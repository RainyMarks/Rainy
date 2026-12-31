//! Paged history reading, sparse byte-offset indexing, around-entry windowing, and streaming full-chat entry search.
//! The cursor is an entry id, never a file offset supplied by the client.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::sync::Arc;

use rainy_protocol::{
    AssistantBlock, HistoryPage, ResultContent, SessionEntryMatch, SessionSearchEntriesResponse, TranscriptEntry,
};
use serde_json::Value;

use super::{CHAT_FORMAT_VERSION, ChatStore, EntryLineFast, is_fast_entry_candidate, not_found, parse_entry_owned, snippet, unreadable, valid_id};
use crate::error::{HostError, HostResult};
use crate::locale::l;

/// One oversized entry must still be readable. Only explicitly paged requests have a byte cap.
const PAGE_BYTES: usize = 8 << 20;
/// Record one sparse checkpoint every `SPARSE_STRIDE` entries so seeks scan at most 99 lines.
const SPARSE_STRIDE: usize = 100;
/// Maximum cached exact `entry_id -> (index, byte_offset)` hints per chat.
const MAX_BY_ID_HINTS: usize = 512;

/// Sparse disposable byte-offset index for one chat's `.jsonl` file.
#[derive(Default, Clone)]
pub(in crate::agent) struct SparseIndex {
    /// Byte offset immediately after the header line.
    head: u64,
    /// Byte offset of the end of the last complete `\n`-terminated line indexed so far.
    indexed_len: u64,
    /// Total valid `"entry"` lines strictly inside `head..indexed_len`.
    committed_entries: usize,
    /// Ascending sparse checkpoints `(entry_index, entry_id, byte_offset)` strictly inside `head..indexed_len`.
    anchors: Vec<(usize, String, u64)>,
    /// Optional final valid entry lacking a trailing `\n` at EOF (`>= indexed_len`), never committed into `anchors`
    /// until its newline arrives so repeated syncs never double-count it.
    trailing: Option<(String, u64)>,
    /// Bounded cache of exact `(entry_index, byte_offset)` for recently resolved anchors inside `head..indexed_len`.
    by_id: HashMap<String, (usize, u64)>,
}

impl SparseIndex {
    fn reset(&mut self, head: u64) {
        self.head = head;
        self.indexed_len = head;
        self.committed_entries = 0;
        self.anchors.clear();
        self.trailing = None;
        self.by_id.clear();
    }

    fn total_entries(&self) -> usize {
        self.committed_entries + usize::from(self.trailing.is_some())
    }

    fn remember_id(&mut self, id: String, index: usize, offset: u64) {
        // Never cache the mutable unterminated trailing line inside `by_id`.
        if offset >= self.indexed_len {
            return;
        }
        if self.by_id.len() >= MAX_BY_ID_HINTS && !self.by_id.contains_key(&id) {
            self.by_id.clear();
        }
        self.by_id.insert(id, (index, offset));
    }

    /// Nearest sparse checkpoint with `checkpoint.index <= target_index`.
    fn checkpoint_at_or_before(&self, target_index: usize) -> (usize, u64) {
        let pos = self.anchors.partition_point(|(idx, _, _)| *idx <= target_index);
        if pos == 0 {
            (0, self.head)
        } else {
            let (idx, _, offset) = &self.anchors[pos - 1];
            (*idx, *offset)
        }
    }
}

struct PageBudget {
    remaining: usize,
    used: usize,
}

impl PageBudget {
    fn take(&mut self, entry: &TranscriptEntry) -> bool {
        if self.remaining == 0 {
            return false;
        }
        let total = self.used.saturating_add(entry.estimated_bytes());
        if self.used != 0 && total > PAGE_BYTES {
            return false;
        }
        self.remaining -= 1;
        self.used = total;
        true
    }
}

/// The anchor itself never needs to fit: it is already on the client. Only acknowledge
/// it when every newer entry fits, even when it is just past the last accepted entry.
pub(in crate::agent) fn history_start(entries: &[TranscriptEntry], limit: Option<usize>, after: Option<&str>) -> (usize, Option<String>) {
    if limit.is_none() && after.is_none() {
        return (0, None);
    }
    let mut budget = limit.map(|remaining| PageBudget { remaining, used: 0 });
    for (index, entry) in entries.iter().enumerate().rev() {
        if after == Some(entry.id()) {
            return (index + 1, Some(entry.id().to_owned()));
        }
        if budget.as_mut().is_some_and(|budget| !budget.take(entry)) {
            return (index + 1, None);
        }
    }
    (0, None)
}

