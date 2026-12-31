//! Incremental turn-row builder. Large result bodies are prepared only for visible, expanded cards.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use base64::Engine as _;
use gpui_kit::*;
use rainy_protocol::{AssistantBlock, AssistantMessage, ResultContent, TranscriptEntry};
use serde_json::{Map, Value};
use similar::DiffableStr as _;

use crate::i18n::{self, Locale};
use crate::store::chat::{ChatView, RunningTool, TurnRange, assistant_text};
use crate::ui::format_tokens;
use crate::ui::markdown::{prepare_markdown, prepare_typed_html};
use crate::ui::tool_title::{is_command, patch_files, relative_to, tool_title_in};

use super::model::{
    Block, DIFF_CONTEXT, DIFF_TIMEOUT, Diff, Exit, Footer, LINE_CHARS, LineKind, OUTPUT_LINES, Refusal, ResultView, RowSource, SubagentView, SwarmRun,
    TURN_CHUNK_BLOCKS, ToolRow, ToolState, TurnRow,
};

const INLINE_BYTES: usize = 4096;
/// Bounded LRU cache limits for decoded tool previews (diffs, images, clipped large outputs).
const MAX_PREVIEW_ENTRIES: usize = 128;
const MAX_PREVIEW_BYTES: usize = 16 << 20;

fn result_text(content: &[ResultContent]) -> String {
    content
        .iter()
        .filter_map(|block| match block {
            ResultContent::Text { text } => Some(text.as_str()),
            ResultContent::Image { .. } => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn image_format(mime: &str) -> ImageFormat {
    match mime {
        "image/png" => ImageFormat::Png,
        "image/gif" => ImageFormat::Gif,
        "image/webp" => ImageFormat::Webp,
        "image/bmp" => ImageFormat::Bmp,
        "image/svg+xml" => ImageFormat::Svg,
        _ => ImageFormat::Jpeg,
    }
}

/// Commands, whose cards show how they ended.
fn is_terminal(name: &str) -> bool {
    is_command(name) || matches!(name, "command_output" | "stop_command")
}

fn clip_line(text: &str) -> String {
    match text.char_indices().nth(LINE_CHARS) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_owned(),
    }
}

fn clip_output(text: &SharedString) -> (SharedString, usize) {
    let count = text.lines().count();
    if count <= OUTPUT_LINES {
        return (text.clone(), 0);
    }
    let head = text.lines().take(OUTPUT_LINES / 2).collect::<Vec<_>>().join("\n");
    let mut tail = text.lines().rev().take(OUTPUT_LINES / 2).collect::<Vec<_>>();
    tail.reverse();
    (format!("{head}\n…\n{}", tail.join("\n")).into(), count - OUTPUT_LINES)
}

/// Historical results have no line counts. Count common lines without building an edit script,
/// grouping context, or formatting lines for a collapsed card.
fn line_counts(before: &str, after: &str) -> (usize, usize) {
    struct Matches(usize);
    impl similar::algorithms::DiffHook for Matches {
        type Error = std::convert::Infallible;

        fn equal(&mut self, _: usize, _: usize, len: usize) -> Result<(), Self::Error> {
            self.0 += len;
            Ok(())
        }
    }

    if before == after {
        return (0, 0);
    }
    let (old, new) = (before.tokenize_lines(), after.tokenize_lines());
    let mut matched = Matches(0);
    if !old.is_empty() && !new.is_empty() {
        let deadline = Some(Instant::now() + DIFF_TIMEOUT);
        let Ok(()) = similar::algorithms::myers::diff_deadline(&mut matched, &old, 0..old.len(), &new, 0..new.len(), deadline);
    }
    (new.len() - matched.0, old.len() - matched.0)
}

fn diff_of(before: &str, after: &str) -> Diff {
    let diff = similar::TextDiff::configure().timeout(DIFF_TIMEOUT).diff_lines(before, after);
    let (mut added, mut removed) = (0, 0);
    for op in diff.ops() {
        let (_, old, new) = op.as_tag_tuple();
        match op.tag() {
            similar::DiffTag::Delete => removed += old.len(),
            similar::DiffTag::Insert => added += new.len(),
            similar::DiffTag::Replace => {
                removed += old.len();
                added += new.len();
            }
            similar::DiffTag::Equal => {}
        }
    }
    let (mut lines, mut hidden) = (Vec::new(), 0);
    for (index, group) in diff.grouped_ops(DIFF_CONTEXT).iter().enumerate() {
        if index > 0 && lines.len() < OUTPUT_LINES {
            lines.push((LineKind::Gap, SharedString::new_static("⋯")));
        }
        for op in group {
            for change in diff.iter_changes(op) {
                if lines.len() >= OUTPUT_LINES {
                    hidden += 1;
                    continue;
                }
                let (kind, mark) = match change.tag() {
                    similar::ChangeTag::Delete => (LineKind::Removed, '-'),
                    similar::ChangeTag::Insert => (LineKind::Added, '+'),
                    similar::ChangeTag::Equal => (LineKind::Context, ' '),
                };
                lines.push((kind, format!("{mark} {}", clip_line(change.value().trim_end_matches(['\n', '\r']))).into()));
            }
        }
    }
    Diff { added, removed, lines, hidden, truncated: false }
}

fn patch_file_note(file: &Value, locale: Locale) -> String {
    match (file["operation"].as_str(), file["movedFrom"].as_str()) {
        (_, Some(from)) => format!(" · {}", i18n::format(locale, "chat.patchMovedFrom", &[("from", &from)])),
        (Some("create"), _) => format!(" · {}", i18n::text(locale, "chat.patchCreated")),
        (Some("delete"), _) => format!(" · {}", i18n::text(locale, "chat.patchDeleted")),
        _ => String::new(),
    }
}

/// Parse Host-precomputed `previewLines` entries (`{ kind, oldLine?, newLine?, text }`) directly into display lines
/// without running Myers diffing on the UI thread.
fn push_preview_lines(lines_json: &[Value], out: &mut Vec<(LineKind, SharedString)>, hidden: &mut usize) {
    for item in lines_json {
        let Some(kind_str) = item["kind"].as_str() else { continue };
        let raw = item["text"].as_str().unwrap_or_default().trim_end_matches(['\n', '\r']);
        let formatted = match kind_str {
            "context" => (LineKind::Context, format!("  {}", clip_line(raw)).into()),
            "add" => (LineKind::Added, format!("+ {}", clip_line(raw)).into()),
            "remove" => (LineKind::Removed, format!("- {}", clip_line(raw)).into()),
            "gap" => (LineKind::Gap, SharedString::new_static("⋯")),
            "file" => (LineKind::File, clip_line(raw).into()),
            _ => continue,
        };
        if out.len() < OUTPUT_LINES {
            out.push(formatted);
        } else {
            *hidden += 1;
        }
    }
}

fn precomputed_counts_of(tool_name: &str, details: Option<&Map<String, Value>>) -> Option<(usize, usize)> {
    let details = details?;
    match tool_name {
        "write" | "edit" => {
            let added = details.get("added").and_then(Value::as_u64)? as usize;
            let removed = details.get("removed").and_then(Value::as_u64)? as usize;
            Some((added, removed))
        }
        "apply_patch" => {
            if let Some(files) = details.get("files").and_then(Value::as_array)
                && !files.is_empty()
                && files.iter().all(|file| file["added"].is_u64() && file["removed"].is_u64())
            {
                let mut counts = (0usize, 0usize);
                for file in files {
                    counts.0 += file["added"].as_u64().unwrap_or(0) as usize;
                    counts.1 += file["removed"].as_u64().unwrap_or(0) as usize;
                }
                return (files.len() > 1 || counts != (0, 0)).then_some(counts);
            }
            let added = details.get("added").and_then(Value::as_u64)? as usize;
            let removed = details.get("removed").and_then(Value::as_u64)? as usize;
            Some((added, removed))
        }
        _ => None,
    }
}

fn details_has_precomputed_diff(tool_name: &str, details: Option<&Map<String, Value>>) -> bool {
    let Some(details) = details else { return false };
    match tool_name {
        "write" | "edit" => details.get("previewLines").and_then(Value::as_array).is_some(),
        "apply_patch" => {
            details.get("files").and_then(Value::as_array).is_some_and(|files| files.iter().any(|f| f["previewLines"].is_array()))
                || details.get("previewLines").and_then(Value::as_array).is_some()
        }
        _ => false,
    }
}

fn precomputed_diff(tool_name: &str, details: &Value, locale: Locale) -> Option<Diff> {
    match tool_name {
        "write" | "edit" => {
            let arr = details.get("previewLines").and_then(Value::as_array)?;
            let mut lines = Vec::with_capacity(arr.len().min(OUTPUT_LINES));
            let mut hidden = 0usize;
            push_preview_lines(arr, &mut lines, &mut hidden);
            let added = details.get("added").and_then(Value::as_u64).map(|n| n as usize).unwrap_or_else(|| lines.iter().filter(|(k, _)| *k == LineKind::Added).count());
            let removed = details.get("removed").and_then(Value::as_u64).map(|n| n as usize).unwrap_or_else(|| lines.iter().filter(|(k, _)| *k == LineKind::Removed).count());
            let truncated = details.get("truncated").and_then(Value::as_bool).unwrap_or(false);
            Some(Diff { added, removed, lines, hidden, truncated })
        }
        "apply_patch" => {
            if let Some(files) = details.get("files").and_then(Value::as_array)
                && files.iter().any(|file| file["previewLines"].is_array())
            {
                let mut combined = Diff { added: 0, removed: 0, lines: Vec::new(), hidden: 0, truncated: details["truncated"].as_bool().unwrap_or(false) };
                for file in files {
                    let path = file["path"].as_str().unwrap_or_default();
                    let note = patch_file_note(file, locale);
                    if let Some(arr) = file.get("previewLines").and_then(Value::as_array) {
                        if files.len() > 1 {
                            if combined.lines.len() < OUTPUT_LINES {
                                combined.lines.push((LineKind::File, format!("{path}{note}").into()));
                            } else {
                                combined.hidden += 1;
                            }
                        }
                        let before_len = combined.lines.len();
                        push_preview_lines(arr, &mut combined.lines, &mut combined.hidden);
                        combined.added += file["added"].as_u64().map(|n| n as usize).unwrap_or_else(|| combined.lines[before_len..].iter().filter(|(k, _)| *k == LineKind::Added).count());
                        combined.removed += file["removed"].as_u64().map(|n| n as usize).unwrap_or_else(|| combined.lines[before_len..].iter().filter(|(k, _)| *k == LineKind::Removed).count());
                        combined.truncated |= file["truncated"].as_bool().unwrap_or(false);
                    } else if let Some(after) = file["after"].as_str() {
                        let diff = diff_of(file["before"].as_str().unwrap_or_default(), after);
                        combined.added += diff.added;
                        combined.removed += diff.removed;
                        if files.len() > 1 {
                            if combined.lines.len() < OUTPUT_LINES {
                                combined.lines.push((LineKind::File, format!("{path}{note}").into()));
                            } else {
                                combined.hidden += 1;
                            }
                        }
                        for line in diff.lines {
                            if combined.lines.len() < OUTPUT_LINES {
                                combined.lines.push(line);
                            } else {
                                combined.hidden += 1;
                            }
                        }
                        combined.hidden += diff.hidden;
                    }
                }
                return (!combined.lines.is_empty() || combined.added + combined.removed > 0 || combined.truncated).then_some(combined);
            }
            let arr = details.get("previewLines").and_then(Value::as_array)?;
            let mut lines = Vec::with_capacity(arr.len().min(OUTPUT_LINES));
            let mut hidden = 0usize;
            push_preview_lines(arr, &mut lines, &mut hidden);
            let added = details.get("added").and_then(Value::as_u64).map(|n| n as usize).unwrap_or_else(|| lines.iter().filter(|(k, _)| *k == LineKind::Added).count());
            let removed = details.get("removed").and_then(Value::as_u64).map(|n| n as usize).unwrap_or_else(|| lines.iter().filter(|(k, _)| *k == LineKind::Removed).count());
            let truncated = details.get("truncated").and_then(Value::as_bool).unwrap_or(false);
            (!lines.is_empty() || added + removed > 0 || truncated).then_some(Diff { added, removed, lines, hidden, truncated })
        }
        _ => None,
    }
}

/// A `toolResult` entry of the turn.
struct ResultEntry<'a> {
    id: &'a str,
    call_id: &'a str,
    tool_name: &'a str,
    content: &'a [ResultContent],
    is_error: bool,
    details: Option<&'a Value>,
}

/// The diff of each file an `apply_patch` call changed, under a line naming the file.
fn patch_diff(files: &[Value], locale: Locale) -> Option<Diff> {
    let mut combined = Diff { added: 0, removed: 0, lines: Vec::new(), hidden: 0, truncated: false };
    for file in files {
        let path = file["path"].as_str().unwrap_or_default();
        let Some(after) = file["after"].as_str() else { continue };
        let note = patch_file_note(file, locale);
        let diff = diff_of(file["before"].as_str().unwrap_or_default(), after);
        combined.added += diff.added;
        combined.removed += diff.removed;
        if files.len() > 1 {
            if combined.lines.len() < OUTPUT_LINES {
                combined.lines.push((LineKind::File, format!("{path}{note}").into()));
            } else {
                combined.hidden += 1;
            }
        }
        for line in diff.lines {
            if combined.lines.len() < OUTPUT_LINES {
                combined.lines.push(line);
            } else {
                combined.hidden += 1;
            }
        }
        combined.hidden += diff.hidden;
    }
    (!combined.lines.is_empty() || combined.added + combined.removed > 0).then_some(combined)
}

fn result_view(result: &ResultEntry<'_>) -> ResultView {
    let details = result.details.and_then(Value::as_object);
    let field = |key: &str| details.and_then(|details| details.get(key));
    let string = |key: &str| field(key).and_then(Value::as_str);
    let refused = match string("refused") {
        Some("user") => Some(Refusal::User),
        Some("mode") => Some(Refusal::Mode),
        _ => None,
    };
    let files: &[Value] = field("files").and_then(Value::as_array).map_or(&[], Vec::as_slice);
    let suppressed = result.is_error || refused.is_some();
    let precomputed_counts = (!suppressed).then(|| precomputed_counts_of(result.tool_name, details)).flatten();
    let has_precomputed_diff = !suppressed && details_has_precomputed_diff(result.tool_name, details);
    let has_diff = if suppressed {
        false
    } else if has_precomputed_diff || precomputed_counts.is_some() {
        true
    } else {
        match result.tool_name {
            "write" | "edit" => string("after").is_some(),
            "apply_patch" => files.iter().any(|file| file["after"].is_string()),
            _ => false,
        }
    };
    let undoable_field = field("undoable").and_then(Value::as_bool) == Some(true);
    let (changes, undo): (Vec<SharedString>, Vec<SharedString>) = match result.tool_name {
        _ if suppressed => (Vec::new(), Vec::new()),
        "write" | "edit" => {
            let id: SharedString = result.call_id.to_owned().into();
            (vec![id.clone()], if undoable_field { vec![id] } else { Vec::new() })
        }
        "apply_patch" => {
            let id = |file: &Value| file["changeId"].as_str().map(|id| SharedString::from(id.to_owned()));
            (files.iter().filter_map(id).collect(), files.iter().filter(|file| file["undoable"].as_bool() == Some(true)).filter_map(id).collect())
        }
        _ => (Vec::new(), Vec::new()),
    };
    let plan = (matches!(result.tool_name, "todo_write" | "update_plan" | "write_todos") && !result.is_error).then(|| {
        field("plan")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|item| (SharedString::from(item["text"].as_str().unwrap_or_default().to_owned()), SharedString::from(item["status"].as_str().unwrap_or("pending").to_owned())))
            .collect()
    });
    let exit = (is_terminal(result.tool_name) && details.is_some() && refused.is_none()).then(|| {
        match (field("exitCode").and_then(Value::as_i64), string("signal")) {
            (Some(code), _) => Exit::Code(code),
            (None, Some(signal)) => Exit::Signal(signal.to_owned().into()),
            // A command left running in the background has no exit code yet, which is not a failure.
            _ if string("state") == Some("running") || (field("jobId").is_some() && string("state") != Some("exited")) => Exit::Background,
            _ => Exit::Unknown,
        }
    });
    let mut bytes = 0;
    let mut has_images = false;
    for block in result.content {
        match block {
            ResultContent::Text { text } => bytes += text.len() + 1,
            ResultContent::Image { .. } => has_images = true,
        }
    }
    ResultView {
        entry: result.id.to_owned().into(),
        text: (bytes <= INLINE_BYTES + 1).then(|| result_text(result.content).into()),
        has_diff,
        precomputed_counts,
        has_precomputed_diff,
        has_images,
        exit,
        refused,
        undoable: !undo.is_empty(),
        changes,
        undo,
        plan,
        failed: result.is_error,
    }
}

