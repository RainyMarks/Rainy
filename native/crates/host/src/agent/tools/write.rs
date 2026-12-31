//! `write` and `edit`: whole-file writes and literal replacements, both guarded by a prior read.

use std::path::Path;

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::encoding::{Decoded, Encoding, decode, encode, round_trips};
use super::{Tool, ToolContext, ToolOutput, Updates, params, spec, version_of};
use crate::agent::llm::ToolSpec;

/// Files larger than this keep no snapshot, so their changes cannot be undone.
pub const MAX_SNAPSHOT_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum text bytes per side decoded for computing compact diff previews (never stored raw in `details`).
const DIFF_INPUT_LIMIT: usize = 4 * 1024 * 1024;
/// Context lines kept before and after each changed hunk in `details.previewLines`.
const DIFF_CONTEXT_LINES: usize = 3;
/// Maximum preview lines persisted per tool call across `write`, `edit`, or `apply_patch`.
pub(super) const MAX_PREVIEW_LINES: usize = 120;
/// Maximum serialized text bytes across all `previewLines` of one tool call.
pub(super) const MAX_PREVIEW_BYTES: usize = 16 * 1024;
/// Maximum characters kept for a single preview line.
const MAX_PREVIEW_LINE_CHARS: usize = 240;
/// Maximum Myers edit distance traced for exact hunk reconstruction before falling back to a bounded middle summary.
const MAX_MYERS_TRACE_EDITS: usize = 500;

/// Remaining preview budget shared across files in a multi-file `apply_patch` call.
#[derive(Clone, Copy)]
pub(super) struct PreviewBudget {
    pub lines: usize,
    pub bytes: usize,
}

impl Default for PreviewBudget {
    fn default() -> Self {
        Self { lines: MAX_PREVIEW_LINES, bytes: MAX_PREVIEW_BYTES }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct PreviewLine {
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    old_line: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    new_line: Option<u64>,
    text: String,
}

#[derive(Clone, Copy)]
enum DiffOp {
    Equal(usize, usize),
    Delete(usize),
    Insert(usize),
}

fn split_lf_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    text.strip_suffix('\n').unwrap_or(text).split('\n').collect()
}

fn clip_preview_line(line: &str) -> String {
    let clean = line.strip_suffix('\r').unwrap_or(line);
    if clean.chars().count() > MAX_PREVIEW_LINE_CHARS {
        format!("{}…", crate::text::truncate_chars(clean, MAX_PREVIEW_LINE_CHARS))
    } else {
        clean.to_owned()
    }
}

/// Myers shortest edit script between `a` and `b` when edit distance `<= MAX_MYERS_TRACE_EDITS`.
fn myers_ops(a: &[&str], b: &[&str]) -> Option<Vec<DiffOp>> {
    let (n, m) = (a.len(), b.len());
    if n == 0 {
        return Some((0..m).map(DiffOp::Insert).collect());
    }
    if m == 0 {
        return Some((0..n).map(DiffOp::Delete).collect());
    }
    let max_d = (n + m).min(MAX_MYERS_TRACE_EDITS);
    let offset = max_d as isize;
    let mut v = vec![0isize; 2 * max_d + 3];
    let mut trace: Vec<Vec<isize>> = Vec::new();
    let mut found = None;
    'outer: for d in 0..=max_d {
        let di = d as isize;
        let mut k = -di;
        while k <= di {
            let idx = (offset + k) as usize;
            let mut x = if k == -di || (k != di && v[idx - 1] < v[idx + 1]) { v[idx + 1] } else { v[idx - 1] + 1 };
            let mut y = x - k;
            while (x as usize) < n && (y as usize) < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[idx] = x;
            if (x as usize) >= n && (y as usize) >= m {
                trace.push(v[(offset - di) as usize..=(offset + di) as usize].to_vec());
                found = Some(d);
                break 'outer;
            }
            k += 2;
        }
        trace.push(v[(offset - di) as usize..=(offset + di) as usize].to_vec());
    }
    let found_d = found?;
    let mut ops = Vec::with_capacity(n + m);
    let (mut x, mut y) = (n as isize, m as isize);
    for d in (1..=found_d).rev() {
        let di = d as isize;
        let prev_d = di - 1;
        let prev = &trace[d - 1];
        let k = x - y;
        let down = k == -di || (k != di && prev[(k - 1 + prev_d) as usize] < prev[(k + 1 + prev_d) as usize]);
        let prev_k = if down { k + 1 } else { k - 1 };
        let prev_x = prev[(prev_k + prev_d) as usize];
        let prev_y = prev_x - prev_k;
        while x > prev_x && y > prev_y {
            x -= 1;
            y -= 1;
            ops.push(DiffOp::Equal(x as usize, y as usize));
        }
        if down {
            y -= 1;
            ops.push(DiffOp::Insert(y as usize));
        } else {
            x -= 1;
            ops.push(DiffOp::Delete(x as usize));
        }
    }
    while x > 0 && y > 0 {
        x -= 1;
        y -= 1;
        ops.push(DiffOp::Equal(x as usize, y as usize));
    }
    ops.reverse();
    Some(ops)
}