/// Read a centered window around `around` from an in-memory entry slice, enforcing `PAGE_BYTES` outwards.
pub(in crate::agent) fn history_around(entries: &[TranscriptEntry], around: &str, limit: usize) -> HostResult<HistoryPage> {
    let limit = limit.max(1);
    let target_idx = entries.iter().rposition(|entry| entry.id() == around).ok_or_else(missing_anchor)?;
    let total = entries.len();
    let half = limit / 2;
    let mut start_idx = target_idx.saturating_sub(half);
    let end_idx = start_idx.saturating_add(limit).min(total);
    if end_idx - start_idx < limit {
        start_idx = end_idx.saturating_sub(limit);
    }
    let slice = &entries[start_idx..end_idx];
    let target_pos = target_idx - start_idx;
    let (mut lo, mut hi) = (target_pos, target_pos + 1);
    let mut used = slice[target_pos].estimated_bytes();
    while hi - lo < limit && (lo > 0 || hi < slice.len()) {
        let mut grew = false;
        if lo > 0 {
            let cost = slice[lo - 1].estimated_bytes();
            if used.saturating_add(cost) <= PAGE_BYTES {
                lo -= 1;
                used += cost;
                grew = true;
            }
        }
        if hi - lo < limit && hi < slice.len() {
            let cost = slice[hi].estimated_bytes();
            if used.saturating_add(cost) <= PAGE_BYTES {
                used += cost;
                hi += 1;
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }
    let actual_start = start_idx + lo;
    Ok(HistoryPage {
        entries: slice[lo..hi].to_vec(),
        has_earlier: actual_start > 0,
        earlier_count: Some(actual_start),
    })
}

/// Search an in-memory entry slice for case-insensitive substring `query`, matching on-disk index semantics.
pub(in crate::agent) fn search_entries_slice(entries: &[TranscriptEntry], query: &str, limit: usize) -> SessionSearchEntriesResponse {
    let needle_lower = query.to_lowercase();
    if needle_lower.is_empty() {
        return SessionSearchEntriesResponse::default();
    }
    let mut matches = Vec::new();
    let mut truncated = false;
    for (idx, item) in entries.iter().enumerate() {
        if let Some(found_snippet) = match_entry_snippet(item, &needle_lower) {
            if matches.len() >= limit {
                truncated = true;
                break;
            }
            let (kind, timestamp) = entry_kind_and_ts(item);
            matches.push(SessionEntryMatch {
                entry_id: item.id().to_owned(),
                index: idx,
                kind: kind.to_owned(),
                snippet: found_snippet,
                timestamp,
            });
        }
    }
    SessionSearchEntriesResponse { matches, truncated }
}

pub(in crate::agent) fn missing_anchor() -> HostError {
    HostError::new("history-changed", l("历史记录已变化，请重新打开对话。", "History changed. Reopen the chat."))
}

enum LineId {
    Entry(String),
    NotEntry,
    Unknown,
}

fn trim_line_bytes(mut line: &[u8]) -> &[u8] {
    while let Some(&last) = line.last() {
        if last == b'\n' || last == b'\r' {
            line = &line[..line.len() - 1];
        } else {
            break;
        }
    }
    line
}

fn skip_ws(bytes: &[u8], i: &mut usize) {
    while *i < bytes.len() && matches!(bytes[*i], b' ' | b'\t' | b'\r' | b'\n') {
        *i += 1;
    }
}

fn read_json_string<'a>(bytes: &'a [u8], i: &mut usize) -> Option<Cow<'a, str>> {
    if bytes.get(*i) != Some(&b'"') {
        return None;
    }
    let start = *i;
    *i += 1;
    let mut escaped = false;
    while *i < bytes.len() {
        match bytes[*i] {
            b'\\' => {
                escaped = true;
                *i += 2;
                if *i > bytes.len() {
                    return None;
                }
            }
            b'"' => {
                let end = *i;
                *i += 1;
                return if !escaped {
                    std::str::from_utf8(&bytes[start + 1..end]).ok().map(Cow::Borrowed)
                } else {
                    serde_json::from_slice::<String>(&bytes[start..=end]).ok().map(Cow::Owned)
                };
            }
            _ => *i += 1,
        }
    }
    None
}

/// Zero-DOM depth-aware scanner extracting `"id"` from `"type":"entry"` lines without touching multi-megabyte
/// payloads that follow `"id"`. Rejects non-entry lines (`header`, `meta`, `review`) in ~15 bytes.
fn scan_entry_id(raw: &[u8]) -> LineId {
    let bytes = trim_line_bytes(raw);
    if bytes.is_empty() {
        return LineId::NotEntry;
    }
    let mut i = 0;
    skip_ws(bytes, &mut i);
    // Quick structural check rejects truncated crash lines before scanning.
    let mut trimmed_end = bytes.len();
    while trimmed_end > i && matches!(bytes[trimmed_end - 1], b' ' | b'\t') {
        trimmed_end -= 1;
    }
    if bytes.get(i) != Some(&b'{') || bytes.get(trimmed_end.saturating_sub(1)) != Some(&b'}') {
        return LineId::Unknown;
    }
    let bytes = &bytes[..trimmed_end];
    i += 1;
    let mut depth: usize = 1;
    let mut is_obj_mask: u64 = 1u64 << 1;
    let mut expect_key = true;
    let mut is_entry = false;
    let mut in_entry_obj = false;
    let mut found_id: Option<String> = None;

    while i < bytes.len() {
        skip_ws(bytes, &mut i);
        if i >= bytes.len() {
            break;
        }
        let in_obj = (is_obj_mask >> depth) & 1 != 0;
        if expect_key && in_obj {
            if bytes[i] == b'}' {
                if depth == 2 && in_entry_obj {
                    in_entry_obj = false;
                }
                depth -= 1;
                expect_key = false;
                i += 1;
                if depth == 0 {
                    break;
                }
                continue;
            }
            let Some(key) = read_json_string(bytes, &mut i) else { return LineId::Unknown };
            skip_ws(bytes, &mut i);
            if bytes.get(i) != Some(&b':') {
                return LineId::Unknown;
            }
            i += 1;
            skip_ws(bytes, &mut i);
            if depth == 1 && key == "type" {
                let Some(val) = read_json_string(bytes, &mut i) else { return LineId::Unknown };
                if val == "entry" {
                    is_entry = true;
                    if let Some(id) = found_id {
                        return LineId::Entry(id);
                    }
                } else {
                    return LineId::NotEntry;
                }
                expect_key = false;
            } else if depth == 1 && key == "entry" {
                if bytes.get(i) == Some(&b'{') {
                    depth += 1;
                    is_obj_mask |= 1u64 << depth;
                    in_entry_obj = true;
                    expect_key = true;
                    i += 1;
                } else {
                    expect_key = false;
                }
            } else if depth == 2 && in_entry_obj && key == "id" {
                let Some(val) = read_json_string(bytes, &mut i) else { return LineId::Unknown };
                if is_entry {
                    return LineId::Entry(val.into_owned());
                }
                found_id = Some(val.into_owned());
                expect_key = false;
            } else {
                expect_key = false;
            }
            continue;
        }
        match bytes[i] {
            b'"' => {
                if read_json_string(bytes, &mut i).is_none() {
                    return LineId::Unknown;
                }
            }
            b'{' => {
                depth += 1;
                if depth >= 63 {
                    return LineId::Unknown;
                }
                is_obj_mask |= 1u64 << depth;
                expect_key = true;
                i += 1;
            }
            b'[' => {
                depth += 1;
                if depth >= 63 {
                    return LineId::Unknown;
                }
                is_obj_mask &= !(1u64 << depth);
                expect_key = false;
                i += 1;
            }
            b'}' => {
                if depth == 2 && in_entry_obj {
                    in_entry_obj = false;
                }
                if depth == 0 {
                    return LineId::Unknown;
                }
                depth -= 1;
                expect_key = false;
                i += 1;
                if depth == 0 {
                    break;
                }
            }
            b']' => {
                if depth == 0 {
                    return LineId::Unknown;
                }
                depth -= 1;
                expect_key = false;
                i += 1;
            }
            b',' => {
                expect_key = in_obj;
                i += 1;
            }
            _ => i += 1,
        }
    }
    if is_entry && let Some(id) = found_id {
        LineId::Entry(id)
    } else {
        LineId::Unknown
    }
}