#[derive(Default)]
pub(super) struct ResultPreview {
    pub counts: Option<(usize, usize)>,
    pub diff: Option<Diff>,
    pub images: Vec<Arc<Image>>,
    pub output: Option<(SharedString, usize)>,
}

impl ResultPreview {
    fn estimated_bytes(&self) -> usize {
        let mut bytes = std::mem::size_of::<Self>();
        if let Some(diff) = &self.diff {
            bytes += diff.lines.iter().map(|(_, s)| s.len() + 24).sum::<usize>();
        }
        bytes += self.images.iter().map(|img| img.bytes.len() + 64).sum::<usize>();
        if let Some((text, _)) = &self.output {
            bytes += text.len();
        }
        bytes
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct PreviewKey {
    pub session: SharedString,
    pub entry: SharedString,
    pub open: bool,
    locale_zh: bool,
}

impl PreviewKey {
    pub(super) fn new(session: SharedString, entry: SharedString, open: bool, locale: Locale) -> Self {
        Self { session, entry, open, locale_zh: matches!(locale, Locale::Zh) }
    }
}

struct CachedPreview {
    preview: Rc<ResultPreview>,
    bytes: usize,
    tick: u64,
}

/// Bounded LRU cache of computed tool card previews (diffs, decoded images, clipped large outputs).
/// Persists across scroll-out/scroll-back while capping memory to `max_entries` and `max_bytes`.
pub struct PreviewCache {
    entries: HashMap<PreviewKey, CachedPreview>,
    in_flight: HashSet<PreviewKey>,
    total_bytes: usize,
    tick: u64,
    max_entries: usize,
    max_bytes: usize,
}

impl Default for PreviewCache {
    fn default() -> Self {
        Self::with_limits(MAX_PREVIEW_ENTRIES, MAX_PREVIEW_BYTES)
    }
}

impl Global for PreviewCache {}

impl PreviewCache {
    pub(super) fn with_limits(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            in_flight: HashSet::new(),
            total_bytes: 0,
            tick: 0,
            max_entries: max_entries.max(1),
            max_bytes: max_bytes.max(1),
        }
    }

    pub(super) fn contains(&self, key: &PreviewKey) -> bool {
        self.entries.contains_key(key)
    }

    pub(super) fn get(&mut self, key: &PreviewKey) -> Option<Rc<ResultPreview>> {
        let entry = self.entries.get_mut(key)?;
        self.tick = self.tick.wrapping_add(1);
        entry.tick = self.tick;
        Some(Rc::clone(&entry.preview))
    }

    pub(super) fn begin_flight(&mut self, key: &PreviewKey) -> bool {
        self.in_flight.insert(key.clone())
    }

    pub(super) fn end_flight(&mut self, key: &PreviewKey) {
        self.in_flight.remove(key);
    }

    pub(super) fn insert(&mut self, key: PreviewKey, preview: Rc<ResultPreview>) {
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        let bytes = preview.estimated_bytes();
        if let Some(old) = self.entries.insert(key.clone(), CachedPreview { preview, bytes, tick }) {
            self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
        }
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        while self.entries.len() > self.max_entries || (self.total_bytes > self.max_bytes && self.entries.len() > 1) {
            let victim = self
                .entries
                .iter()
                .filter(|(k, _)| *k != &key)
                .min_by_key(|(_, v)| v.tick)
                .map(|(k, _)| k.clone());
            let Some(victim) = victim else { break };
            if let Some(removed) = self.entries.remove(&victim) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
            }
        }
    }
}

/// Self-contained payload extracted on the UI thread in O(1) so legacy Myers diffs, base64 image decoding,
/// and large output clipping can run off the UI thread via `cx.background_spawn`.
pub(super) struct PreviewJob {
    tool_name: String,
    open: bool,
    locale: Locale,
    has_diff: bool,
    precomputed_counts: Option<(usize, usize)>,
    details: Option<Value>,
    images: Vec<(String, String)>,
    output_text: Option<String>,
}

/// Fast-path parser for Host-precomputed `details.previewLines` (microseconds, zero Myers diffing).
pub(super) fn fast_precomputed_preview(view: &ChatView, result: &ResultView, locale: Locale) -> Option<ResultPreview> {
    if !result.has_precomputed_diff {
        return None;
    }
    let TranscriptEntry::ToolResult { tool_name, details, .. } = view.entry(result.entry.as_ref())? else { return None };
    let diff = precomputed_diff(tool_name, details.as_ref()?, locale)?;
    let counts = result.precomputed_counts.or(Some((diff.added, diff.removed)));
    Some(ResultPreview { counts, diff: Some(diff), images: Vec::new(), output: None })
}

/// Extract raw inputs for background preview computation using O(1) entry lookup (safe across chunked turns).
pub(super) fn extract_preview_job(view: &ChatView, result: &ResultView, open: bool, locale: Locale) -> Option<PreviewJob> {
    let TranscriptEntry::ToolResult { tool_name, content, details, .. } = view.entry(result.entry.as_ref())? else { return None };
    let images = if open && result.has_images {
        content
            .iter()
            .filter_map(|block| match block {
                ResultContent::Image { data, mime_type } => Some((mime_type.clone(), data.clone())),
                ResultContent::Text { .. } => None,
            })
            .collect()
    } else {
        Vec::new()
    };
    let output_text = (open && result.text.is_none() && result.plan.is_none() && result.refused.is_none())
        .then(|| result_text(content));
    Some(PreviewJob {
        tool_name: tool_name.clone(),
        open,
        locale,
        has_diff: result.has_diff,
        precomputed_counts: result.precomputed_counts,
        details: result.has_diff.then(|| details.clone()).flatten(),
        images,
        output_text,
    })
}

/// Execute diffing, base64 image decoding, and large output clipping (designed to run on a background worker).
pub(super) fn compute_preview(job: PreviewJob) -> ResultPreview {
    let mut preview = ResultPreview { counts: job.precomputed_counts, ..ResultPreview::default() };
    if job.has_diff
        && let Some(details) = job.details.as_ref()
    {
        if job.open {
            if let Some(diff) = precomputed_diff(&job.tool_name, details, job.locale) {
                preview.counts = preview.counts.or(Some((diff.added, diff.removed)));
                preview.diff = Some(diff);
            } else {
                let patch = job.tool_name == "apply_patch";
                preview.diff = if patch {
                    details["files"].as_array().and_then(|files| patch_diff(files, job.locale))
                } else {
                    details["after"].as_str().map(|after| diff_of(details["before"].as_str().unwrap_or_default(), after))
                };
                preview.counts = preview.counts.or_else(|| preview.diff.as_ref().map(|diff| (diff.added, diff.removed)));
            }
        } else if preview.counts.is_none() {
            let patch = job.tool_name == "apply_patch";
            let files: Option<&[Value]> = if patch {
                details["files"].as_array().map(Vec::as_slice)
            } else {
                Some(std::slice::from_ref(details))
            };
            if let Some(files) = files {
                let mut counts = (0, 0);
                for file in files {
                    if let (Some(a), Some(r)) = (file["added"].as_u64(), file["removed"].as_u64()) {
                        counts.0 += a as usize;
                        counts.1 += r as usize;
                        continue;
                    }
                    let Some(after) = file["after"].as_str() else { continue };
                    let (added, removed) = line_counts(file["before"].as_str().unwrap_or_default(), after);
                    counts.0 += added;
                    counts.1 += removed;
                }
                preview.counts = (!patch || files.len() > 1 || counts != (0, 0)).then_some(counts);
            }
        }
    }
    if !job.images.is_empty() {
        let engine = base64::engine::general_purpose::STANDARD;
        preview.images = job
            .images
            .into_iter()
            .filter_map(|(mime, data)| Some(Arc::new(Image::from_bytes(image_format(&mime), engine.decode(data).ok()?))))
            .collect();
    }
    if let Some(raw) = job.output_text
        && preview.diff.is_none()
    {
        let text: SharedString = raw.into();
        preview.output = Some(if job.tool_name == "task" { (text, 0) } else { clip_output(&text) });
    }
    preview
}

/// Synchronous preview builder kept for unit tests; production UI runs `compute_preview` on `background_spawn`.
#[cfg(test)]
pub(super) fn prepare_preview(view: &ChatView, row: usize, result: &ResultView, open: bool, locale: Locale) -> Option<ResultPreview> {
    if row < usize::from(view.truncated) {
        return None;
    }
    let job = extract_preview_job(view, result, open, locale)?;
    Some(compute_preview(job))
}

/// A path inside the chat's folder as the line shows it, relative to the folder; others as they are.
fn shown_path(cwd: &str, path: &str) -> Option<String> {
    relative_to(path, cwd)
}

/// A sub-agent's steps from a `task` call's `details`.
fn subagent_view(locale: Locale, cwd: &str, details: &Value) -> SubagentView {
    let empty = Map::new();
    let steps: Vec<(SharedString, ToolState)> = details["activity"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|call| match call {
            // Chats from before 4.13 kept only each step's tool.
            Value::String(name) => (SharedString::from(name.clone()), ToolState::Done),
            _ => {
                let name = call["name"].as_str().unwrap_or_default();
                let arguments = call["args"].as_object().unwrap_or(&empty);
                let state = match call["state"].as_str() {
                    Some("running") => ToolState::Running,
                    Some("failed") => ToolState::Failed,
                    _ => ToolState::Done,
                };
                (tool_title_in(locale, name, arguments, Some(cwd)).into(), state)
            }
        })
        .collect();
    let calls = details["calls"].as_u64().map_or(0, |calls| calls as usize).max(steps.len());
    SubagentView {
        earlier: calls - steps.len(),
        calls,
        steps,
        model: details["model"].as_str().map(|model| model.to_owned().into()),
        stopped: details["stopped"].as_str().map(|stopped| stopped.to_owned().into()),
    }
}