/// Push one preview line if within `budget`; returns `false` (marking truncated) once the line or byte cap is hit.
fn push_preview(out: &mut Vec<PreviewLine>, budget: &mut PreviewBudget, line: PreviewLine) -> bool {
    let cost = line.text.len() + 32;
    if budget.lines == 0 || (budget.bytes < cost && !out.is_empty()) || budget.bytes == 0 {
        return false;
    }
    budget.lines -= 1;
    budget.bytes = budget.bytes.saturating_sub(cost);
    out.push(line);
    true
}

/// Keep the replaced content for undo; a failure costs only the undo. `before` is `None` for a new file.
async fn keep_for_undo(context: &ToolContext, call_id: &str, path: &Path, before: Option<Option<Vec<u8>>>, after: Vec<u8>) -> bool {
    match (before, &context.record_change) {
        (Some(before), Some(record)) => record(call_id.to_owned(), path.to_path_buf(), before, Some(after)).await,
        _ => false,
    }
}

/// Store precomputed compact diff metadata (`added`, `removed`, `truncated`, `previewLines`) without persisting
/// full `before`/`after` file bodies in chat JSONL.
pub(super) fn write_compact_diff(details: &mut Value, before: Option<&str>, after: &str, budget: &mut PreviewBudget) {
    let before_str = before.unwrap_or_default();
    if before_str.len() > DIFF_INPUT_LIMIT || after.len() > DIFF_INPUT_LIMIT {
        let before_lines = split_lf_lines(before_str).len() as u64;
        let after_lines = split_lf_lines(after).len() as u64;
        details["added"] = json!(after_lines);
        details["removed"] = json!(before_lines);
        details["truncated"] = json!(true);
        details["previewLines"] = json!([]);
        return;
    }
    let a = split_lf_lines(before_str);
    let b = split_lf_lines(after);
    if a == b {
        details["added"] = json!(0u64);
        details["removed"] = json!(0u64);
        details["truncated"] = json!(false);
        details["previewLines"] = json!([]);
        return;
    }
    let head = a.iter().zip(&b).take_while(|(left, right)| left == right).count();
    let tail = a[head..].iter().rev().zip(b[head..].iter().rev()).take_while(|(left, right)| left == right).count();
    let a_mid = &a[head..a.len() - tail];
    let b_mid = &b[head..b.len() - tail];
    let head_ctx_start = head.saturating_sub(DIFF_CONTEXT_LINES);
    let tail_ctx_len = tail.min(DIFF_CONTEXT_LINES);

    let mut preview_lines = Vec::new();
    let mut truncated = false;
    let (added, removed) = match myers_ops(a_mid, b_mid) {
        Some(inner_ops) => {
            let mut ops = Vec::with_capacity((head - head_ctx_start) + inner_ops.len() + tail_ctx_len);
            for i in head_ctx_start..head {
                ops.push(DiffOp::Equal(i, i));
            }
            let (mut added, mut removed) = (0u64, 0u64);
            for op in inner_ops {
                match op {
                    DiffOp::Equal(oa, nb) => ops.push(DiffOp::Equal(head + oa, head + nb)),
                    DiffOp::Delete(oa) => {
                        removed += 1;
                        ops.push(DiffOp::Delete(head + oa));
                    }
                    DiffOp::Insert(nb) => {
                        added += 1;
                        ops.push(DiffOp::Insert(head + nb));
                    }
                }
            }
            let a_tail_start = a.len() - tail;
            let b_tail_start = b.len() - tail;
            for offset in 0..tail_ctx_len {
                ops.push(DiffOp::Equal(a_tail_start + offset, b_tail_start + offset));
            }
            // Mark ops within `DIFF_CONTEXT_LINES` of any change so unchanged interior runs collapse into `"gap"`.
            let mut keep = vec![false; ops.len()];
            for (idx, op) in ops.iter().enumerate() {
                if !matches!(op, DiffOp::Equal(_, _)) {
                    let lo = idx.saturating_sub(DIFF_CONTEXT_LINES);
                    let hi = (idx + DIFF_CONTEXT_LINES).min(ops.len() - 1);
                    for slot in &mut keep[lo..=hi] {
                        *slot = true;
                    }
                }
            }
            let mut in_gap = false;
            for (idx, &op) in ops.iter().enumerate() {
                if !keep[idx] {
                    if !preview_lines.is_empty() {
                        in_gap = true;
                    }
                    continue;
                }
                if in_gap {
                    if !push_preview(
                        &mut preview_lines,
                        budget,
                        PreviewLine { kind: "gap", old_line: None, new_line: None, text: "⋯".into() },
                    ) {
                        truncated = true;
                        break;
                    }
                    in_gap = false;
                }
                let line = match op {
                    DiffOp::Equal(oa, nb) => PreviewLine {
                        kind: "context",
                        old_line: Some((oa + 1) as u64),
                        new_line: Some((nb + 1) as u64),
                        text: clip_preview_line(a[oa]),
                    },
                    DiffOp::Delete(oa) => PreviewLine {
                        kind: "remove",
                        old_line: Some((oa + 1) as u64),
                        new_line: None,
                        text: clip_preview_line(a[oa]),
                    },
                    DiffOp::Insert(nb) => PreviewLine {
                        kind: "add",
                        old_line: None,
                        new_line: Some((nb + 1) as u64),
                        text: clip_preview_line(b[nb]),
                    },
                };
                if !push_preview(&mut preview_lines, budget, line) {
                    truncated = true;
                    break;
                }
            }
            (added, removed)
        }
        None => {
            // Very large edit (> MAX_MYERS_TRACE_EDITS): keep exact counts and a bounded preview of the differing span.
            let (added, removed) = crate::agent::changes::line_counts(before_str, after);
            let mut emit = |line: PreviewLine, truncated: &mut bool| -> bool {
                if push_preview(&mut preview_lines, budget, line) {
                    true
                } else {
                    *truncated = true;
                    false
                }
            };
            let mut ok = true;
            for (i, text) in a.iter().enumerate().take(head).skip(head_ctx_start) {
                if !emit(
                    PreviewLine { kind: "context", old_line: Some((i + 1) as u64), new_line: Some((i + 1) as u64), text: clip_preview_line(text) },
                    &mut truncated,
                ) {
                    ok = false;
                    break;
                }
            }
            if ok {
                for (offset, text) in a_mid.iter().enumerate() {
                    if !emit(
                        PreviewLine { kind: "remove", old_line: Some((head + offset + 1) as u64), new_line: None, text: clip_preview_line(text) },
                        &mut truncated,
                    ) {
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                for (offset, text) in b_mid.iter().enumerate() {
                    if !emit(
                        PreviewLine { kind: "add", old_line: None, new_line: Some((head + offset + 1) as u64), text: clip_preview_line(text) },
                        &mut truncated,
                    ) {
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                let a_tail_start = a.len() - tail;
                let b_tail_start = b.len() - tail;
                for offset in 0..tail_ctx_len {
                    if !emit(
                        PreviewLine {
                            kind: "context",
                            old_line: Some((a_tail_start + offset + 1) as u64),
                            new_line: Some((b_tail_start + offset + 1) as u64),
                            text: clip_preview_line(a[a_tail_start + offset]),
                        },
                        &mut truncated,
                    ) {
                        break;
                    }
                }
            }
            (added, removed)
        }
    };
    details["added"] = json!(added);
    details["removed"] = json!(removed);
    details["truncated"] = json!(truncated);
    details["previewLines"] = json!(preview_lines);
}

fn count_byte_lines(bytes: &[u8]) -> u64 {
    if bytes.is_empty() {
        return 0;
    }
    let trimmed = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    trimmed.iter().filter(|&&b| b == b'\n').count() as u64 + 1
}

/// Convenience wrapper for single-file tools (`write`, `edit`).
pub(super) fn diff_sides(details: &mut Value, before: Option<&str>, after: &str) {
    let mut budget = PreviewBudget::default();
    write_compact_diff(details, before, after, &mut budget);
}

/// A file's text for an edit, in an encoding it can be written back in without touching the rest of the file.
pub(super) fn editable(bytes: &[u8], display: &str) -> Result<Decoded, String> {
    let decoded = decode(bytes).ok_or_else(|| format!("cannot modify \"{display}\": it is binary or its text encoding is not UTF-8, UTF-16 with a byte-order mark or GB18030"))?;
    if !round_trips(bytes, &decoded) {
        let why = if decoded.damaged { "UTF-8 text has invalid bytes".to_owned() } else { format!("{} text does not convert back to the same bytes", decoded.encoding.label()) };
        return Err(format!("cannot modify \"{display}\": its {why}, so an edit could damage it; change it with a command that keeps its bytes"));
    }
    Ok(decoded)
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    std::fs::write(path, bytes).map_err(|error| error.to_string())
}

#[derive(Deserialize)]
struct WriteParams {
    file_path: String,
    content: String,
}

pub struct Write {
    context: ToolContext,
    spec: ToolSpec,
}

impl Write {
    pub fn new(context: ToolContext) -> Self {
        let spec = spec(
            "write",
            "Create or replace a file. Inspect existing files before overwriting. A replaced file keeps its text encoding when it can.",
            json!({
                "type": "object",
                "properties": {
                    "file_path": { "type": "string", "description": "Path to write, resolved by the filesystem backend." },
                    "content": { "type": "string", "description": "Full UTF-8 text content to write." },
                },
                "required": ["file_path", "content"],
            }),
        );
        Self { context, spec }
    }

    async fn run(&self, call_id: String, args: Value) -> Result<ToolOutput, String> {
        let params: WriteParams = params(args)?;
        let context = &self.context;
        let (absolute, display) = context.resolve(&params.file_path)?;
        let current = version_of(&absolute)?;
        context.observations.assert_current(&absolute, current.clone(), &display, "write")?;
        // `Some(None)`: the file is new; `None`: too large to keep for undo.
        let original: Option<Option<Vec<u8>>> = match &current {
            None => Some(None),
            Some(_) => {
                let size = std::fs::metadata(&absolute).map_err(|error| error.to_string())?.len();
                if size > MAX_SNAPSHOT_BYTES { None } else { Some(Some(std::fs::read(&absolute).map_err(|error| error.to_string())?)) }
            }
        };
        let old_bytes = original.clone().flatten();
        let decoded = old_bytes.as_deref().and_then(decode);
        let before = old_bytes.as_ref().filter(|bytes| bytes.len() <= DIFF_INPUT_LIMIT).map(|bytes| {
            decoded
                .as_ref()
                .map_or_else(|| String::from_utf8_lossy(bytes).into_owned(), |decoded| decoded.text.clone())
                .replace("\r\n", "\n")
        });
        let old_line_count = old_bytes.as_deref().map(count_byte_lines);
        // A replaced file keeps its encoding and byte-order mark when its text converts back unchanged.
        let kept = match (&old_bytes, decoded) {
            (Some(bytes), Some(decoded)) if round_trips(bytes, &decoded) => Some(decoded),
            _ => None,
        };
        let stored = kept.as_ref().and_then(|kept| {
            let content = if kept.bom { params.content.strip_prefix('\u{feff}').unwrap_or(&params.content) } else { &params.content };
            encode(kept.encoding, kept.bom, content)
        });
        let bytes = stored.clone().unwrap_or_else(|| params.content.clone().into_bytes());
        write_file(&absolute, &bytes)?;
        if let Some(written) = version_of(&absolute)? {
            context.observations.record(&absolute, Some(written));
        }
        context.touched(&absolute);
        let undoable = keep_for_undo(context, &call_id, &absolute, original, bytes).await;
        let operation = if current.is_none() { "create" } else { "update" };
        let encoding = match &kept {
            Some(kept) if kept.encoding != Encoding::Utf8 && stored.is_none() => format!(" as UTF-8: {}, its previous encoding, cannot store some of the new characters", kept.encoding.label()),
            Some(kept) if kept.encoding != Encoding::Utf8 => format!(" in its {} encoding", kept.encoding.label()),
            _ => String::new(),
        };
        let mut details = json!({ "path": display, "operation": operation });
        let after_lf = params.content.replace("\r\n", "\n");
        if current.is_some() && before.is_none() {
            // Existing file exceeded DIFF_INPUT_LIMIT (or MAX_SNAPSHOT_BYTES): do not misreport overwrite as creation.
            details["added"] = json!(split_lf_lines(&after_lf).len() as u64);
            details["removed"] = json!(old_line_count.unwrap_or(0));
            details["truncated"] = json!(true);
            details["previewLines"] = json!([]);
        } else {
            diff_sides(&mut details, before.as_deref(), &after_lf);
        }
        if undoable {
            details["undoable"] = json!(true);
        }
        let verb = if operation == "create" { "Created" } else { "Updated" };
        Ok(ToolOutput::text(format!("<path>{display}</path>\n<type>file</type>\n<content>\n{verb} file{encoding}\n</content>"), details))
    }
}

impl Tool for Write {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn execute(&self, call_id: String, args: Value, _cancel: CancellationToken, _updates: Updates) -> BoxFuture<'_, Result<ToolOutput, String>> {
        Box::pin(self.run(call_id, args))
    }
}

/// Replace literal text in LF-normalized content; CRLF inside the strings is normalized too.
pub fn apply_edit(content: &str, old: &str, new: &str, replace_all: bool, display: &str) -> Result<String, String> {
    let (old, new) = (old.replace("\r\n", "\n"), new.replace("\r\n", "\n"));
    if old.is_empty() {
        return Err("old_string must be a non-empty string".into());
    }
    if old == new {
        return Err("old_string and new_string must differ".into());
    }
    let matches = content.matches(&old).count();
    if matches == 0 {
        return Err(format!("old_string was not found in \"{display}\""));
    }
    if !replace_all && matches > 1 {
        return Err(format!("old_string matched {matches} times in \"{display}\"; provide a more specific old_string or set replace_all to true"));
    }
    Ok(if replace_all { content.replace(&old, &new) } else { content.replacen(&old, &new, 1) })
}

#[derive(Deserialize)]
struct EditParams {
    file_path: String,
    old_string: String,
    new_string: String,
    #[serde(default)]
    replace_all: bool,
}

pub struct Edit {
    context: ToolContext,
    spec: ToolSpec,
}

impl Edit {
    pub fn new(context: ToolContext) -> Self {
        let spec = spec(
            "edit",
            "Apply an exact text replacement to a previously read file. The file keeps its text encoding.",
            json!({
                "type": "object",
                "properties": {
                    "file_path": { "type": "string", "description": "Path to edit, resolved by the filesystem backend." },
                    "old_string": { "type": "string", "description": "Literal text to replace." },
                    "new_string": { "type": "string", "description": "Literal replacement text. Use an empty string to delete the match." },
                    "replace_all": { "type": "boolean", "description": "Replace all matches. Defaults to false; when false, old_string must appear exactly once." },
                },
                "required": ["file_path", "old_string", "new_string"],
            }),
        );
        Self { context, spec }
    }

    async fn run(&self, call_id: String, args: Value) -> Result<ToolOutput, String> {
        let params: EditParams = params(args)?;
        let context = &self.context;
        let (absolute, display) = context.resolve(&params.file_path)?;
        let current = version_of(&absolute)?.ok_or_else(|| format!("cannot modify \"{display}\": not found"))?;
        context.observations.assert_current(&absolute, Some(current), &display, "modify")?;
        let file_len = std::fs::metadata(&absolute).map_err(|error| error.to_string())?.len();
        if file_len > MAX_SNAPSHOT_BYTES {
            return Err(format!("cannot modify \"{display}\": file is too large ({file_len} bytes, limit {MAX_SNAPSHOT_BYTES})"));
        }
        let bytes = std::fs::read(&absolute).map_err(|error| error.to_string())?;
        let decoded = editable(&bytes, &display)?;
        // The file keeps its dominant line ending across its full text.
        let crlf = decoded.text.matches("\r\n").count();
        let lf = decoded.text.matches('\n').count() - crlf;
        let normalized = decoded.text.replace("\r\n", "\n");
        let edited = apply_edit(&normalized, &params.old_string, &params.new_string, params.replace_all, &display)?;
        let text = if crlf > lf { edited.replace('\n', "\r\n") } else { edited.clone() };
        let output = encode(decoded.encoding, decoded.bom, &text)
            .ok_or_else(|| format!("cannot modify \"{display}\": it is stored as {}, which cannot store some characters of new_string", decoded.encoding.label()))?;
        std::fs::write(&absolute, &output).map_err(|error| error.to_string())?;
        if let Some(written) = version_of(&absolute)? {
            context.observations.record(&absolute, Some(written));
        }
        context.touched(&absolute);
        let before = (bytes.len() as u64 <= MAX_SNAPSHOT_BYTES).then_some(Some(bytes));
        let undoable = keep_for_undo(context, &call_id, &absolute, before, output).await;
        let message = if params.replace_all {
            format!("The file {display} has been updated. All occurrences were successfully replaced.")
        } else {
            format!("The file {display} has been updated successfully.")
        };
        let mut details = json!({ "path": display, "operation": "update" });
        diff_sides(&mut details, Some(&normalized), &edited);
        if undoable {
            details["undoable"] = json!(true);
        }
        Ok(ToolOutput::text(message, details))
    }
}

impl Tool for Edit {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn execute(&self, call_id: String, args: Value, _cancel: CancellationToken, _updates: Updates) -> BoxFuture<'_, Result<ToolOutput, String>> {
        Box::pin(self.run(call_id, args))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_like_3x() {
        assert_eq!(apply_edit("a\nb\na", "b", "c", false, "f").unwrap(), "a\nc\na");
        assert!(apply_edit("a\na", "a", "b", false, "f").unwrap_err().contains("matched 2 times"));
        assert_eq!(apply_edit("a\na", "a", "b", true, "f").unwrap(), "b\nb");
        assert_eq!(apply_edit("x\ny", "x\r\ny", "z", false, "f").unwrap(), "z");
        assert!(apply_edit("x", "q", "z", false, "f").is_err());
    }

    #[test]
    fn compact_diff_emits_bounded_preview_without_raw_before_after() {
        let mut details = json!({ "path": "a.rs", "operation": "update" });
        diff_sides(&mut details, Some("l1\nl2\nl3\nl4\nl5\n"), "l1\nl2\nchanged\nl4\nl5\n");
        assert!(details.get("before").is_none() && details.get("after").is_none());
        assert_eq!(details["added"], 1);
        assert_eq!(details["removed"], 1);
        assert_eq!(details["truncated"], false);
        let lines = details["previewLines"].as_array().unwrap();
        assert!(lines.iter().any(|l| l["kind"] == "remove" && l["oldLine"] == 3 && l["text"] == "l3" && l.get("newLine").is_none()));
        assert!(lines.iter().any(|l| l["kind"] == "add" && l["newLine"] == 3 && l["text"] == "changed" && l.get("oldLine").is_none()));

        // Multi-hunk edit inserts a gap line between distant hunks.
        let mut before_lines: Vec<String> = (1..=20).map(|i| format!("line-{i}")).collect();
        let mut after_lines = before_lines.clone();
        after_lines[1] = "edited-2".into();
        after_lines[18] = "edited-19".into();
        let mut multi = json!({});
        diff_sides(&mut multi, Some(&before_lines.join("\n")), &after_lines.join("\n"));
        assert_eq!((&multi["added"], &multi["removed"], &multi["truncated"]), (&json!(2), &json!(2), &json!(false)));
        let multi_preview = multi["previewLines"].as_array().unwrap();
        assert!(multi_preview.iter().any(|l| l["kind"] == "gap" && l["text"] == "⋯"));

        // Huge new file is strictly capped in lines and bytes and marked truncated.
        before_lines.clear();
        let huge: String = (0..1000).map(|i| format!("line {i} {}\n", "x".repeat(60))).collect();
        let mut created = json!({});
        diff_sides(&mut created, None, &huge);
        assert_eq!(created["added"], 1000);
        assert_eq!(created["removed"], 0);
        assert_eq!(created["truncated"], true);
        let preview = created["previewLines"].as_array().unwrap();
        assert!(preview.len() <= MAX_PREVIEW_LINES);
        assert!(serde_json::to_string(&created).unwrap().len() <= MAX_PREVIEW_BYTES + 2048);
    }

    #[tokio::test]
    async fn write_overwriting_oversized_existing_file_marks_truncated_instead_of_creation() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("huge.txt");
        let big = format!("{}line\n", "a".repeat(DIFF_INPUT_LIMIT + 10));
        std::fs::write(&target, &big).unwrap();
        let ctx = super::super::test_context(dir.path());
        ctx.observations.record(&target, version_of(&target).unwrap());
        let tool = Write::new(ctx);
        let out = tool
            .run("c1".into(), json!({ "file_path": "huge.txt", "content": "small\nreplacement\n" }))
            .await
            .unwrap();
        let details = out.details.unwrap();
        assert_eq!(details["operation"], "update");
        assert_eq!(details["added"], 2);
        assert_eq!(details["removed"], 1);
        assert_eq!(details["truncated"], true);
        assert_eq!(details["previewLines"], json!([]));
    }
}