fn is_fast_non_entry_candidate(text: &str) -> bool {
    (text.starts_with("{\"type\":\"meta\"")
        || text.starts_with("{\"type\":\"review\"")
        || text.starts_with("{\"type\":\"header\"")
        || text.ends_with(",\"type\":\"meta\"}")
        || text.ends_with(",\"type\":\"review\"}")
        || text.ends_with(",\"type\":\"header\"}"))
        && text.starts_with('{')
        && text.ends_with('}')
}

/// Deserialize a JSONL line directly into [`TranscriptEntry`] on the fast path (matching both `"type"`-first and
/// `BTreeMap` `"type"`-last orders), falling back to `Value` + [`parse_entry_owned`] repair only on error or damaged UTF-8.
fn entry(line: &[u8]) -> Result<Option<TranscriptEntry>, ()> {
    let trimmed = trim_line_bytes(line);
    if trimmed.is_empty() {
        return Ok(None);
    }
    if let Ok(text) = std::str::from_utf8(trimmed) {
        if is_fast_entry_candidate(text) {
            if let Ok(EntryLineFast { record_type, entry }) = serde_json::from_str::<EntryLineFast>(text)
                && record_type == "entry"
            {
                return Ok(Some(entry));
            }
        } else if is_fast_non_entry_candidate(text)
            && serde_json::from_str::<serde::de::IgnoredAny>(text).is_ok()
        {
            return Ok(None);
        }
    }
    // Fallback matching read_file's recovery of damaged UTF-8 and legacy 3.x odd-shaped entries.
    let mut record: Value = serde_json::from_str(&String::from_utf8_lossy(trimmed)).map_err(|_| ())?;
    if record["type"] != "entry" {
        return Ok(None);
    }
    parse_entry_owned(record.get_mut("entry").ok_or(())?.take()).map(Some).ok_or(())
}

/// Validate the header line and return `(file, header_end_offset, file_len)`.
fn open_verified(path: &std::path::Path, id: &str) -> HostResult<(File, u64, u64)> {
    let file = File::open(path)?;
    let file_len = file.metadata()?.len();
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    let head = reader.read_until(b'\n', &mut line)? as u64;
    let header: Value = serde_json::from_str(&String::from_utf8_lossy(&line)).map_err(|err| unreadable(id, &err.to_string()))?;
    if header["type"] != "header" || header["version"] != CHAT_FORMAT_VERSION || header["id"] != id {
        return Err(unreadable(id, &l("文件头的格式未知。", "Unknown file header.")));
    }
    Ok((reader.into_inner(), head, file_len))
}

/// Advance or build `index` across `index.indexed_len..file_len`, recording one checkpoint every [`SPARSE_STRIDE`] entries.
/// Unterminated trailing lines at EOF are tracked separately in `index.trailing` so repeated syncs never double-count them.
fn sync_sparse_index(file: &mut File, head: u64, file_len: u64, index: &mut SparseIndex) -> HostResult<()> {
    if index.head != head || index.indexed_len < head || index.indexed_len > file_len {
        index.reset(head);
    }
    // Always rescan any bytes past `indexed_len` cleanly without double-counting an unterminated EOF line.
    index.trailing = None;
    if index.indexed_len == file_len {
        return Ok(());
    }
    file.seek(SeekFrom::Start(index.indexed_len))?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut line = Vec::new();
    let mut offset = index.indexed_len;
    loop {
        line.clear();
        let read = reader.read_until(b'\n', &mut line)?;
        if read == 0 {
            break;
        }
        let line_start = offset;
        let ended = line.last() == Some(&b'\n');
        let line_id = match scan_entry_id(&line) {
            LineId::Entry(id) => Some(id),
            LineId::NotEntry => None,
            LineId::Unknown => match entry(&line) {
                Ok(Some(item)) => Some(item.id().to_owned()),
                Ok(None) | Err(()) => None,
            },
        };
        offset += read as u64;
        if ended {
            if let Some(entry_id) = line_id {
                let entry_idx = index.committed_entries;
                if entry_idx.is_multiple_of(SPARSE_STRIDE) {
                    index.anchors.push((entry_idx, entry_id, line_start));
                }
                index.committed_entries += 1;
            }
            index.indexed_len = offset;
        } else if let Some(entry_id) = line_id {
            index.trailing = Some((entry_id, line_start));
        }
    }
    Ok(())
}