/// A path as the Host reaches it: relative ones are in the chat's folder.
fn host_path(cwd: &str, path: &str) -> String {
    let absolute = path.starts_with('/') || path.starts_with('\\') || path.as_bytes().get(1) == Some(&b':');
    if absolute || cwd.is_empty() { path.to_owned() } else { format!("{}/{}", cwd.trim_end_matches(['/', '\\']), path.trim_start_matches("./")) }
}

struct BuildContext<'a> {
    locale: Locale,
    cwd: &'a str,
    running: &'a BTreeMap<String, RunningTool>,
    waiting: HashSet<&'a str>,
    /// Calls the user undid, from the `context` entries that record it.
    reverted: &'a HashSet<String>,
    /// Entry id of the newest compaction checkpoint in the loaded window.
    latest_compaction: Option<&'a str>,
    thinking_since: Option<&'a (String, Instant)>,
    /// The chat runs a turn (not a compaction), and when it last changed.
    turn_running: bool,
    changed_at: Instant,
    compacting: bool,
}

/// Parts of an earlier build of a turn that come out the same: finished text/thinking blocks,
/// finished `ToolRow`s, immutable `ResultView`s, unchanged chunk slices, and settled preceding stream blocks.
#[derive(Default)]
struct Reuse<'a> {
    blocks: HashMap<&'a str, &'a Block>,
    stream_blocks: HashMap<&'a str, &'a Block>,
    tools: HashMap<&'a str, &'a ToolRow>,
    results: HashMap<&'a str, &'a Arc<ResultView>>,
    user: Option<(&'a SharedString, &'a SharedString)>,
    chunks: HashMap<&'a str, &'a Arc<[Block]>>,
}

impl<'a> Reuse<'a> {
    fn of_slice(rows: &'a [TurnRow]) -> Self {
        let mut reuse = Self::default();
        for row in rows {
            if reuse.user.is_none()
                && let (Some((text, _)), Some(html)) = (&row.user, &row.user_html)
            {
                reuse.user = Some((text, html));
            }
            reuse.chunks.insert(row.key.as_ref(), &row.blocks);
            reuse.take(&row.blocks);
        }
        reuse
    }

    fn take(&mut self, blocks: &'a [Block]) {
        let reuse = self;
        for block in blocks {
            match block {
                Block::Thinking { key, live: false, .. } | Block::Text { key, .. } => {
                    if key.starts_with("stream:") {
                        reuse.stream_blocks.insert(key.as_ref(), block);
                    } else {
                        reuse.blocks.insert(key.as_ref(), block);
                    }
                }
                Block::Tool(tool) => {
                    if let Some(result) = &tool.result {
                        reuse.results.insert(result.entry.as_ref(), result);
                    }
                    if matches!(tool.state, ToolState::Done | ToolState::Failed) {
                        reuse.tools.insert(tool.call_id.as_ref(), tool);
                    }
                }
                Block::Swarm(run) => reuse.take(&run.blocks),
                _ => {}
            }
        }
    }
}

/// A finished call of the swarm tools, which folds with its neighbours.
fn swarm_call(block: &Block) -> Option<&ToolRow> {
    match block {
        Block::Tool(tool) if tool.name.starts_with("swarm_") && matches!(tool.state, ToolState::Done | ToolState::Failed) => Some(tool),
        _ => None,
    }
}

/// Fold even a single board delivery, or a run of two or more finished swarm calls. Leave live tools
/// and the thinking after the last call visible.
fn fold_swarm(blocks: Vec<Block>) -> Vec<Block> {
    let mut out = Vec::with_capacity(blocks.len());
    let mut at = 0;
    while at < blocks.len() {
        let mut end = at;
        let mut last = at;
        let mut first = None;
        let mut received = 0;
        let mut calls = Vec::new();
        while let Some(block) = blocks.get(end) {
            if let Some(tool) = swarm_call(block) {
                first.get_or_insert(&tool.call_id);
                calls.push(tool);
                last = end;
            } else if let Block::SwarmPost { key, .. } = block {
                first.get_or_insert(key);
                received += 1;
                last = end;
            } else if !matches!(block, Block::Thinking { live: false, .. }) {
                break;
            }
            end += 1;
        }
        let Some(first) = first.filter(|_| received > 0 || calls.len() >= 2) else {
            out.push(blocks[at].clone());
            at += 1;
            continue;
        };
        let count = |name: &str| calls.iter().filter(|tool| tool.name.as_ref() == name).count();
        let (added, posted, waited) = (count("swarm_add"), count("swarm_post"), count("swarm_wait"));
        out.push(Block::Swarm(SwarmRun {
            key: format!("swarm:{first}").into(),
            blocks: blocks[at..=last].to_vec().into(),
            added,
            posted,
            received,
            waited,
            other: calls.len() - added - posted - waited,
            failed: calls.iter().any(|tool| tool.state == ToolState::Failed),
        }));
        at = last + 1;
    }
    out
}

/// Whether a block of an earlier build comes out the same: no call in it runs, waits, or was undone since,
/// and any compaction divider still has the same `is_latest` status.
fn settled(block: &Block, ctx: &BuildContext<'_>) -> bool {
    match block {
        Block::Tool(tool) => {
            let id = tool.call_id.as_ref();
            !matches!(tool.state, ToolState::Running | ToolState::Waiting)
                && !ctx.running.contains_key(id)
                && !ctx.waiting.contains(id)
                && tool.reverted == reverted(ctx, id, tool.result.as_deref())
        }
        Block::Compaction { key, is_latest, .. } => *is_latest == (ctx.latest_compaction == Some(key.as_ref())),
        Block::Swarm(run) => run.blocks.iter().all(|block| settled(block, ctx)),
        _ => true,
    }
}

fn prepare_block_markdown(raw: &SharedString) -> SharedString {
    if !raw.contains("\\(") && !raw.contains("\\[") {
        raw.clone()
    } else {
        prepare_markdown(raw)
    }
}

/// Whether the user undid a call: its own id for `write` and `edit`, every file's change for `apply_patch`.
fn reverted(ctx: &BuildContext<'_>, id: &str, result: Option<&ResultView>) -> bool {
    ctx.reverted.contains(id) || result.is_some_and(|result| !result.changes.is_empty() && result.changes.iter().all(|change| ctx.reverted.contains(change.as_ref())))
}

/// `unfinished`: a call without a result is still to run.
fn tool_row(
    ctx: &BuildContext<'_>,
    results: &HashMap<&str, ResultEntry<'_>>,
    reuse: Option<&Reuse<'_>>,
    entry_id: &str,
    id: &str,
    name: &str,
    arguments: &Map<String, Value>,
    unfinished: bool,
) -> ToolRow {
    let result = results.get(id);
    let running = ctx.running.get(id);
    let state = if ctx.waiting.contains(id) {
        ToolState::Waiting
    } else if let Some(result) = result {
        if result.is_error { ToolState::Failed } else { ToolState::Done }
    } else if running.is_some() || unfinished {
        ToolState::Running
    } else {
        ToolState::Failed
    };

    // Fast path: reuse an already-finished ToolRow whole (zero title/subagent/clip_output work during streaming).
    if matches!(state, ToolState::Done | ToolState::Failed)
        && let Some(prev) = reuse.and_then(|r| r.tools.get(id))
        && prev.state == state
        && prev.entry_id.as_ref() == entry_id
        && prev.name.as_ref() == name
        && prev.result.as_ref().map(|r| r.entry.as_ref()) == result.map(|r| r.id)
        && prev.reverted == reverted(ctx, id, prev.result.as_deref())
    {
        return (*prev).clone();
    }

    let subagent = (name == "task").then(|| {
        let details = result.and_then(|result| result.details).or_else(|| running.and_then(|tool| tool.details.as_ref()));
        Arc::new(details.map_or_else(SubagentView::default, |details| subagent_view(ctx.locale, ctx.cwd, details)))
    });
    let result = result.map(|result| match reuse.and_then(|reuse| reuse.results.get(result.id)) {
        Some(view) => Arc::clone(view),
        None => Arc::new(result_view(result)),
    });
    let output: Option<SharedString> = match &result {
        Some(result) => result.text.clone(),
        None => running.and_then(|tool| tool.partial.clone()).map(Into::into),
    };
    let clipped_output = output.as_ref().map(clip_output);
    let command = is_command(name).then(|| arguments.get("command").and_then(Value::as_str).unwrap_or_default().to_owned().into());
    let patched = (name == "apply_patch").then(|| patch_files(arguments.get("input").and_then(Value::as_str).unwrap_or_default())).filter(|files| files.len() == 1);
    let file = arguments
        .get("file_path")
        .and_then(Value::as_str)
        .or_else(|| patched.as_ref().map(|files| files[0]))
        .filter(|path| !path.trim().is_empty())
        .map(|path| (SharedString::from(shown_path(ctx.cwd, path).unwrap_or_else(|| path.to_owned())), SharedString::from(host_path(ctx.cwd, path))));
    let is_reverted = reverted(ctx, id, result.as_deref());
    let title = match arguments.get("teamMember").and_then(Value::as_str).filter(|member| !member.is_empty()) {
        // A call of an external agent's team member (Antigravity), not of the chat's own agent.
        Some(member) => format!("{member} · {}", tool_title_in(ctx.locale, name, arguments, Some(ctx.cwd))),
        None => tool_title_in(ctx.locale, name, arguments, Some(ctx.cwd)),
    };
    ToolRow {
        entry_id: entry_id.to_owned().into(),
        call_id: id.to_owned().into(),
        name: name.to_owned().into(),
        title: title.into(),
        command,
        state,
        output,
        clipped_output,
        file,
        result,
        reverted: is_reverted,
        subagent,
    }
}

struct AssistantBlocksInput<'a> {
    ctx: &'a BuildContext<'a>,
    results: &'a HashMap<&'a str, ResultEntry<'a>>,
    reuse: Option<&'a Reuse<'a>>,
    key: &'a str,
    message: &'a AssistantMessage,
    /// `live`: the message is the stream; `pending`: its turn is still running.
    live: bool,
    pending: bool,
    thinking_ms: Option<&'a Map<String, Value>>,
}

fn assistant_blocks(input: AssistantBlocksInput<'_>, out: &mut Vec<Block>) {
    let AssistantBlocksInput { ctx, results, reuse, key, message, live, pending, thinking_ms } = input;
    let last = message.content.len().saturating_sub(1);
    for (index, block) in message.content.iter().enumerate() {
        let block_key = format!("{key}:{index}");
        if !live
            && let Some(earlier) = reuse.and_then(|reuse| reuse.blocks.get(block_key.as_str()))
        {
            out.push((*earlier).clone());
            continue;
        }
        // Inside an active stream, preceding blocks (< last) are already settled and can be reused if unchanged.
        if live && index < last {
            let lookup_key = if matches!(block, AssistantBlock::Thinking { .. }) && message.timestamp > 0.0 {
                format!("think:{}:{index}", message.timestamp)
            } else {
                block_key.clone()
            };
            let candidate = reuse.and_then(|r| r.stream_blocks.get(lookup_key.as_str()).or_else(|| r.blocks.get(lookup_key.as_str())));
            if let Some(earlier) = candidate {
                let matches_content = match (block, *earlier) {
                    (AssistantBlock::Text { text, .. }, Block::Text { text: prev, .. }) => prev.as_ref() == text.as_str(),
                    (AssistantBlock::Thinking { thinking, redacted, .. }, Block::Thinking { text: prev, redacted: prev_red, live: false, .. }) => {
                        prev.as_ref() == thinking.as_str() && *prev_red == redacted.unwrap_or(false)
                    }
                    _ => false,
                };
                if matches_content {
                    out.push((*earlier).clone());
                    continue;
                }
            }
        }
        match block {
            AssistantBlock::Thinking { thinking, redacted, .. } => {
                let redacted = redacted.unwrap_or(false);
                if thinking.trim().is_empty() && !redacted {
                    continue;
                }
                let is_live_block = live && index == last;
                let live_started = is_live_block.then(|| {
                    let live_key = format!("{}:{index}", message.timestamp);
                    ctx.thinking_since.filter(|(k, _)| *k == live_key).map(|(_, since)| *since)
                }).flatten();
                let duration_ms = thinking_ms
                    .and_then(|map| map.get(&index.to_string()))
                    .and_then(Value::as_f64)
                    .or_else(|| live_started.map(|since| since.elapsed().as_millis() as f64));
                // The same key while the reply streams and once it is saved, so a block the user opened stays open when
                // the reply ends (the streaming message and the saved one share their start time).
                let key_id = if message.timestamp > 0.0 { format!("think:{}:{index}", message.timestamp) } else { block_key };
                let text: SharedString = thinking.clone().into();
                let prepared = prepare_block_markdown(&text);
                out.push(Block::Thinking {
                    key: key_id.into(),
                    entry_id: key.to_owned().into(),
                    text,
                    prepared,
                    redacted,
                    live: is_live_block,
                    duration_ms,
                    started_at: live_started,
                });
            }
            AssistantBlock::Text { text, .. } => {
                if !text.trim().is_empty() {
                    let raw: SharedString = text.clone().into();
                    let prepared = prepare_block_markdown(&raw);
                    out.push(Block::Text { key: block_key.into(), text: raw, prepared });
                }
            }
            AssistantBlock::ToolCall { id, name, arguments, .. } => {
                out.push(Block::Tool(tool_row(ctx, results, reuse, key, id, name, arguments, live || pending)));
            }
        }
    }
    match message.stop_reason.as_str() {
        "error" => out.push(Block::Error { entry_id: key.to_owned().into(), text: message.error_message.clone().unwrap_or_default().into() }),
        "aborted" => out.push(Block::Muted { entry_id: key.to_owned().into(), text: i18n::text(ctx.locale, "chat.stopped").into() }),
        _ => {}
    }
}

fn turn_key<'a>(entries: &'a [TranscriptEntry], range: &TurnRange) -> &'a str {
    match entries.get(range.user.unwrap_or(range.items.start)) {
        Some(TranscriptEntry::User { id, .. }) => id,
        Some(TranscriptEntry::Context { id, label, .. }) if label == "swarm" => id,
        _ => "lead",
    }
}

/// Whether an earlier build of a turn (one or more chunks) comes out the same: the same entries, and none of
/// its calls runs, waits, was undone, or lost its latest-compaction badge.
fn unchanged_turn(chunks: &[TurnRow], entries: &[TranscriptEntry], range: &TurnRange, ctx: &BuildContext<'_>) -> bool {
    let Some(first) = chunks.first() else { return false };
    let ids = &first.source.entries;
    let user = range.user.and_then(|idx| entries.get(idx));
    let items = &entries[range.items.clone()];
    !first.source.live
        && ids.len() == usize::from(user.is_some()) + items.len()
        && user.into_iter().chain(items.iter()).zip(ids.iter()).all(|(entry, id)| entry.id() == id.as_ref())
        && chunks.iter().all(|chunk| chunk.blocks.iter().all(|block| settled(block, ctx)))
}

struct TurnBuildInput<'a> {
    ctx: &'a BuildContext<'a>,
    chat: &'a SharedString,
    user_entry: Option<&'a TranscriptEntry>,
    items: &'a [TranscriptEntry],
    key: &'a str,
    live: bool,
    stream: Option<&'a AssistantMessage>,
    reuse: Option<&'a Reuse<'a>>,
}

/// Build one turn, splitting long turns (`blocks.len() > TURN_CHUNK_BLOCKS`) into virtualized `TurnRow` chunks
/// so GPUI's `ListState` only lays out blocks near the viewport.
fn build_turn_chunks(input: TurnBuildInput<'_>, out: &mut Vec<TurnRow>) {
    let TurnBuildInput { ctx, chat, user_entry, items, key, live, stream, reuse } = input;
    let locale = ctx.locale;
    let mut results: HashMap<&str, ResultEntry<'_>> = HashMap::new();
    for item in items {
        if let TranscriptEntry::ToolResult { id, tool_call_id, tool_name, content, is_error, details, .. } = item {
            results.entry(tool_call_id.as_str()).or_insert(ResultEntry { id, call_id: tool_call_id, tool_name, content, is_error: *is_error, details: details.as_ref() });
        }
    }
    let mut blocks = Vec::new();
    let mut footer = None;
    let mut copy = None;
    // The answer is the last reply when it called no tools, or when it failed or stopped.
    let answer = (!live)
        .then(|| {
            items.iter().rev().find_map(|item| match item {
                TranscriptEntry::Assistant { id, message, .. } => Some((id.as_str(), message)),
                _ => None,
            })
        })
        .flatten()
        .filter(|(_, message)| {
            matches!(message.stop_reason.as_str(), "error" | "aborted")
                || !message.content.iter().any(|block| matches!(block, AssistantBlock::ToolCall { .. }))
        })
        .map(|(id, _)| id);
    let mut answer_from = None;
    let (mut work_steps, mut reads, mut searches, mut changes, mut commands, mut others) = (0, 0, 0, 0, 0, 0);
    for item in items {
        match item {
            TranscriptEntry::Assistant { id, .. } if Some(id.as_str()) == answer => {}
            TranscriptEntry::Assistant { .. } => work_steps += 1,
            TranscriptEntry::ToolResult { tool_name, details, .. } => {
                work_steps += 1;
                match tool_name.as_str() {
                    "read" => reads += 1,
                    "grep" | "glob" | "recall" => searches += 1,
                    "write" | "edit" => changes += 1,
                    "apply_patch" => changes += details.as_ref().and_then(|details| details["files"].as_array()).map_or(1, |files| files.len().max(1)),
                    "bash" | "pwsh" => commands += 1,
                    _ => others += 1,
                }
            }
            _ => {}
        }
    }
    let summary = [
        (reads, "chat.readFiles"),
        (searches, "chat.searched"),
        (changes, "chat.changedFiles"),
        (commands, "chat.ranCommands"),
        (others, "chat.calledTools"),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, key)| i18n::format(locale, key, &[("count", &count)]))
    .collect::<Vec<_>>()
    .join(" · ");
    for item in items {
        match item {
            TranscriptEntry::Assistant { id, message, thinking_ms, .. } => {
                if Some(id.as_str()) == answer {
                    answer_from = Some(blocks.len());
                }
                assistant_blocks(
                    AssistantBlocksInput { ctx, results: &results, reuse, key: id, message, live: false, pending: live, thinking_ms: thinking_ms.as_ref() },
                    &mut blocks,
                );
                if !live {
                    let text = assistant_text(message);
                    if !text.is_empty() {
                        copy = Some(text.into());
                    }
                }
            }
            TranscriptEntry::Notice { id, level, text, code, .. } => {
                // A stopped reply already says so right above.
                let stopped = i18n::text(locale, "chat.stopped");
                let said = code.as_deref() == Some("stopped") && matches!(blocks.last(), Some(Block::Muted { text, .. }) if text.as_ref() == stopped);
                if !said {
                    blocks.push(Block::Notice { entry_id: id.clone().into(), level: level.clone().into(), text: text.clone().into() });
                }
            }
            TranscriptEntry::Compaction { id, summary, tokens_before, trigger, request, .. } => {
                let is_recall = request.as_ref().and_then(|request| request["mode"].as_str()) == Some("recall");
                let label_key = match (trigger == "manual", is_recall) {
                    (true, true) => "chat.compactionRecallManual",
                    (false, true) => "chat.compactionRecall",
                    (true, false) => "chat.compactionManual",
                    (false, false) => "chat.compaction",
                };
                let label = i18n::format(locale, label_key, &[("tokens", &format_tokens(*tokens_before))]);
                let summary_ss: SharedString = summary.clone().into();
                let prepared = if summary_ss.trim().is_empty() { SharedString::default() } else { prepare_block_markdown(&summary_ss) };
                let is_latest = ctx.latest_compaction == Some(id.as_str());
                blocks.push(Block::Compaction {
                    key: id.clone().into(),
                    label: label.into(),
                    summary: summary_ss,
                    prepared,
                    is_recall,
                    is_latest,
                });
            }
            TranscriptEntry::Cleared { id, entry_ids, tokens_before, tokens_after, .. } => {
                let freed = format_tokens((tokens_before - tokens_after).max(0.0));
                let text = i18n::format(locale, "chat.clearedOutputs", &[("count", &entry_ids.len()), ("tokens", &freed)]);
                blocks.push(Block::Cleared { entry_id: id.clone().into(), text: text.into() });
            }
            TranscriptEntry::Context { id, label, text, reverted: None, .. } if label == "swarm" => {
                blocks.push(Block::SwarmPost { key: id.clone().into(), text: text.clone().into() });
            }
            TranscriptEntry::Context { id, label, reverted, .. } => {
                let text = match reverted {
                    Some(ids) => i18n::format(locale, "chat.revertedNotice", &[("count", &ids.len())]),
                    None => i18n::text(locale, match label.as_str() {
                        "collaboration" => "collab.context",
                        "instructions" => "chat.contextInstructions",
                        "memory" => "chat.contextMemory",
                        "reference" => "chat.contextReference",
                        _ => "chat.contextNotice",
                    })
                    .to_owned(),
                };
                blocks.push(Block::Muted { entry_id: id.clone().into(), text: text.into() });
            }
            TranscriptEntry::Turn { id, duration_ms, usage, requests, .. } => {
                footer = Some(Footer { id: id.clone().into(), duration_ms: *duration_ms, usage: usage.clone(), requests: *requests });
            }
            TranscriptEntry::User { .. } | TranscriptEntry::ToolResult { .. } => {}
        }
    }
    let (user, user_html) = match user_entry {
        Some(TranscriptEntry::User { text, images, .. }) => {
            let (raw, html) = match reuse.and_then(|r| r.user) {
                Some((prev_text, prev_html)) if prev_text.as_ref() == text.as_str() => (prev_text.clone(), prev_html.clone()),
                _ => (SharedString::from(text.clone()), prepare_typed_html(text)),
            };
            (Some((raw, images.as_ref().map_or(0, Vec::len))), Some(html))
        }
        _ => (None, None),
    };
    // The work before the answer, its swarm calls folded.
    let answer = blocks.split_off(answer_from.unwrap_or(blocks.len()));
    let mut blocks = fold_swarm(blocks);
    let mut answer_from = blocks.len();
    blocks.extend(answer);
    if let Some(stream) = stream {
        assistant_blocks(
            AssistantBlocksInput { ctx, results: &results, reuse, key: "stream", message: stream, live: true, pending: true, thinking_ms: None },
            &mut blocks,
        );
        answer_from = blocks.len();
    }
    let entries: Arc<[SharedString]> = user_entry.into_iter().chain(items.iter()).map(|entry| SharedString::from(entry.id().to_owned())).collect();
    // Nothing streams and no tool runs or waits for approval: the agent is starting, or working out its next step.
    let busy_block = blocks.last().is_some_and(|block| matches!(block, Block::Tool(tool) if matches!(tool.state, ToolState::Running | ToolState::Waiting)));
    let streaming = stream.is_some_and(|stream| !stream.content.is_empty());
    let is_waiting = live && ctx.turn_running && !streaming && !busy_block;
    let waiting = is_waiting.then(|| ctx.changed_at.elapsed().as_secs_f64() * 1000.);
    let waiting_since = is_waiting.then_some(ctx.changed_at);
    let compacting = live && ctx.compacting;
    let footer = footer.filter(|_| !live);
    let fold_duration_ms = footer.as_ref().map(|f| f.duration_ms);
    let turn_key: SharedString = key.to_owned().into();
    let summary: SharedString = summary.into();
    let source = RowSource { chat: chat.clone(), locale, entries, live: live || stream.is_some() };

    if blocks.len() <= TURN_CHUNK_BLOCKS {
        out.push(TurnRow {
            key: turn_key.clone(),
            turn_key,
            chunk_index: 0,
            chunk_count: 1,
            block_offset: 0,
            user,
            user_html,
            blocks: blocks.into(),
            live,
            footer,
            fold_duration_ms,
            copy,
            answer_from,
            work_steps,
            summary,
            waiting,
            waiting_since,
            compacting,
            source,
        });
        return;
    }

    let chunk_count = blocks.len().div_ceil(TURN_CHUNK_BLOCKS);
    let mut user = user;
    let mut user_html = user_html;
    let mut footer = footer;
    let mut drain = blocks.into_iter();
    for chunk_index in 0..chunk_count {
        let is_first = chunk_index == 0;
        let is_last = chunk_index + 1 == chunk_count;
        let block_offset = chunk_index * TURN_CHUNK_BLOCKS;
        let chunk_key: SharedString = if is_first { turn_key.clone() } else { format!("{turn_key}#c{chunk_index}").into() };
        let chunk_vec: Vec<Block> = drain.by_ref().take(TURN_CHUNK_BLOCKS).collect();
        // Reuse the previous chunk's `Arc<[Block]>` when identical so unchanged prefix chunks of a growing live
        // turn preserve pointer identity and skip remeasurement.
        let chunk_blocks: Arc<[Block]> = match reuse.and_then(|r| r.chunks.get(chunk_key.as_ref()).copied()) {
            Some(prev) if prev.as_ref() == chunk_vec.as_slice() => Arc::clone(prev),
            _ => chunk_vec.into(),
        };
        out.push(TurnRow {
            key: chunk_key,
            turn_key: turn_key.clone(),
            chunk_index,
            chunk_count,
            block_offset,
            user: if is_first { user.take() } else { None },
            user_html: if is_first { user_html.take() } else { None },
            blocks: chunk_blocks,
            live,
            footer: if is_last { footer.take() } else { None },
            fold_duration_ms: if is_first { fold_duration_ms } else { None },
            copy: if is_last { copy.take() } else { None },
            answer_from,
            work_steps,
            summary: if is_first { summary.clone() } else { SharedString::default() },
            waiting: if is_last { waiting } else { None },
            waiting_since: if is_last { waiting_since } else { None },
            compacting: if is_last { compacting } else { false },
            source: source.clone(),
        });
    }
}

/// Group contiguous chunks of `previous` by their base `turn_key`.
fn index_previous_turns(previous: &[TurnRow]) -> HashMap<&str, Range<usize>> {
    let mut map = HashMap::new();
    let mut i = 0;
    while i < previous.len() {
        let key = previous[i].turn_key.as_ref();
        let start = i;
        i += 1;
        while i < previous.len() && previous[i].turn_key.as_ref() == key {
            i += 1;
        }
        map.entry(key).or_insert(start..i);
    }
    map
}