/// Locate an entry's `(index, byte_offset)` using cached hints or a cheap ID-only scan (no entry deserialization).
fn locate_entry(file: &mut File, index: &mut SparseIndex, target_id: &str) -> HostResult<Option<(usize, u64)>> {
    if let Some(&hit) = index.by_id.get(target_id) {
        return Ok(Some(hit));
    }
    if let Some((idx, _, off)) = index.anchors.iter().find(|(_, id, _)| id == target_id) {
        let hit = (*idx, *off);
        index.remember_id(target_id.to_owned(), hit.0, hit.1);
        return Ok(Some(hit));
    }
    if let Some((id, off)) = &index.trailing
        && id == target_id
    {
        return Ok(Some((index.committed_entries, *off)));
    }
    file.seek(SeekFrom::Start(index.head))?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut line = Vec::new();
    let mut offset = index.head;
    let mut cur_idx = 0usize;
    while offset < index.indexed_len {
        line.clear();
        let read = reader.read_until(b'\n', &mut line)?;
        if read == 0 {
            break;
        }
        let line_start = offset;
        offset += read as u64;
        let line_id = match scan_entry_id(&line) {
            LineId::Entry(id) => Some(id),
            LineId::NotEntry => None,
            LineId::Unknown => match entry(&line) {
                Ok(Some(item)) => Some(item.id().to_owned()),
                Ok(None) | Err(()) => None,
            },
        };
        if let Some(id) = line_id {
            if id == target_id {
                index.remember_id(id, cur_idx, line_start);
                return Ok(Some((cur_idx, line_start)));
            }
            cur_idx += 1;
        }
    }
    Ok(None)
}

/// Read entries with 0-based indices `start_idx..end_idx` (and strictly before `end_offset` when anchored),
/// seeking from the nearest sparse checkpoint `<= start_idx` and keeping `cur_idx` aligned with [`SparseIndex`]
/// even if a line has a scannable `"id"` but fails schema deserialization.
fn read_entry_range(
    file: &mut File,
    id: &str,
    index: &SparseIndex,
    start_idx: usize,
    end_idx: usize,
    end_offset: Option<u64>,
) -> HostResult<Vec<(usize, u64, TranscriptEntry)>> {
    if start_idx >= end_idx {
        return Ok(Vec::new());
    }
    let (mut cur_idx, seek_off) = index.checkpoint_at_or_before(start_idx);
    file.seek(SeekFrom::Start(seek_off))?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut line = Vec::new();
    let mut offset = seek_off;
    let mut items = Vec::with_capacity(end_idx - start_idx);
    let mut damaged = 0usize;
    while cur_idx < end_idx && end_offset.is_none_or(|limit| offset < limit) {
        line.clear();
        let read = reader.read_until(b'\n', &mut line)?;
        if read == 0 {
            break;
        }
        let line_start = offset;
        offset += read as u64;
        if cur_idx < start_idx {
            match scan_entry_id(&line) {
                LineId::Entry(_) => cur_idx += 1,
                LineId::NotEntry => {}
                LineId::Unknown => match entry(&line) {
                    Ok(Some(_)) => cur_idx += 1,
                    Ok(None) => {}
                    Err(()) => damaged += 1,
                },
            }
            continue;
        }
        match entry(&line) {
            Ok(Some(item)) => {
                items.push((cur_idx, line_start, item));
                cur_idx += 1;
            }
            Ok(None) => {}
            Err(()) => {
                damaged += 1;
                if matches!(scan_entry_id(&line), LineId::Entry(_)) {
                    cur_idx += 1;
                }
            }
        }
    }
    if damaged > 0 {
        log::warn!("chat {id}: skipped {damaged} damaged line(s) while reading history");
    }
    Ok(items)
}

fn contains_ascii_icase(haystack: &[u8], needle_lower: &[u8]) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if needle_lower.len() > haystack.len() {
        return false;
    }
    let first = needle_lower[0];
    let first_upper = first.to_ascii_uppercase();
    let limit = haystack.len() - needle_lower.len();
    let mut i = 0;
    while i <= limit {
        let byte = haystack[i];
        if (byte == first || byte == first_upper)
            && haystack[i..i + needle_lower.len()].eq_ignore_ascii_case(needle_lower)
        {
            return true;
        }
        i += 1;
    }
    false
}

fn can_use_raw_ascii_prefilter(query: &str) -> bool {
    !query.is_empty()
        && query.bytes().all(|b| (0x20..0x7f).contains(&b) && !matches!(b, b'\\' | b'"' | b'<' | b'>' | b'&'))
}

fn entry_kind_and_ts(entry: &TranscriptEntry) -> (&'static str, u64) {
    let (kind, ts) = match entry {
        TranscriptEntry::User { ts, .. } => ("user", *ts),
        TranscriptEntry::Assistant { ts, .. } => ("assistant", *ts),
        TranscriptEntry::ToolResult { ts, .. } => ("toolResult", *ts),
        TranscriptEntry::Context { ts, .. } => ("context", *ts),
        TranscriptEntry::Compaction { ts, .. } => ("compaction", *ts),
        TranscriptEntry::Cleared { ts, .. } => ("cleared", *ts),
        TranscriptEntry::Notice { ts, .. } => ("notice", *ts),
        TranscriptEntry::Turn { ts, .. } => ("turn", *ts),
    };
    (kind, if ts.is_finite() && ts > 0.0 { ts as u64 } else { 0 })
}

/// Find the first matching searchable text segment of `entry` (excluding base64 image payloads) for `needle_lower`.
fn match_entry_snippet(entry: &TranscriptEntry, needle_lower: &str) -> Option<String> {
    let check = |text: &str| -> Option<String> {
        if text.is_empty() {
            return None;
        }
        text.to_lowercase().contains(needle_lower).then(|| snippet(text, needle_lower))
    };
    match entry {
        TranscriptEntry::User { text, .. } => check(text),
        TranscriptEntry::Assistant { message, .. } => {
            for block in &message.content {
                match block {
                    AssistantBlock::Text { text, .. } => {
                        if let Some(found) = check(text) {
                            return Some(found);
                        }
                    }
                    AssistantBlock::Thinking { thinking, .. } => {
                        if let Some(found) = check(thinking) {
                            return Some(found);
                        }
                    }
                    AssistantBlock::ToolCall { name, arguments, .. } => {
                        if let Some(found) = check(name) {
                            return Some(found);
                        }
                        if !arguments.is_empty()
                            && let Ok(args_text) = serde_json::to_string(arguments)
                            && let Some(found) = check(&args_text)
                        {
                            return Some(found);
                        }
                    }
                }
            }
            None
        }
        TranscriptEntry::ToolResult { tool_name, content, .. } => {
            if let Some(found) = check(tool_name) {
                return Some(found);
            }
            for part in content {
                if let ResultContent::Text { text } = part
                    && let Some(found) = check(text)
                {
                    return Some(found);
                }
            }
            None
        }
        TranscriptEntry::Context { text, .. } | TranscriptEntry::Notice { text, .. } => check(text),
        TranscriptEntry::Compaction { summary, .. } => check(summary),
        TranscriptEntry::Cleared { .. } | TranscriptEntry::Turn { .. } => None,
    }
}