/// The rows of a chat; turns of `previous` that come out the same are taken over instead of built again.
fn rows_from(view: &ChatView, locale: Locale, previous: &[TurnRow]) -> Vec<TurnRow> {
    let snapshot = &view.snapshot;
    let chat: SharedString = snapshot.summary.id.clone().into();
    let ctx = BuildContext {
        locale,
        cwd: &snapshot.summary.cwd,
        running: &view.tools,
        waiting: snapshot.approvals.iter().map(|approval| approval.tool_call_id.as_str()).collect(),
        reverted: view.reverted_ids(),
        latest_compaction: view.latest_compaction_id(),
        thinking_since: view.thinking_since.as_ref(),
        turn_running: snapshot.summary.status == "running",
        changed_at: view.changed_at,
        compacting: snapshot.summary.status == "compacting",
    };
    let busy = view.busy() && !view.detached_tail;
    let ranges = view.turn_ranges();
    let count = ranges.len();
    let mut by_key: Option<HashMap<&str, Range<usize>>> = None;
    let mut prev_cursor = 0usize;
    let mut rows = Vec::with_capacity(previous.len().max(count).max(1));
    for (index, range) in ranges.iter().enumerate() {
        let last = index + 1 == count;
        let live = busy && last;
        let stream = (!view.detached_tail).then(|| view.streaming()).flatten().filter(|_| last);
        let key = turn_key(&snapshot.entries, range);
        // Fast cursor path when turns stay aligned; lazily index by `turn_key` if older pages shifted indices.
        let prior_slice = if let Some(first) = previous.get(prev_cursor).filter(|row| row.turn_key.as_ref() == key) {
            let start = prev_cursor;
            let mut end = start + 1;
            while previous.get(end).is_some_and(|row| row.turn_key.as_ref() == key) {
                end += 1;
            }
            prev_cursor = end;
            (first.source.chat == chat && first.source.locale == locale).then_some(&previous[start..end])
        } else {
            let map = by_key.get_or_insert_with(|| index_previous_turns(previous));
            map.get(key)
                .map(|r| &previous[r.clone()])
                .filter(|slice| slice.first().is_some_and(|row| row.source.chat == chat && row.source.locale == locale))
        };
        if let Some(prior) = prior_slice.filter(|prior| !live && stream.is_none() && unchanged_turn(prior, &snapshot.entries, range, &ctx)) {
            rows.extend(prior.iter().cloned());
            continue;
        }
        let reuse = prior_slice.map(Reuse::of_slice);
        let user_entry = range.user.and_then(|idx| snapshot.entries.get(idx));
        let items = &snapshot.entries[range.items.clone()];
        build_turn_chunks(TurnBuildInput { ctx: &ctx, chat: &chat, user_entry, items, key, live, stream, reuse: reuse.as_ref() }, &mut rows);
    }
    if rows.is_empty()
        && let Some(stream) = view.streaming()
    {
        build_turn_chunks(
            TurnBuildInput {
                ctx: &ctx,
                chat: &chat,
                user_entry: None,
                items: &[],
                key: "lead",
                live: true,
                stream: Some(stream),
                reuse: None,
            },
            &mut rows,
        );
    }
    rows
}

/// Turns of a chat as the transcript shows them.
pub fn build_rows(view: &ChatView, locale: Locale) -> Vec<TurnRow> {
    rows_from(view, locale, &[])
}

/// The rows `build_rows` makes, reusing the finished turns of `previous` (rows of an earlier state of the same chat)
/// while only the live turn changed.
pub fn rebuild_rows(view: &ChatView, locale: Locale, previous: &[TurnRow]) -> Vec<TurnRow> {
    if previous.is_empty() { build_rows(view, locale) } else { rows_from(view, locale, previous) }
}