impl ChatStore {
    #[cfg(test)]
    pub async fn page(self: &Arc<Self>, id: &str, before: Option<String>, limit: usize) -> HostResult<HistoryPage> {
        Ok(self.read_window(id, before, limit, None).await?.0)
    }

    /// Read a history page whose [`HistoryPage::earlier_count`] holds the exact count of entries before the window.
    pub async fn read_window(
        self: &Arc<Self>,
        id: &str,
        before: Option<String>,
        limit: usize,
        after: Option<String>,
    ) -> HostResult<(HistoryPage, Option<String>)> {
        if !valid_id(id) {
            return Err(not_found());
        }
        let lock = self.lock(id);
        let _guard = lock.lock().await;
        self.require(id)?;
        let (store, id) = (self.clone(), id.to_owned());
        tokio::task::spawn_blocking(move || store.read_page(&id, before.as_deref(), limit, after.as_deref()))
            .await
            .map_err(|e| HostError::other(e.to_string()))?
    }

    /// Read a chronological window centered around `around` entry id, with exact [`HistoryPage::earlier_count`].
    pub async fn read_around(
        self: &Arc<Self>,
        id: &str,
        around: String,
        limit: usize,
    ) -> HostResult<HistoryPage> {
        if !valid_id(id) {
            return Err(not_found());
        }
        let lock = self.lock(id);
        let _guard = lock.lock().await;
        self.require(id)?;
        let (store, id) = (self.clone(), id.to_owned());
        tokio::task::spawn_blocking(move || store.read_around_sync(&id, &around, limit))
            .await
            .map_err(|e| HostError::other(e.to_string()))?
    }

    /// Stream-search all persisted entries of one chat for case-insensitive substring `query`.
    pub async fn search_entries(
        self: &Arc<Self>,
        id: &str,
        query: String,
        limit: usize,
    ) -> HostResult<SessionSearchEntriesResponse> {
        if !valid_id(id) {
            return Err(not_found());
        }
        let lock = self.lock(id);
        let _guard = lock.lock().await;
        self.require(id)?;
        let (store, id) = (self.clone(), id.to_owned());
        tokio::task::spawn_blocking(move || store.search_entries_sync(&id, &query, limit))
            .await
            .map_err(|e| HostError::other(e.to_string()))?
    }

    fn take_or_sync_index(&self, id: &str, file: &mut File, head: u64, file_len: u64) -> HostResult<SparseIndex> {
        let mut index = self.page_offsets.lock().unwrap().get(id).cloned().unwrap_or_default();
        sync_sparse_index(file, head, file_len, &mut index)?;
        Ok(index)
    }

    fn store_index(&self, id: &str, index: SparseIndex) {
        self.page_offsets.lock().unwrap().insert(id.to_owned(), index);
    }

    fn read_page(&self, id: &str, before: Option<&str>, limit: usize, after: Option<&str>) -> HostResult<(HistoryPage, Option<String>)> {
        let (mut file, head, file_len) = open_verified(&self.path(id), id)?;
        let mut index = self.take_or_sync_index(id, &mut file, head, file_len)?;
        let (end_idx, end_offset) = match before {
            None => (index.total_entries(), None),
            Some(anchor) => {
                let Some((anchor_idx, anchor_off)) = locate_entry(&mut file, &mut index, anchor)? else {
                    self.store_index(id, index);
                    return Err(missing_anchor());
                };
                (anchor_idx, Some(anchor_off))
            }
        };
        if end_idx == 0 {
            self.store_index(id, index);
            return Ok((HistoryPage { entries: Vec::new(), has_earlier: false, earlier_count: Some(0) }, None));
        }
        // Include one extra entry when `after` is supplied so `history_start` acknowledges an anchor sitting right
        // before the `limit`-th entry.
        let want = if after.is_some() { limit.saturating_add(1) } else { limit };
        let window_start = end_idx.saturating_sub(want);
        let raw = read_entry_range(&mut file, id, &index, window_start, end_idx, end_offset)?;
        let raw_entries: Vec<TranscriptEntry> = raw.iter().map(|(_, _, item)| item.clone()).collect();
        let (rel_start, resumed_after) = history_start(&raw_entries, Some(limit), after);
        let mut kept = Vec::with_capacity(raw.len().saturating_sub(rel_start));
        let mut first_meta: Option<(usize, u64, String)> = None;
        for (entry_idx, entry_off, item) in raw.into_iter().skip(rel_start) {
            if first_meta.is_none() {
                first_meta = Some((entry_idx, entry_off, item.id().to_owned()));
            }
            kept.push(item);
        }
        let actual_start = match &first_meta {
            Some((idx, _, _)) => *idx,
            None => end_idx,
        };
        if let Some((idx, off, entry_id)) = first_meta {
            index.remember_id(entry_id, idx, off);
        }
        self.store_index(id, index);
        let has_earlier = actual_start > 0;
        Ok((HistoryPage { entries: kept, has_earlier, earlier_count: Some(actual_start) }, resumed_after))
    }