/// A run of pure tail appends can change only the last rendered block. Whole snapshots, tool
/// events, a newly visible block (initially whitespace) or a locale switch use the regular builder.
pub fn update_stream_tail(view: &ChatView, locale: Locale, revision: u64, rows: &mut Rc<Vec<TurnRow>>) -> bool {
    if !view.only_tail_grew_since(revision) || view.snapshot.summary.status != "running" {
        return false;
    }
    let Some(row) = rows.last() else { return false };
    if !row.live || row.source.locale != locale || row.source.chat.as_ref() != view.snapshot.summary.id {
        return false;
    }
    let Some(message) = view.streaming() else { return false };
    let Some(index) = message.content.len().checked_sub(1) else { return false };
    let updated = match (&message.content[index], row.blocks.last()) {
        (AssistantBlock::Text { text, .. }, Some(Block::Text { key, .. })) if key.as_ref() == format!("stream:{index}") => text,
        (AssistantBlock::Thinking { thinking, .. }, Some(Block::Thinking { key, live: true, .. })) => {
            let expected = if message.timestamp > 0.0 { format!("think:{}:{index}", message.timestamp) } else { format!("stream:{index}") };
            if key.as_ref() != expected {
                return false;
            }
            thinking
        }
        _ => return false,
    };
    let Some(row) = Rc::make_mut(rows).last_mut() else { return false };
    let (text, prepared) = match Arc::make_mut(&mut row.blocks).last_mut() {
        Some(Block::Text { text, prepared, .. }) => (text, prepared),
        Some(Block::Thinking { text, prepared, started_at, .. }) => {
            // A snapshot opened mid-thought gets its timer with the first append.
            *started_at = view.thinking_since.as_ref().map(|(_, since)| *since);
            (text, prepared)
        }
        _ => return false,
    };
    *text = updated.clone().into();
    *prepared = prepare_block_markdown(text);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::tool_card::{live_tail, report_text};
    // `gpui_kit::*` brings GPUI's own `test` macro; use Rust's.
    use ::core::prelude::v1::test;
    use serde_json::json;

    fn chat(id: &str, entries: Value, streaming: Value, status: &str) -> ChatView {
        ChatView::new(
            serde_json::from_value(json!({
                "summary": {"id": id, "workspaceId": null, "cwd": "/p", "title": "t", "createdAt": 1, "updatedAt": 2,
                            "archived": false, "pinned": false, "status": status},
                "entries": entries, "model": null, "queue": [], "context": null, "streaming": streaming,
                "runningTools": [], "permission": "ask", "approvals": [], "background": []
            }))
            .unwrap(),
            true,
        )
    }

    fn view(entries: Value, streaming: Value, status: &str) -> ChatView {
        chat("s", entries, streaming, status)
    }

    fn assistant(id: &str, content: Value, stop: &str) -> Value {
        json!({"id": id, "kind": "assistant", "ts": 2, "message": {"role": "assistant", "content": content, "api": "x",
            "provider": "p", "model": "m", "stopReason": stop, "timestamp": 2,
            "usage": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
                      "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}}}})
    }

    fn call(id: &str, name: &str, arguments: Value) -> Value {
        json!({"type": "toolCall", "id": id, "name": name, "arguments": arguments})
    }

    fn result(id: &str, call: &str, name: &str, content: Value, error: bool, details: Value) -> Value {
        json!({"id": id, "kind": "toolResult", "ts": 3, "toolCallId": call, "toolName": name, "content": content, "isError": error, "details": details})
    }

    fn tools(row: &TurnRow) -> Vec<&ToolRow> {
        row.blocks.iter().filter_map(|block| if let Block::Tool(tool) = block { Some(tool) } else { None }).collect()
    }

    fn append(index: usize, at: usize, text: &str) -> rainy_protocol::StreamUpdate {
        rainy_protocol::StreamUpdate::Patch(rainy_protocol::StreamPatch {
            append: vec![rainy_protocol::PatchAppend { index, at, text: text.to_owned() }],
            blocks: Vec::new(),
        })
    }

    #[test]
    fn pure_stream_appends_only_replace_the_last_visible_block() {
        let stream = assistant("a", json!([{"type": "thinking", "thinking": "plan"}, {"type": "text", "text": "你😀"}]), "pending")["message"].clone();
        let mut chat = view(json!([{"id": "u", "kind": "user", "text": "x"}]), stream, "running");
        let mut rows = Rc::new(build_rows(&chat, Locale::Zh));
        let original = rows.clone();
        let revision = chat.revision;
        assert!(chat.apply_stream(append(1, 3, "好")));
        assert!(chat.apply_stream(append(1, 4, "!")));
        assert!(!chat.apply_stream(append(1, 4, "stale")));
        assert!(!update_stream_tail(&chat, Locale::En, revision, &mut rows));
        assert!(update_stream_tail(&chat, Locale::Zh, revision, &mut rows));
        assert_eq!(*rows, build_rows(&chat, Locale::Zh));
        assert!(matches!(&original[0].blocks[1], Block::Text { text, .. } if text == "你😀"));
        assert!(Arc::ptr_eq(&original[0].source.entries, &rows[0].source.entries));
        let revision = chat.revision;
        assert!(chat.apply_stream(append(0, 4, " adjusted")));
        assert!(chat.apply_stream(append(1, 5, "好")));
        assert!(!update_stream_tail(&chat, Locale::Zh, revision, &mut rows));
        let whole = chat.streaming().unwrap().clone();
        assert!(chat.apply_stream(rainy_protocol::StreamUpdate::Whole(Some(Box::new(whole)))));
        assert!(!update_stream_tail(&chat, Locale::Zh, revision, &mut rows));
    }

    #[test]
    #[ignore = "manual A/B timing of transcript row updates without a window or model"]
    fn stream_performance() {
        let mut entries = Vec::new();
        for i in 0..120 {
            entries.push(json!({"id": format!("u{i}"), "kind": "user", "text": "question"}));
            entries.push(assistant(&format!("a{i}"), json!([{"type": "text", "text": "answer"}]), "stop"));
        }
        entries.push(json!({"id": "last", "kind": "user", "text": "run"}));
        for i in 0..80 {
            let id = format!("c{i}");
            entries.push(assistant(&format!("step{i}"), json!([call(&id, "read", json!({"file_path": "a.txt"}))]), "toolUse"));
            entries.push(result(&format!("r{i}"), &id, "read", json!([{"type": "text", "text": "tool output"}]), false, Value::Null));
        }
        let stream = assistant("a", json!([{"type": "text", "text": "答"}]), "pending")["message"].clone();
        let initial = view(Value::from(entries), stream, "running");
        let delta = "一段中文和 emoji 😀 ";
        let replay = |fast: bool| {
            let mut chat = initial.clone();
            let mut rows = Rc::new(build_rows(&chat, Locale::Zh));
            let mut at = 1;
            let start = Instant::now();
            for _ in 0..512 {
                let revision = chat.revision;
                assert!(chat.apply_stream(append(0, at, delta)));
                at += delta.encode_utf16().count();
                if fast {
                    assert!(update_stream_tail(&chat, Locale::Zh, revision, &mut rows));
                } else {
                    rows = Rc::new(rebuild_rows(&chat, Locale::Zh, &rows));
                }
                std::hint::black_box(&rows);
            }
            let time = start.elapsed();
            assert_eq!(*rows, build_rows(&chat, Locale::Zh));
            time
        };
        eprintln!("row update, 401 entries / 512 chunks: rebuild {:?}, tail {:?}", replay(false), replay(true));
    }

    #[test]
    fn swarm_updates_fold_without_a_user_bubble_or_replacing_the_previous_answer() {
        let board = "[Swarm board]\n@verifier → @coordinator (turn report):\nchecked\n\nMembers:\n@verifier — idle";
        let entries = json!([
            {"id": "u1", "kind": "user", "text": "/swarm check"},
            assistant("a1", json!([{"type": "text", "text": "First answer"}]), "stop"),
            {"id": "t1", "kind": "turn", "requests": 1},
            {"id": "old", "kind": "user", "text": board},
            {"id": "update", "kind": "context", "label": "swarm", "text": board},
            assistant("a2", json!([{"type": "text", "text": "Follow-up"}]), "stop"),
        ]);
        let mut snapshot = view(entries, Value::Null, "idle").snapshot;
        snapshot.summary.swarm = Some(rainy_protocol::SwarmLink { coordinator: "s".into(), name: "coordinator".into() });
        let mut chat = ChatView::new(snapshot, true);
        let rows = build_rows(&chat, Locale::Zh);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].copy.as_deref(), Some("First answer"));
        assert_eq!(rows[0].footer.as_ref().unwrap().id, "t1");
        assert!(rows[1].user.is_none());
        assert_eq!(rows[1].copy.as_deref(), Some("Follow-up"));
        let Block::Swarm(run) = &rows[1].blocks[0] else { panic!("expected a folded delivery") };
        assert_eq!(run.received, 2);
        assert!(matches!(&run.blocks[0], Block::SwarmPost { text, .. } if text == board));
        for entry in [json!({"id": "t2", "kind": "turn"}), json!({"id": "live", "kind": "context", "label": "swarm", "text": board})] {
            chat.apply_entry(rainy_protocol::SessionEntryEvent { session_id: "s".into(), entry: serde_json::from_value(entry).unwrap() });
        }
        let updated = rebuild_rows(&chat, Locale::Zh, &rows);
        assert_eq!(updated.len(), 3);
        assert_ne!(updated[1].key, updated[2].key);
        assert!(updated[2].user.is_none());
        assert!(matches!(&updated[2].blocks[0], Block::Swarm(run) if run.received == 1));
    }

    #[test]
    fn a_coordinators_swarm_calls_fold_into_one_line() {
        let user = json!({"id": "u1", "kind": "user", "ts": 1, "text": "分头找"});
        let think = |text: &str| json!({"type": "thinking", "thinking": text});
        let ok = |id: &str, call: &str, name: &str| result(id, call, name, json!([{"type": "text", "text": "ok"}]), false, Value::Null);
        let entries = json!([
            user,
            assistant("a1", json!([think("plan"), call("c1", "swarm_add", json!({"name": "scan"})), call("c2", "swarm_add", json!({"name": "read"}))]), "toolUse"),
            ok("r1", "c1", "swarm_add"),
            ok("r2", "c2", "swarm_add"),
            assistant("a2", json!([think("tell"), call("c3", "swarm_post", json!({"to": ["@scan"], "text": "go"}))]), "toolUse"),
            ok("r3", "c3", "swarm_post"),
            assistant("a3", json!([think("wait"), call("c4", "swarm_wait", json!({}))]), "toolUse"),
            ok("r4", "c4", "swarm_wait"),
            assistant("a4", json!([call("c5", "read", json!({"file_path": "/p/a.txt"}))]), "toolUse"),
            ok("r5", "c5", "read"),
            assistant("a5", json!([{"type": "text", "text": "好了"}]), "stop"),
        ]);
        let rows = build_rows(&view(entries.clone(), Value::Null, "idle"), Locale::Zh);
        let row = &rows[0];
        let Block::Swarm(run) = &row.blocks[0] else { panic!("a swarm run first: {:?}", row.blocks[0]) };
        assert_eq!((run.added, run.posted, run.waited, run.other, run.failed), (2, 1, 1, 0, false));
        assert_eq!(run.blocks.len(), 7, "three thinking blocks and four calls");
        assert!(matches!(&row.blocks[1], Block::Tool(tool) if tool.name == "read"));
        assert_eq!(row.answer_from, 2);
        assert!(matches!(&row.blocks[2], Block::Text { text, .. } if text == "好了"));
        // A post to `@scan` names it once.
        let Block::Tool(post) = &run.blocks[4] else { panic!("post") };
        assert_eq!(post.title, "发到看板 → @scan");
        // While the wait still runs it stays on its own line, after the calls already done.
        let mut live = view(json!(entries.as_array().unwrap()[..7]), Value::Null, "running");
        live.tools.insert("c4".into(), RunningTool::default());
        let rows = build_rows(&live, Locale::Zh);
        assert!(matches!(&rows[0].blocks[0], Block::Swarm(run) if run.blocks.len() == 5));
        assert!(matches!(rows[0].blocks.last(), Some(Block::Tool(tool)) if tool.name == "swarm_wait" && tool.state == ToolState::Running));
        // A lone swarm call is not folded.
        let one = json!([{"id": "u1", "kind": "user", "ts": 1, "text": "x"}, assistant("a1", json!([call("c1", "swarm_wait", json!({}))]), "toolUse"), ok("r1", "c1", "swarm_wait")]);
        assert!(matches!(&build_rows(&view(one, Value::Null, "idle"), Locale::Zh)[0].blocks[0], Block::Tool(_)));
    }

    #[test]
    fn a_sub_agents_card_lists_its_steps_and_its_report() {
        let user = json!({"id": "u1", "kind": "user", "ts": 1, "text": "找登录"});
        let task = call("t1", "task", json!({"description": "Find the login flow", "prompt": "Where is the login?"}));
        // While it works: its latest steps, the last one running, and how many it made in all.
        let mut running = view(json!([user.clone(), assistant("a1", json!([task.clone()]), "toolUse")]), Value::Null, "running");
        running.tools.insert("t1".into(), RunningTool {
            tool_name: "task".into(),
            args: None,
            partial: Some("Looking at the auth module".into()),
            details: Some(json!({"steps": 2, "calls": 14, "activity": [
                {"id": "s1", "name": "grep", "args": {"pattern": "login"}, "state": "done"},
                {"id": "s2", "name": "read", "args": {"file_path": "/p/src/auth.rs"}, "state": "running"},
            ]})),
        });
        let rows = build_rows(&running, Locale::Zh);
        let tool = tools(&rows[0])[0];
        let agent = tool.subagent.as_deref().expect("a sub-agent card");
        assert_eq!(tool.state, ToolState::Running);
        let steps: Vec<(&str, ToolState)> = agent.steps.iter().map(|(title, state)| (title.as_ref(), *state)).collect();
        assert_eq!(steps, [("搜索内容 login", ToolState::Done), ("读取 src/auth.rs", ToolState::Running)]);
        assert_eq!((agent.calls, agent.earlier), (14, 12));
        assert_eq!(tool.output.as_deref(), Some("Looking at the auth module"));
        // Just started: no steps yet, still a sub-agent card.
        let mut starting = view(json!([user.clone(), assistant("a1", json!([task.clone()]), "toolUse")]), Value::Null, "running");
        starting.tools.insert("t1".into(), RunningTool::default());
        assert_eq!(tools(&build_rows(&starting, Locale::Zh)[0])[0].subagent.as_deref(), Some(&SubagentView::default()));
        // Its result: the report and the limit it hit. Chats from before 4.13 kept only each step's tool.
        let report = "Found it in `src/auth.rs`.\n\n[the sub-agent reached its step limit; its report may be incomplete]";
        let done = json!([user, assistant("a1", json!([task]), "toolUse"),
            result("r1", "t1", "task", json!([{"type": "text", "text": report}]), false, json!({"steps": 24, "activity": ["grep", "read"], "stopped": "steps"}))]);
        let rows = build_rows(&view(done, Value::Null, "idle"), Locale::Zh);
        let tool = tools(&rows[0])[0];
        let agent = tool.subagent.as_deref().expect("a sub-agent card");
        assert_eq!(agent.steps.iter().map(|(title, _)| title.as_ref()).collect::<Vec<_>>(), ["grep", "read"]);
        assert_eq!((agent.calls, agent.earlier, agent.stopped.as_deref()), (2, 0, Some("steps")));
        assert_eq!(report_text(tool.output.as_deref().unwrap(), true), "Found it in `src/auth.rs`.");
        assert_eq!(report_text("(the sub-agent reported nothing)", false), "");
        // What it is writing: the last lines, inside the code block they belong to.
        let writing = "## Found\n\n```rust\nfn a() {}\nfn b() {}\nfn c() {}\nfn d() {}\nfn e() {}\nfn f() {}";
        assert_eq!(live_tail(writing), "```rust\nfn a() {}\nfn b() {}\nfn c() {}\nfn d() {}\nfn e() {}\nfn f() {}");
        assert_eq!(live_tail("one\n\ntwo"), "one\n\ntwo");
        assert_eq!(live_tail("```\nx\n```\n1\n2\n3\n4\n5\n6"), "1\n2\n3\n4\n5\n6");
        // Other tools have no sub-agent card.
        assert!(tools(&build_rows(&view(json!([assistant("a2", json!([call("c1", "read", json!({"file_path": "a.txt"}))]), "toolUse")]), Value::Null, "idle"), Locale::Zh)[0])[0].subagent.is_none());
    }

    #[test]
    fn a_running_turn_waits_while_nothing_streams_or_runs() {
        let user = json!({"id": "u1", "kind": "user", "ts": 1, "text": "你好"});
        // Just sent: the agent has said nothing yet.
        let rows = build_rows(&view(json!([user.clone()]), Value::Null, "running"), Locale::Zh);
        assert!(rows[0].waiting.is_some());
        // The reply streams.
        let streaming = assistant("x", json!([{"type": "text", "text": "正在"}]), "pending")["message"].clone();
        assert!(build_rows(&view(json!([user.clone()]), streaming, "running"), Locale::Zh)[0].waiting.is_none());
        // A tool runs.
        let calling = json!([user.clone(), assistant("a1", json!([call("c1", "read", json!({"file_path": "a.txt"}))]), "toolUse")]);
        let mut running = view(calling, Value::Null, "running");
        running.tools.insert("c1".into(), RunningTool::default());
        assert!(build_rows(&running, Locale::Zh)[0].waiting.is_none());
        // Between steps: the tool is done and the next reply has not begun.
        let between = json!([user.clone(), assistant("a1", json!([call("c1", "read", json!({"file_path": "a.txt"}))]), "toolUse"),
            result("r1", "c1", "read", json!([{"type": "text", "text": "hello"}]), false, Value::Null)]);
        assert!(build_rows(&view(between, Value::Null, "running"), Locale::Zh)[0].waiting.is_some());
        // Idle, or compacting.
        assert!(build_rows(&view(json!([user.clone()]), Value::Null, "idle"), Locale::Zh)[0].waiting.is_none());
        // Compacting says so instead.
        let compacting = &build_rows(&view(json!([user.clone()]), Value::Null, "compacting"), Locale::Zh)[0];
        assert!(compacting.waiting.is_none() && compacting.compacting);
        assert!(!build_rows(&view(json!([user]), Value::Null, "running"), Locale::Zh)[0].compacting);
    }

    #[test]
    fn builds_turns_with_tools_and_footer() {
        let entries = json!([
            {"id": "u1", "kind": "user", "ts": 1, "text": "读 a.txt"},
            assistant("a1", json!([{"type": "thinking", "thinking": "想想"}, call("c1", "read", json!({"file_path": "a.txt"}))]), "toolUse"),
            result("r1", "c1", "read", json!([{"type": "text", "text": "hello"}]), false, Value::Null),
            assistant("a2", json!([{"type": "text", "text": "内容是 hello"}]), "stop"),
            {"id": "t1", "kind": "turn", "ts": 4, "durationMs": 3200, "usage": {"input": 10, "output": 5, "cacheRead": 0, "cacheWrite": 0}, "provider": "p", "model": "m", "requests": 2}
        ]);
        let rows = build_rows(&view(entries, Value::Null, "idle"), Locale::Zh);
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.user.as_ref().unwrap().0, "读 a.txt");
        assert!(row.user_html.as_deref().is_some_and(|h| h.contains("读 a.txt")));
        assert!(matches!(&row.blocks[0], Block::Thinking { .. }));
        let Block::Tool(tool) = &row.blocks[1] else { panic!("tool") };
        assert_eq!((tool.title.as_ref(), tool.state, tool.output.as_deref()), ("读取 a.txt", ToolState::Done, Some("hello")));
        assert_eq!(tool.file.as_ref().map(|(shown, target)| (shown.as_ref(), target.as_ref())), Some(("a.txt", "/p/a.txt")));
        assert!(matches!(&row.blocks[2], Block::Text { text, .. } if text == "内容是 hello"));
        assert_eq!(row.footer.as_ref().unwrap().duration_ms, 3200.0);
        assert_eq!(row.copy.as_deref(), Some("内容是 hello"));
    }

    #[test]
    fn appends_the_streaming_reply_to_the_last_turn() {
        let entries = json!([{"id": "u1", "kind": "user", "ts": 1, "text": "hi"}]);
        let streaming = assistant("x", json!([{"type": "text", "text": "正在"}]), "pending")["message"].clone();
        let rows = build_rows(&view(entries, streaming, "running"), Locale::Zh);
        assert!(rows[0].live);
        assert!(matches!(&rows[0].blocks[0], Block::Text { key, .. } if key == "stream:0"));
    }

    #[test]
    fn a_thinking_block_keeps_its_key_when_the_reply_is_saved() {
        let user = json!({"id": "u1", "kind": "user", "ts": 1, "text": "hi"});
        let content = json!([{"type": "thinking", "thinking": "想一想"}, {"type": "text", "text": "好"}]);
        let streaming = assistant("x", content.clone(), "pending")["message"].clone();
        let live = build_rows(&view(json!([user.clone()]), streaming, "running"), Locale::Zh);
        let saved = build_rows(&view(json!([user, assistant("a1", content, "stop")]), Value::Null, "idle"), Locale::Zh);
        let key = |rows: &[TurnRow]| match &rows[0].blocks[0] {
            Block::Thinking { key, .. } => key.clone(),
            other => panic!("{other:?}"),
        };
        // A block the user opened while it streamed is open by the same key once saved.
        assert_eq!(key(&live), key(&saved));
    }

    #[test]
    fn shows_what_tool_results_hold() {
        let entries = json!([
            {"id": "u1", "kind": "user", "ts": 1, "text": "改"},
            assistant("a1", json!([
                call("w", "write", json!({"file_path": "C:\\p\\b.txt"})),
                call("b", "bash", json!({"command": "false", "description": "fail"})),
                call("d", "edit", json!({"file_path": "c.txt"})),
                call("s", "browser_screenshot", json!({})),
                call("q", "bash", json!({"command": "sleep 9", "description": "wait"})),
            ]), "toolUse"),
            result("r1", "w", "write", json!([{"type": "text", "text": "Updated"}]), false, json!({"path": "b.txt", "before": "a\nb\nc\n", "after": "a\nB\nc\nd\n", "undoable": true})),
            result("r2", "b", "bash", json!([{"type": "text", "text": ""}]), false, json!({"command": "false", "exitCode": 1, "signal": null})),
            result("r3", "d", "edit", json!([{"type": "text", "text": "denied"}]), true, json!({"refused": "user"})),
            result("r4", "s", "browser_screenshot", json!([{"type": "image", "data": "aGVsbG8=", "mimeType": "image/png"}]), false, Value::Null),
            result("r5", "q", "bash", json!([{"type": "text", "text": "[j1 is running]"}]), false, json!({"exitCode": null, "signal": null, "jobId": "j1"})),
            {"id": "x1", "kind": "context", "ts": 4, "label": "notice", "text": "undone", "reverted": ["w"]}
        ]);
        let chat = view(entries, Value::Null, "idle");
        let rows = build_rows(&chat, Locale::Zh);
        let tools = tools(&rows[0]);
        let write = tools[0].result.as_ref().unwrap();
        let closed = prepare_preview(&chat, 0, write, false, Locale::Zh).unwrap();
        assert_eq!(closed.counts, Some((2, 1)));
        assert!(closed.diff.is_none());
        let diff = prepare_preview(&chat, 0, write, true, Locale::Zh).unwrap().diff.unwrap();
        assert_eq!((diff.added, diff.removed, diff.hidden), (2, 1, 0));
        assert!(diff.lines.iter().any(|(kind, text)| *kind == LineKind::Removed && text == "- b"));
        assert!(write.undoable && tools[0].reverted);
        assert_eq!(tools[0].file.as_ref().unwrap().1, "C:\\p\\b.txt");
        assert_eq!(tools[1].result.as_ref().unwrap().exit, Some(Exit::Code(1)));
        assert_eq!((tools[2].state, tools[2].result.as_ref().unwrap().refused), (ToolState::Failed, Some(Refusal::User)));
        let screenshot = tools[3].result.as_ref().unwrap();
        assert!(screenshot.has_images);
        assert!(prepare_preview(&chat, 0, screenshot, false, Locale::Zh).unwrap().images.is_empty());
        assert_eq!(prepare_preview(&chat, 0, screenshot, true, Locale::Zh).unwrap().images[0].bytes, b"hello");
        assert_eq!(tools[4].result.as_ref().unwrap().exit, Some(Exit::Background));
        assert!(matches!(rows[0].blocks.last(), Some(Block::Muted { text, .. }) if text == "已撤销 1 处文件修改"));
    }

    #[test]
    fn large_results_stay_in_the_chat_until_opened() {
        let text = "一行很长的输出\n".repeat(500);
        let entries = json!([
            {"id": "u1", "kind": "user", "ts": 1, "text": "读"},
            assistant("a1", json!([call("r", "read", json!({})), call("t", "task", json!({}))]), "toolUse"),
            result("r1", "r", "read", json!([{"type": "text", "text": text}]), false, Value::Null),
            result("r2", "t", "task", json!([{"type": "text", "text": text}]), false, Value::Null)
        ]);
        let mut chat = view(entries, Value::Null, "idle");
        let rows = build_rows(&chat, Locale::Zh);
        let tools = tools(&rows[0]);
        for tool in &tools {
            assert!(tool.output.is_none() && tool.clipped_output.is_none());
            let result = tool.result.as_ref().unwrap();
            assert!(result.text.is_none());
            assert!(prepare_preview(&chat, 0, result, false, Locale::Zh).unwrap().output.is_none());
        }
        let read = tools[0].result.as_ref().unwrap();
        let report = tools[1].result.as_ref().unwrap();
        let (clipped, hidden) = prepare_preview(&chat, 0, read, true, Locale::Zh).unwrap().output.unwrap();
        assert_eq!((clipped.lines().count(), hidden), (OUTPUT_LINES + 1, 500 - OUTPUT_LINES));
        chat.truncated = true;
        assert!(prepare_preview(&chat, 0, report, true, Locale::Zh).is_none());
        assert_eq!(prepare_preview(&chat, 1, report, true, Locale::Zh).unwrap().output, Some((text.into(), 0)));
    }

    #[test]
    fn shows_patches_and_plans() {
        let patch = "*** Begin Patch\n*** Update File: a.txt\n-x\n+y\n*** Add File: n.txt\n+z\n*** End Patch";
        let entries = json!([
            {"id": "u1", "kind": "user", "ts": 1, "text": "改"},
            assistant("a1", json!([
                call("p", "apply_patch", json!({"input": patch})),
                call("t", "update_plan", json!({"plan": [{"step": "Read", "status": "completed"}, {"step": "Fix", "status": "in_progress"}]})),
            ]), "toolUse"),
            result("r1", "p", "apply_patch", json!([{"type": "text", "text": "Success."}]), false, json!({"files": [
                {"changeId": "p#0", "path": "a.txt", "operation": "update", "before": "x\n", "after": "y\n", "undoable": true},
                {"changeId": "p#1", "path": "n.txt", "operation": "create", "after": "z\n"},
            ]})),
            result("r2", "t", "update_plan", json!([{"type": "text", "text": "Plan updated"}]), false, json!({"plan": [{"text": "Read", "status": "completed"}, {"text": "Fix", "status": "in_progress"}]})),
            {"id": "x1", "kind": "context", "ts": 4, "label": "notice", "text": "undone", "reverted": ["p#0"]}
        ]);
        let chat = view(entries.clone(), Value::Null, "idle");
        let rows = build_rows(&chat, Locale::Zh);
        let tools = tools(&rows[0]);
        let patched = tools[0].result.as_ref().unwrap();
        let closed = prepare_preview(&chat, 0, patched, false, Locale::Zh).unwrap();
        assert_eq!(closed.counts, Some((2, 1)));
        assert!(closed.diff.is_none());
        let diff = prepare_preview(&chat, 0, patched, true, Locale::Zh).unwrap().diff.unwrap();
        assert_eq!((diff.added, diff.removed), (2, 1));
        assert_eq!(diff.lines[0], (LineKind::File, SharedString::from("a.txt")));
        assert!(diff.lines.iter().any(|(kind, text)| *kind == LineKind::File && text == "n.txt · 新建"));
        assert_eq!((patched.changes.len(), patched.undo.len()), (2, 1));
        // One of the two files undone leaves the call standing.
        assert!(patched.undoable && !tools[0].reverted);
        assert_eq!(tools[0].title, "修改 2 个文件");
        let plan = tools[1].result.as_ref().unwrap().plan.as_ref().unwrap();
        assert_eq!(plan[1], (SharedString::from("Fix"), SharedString::from("in_progress")));
        assert_eq!(tools[1].title, "更新计划（1/2）");
        // Both files undone: the call is undone.
        let mut entries = entries;
        entries.as_array_mut().unwrap().push(json!({"id": "x2", "kind": "context", "ts": 5, "label": "notice", "text": "undone", "reverted": ["p#1"]}));
        assert!(tools_reverted(&build_rows(&view(entries, Value::Null, "idle"), Locale::Zh)[0]));
    }

    fn tools_reverted(row: &TurnRow) -> bool {
        tools(row)[0].reverted
    }

    #[test]
    fn calls_of_a_running_turn_without_results_are_running() {
        let entries = json!([
            {"id": "u1", "kind": "user", "ts": 1, "text": "跑"},
            assistant("a1", json!([call("c1", "read", json!({"file_path": "a"})), call("c2", "read", json!({"file_path": "b"}))]), "toolUse"),
        ]);
        let states = |status: &str| build_rows(&view(entries.clone(), Value::Null, status), Locale::Zh)[0].blocks.iter().filter_map(|block| match block {
            Block::Tool(tool) => Some(tool.state),
            _ => None,
        }).collect::<Vec<_>>();
        assert_eq!(states("running"), [ToolState::Running, ToolState::Running]);
        assert_eq!(states("idle"), [ToolState::Failed, ToolState::Failed]);
    }

    #[test]
    fn rebuilds_only_what_changed() {
        let first = vec![
            json!({"id": "u1", "kind": "user", "ts": 1, "text": "一"}),
            assistant("a1", json!([{"type": "thinking", "thinking": "想"}, call("c1", "write", json!({"file_path": "a"}))]), "toolUse"),
            result("r1", "c1", "write", json!([{"type": "text", "text": "ok"}]), false, json!({"path": "a", "after": "x\n", "undoable": true})),
            assistant("a2", json!([{"type": "text", "text": "答一"}]), "stop"),
            json!({"id": "u2", "kind": "user", "ts": 5, "text": "这是一个用于测试指针复用的较长用户输入"}),
            assistant("a3", json!([{"type": "text", "text": "先看看这个文件里现在写了什么"}, call("c2", "edit", json!({"file_path": "b"}))]), "toolUse"),
            result("r2", "c2", "edit", json!([{"type": "text", "text": "ok output line for pointer reuse"}]), false, json!({"path": "b", "before": "1\n", "after": "2\n"})),
        ];
        let stream = |thinking: &str, text: &str| {
            assistant("x", json!([{"type": "thinking", "thinking": thinking}, {"type": "text", "text": text}]), "pending")["message"].clone()
        };
        let previous = build_rows(&view(Value::from(first.clone()), stream("已完成思考内容并且足够长以分配在堆上", "正"), "running"), Locale::Zh);
        // A streamed token: finished turns, finished ToolRows, user HTML, and settled preceding stream blocks are reused.
        let token = view(Value::from(first.clone()), stream("已完成思考内容并且足够长以分配在堆上", "正在"), "running");
        let rows = rebuild_rows(&token, Locale::Zh, &previous);
        assert_eq!(rows, build_rows(&token, Locale::Zh));
        assert!(Arc::ptr_eq(&rows[0].blocks, &previous[0].blocks));
        assert!(!Arc::ptr_eq(&rows[1].blocks, &previous[1].blocks));
        assert_eq!(rows[1].user_html.as_ref().unwrap().as_ptr(), previous[1].user_html.as_ref().unwrap().as_ptr());
        let (Block::Text { text: now, .. }, Block::Text { text: before, .. }) = (&rows[1].blocks[0], &previous[1].blocks[0]) else { panic!("text") };
        assert_eq!(now.as_ptr(), before.as_ptr());
        // Finished ToolRow and its pre-clipped output are reused wholesale across stream tokens.
        assert!(Arc::ptr_eq(tools(&rows[1])[0].result.as_ref().unwrap(), tools(&previous[1])[0].result.as_ref().unwrap()));
        assert_eq!(
            tools(&rows[1])[0].clipped_output.as_ref().unwrap().0.as_ptr(),
            tools(&previous[1])[0].clipped_output.as_ref().unwrap().0.as_ptr()
        );
        // Preceding settled thinking block inside the live stream is reused without re-cloning.
        let (Block::Thinking { text: now_th, .. }, Block::Thinking { text: prev_th, .. }) = (&rows[1].blocks[2], &previous[1].blocks[2]) else {
            panic!("stream thinking");
        };
        assert_eq!(now_th.as_ptr(), prev_th.as_ptr());

        // The reply settles and a new turn starts; undoing a change of the first turn builds that turn again.
        let mut next = first.clone();
        next.push(assistant("a4", json!([{"type": "text", "text": "答二"}]), "stop"));
        next.push(json!({"id": "u3", "kind": "user", "ts": 7, "text": "撤销"}));
        next.push(json!({"id": "x1", "kind": "context", "ts": 8, "label": "notice", "text": "undone", "reverted": ["c1"]}));
        let turn = view(Value::from(next.clone()), Value::Null, "idle");
        let later = rebuild_rows(&turn, Locale::Zh, &rows);
        assert_eq!(later, build_rows(&turn, Locale::Zh));
        assert_eq!(later.len(), 3);
        assert!(!Arc::ptr_eq(&later[0].blocks, &rows[0].blocks) && tools(&later[0])[0].reverted);
        // Nothing changed: every turn is taken over.
        let again = rebuild_rows(&turn, Locale::Zh, &later);
        assert!(again.iter().zip(&later).all(|(row, earlier)| Arc::ptr_eq(&row.blocks, &earlier.blocks)));
        // Another language, another chat, or a window that starts later (a reload) builds again.
        let english = rebuild_rows(&turn, Locale::En, &later);
        assert_eq!(english, build_rows(&turn, Locale::En));
        assert!(!Arc::ptr_eq(&english[0].blocks, &later[0].blocks));
        let other = chat("other", Value::from(next.clone()), Value::Null, "idle");
        assert!(!Arc::ptr_eq(&rebuild_rows(&other, Locale::Zh, &later)[2].blocks, &later[2].blocks));
        let window = view(Value::from(next[2..].to_vec()), Value::Null, "idle");
        let shifted = rebuild_rows(&window, Locale::Zh, &later);
        assert_eq!(shifted, build_rows(&window, Locale::Zh));
        assert!(Arc::ptr_eq(&shifted[1].blocks, &later[1].blocks));
    }

    #[test]
    fn shows_paths_in_the_folder_relative_to_it() {
        assert_eq!(shown_path(r"C:\Work\app", r"C:\Work\app\src\a.py").as_deref(), Some(r"src\a.py"));
        assert_eq!(shown_path(r"C:\Work\app\", r"c:\work\app\a.py").as_deref(), Some("a.py"));
        assert_eq!(shown_path("/home/me/app", "/home/me/app/a.py").as_deref(), Some("a.py"));
        assert_eq!(shown_path(r"C:\Work\app", r"C:\Work\apple\a.py"), None);
        assert_eq!(shown_path(r"C:\Work\app", "src/a.py"), None);
        assert_eq!(shown_path("", "/a.py"), None);
        // The folder's length falls inside `裂` of a path elsewhere; this panicked on every start of 4.10.0.
        assert_eq!(shown_path(r"C:\Users\ROG\Desktop", r"C:\迅雷下载\撕裂者核弹-数据版\说明.txt"), None);
        assert_eq!(shown_path(r"C:\Users\ROG\Desktop", r"C:\Users\ROG\Desktop\撕裂者\a.txt").as_deref(), Some(r"撕裂者\a.txt"));
        let args = json!({ "file_path": r"C:\Work\app\report.py", "offset": 3 }).as_object().unwrap().clone();
        assert_eq!(tool_title_in(Locale::Zh, "read", &args, Some(r"C:\Work\app")), "读取 report.py（从第 3 行起）");
    }

    #[test]
    fn clips_long_output() {
        let text = (0..100).map(|n| n.to_string()).collect::<Vec<_>>().join("\n");
        let (clipped, hidden) = clip_output(&text.into());
        assert_eq!(hidden, 40);
        assert!(clipped.starts_with("0\n") && clipped.ends_with("\n99"));
    }

    #[test]
    fn splits_long_turns_into_virtualized_chunks_and_updates_streaming_tail() {
        let mut entries = vec![json!({"id": "u1", "kind": "user", "ts": 1, "text": "run many tools"})];
        for i in 0..30 {
            let cid = format!("c{i}");
            entries.push(assistant(&format!("a{i}"), json!([call(&cid, "read", json!({"file_path": format!("f{i}.rs")}))]), "toolUse"));
            entries.push(result(&format!("r{i}"), &cid, "read", json!([{"type": "text", "text": "ok"}]), false, Value::Null));
        }
        let stream = assistant("s", json!([{"type": "text", "text": "hello"}]), "pending")["message"].clone();
        let mut chat = view(Value::from(entries), stream, "running");
        let mut rows = Rc::new(build_rows(&chat, Locale::Zh));
        // 30 tool blocks + 1 streaming text block = 31 blocks -> 3 chunks (12, 12, 7).
        assert_eq!(rows.len(), 31usize.div_ceil(TURN_CHUNK_BLOCKS));
        assert_eq!(rows[0].chunk_index, 0);
        assert_eq!(rows[0].chunk_count, rows.len());
        assert!(rows[0].user.is_some());
        assert!(rows[1].user.is_none());
        assert_eq!(rows[1].turn_key, rows[0].turn_key);
        assert_eq!(rows[1].block_offset, TURN_CHUNK_BLOCKS);
        assert_eq!(rows[2].block_offset, TURN_CHUNK_BLOCKS * 2);

        // Pure streaming patch updates ONLY the final chunk without touching earlier chunk Arcs.
        let rev = chat.revision;
        let first_chunk_blocks = Arc::clone(&rows[0].blocks);
        assert!(chat.apply_stream(append(0, 5, " world")));
        assert!(update_stream_tail(&chat, Locale::Zh, rev, &mut rows));
        assert!(Arc::ptr_eq(&rows[0].blocks, &first_chunk_blocks));
        assert_eq!(*rows, build_rows(&chat, Locale::Zh));

        // Periodic whole snapshot extending only the tail ALSO stays on `update_stream_tail`.
        let rev2 = chat.revision;
        let whole_msg: AssistantMessage = serde_json::from_value(
            assistant("s", json!([{"type": "text", "text": "hello world!"}]), "pending")["message"].clone(),
        )
        .unwrap();
        assert!(chat.apply_stream(rainy_protocol::StreamUpdate::Whole(Some(Box::new(whole_msg)))));
        assert!(update_stream_tail(&chat, Locale::Zh, rev2, &mut rows));
        assert!(Arc::ptr_eq(&rows[0].blocks, &first_chunk_blocks));
        assert_eq!(*rows, build_rows(&chat, Locale::Zh));

        // Full rebuild of the live turn reuses unchanged earlier chunks wholesale via `Arc::clone`.
        let rebuilt = rebuild_rows(&chat, Locale::Zh, &rows);
        assert!(Arc::ptr_eq(&rebuilt[0].blocks, &first_chunk_blocks));
        assert!(Arc::ptr_eq(&rebuilt[1].blocks, &rows[1].blocks));
    }

    #[test]
    fn precomputed_details_diffs_skip_myers_and_fall_back_to_legacy() {
        let entries = json!([
            {"id": "u1", "kind": "user", "ts": 1, "text": "edit"},
            assistant("a1", json!([
                call("e1", "edit", json!({"file_path": "a.rs"})),
                call("p1", "apply_patch", json!({"input": "*** Begin Patch\n*** End Patch"})),
                call("e2", "write", json!({"file_path": "legacy.rs"})),
            ]), "toolUse"),
            // New Host contract: precomputed counts + previewLines with NO `before`/`after`.
            result("r1", "e1", "edit", json!([{"type": "text", "text": "Updated"}]), false, json!({
                "path": "a.rs",
                "added": 4,
                "removed": 2,
                "truncated": true,
                "previewLines": [
                    {"kind": "context", "oldLine": 1, "newLine": 1, "text": "fn main() {"},
                    {"kind": "remove", "oldLine": 2, "text": "old()"},
                    {"kind": "add", "newLine": 2, "text": "new()"},
                    {"kind": "gap", "text": "⋯"},
                    {"kind": "add", "newLine": 20, "text": "tail()"}
                ],
                "undoable": true
            })),
            // New Host contract for multi-file `apply_patch`.
            result("r2", "p1", "apply_patch", json!([{"type": "text", "text": "Patched"}]), false, json!({
                "files": [
                    {
                        "changeId": "p1#0", "path": "x.rs", "operation": "update", "undoable": true,
                        "added": 1, "removed": 1, "truncated": false,
                        "previewLines": [
                            {"kind": "remove", "oldLine": 1, "text": "x"},
                            {"kind": "add", "newLine": 1, "text": "y"}
                        ]
                    },
                    {
                        "changeId": "p1#1", "path": "n.rs", "operation": "create",
                        "added": 2, "removed": 0, "truncated": false,
                        "previewLines": [
                            {"kind": "add", "newLine": 1, "text": "one"},
                            {"kind": "add", "newLine": 2, "text": "two"}
                        ]
                    }
                ]
            })),
            // Legacy 3.x/4.x transcript: only `before`/`after`, no precomputed fields.
            result("r3", "e2", "write", json!([{"type": "text", "text": "Saved"}]), false, json!({
                "path": "legacy.rs", "before": "a\nb\n", "after": "a\nB\nc\n"
            })),
        ]);
        let chat = view(entries, Value::Null, "idle");
        let rows = build_rows(&chat, Locale::En);
        let tools = tools(&rows[0]);

        // Precomputed edit: counts ready immediately on ResultView, fast preview skips Myers.
        let e1 = tools[0].result.as_ref().unwrap();
        assert!(e1.has_diff && e1.has_precomputed_diff);
        assert_eq!(e1.precomputed_counts, Some((4, 2)));
        let fast = fast_precomputed_preview(&chat, e1, Locale::En).expect("fast precomputed diff");
        let diff = fast.diff.as_ref().unwrap();
        assert_eq!((diff.added, diff.removed, diff.truncated, diff.hidden), (4, 2, true, 0));
        assert_eq!(diff.lines[0], (LineKind::Context, SharedString::from("  fn main() {")));
        assert_eq!(diff.lines[1], (LineKind::Removed, SharedString::from("- old()")));
        assert_eq!(diff.lines[2], (LineKind::Added, SharedString::from("+ new()")));
        assert_eq!(diff.lines[3], (LineKind::Gap, SharedString::from("⋯")));
        assert_eq!(diff.lines[4], (LineKind::Added, SharedString::from("+ tail()")));

        // Precomputed multi-file apply_patch.
        let p1 = tools[1].result.as_ref().unwrap();
        assert!(p1.has_diff && p1.has_precomputed_diff);
        assert_eq!(p1.precomputed_counts, Some((3, 1)));
        let p_diff = fast_precomputed_preview(&chat, p1, Locale::En).unwrap().diff.unwrap();
        assert_eq!((p_diff.added, p_diff.removed), (3, 1));
        assert_eq!(p_diff.lines[0], (LineKind::File, SharedString::from("x.rs")));
        assert!(p_diff.lines.iter().any(|(k, t)| *k == LineKind::File && t == "n.rs · new"));

        // Legacy write falls back cleanly to background-compatible `extract_preview_job` + `compute_preview`.
        let e2 = tools[2].result.as_ref().unwrap();
        assert!(e2.has_diff && !e2.has_precomputed_diff && e2.precomputed_counts.is_none());
        assert!(fast_precomputed_preview(&chat, e2, Locale::En).is_none());
        let legacy = compute_preview(extract_preview_job(&chat, e2, true, Locale::En).unwrap());
        assert_eq!(legacy.counts, Some((2, 1)));
        assert!(legacy.diff.unwrap().lines.iter().any(|(k, t)| *k == LineKind::Added && t == "+ B"));

        // Counts-only details without `previewLines`/`before`/`after` still fall back to large text output when opened.
        let long_out = "detail line\n".repeat(500);
        let counts_only = view(
            json!([
                {"id": "u1", "kind": "user", "ts": 1, "text": "edit"},
                assistant("a1", json!([call("c9", "edit", json!({"file_path": "z.rs"}))]), "toolUse"),
                result("r9", "c9", "edit", json!([{"type": "text", "text": long_out}]), false, json!({
                    "path": "z.rs", "added": 5, "removed": 2
                })),
            ]),
            Value::Null,
            "idle",
        );
        let c9_rows = build_rows(&counts_only, Locale::En);
        let c9 = self::tools(&c9_rows[0])[0].result.as_ref().unwrap();
        assert!(c9.has_diff && !c9.has_precomputed_diff && c9.text.is_none());
        let fallback = compute_preview(extract_preview_job(&counts_only, c9, true, Locale::En).unwrap());
        assert_eq!(fallback.counts, Some((5, 2)));
        assert!(fallback.diff.is_none());
        assert!(fallback.output.is_some());
    }

    #[test]
    fn preview_cache_evicts_lru_by_count_and_bytes() {
        let mut cache = PreviewCache::with_limits(2, 1024);
        let k1 = PreviewKey::new("s".into(), "e1".into(), true, Locale::En);
        let k2 = PreviewKey::new("s".into(), "e2".into(), true, Locale::En);
        let k3 = PreviewKey::new("s".into(), "e3".into(), true, Locale::En);
        cache.insert(k1.clone(), Rc::new(ResultPreview { counts: Some((1, 0)), ..Default::default() }));
        cache.insert(k2.clone(), Rc::new(ResultPreview { counts: Some((2, 0)), ..Default::default() }));
        // Touch k1 so k2 becomes least-recently used.
        assert_eq!(cache.get(&k1).unwrap().counts, Some((1, 0)));
        cache.insert(k3.clone(), Rc::new(ResultPreview { counts: Some((3, 0)), ..Default::default() }));
        assert!(cache.contains(&k1) && cache.contains(&k3));
        assert!(!cache.contains(&k2));

        // Byte-budget eviction drops older entries when a large preview arrives.
        let mut byte_cache = PreviewCache::with_limits(16, 400);
        byte_cache.insert(k1.clone(), Rc::new(ResultPreview { output: Some(("a".repeat(250).into(), 0)), ..Default::default() }));
        byte_cache.insert(k2.clone(), Rc::new(ResultPreview { output: Some(("b".repeat(250).into(), 0)), ..Default::default() }));
        assert!(!byte_cache.contains(&k1) && byte_cache.contains(&k2));
    }

    #[test]
    fn compaction_and_cleared_entries_render_interactive_dividers_with_latest_boundary() {
        let entries = json!([
            {"id": "u1", "kind": "user", "ts": 1, "text": "old question"},
            {"id": "cmp1", "kind": "compaction", "ts": 2, "firstId": "u1", "lastId": "u1", "summary": "## Summary\n- kept details", "tokensBefore": 12000, "trigger": "auto"},
            {"id": "clr1", "kind": "cleared", "ts": 3, "entryIds": ["r1", "r2"], "tokensBefore": 10000, "tokensAfter": 6000, "trigger": "auto"},
            {"id": "u2", "kind": "user", "ts": 4, "text": "follow up"}
        ]);
        let mut chat = view(entries, Value::Null, "idle");
        let rows = build_rows(&chat, Locale::En);
        assert_eq!(rows.len(), 2);
        assert!(matches!(
            &rows[0].blocks[0],
            Block::Compaction { key, summary, is_recall: false, is_latest: true, .. }
            if key == "cmp1" && summary.contains("kept details")
        ));
        assert!(matches!(&rows[0].blocks[1], Block::Cleared { text, .. } if text.contains("2 older tool outputs")));

        // When a second compaction arrives later, the older turn's divider automatically drops `is_latest`
        // while the newest recall compaction gains it.
        chat.apply_entry(rainy_protocol::SessionEntryEvent {
            session_id: "s".into(),
            entry: serde_json::from_value(json!({
                "id": "cmp2", "kind": "compaction", "ts": 5, "firstId": "u1", "lastId": "u2",
                "summary": "Recall index...", "tokensBefore": 50000, "trigger": "manual",
                "request": {"mode": "recall"}
            }))
            .unwrap(),
        });
        let updated = rebuild_rows(&chat, Locale::En, &rows);
        assert!(matches!(&updated[0].blocks[0], Block::Compaction { key, is_latest: false, .. } if key == "cmp1"));
        assert!(matches!(&updated[1].blocks[0], Block::Compaction { key, is_recall: true, is_latest: true, .. } if key == "cmp2"));
    }
}