    fn read_around_sync(&self, id: &str, around: &str, limit: usize) -> HostResult<HistoryPage> {
        let limit = limit.max(1);
        let (mut file, head, file_len) = open_verified(&self.path(id), id)?;
        let mut index = self.take_or_sync_index(id, &mut file, head, file_len)?;
        let Some((target_idx, _)) = locate_entry(&mut file, &mut index, around)? else {
            self.store_index(id, index);
            return Err(missing_anchor());
        };
        let total = index.total_entries();
        let half = limit / 2;
        let mut start_idx = target_idx.saturating_sub(half);
        let end_idx = (start_idx.saturating_add(limit)).min(total);
        if end_idx - start_idx < limit {
            start_idx = end_idx.saturating_sub(limit);
        }
        let raw = read_entry_range(&mut file, id, &index, start_idx, end_idx, None)?;
        // Enforce PAGE_BYTES expanding outwards from the target entry so the target itself is always present.
        let target_pos = raw.iter().position(|(idx, _, _)| *idx == target_idx).unwrap_or(0);
        let (mut lo, mut hi) = (target_pos, target_pos + 1);
        let mut used = raw.get(target_pos).map_or(0, |(_, _, e)| e.estimated_bytes());
        while hi - lo < limit && (lo > 0 || hi < raw.len()) {
            let mut grew = false;
            if lo > 0 {
                let cost = raw[lo - 1].2.estimated_bytes();
                if used.saturating_add(cost) <= PAGE_BYTES {
                    lo -= 1;
                    used += cost;
                    grew = true;
                }
            }
            if hi - lo < limit && hi < raw.len() {
                let cost = raw[hi].2.estimated_bytes();
                if used.saturating_add(cost) <= PAGE_BYTES {
                    used += cost;
                    hi += 1;
                    grew = true;
                }
            }
            if !grew {
                break;
            }
        }
        let mut kept = Vec::with_capacity(hi - lo);
        let mut first_meta: Option<(usize, u64, String)> = None;
        for (entry_idx, entry_off, item) in raw.into_iter().skip(lo).take(hi - lo) {
            if first_meta.is_none() {
                first_meta = Some((entry_idx, entry_off, item.id().to_owned()));
            }
            kept.push(item);
        }
        let actual_start = first_meta.as_ref().map_or(start_idx, |(idx, _, _)| *idx);
        if let Some((idx, off, entry_id)) = first_meta {
            index.remember_id(entry_id, idx, off);
        }
        self.store_index(id, index);
        Ok(HistoryPage { entries: kept, has_earlier: actual_start > 0, earlier_count: Some(actual_start) })
    }

    fn search_entries_sync(&self, id: &str, query: &str, limit: usize) -> HostResult<SessionSearchEntriesResponse> {
        let needle_lower = query.to_lowercase();
        if needle_lower.is_empty() {
            return Ok(SessionSearchEntriesResponse::default());
        }
        let (file, head, _file_len) = open_verified(&self.path(id), id)?;
        let mut reader = BufReader::with_capacity(64 * 1024, file);
        reader.seek(SeekFrom::Start(head))?;
        let use_ascii_prefilter = can_use_raw_ascii_prefilter(&needle_lower);
        let needle_bytes = needle_lower.as_bytes();
        let mut line = Vec::new();
        let mut matches = Vec::new();
        let mut truncated = false;
        let mut entry_idx = 0usize;
        loop {
            line.clear();
            let read = reader.read_until(b'\n', &mut line)?;
            if read == 0 {
                break;
            }
            let trimmed = trim_line_bytes(&line);
            if trimmed.is_empty() {
                continue;
            }
            if use_ascii_prefilter && !contains_ascii_icase(trimmed, needle_bytes) {
                match scan_entry_id(trimmed) {
                    LineId::Entry(_) => entry_idx += 1,
                    LineId::NotEntry => {}
                    LineId::Unknown => {
                        if matches!(entry(trimmed), Ok(Some(_))) {
                            entry_idx += 1;
                        }
                    }
                }
                continue;
            }
            let item = match entry(trimmed) {
                Ok(Some(item)) => item,
                Ok(None) => continue,
                Err(()) => {
                    // Keep `entry_idx` aligned with `SparseIndex` when a damaged line has a scannable `"id"`.
                    if matches!(scan_entry_id(trimmed), LineId::Entry(_)) {
                        entry_idx += 1;
                    }
                    continue;
                }
            };
            let idx = entry_idx;
            entry_idx += 1;
            if let Some(found_snippet) = match_entry_snippet(&item, &needle_lower) {
                if matches.len() >= limit {
                    truncated = true;
                    break;
                }
                let (kind, timestamp) = entry_kind_and_ts(&item);
                matches.push(SessionEntryMatch {
                    entry_id: item.id().to_owned(),
                    index: idx,
                    kind: kind.to_owned(),
                    snippet: found_snippet,
                    timestamp,
                });
            }
        }
        Ok(SessionSearchEntriesResponse { matches, truncated })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::store::NewChat;
    use serde_json::json;

    #[test]
    fn damaged_text_keeps_its_history_entry() {
        let line = b"{\"type\":\"entry\",\"entry\":{\"kind\":\"user\",\"id\":\"a\",\"text\":\"before\xffafter\"}}";
        assert!(matches!(entry(line), Ok(Some(TranscriptEntry::User { text, .. })) if text == "before\u{fffd}after"));
    }

    #[test]
    fn scan_entry_id_handles_normal_reordered_nested_and_non_entry_lines() {
        assert!(matches!(
            scan_entry_id(br#"{"type":"entry","entry":{"kind":"user","id":"u-1","text":"{\"id\":\"fake\"}"}}"#),
            LineId::Entry(ref id) if id == "u-1"
        ));
        // Reordered keys where `entry` appears before `type`, and nested objects have their own `id`.
        assert!(matches!(
            scan_entry_id(br#"{"entry":{"message":{"id":"nested"},"id":"a-2","kind":"assistant"},"type":"entry"}"#),
            LineId::Entry(ref id) if id == "a-2"
        ));
        assert!(matches!(scan_entry_id(br#"{"type":"meta","title":"hi"}"#), LineId::NotEntry));
        assert!(matches!(scan_entry_id(br#"{"type":"review","kept":["c1"]}"#), LineId::NotEntry));
        assert!(matches!(scan_entry_id(br#"{"type":"entry","entry":{"id":"cut""#), LineId::Unknown));
    }

    #[tokio::test]
    async fn byte_limited_pages_keep_large_entries_and_acknowledge_only_contiguous_tails() {
        let dir = tempfile::tempdir().unwrap();
        let store = ChatStore::load(dir.path().to_owned()).unwrap();
        let make = |id: &str, text: String| TranscriptEntry::User { id: id.into(), ts: 1., text, images: None };
        let entries = vec![make("a", "first".into()), make("b", "x".repeat(PAGE_BYTES + 1)), make("c", "last".into())];
        assert_eq!(history_start(&entries, None, None), (0, None));
        assert_eq!(history_start(&entries, Some(400), Some("a")), (2, None));
        assert_eq!(history_start(&entries, Some(1), Some("b")), (2, Some("b".into())));
        assert_eq!(history_start(&entries[..2], Some(400), None), (1, None));
        let id = store.create(NewChat { entries, ..Default::default() }).unwrap().id;
        let (tail, after) = store.read_window(&id, None, 400, Some("a".into())).await.unwrap();
        assert!(after.is_none() && tail.has_earlier && tail.earlier_count == Some(2));
        assert_eq!(tail.entries.len(), 1);
        assert_eq!(tail.entries[0].id(), "c");
        let (again, after) = store.read_window(&id, None, 1, Some("b".into())).await.unwrap();
        assert_eq!(after.as_deref(), Some("b"));
        assert_eq!(again.earlier_count, Some(2));
        assert_eq!(again.entries, tail.entries);
        let large = store.page(&id, Some("c".into()), 400).await.unwrap();
        assert!(large.has_earlier);
        assert!(matches!(&large.entries[..], [TranscriptEntry::User { text, .. }] if text.len() == PAGE_BYTES + 1));
        let first = store.page(&id, Some("b".into()), 400).await.unwrap();
        assert!(!first.has_earlier);
        assert_eq!(first.entries[0].id(), "a");
    }

    #[tokio::test]
    async fn sparse_index_supports_around_window_earlier_counts_and_entry_search() {
        let dir = tempfile::tempdir().unwrap();
        let store = ChatStore::load(dir.path().to_owned()).unwrap();
        let entries: Vec<TranscriptEntry> = (0..250)
            .map(|i| {
                if i == 120 {
                    serde_json::from_value(json!({
                        "kind": "assistant", "id": format!("e{i}"), "ts": (i + 1) as f64,
                        "message": { "content": [
                            { "type": "thinking", "thinking": "checking PanicToken reason" },
                            { "type": "text", "text": "Normal reply body" }
                        ] }
                    }))
                    .unwrap()
                } else if i == 175 {
                    serde_json::from_value(json!({
                        "kind": "toolResult", "id": format!("e{i}"), "ts": (i + 1) as f64,
                        "toolCallId": "c1", "toolName": "grep",
                        "content": [{ "type": "text", "text": "src/main.rs:9: PanicToken found here" }],
                        "isError": false
                    }))
                    .unwrap()
                } else {
                    TranscriptEntry::User {
                        id: format!("e{i}"),
                        ts: (i + 1) as f64,
                        text: if i == 5 { "First PanicToken mention".into() } else { format!("message number {i}") },
                        images: None,
                    }
                }
            })
            .collect();
        let id = store.create(NewChat { entries, ..Default::default() }).unwrap().id;

        // Tail page builds sparse checkpoints (0, 100, 200) and reports exact earlierCount = 240.
        let (tail, _) = store.read_window(&id, None, 10, None).await.unwrap();
        assert_eq!(tail.entries.len(), 10);
        assert_eq!(tail.entries[0].id(), "e240");
        assert_eq!(tail.earlier_count, Some(240));
        assert_eq!(store.page_offsets.lock().unwrap()[&id].anchors.len(), 3);

        // Jumping around entry e120 returns a centered window [e115..e125] with earlierCount = 115.
        let around = store.read_around(&id, "e120".into(), 10).await.unwrap();
        assert_eq!(around.entries.len(), 10);
        assert_eq!(around.entries.first().unwrap().id(), "e115");
        assert_eq!(around.entries.last().unwrap().id(), "e124");
        assert!(around.has_earlier);
        assert_eq!(around.earlier_count, Some(115));

        // Zero limit clamps to 1 and returns the target entry without panicking.
        let single_disk = store.read_around(&id, "e120".into(), 0).await.unwrap();
        assert_eq!(single_disk.entries.len(), 1);
        assert_eq!(single_disk.entries[0].id(), "e120");
        assert_eq!(single_disk.earlier_count, Some(120));
        let single_mem = history_around(&around.entries, "e120", 0).unwrap();
        assert_eq!(single_mem.entries.len(), 1);
        assert_eq!(single_mem.entries[0].id(), "e120");

        // Searching entries finds matches across user, assistant thinking, and toolResult with exact indices.
        let found = store.search_entries(&id, "panictoken".into(), 10).await.unwrap();
        assert!(!found.truncated);
        assert_eq!(found.matches.len(), 3);
        assert_eq!((found.matches[0].entry_id.as_str(), found.matches[0].index, found.matches[0].kind.as_str()), ("e5", 5, "user"));
        assert_eq!((found.matches[1].entry_id.as_str(), found.matches[1].index, found.matches[1].kind.as_str()), ("e120", 120, "assistant"));
        assert_eq!((found.matches[2].entry_id.as_str(), found.matches[2].index, found.matches[2].kind.as_str()), ("e175", 175, "toolResult"));

        // Truncation sets `truncated: true` when more than `limit` matches exist.
        let limited = store.search_entries(&id, "panictoken".into(), 2).await.unwrap();
        assert_eq!(limited.matches.len(), 2);
        assert!(limited.truncated);
    }

    #[tokio::test]
    #[ignore = "performance comparison on a synthetic transcript"]
    async fn history_performance() {
        use std::time::Instant;
        let dir = tempfile::tempdir().unwrap();
        let store = ChatStore::load(dir.path().to_owned()).unwrap();
        let entries = (0..10_000).map(|i| TranscriptEntry::User {
            id: i.to_string(), ts: i as f64, text: "中文历史记录 🌧 Rainy ".repeat(64), images: None,
        }).collect();
        let id = store.create(NewChat { entries, ..Default::default() }).unwrap().id;
        let mut full_times = Vec::new();
        let mut page_times = Vec::new();
        for pass in 0..6 {
            let mut full = Vec::new();
            let mut tail = Vec::new();
            for full_first in [pass % 2 == 0, pass % 2 != 0] {
                let start = Instant::now();
                if full_first {
                    full = store.read(&id).await.unwrap().entries;
                    full_times.push(start.elapsed().as_micros());
                } else {
                    tail = store.page(&id, None, 400).await.unwrap().entries;
                    page_times.push(start.elapsed().as_micros());
                }
            }
            assert_eq!(tail, full[9600..]);
        }
        println!("10k entries, last 400 identical, full_us={full_times:?}, page_us={page_times:?}");
    }

    #[tokio::test]
    async fn reverse_pages_survive_appends_missing_hints_and_large_lines() {
        let dir = tempfile::tempdir().unwrap();
        let store = ChatStore::load(dir.path().to_owned()).unwrap();
        let entries: Vec<_> = (0..6).map(|i| TranscriptEntry::User {
            id: i.to_string(), ts: i as f64, text: if i == 2 { "你好🌧".repeat(24000) } else { format!("item {i}") }, images: None,
        }).collect();
        let id = store.create(NewChat { entries: entries.clone(), title: "page".into(), ..Default::default() }).unwrap().id;
        store.append_lines(&id, "{\"type\":\"entry\"").unwrap();
        let tail = store.page(&id, None, 2).await.unwrap();
        assert_eq!(tail.entries, entries[4..]);
        assert!(tail.has_earlier);
        store.append_lines(&id, "\n").unwrap();
        store.keep(&id, &["change".into()]).await.unwrap();
        let middle = store.page(&id, Some("4".into()), 2).await.unwrap();
        assert_eq!(middle.entries, entries[2..4]);
        store.page_offsets.lock().unwrap().clear();
        let first = store.page(&id, Some("2".into()), 2).await.unwrap();
        assert_eq!(first.entries, entries[..2]);
        assert!(!first.has_earlier);
        assert!(store.page(&id, Some("gone".into()), 4).await.is_err());
        let review = store.read_review(&id).await.unwrap();
        assert!(review.entries.is_empty());
        assert_eq!(review.kept, ["change"]);
    }

    #[tokio::test]
    async fn trailing_unterminated_line_and_damaged_entry_do_not_corrupt_index_or_duplicate_anchor() {
        let dir = tempfile::tempdir().unwrap();
        let store = ChatStore::load(dir.path().to_owned()).unwrap();
        let make = |id: &str, text: &str| TranscriptEntry::User { id: id.into(), ts: 1., text: text.into(), images: None };
        let id = store.create(NewChat { entries: vec![make("e0", "alpha")], ..Default::default() }).unwrap().id;
        // Append a valid entry WITHOUT trailing `\n` and read twice: count must stay 2 and locate_entry must find it.
        store.append_lines(&id, r#"{"entry":{"id":"e1","kind":"user","text":"beta","ts":2},"type":"entry"}"#).unwrap();
        for _ in 0..3 {
            let (tail, _) = store.read_window(&id, None, 10, None).await.unwrap();
            assert_eq!(tail.entries.len(), 2);
            assert_eq!(tail.earlier_count, Some(0));
            let (before, _) = store.read_window(&id, Some("e1".into()), 10, None).await.unwrap();
            assert_eq!(before.entries.len(), 1);
            assert_eq!(before.entries[0].id(), "e0");
            assert_eq!(before.earlier_count, Some(0));
        }
        // Finish the line, then insert a schema-damaged entry line that still carries `"id"`, followed by valid e2 & e3.
        store.append_lines(&id, "\n").unwrap();
        store
            .append_lines(&id, "{\"type\":\"entry\",\"entry\":{\"id\":\"bad\",\"kind\":\"user\",\"text\":{\"broken\":1}}}\n")
            .unwrap();
        store.append(&id, &[make("e2", "needle-two"), make("e3", "gamma")]).await.unwrap();

        // Paging before `e2` must skip the damaged entry and NEVER duplicate `e2` itself.
        let (page, _) = store.read_window(&id, Some("e2".into()), 2, None).await.unwrap();
        let ids: Vec<&str> = page.entries.iter().map(TranscriptEntry::id).collect();
        assert!(!ids.contains(&"e2"), "before anchor must never be duplicated: {ids:?}");
        assert_eq!(ids, vec!["e1"]);

        // Search entry index stays aligned with SparseIndex regardless of ASCII prefilter.
        let found = store.search_entries(&id, "needle-two".into(), 10).await.unwrap();
        assert_eq!(found.matches.len(), 1);
        assert_eq!((found.matches[0].entry_id.as_str(), found.matches[0].index), ("e2", 3));
        // Non-ASCII query bypasses raw ASCII prefilter and must yield the exact same index.
        let around = store.read_around(&id, "e2".into(), 2).await.unwrap();
        assert!(around.entries.iter().any(|e| e.id() == "e2"));
        assert!(around.earlier_count.is_some());
    }
}
