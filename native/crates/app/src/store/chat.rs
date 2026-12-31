//! One chat as the interface sees it, kept current from Host events (`src/renderer/chat/chat-store.ts`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::sync::LazyLock;

use rainy_protocol::{
    AssistantBlock, AssistantMessage, SessionEntryEvent, SessionSnapshot, SessionStateEvent, SessionToolEvent, StreamBuffer, StreamUpdate, TranscriptEntry,
};
use regex::Regex;
use serde_json::Value;

/// Entries loaded when a chat opens; older ones load on demand.
pub const INITIAL_ENTRIES: usize = 400;
/// Entries requested when jumping around an older search match or outline anchor.
pub const AROUND_ENTRIES: usize = 200;
/// Soft in-memory ceilings for the active chat's loaded transcript window before older head turns are trimmed
/// back to the Host (re-enabling `Load earlier`).
pub const SELECTED_CHAT_MAX_BYTES: usize = 24 << 20;
pub const SELECTED_CHAT_MAX_ENTRIES: usize = 2400;

/// Live output of a running tool.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunningTool {
    pub tool_name: String,
    pub args: Option<Value>,
    pub partial: Option<String>,
    /// What it reports besides its output: a sub-agent's steps.
    pub details: Option<Value>,
}

/// Index range of one turn inside `SessionSnapshot::entries`, maintained incrementally on append.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnRange {
    pub user: Option<usize>,
    pub items: Range<usize>,
}

/// One chat.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatView {
    pub snapshot: SessionSnapshot,
    pub tools: BTreeMap<String, RunningTool>,
    /// Entries before the loaded window exist on the Host.
    pub truncated: bool,
    /// Exact number of entries strictly before the loaded window, when reported by the Host.
    pub earlier_count: Option<usize>,
    /// True when viewing a historical `around` window that is detached from the live tail.
    pub detached_tail: bool,
    /// Approximate in-memory size of the loaded transcript.
    pub entry_bytes: usize,
    /// Bumped on every change, so views can tell whether to rebuild.
    pub revision: u64,
    /// Owns the snapshot's streaming message and its per-block UTF-16 offsets.
    stream: Option<StreamBuffer>,
    /// Earliest revision differing only by appends to the final stream block.
    tail_since: Option<u64>,
    /// The streaming thinking block (`timestamp:index`) and when it began, for its timer.
    pub thinking_since: Option<(String, std::time::Instant)>,
    /// When the chat last changed: while it runs with nothing streaming, how long it has waited for the agent.
    pub changed_at: std::time::Instant,
    /// O(1) entry-id -> index map for incremental deduplication and direct preview lookup.
    entry_index: HashMap<String, usize>,
    /// Tool call ids undone by `context` entries, maintained incrementally to avoid O(N) scans during streaming.
    reverted_ids: HashSet<String>,
    /// Incrementally maintained turn boundaries over `snapshot.entries`.
    turn_ranges: Vec<TurnRange>,
    /// Entry id of the newest compaction checkpoint in the loaded window ("active context starts here").
    latest_compaction_id: Option<String>,
}

impl ChatView {
    pub fn new(mut snapshot: SessionSnapshot, whole: bool) -> Self {
        if let Some(link) = &snapshot.summary.swarm {
            let coordinator = link.coordinator == snapshot.summary.id;
            for entry in &mut snapshot.entries {
                restore_board_context(entry, coordinator);
            }
        }
        let tools = snapshot.running_tools.iter().map(|id| (id.clone(), RunningTool::default())).collect();
        let truncated = snapshot.has_earlier.unwrap_or(!whole && snapshot.entries.len() >= INITIAL_ENTRIES);
        let earlier_count = if truncated { snapshot.earlier_count.filter(|&n| n > 0) } else { Some(0) };
        let entry_bytes = snapshot.entries.iter().map(TranscriptEntry::estimated_bytes).sum();
        let mut entry_index = HashMap::with_capacity(snapshot.entries.len());
        let mut reverted_ids = HashSet::new();
        let mut turn_ranges: Vec<TurnRange> = Vec::new();
        let mut latest_compaction_id = None;
        for (idx, entry) in snapshot.entries.iter().enumerate() {
            entry_index.insert(entry.id().to_owned(), idx);
            if let TranscriptEntry::Context { reverted: Some(ids), .. } = entry {
                reverted_ids.extend(ids.iter().cloned());
            }
            if let TranscriptEntry::Compaction { id, .. } = entry {
                latest_compaction_id = Some(id.clone());
            }
            push_turn_range(&mut turn_ranges, &snapshot.entries, idx);
        }
        let stream = snapshot.streaming.take().map(StreamBuffer::new);
        Self {
            snapshot,
            tools,
            truncated,
            earlier_count,
            detached_tail: false,
            entry_bytes,
            revision: 0,
            stream,
            tail_since: None,
            thinking_since: None,
            changed_at: std::time::Instant::now(),
            entry_index,
            reverted_ids,
            turn_ranges,
            latest_compaction_id,
        }
    }

    pub fn streaming(&self) -> Option<&AssistantMessage> {
        self.stream.as_ref().map(StreamBuffer::message)
    }

    pub fn only_tail_grew_since(&self, revision: u64) -> bool {
        self.tail_since.is_some_and(|first| first <= revision && revision < self.revision)
    }

    pub fn has_entry(&self, id: &str) -> bool {
        self.entry_index.contains_key(id)
    }

    pub fn entry(&self, id: &str) -> Option<&TranscriptEntry> {
        self.entry_index.get(id).and_then(|&idx| self.snapshot.entries.get(idx))
    }

    pub fn latest_compaction_id(&self) -> Option<&str> {
        self.latest_compaction_id.as_deref()
    }

    /// Earlier pages never replace the live tail, running tools, approval state or streaming offsets.
    /// Returns the number of newly prepended entries.
    pub fn prepend(&mut self, mut page: rainy_protocol::HistoryPage) -> usize {
        let mut seen = HashSet::with_capacity(page.entries.len());
        page.entries.retain(|entry| !self.entry_index.contains_key(entry.id()) && seen.insert(entry.id().to_owned()));
        let added = page.entries.len();
        self.truncated = page.has_earlier && added > 0;
        self.snapshot.has_earlier = Some(self.truncated);
        self.earlier_count = if !self.truncated {
            Some(0)
        } else if let Some(count) = page.earlier_count {
            (count > 0).then_some(count)
        } else {
            self.earlier_count.map(|prev| prev.saturating_sub(added)).filter(|&n| n > 0)
        };
        self.snapshot.earlier_count = self.earlier_count;
        if added == 0 {
            self.tail_since = None;
            self.revision += 1;
            return 0;
        }
        for entry in &mut page.entries {
            if let Some(link) = &self.snapshot.summary.swarm {
                restore_board_context(entry, link.coordinator == self.snapshot.summary.id);
            }
            if let TranscriptEntry::Context { reverted: Some(ids), .. } = entry {
                self.reverted_ids.extend(ids.iter().cloned());
            }
            self.entry_bytes += entry.estimated_bytes();
        }
        if self.latest_compaction_id.is_none() {
            self.latest_compaction_id = page.entries.iter().rev().find_map(|entry| match entry {
                TranscriptEntry::Compaction { id, .. } => Some(id.clone()),
                _ => None,
            });
        }
        page.entries.append(&mut self.snapshot.entries);
        self.snapshot.entries = page.entries;
        self.rebuild_indices();
        self.tail_since = None;
        self.revision += 1;
        added
    }

    /// Replace (or stitch when overlapping the live tail) the loaded transcript window with an `around` history slice.
    /// When the slice does not reach the current live tail, marks `detached_tail = true` so live appends never create a gap.
    pub fn apply_around(&mut self, mut page: rainy_protocol::HistoryPage) {
        if let Some(link) = &self.snapshot.summary.swarm {
            let coordinator = link.coordinator == self.snapshot.summary.id;
            for entry in &mut page.entries {
                restore_board_context(entry, coordinator);
            }
        }
        let stitched = if !self.detached_tail {
            page.entries
                .iter()
                .enumerate()
                .rev()
                .find_map(|(page_idx, entry)| {
                    self.entry_index.get(entry.id()).copied().map(|cur_idx| (page_idx, cur_idx))
                })
                .filter(|&(page_idx, cur_idx)| {
                    let tail_after = self.snapshot.entries.len().saturating_sub(cur_idx + 1);
                    page_idx + 1 + tail_after <= SELECTED_CHAT_MAX_ENTRIES
                })
        } else {
            None
        };
        if let Some((page_idx, cur_idx)) = stitched {
            page.entries.truncate(page_idx + 1);
            let mut tail = self.snapshot.entries.split_off(cur_idx + 1);
            page.entries.append(&mut tail);
            self.snapshot.entries = page.entries;
            self.detached_tail = false;
        } else {
            self.snapshot.entries = page.entries;
            self.detached_tail = true;
            self.stream = None;
        }
        self.truncated = page.has_earlier;
        self.snapshot.has_earlier = Some(self.truncated);
        self.earlier_count = if self.truncated { page.earlier_count.filter(|&n| n > 0) } else { Some(0) };
        self.snapshot.earlier_count = self.earlier_count;
        self.rebuild_all_metadata();
        self.tail_since = None;
        self.revision += 1;
    }

    /// Drop oldest whole turns from the head of the loaded window when `entry_bytes` or entry count exceeds the
    /// active-chat ceiling, keeping at least `keep_min_entries` and the final two turns intact. Re-enables
    /// `truncated` so the user can reload trimmed pages on demand if they scroll back up.
    /// Returns the number of entries removed from the front.
    pub fn trim_head_to_budget(&mut self, max_bytes: usize, max_entries: usize, keep_min_entries: usize) -> usize {
        if self.detached_tail {
            return 0;
        }
        let total_entries = self.snapshot.entries.len();
        if (self.entry_bytes <= max_bytes && total_entries <= max_entries) || total_entries <= keep_min_entries || self.turn_ranges.len() <= 2 {
            return 0;
        }
        // Apply 25% hysteresis so trimming happens in chunks rather than on every single entry.
        let target_bytes = max_bytes.saturating_mul(3) / 4;
        let target_entries = max_entries.saturating_mul(3) / 4;
        let mut remaining_bytes = self.entry_bytes;
        let mut cut_entry_idx = 0usize;
        // Never trim into the last two turns so live/recent context remains whole.
        let max_cut_turns = self.turn_ranges.len().saturating_sub(2);
        for turn in self.turn_ranges.iter().take(max_cut_turns) {
            let start = turn.user.unwrap_or(turn.items.start);
            let end = turn.items.end;
            let next_remaining_entries = total_entries.saturating_sub(end);
            if next_remaining_entries < keep_min_entries {
                break;
            }
            let turn_bytes: usize = self.snapshot.entries[start..end].iter().map(TranscriptEntry::estimated_bytes).sum();
            remaining_bytes = remaining_bytes.saturating_sub(turn_bytes);
            cut_entry_idx = end;
            if remaining_bytes <= target_bytes && next_remaining_entries <= target_entries {
                break;
            }
        }
        if cut_entry_idx == 0 {
            return 0;
        }
        self.snapshot.entries.drain(0..cut_entry_idx);
        self.truncated = true;
        self.snapshot.has_earlier = Some(true);
        self.earlier_count = self.earlier_count.map(|prev| prev.saturating_add(cut_entry_idx));
        self.snapshot.earlier_count = self.earlier_count;
        self.rebuild_all_metadata();
        self.tail_since = None;
        self.revision += 1;
        cut_entry_idx
    }

    fn rebuild_indices(&mut self) {
        self.entry_index.clear();
        self.entry_index.reserve(self.snapshot.entries.len());
        self.turn_ranges.clear();
        for (idx, entry) in self.snapshot.entries.iter().enumerate() {
            self.entry_index.insert(entry.id().to_owned(), idx);
            push_turn_range(&mut self.turn_ranges, &self.snapshot.entries, idx);
        }
    }

    fn rebuild_all_metadata(&mut self) {
        self.entry_index.clear();
        self.entry_index.reserve(self.snapshot.entries.len());
        self.reverted_ids.clear();
        self.turn_ranges.clear();
        self.entry_bytes = 0;
        self.latest_compaction_id = None;
        for (idx, entry) in self.snapshot.entries.iter().enumerate() {
            self.entry_bytes += entry.estimated_bytes();
            self.entry_index.insert(entry.id().to_owned(), idx);
            if let TranscriptEntry::Context { reverted: Some(ids), .. } = entry {
                self.reverted_ids.extend(ids.iter().cloned());
            }
            if let TranscriptEntry::Compaction { id, .. } = entry {
                self.latest_compaction_id = Some(id.clone());
            }
            push_turn_range(&mut self.turn_ranges, &self.snapshot.entries, idx);
        }
    }

    pub fn reverted_ids(&self) -> &HashSet<String> {
        &self.reverted_ids
    }

    pub fn turn_ranges(&self) -> &[TurnRange] {
        &self.turn_ranges
    }

    pub fn busy(&self) -> bool {
        matches!(self.snapshot.summary.status.as_str(), "running" | "compacting")
    }

    fn touched(&mut self) -> bool {
        self.tail_since = None;
        self.revision += 1;
        self.changed_at = std::time::Instant::now();
        self.follow_thinking();
        true
    }

    /// Note when the streaming reply's last block began thinking.
    fn follow_thinking(&mut self) {
        let live = self.streaming().and_then(|message| {
            let index = message.content.len().checked_sub(1)?;
            matches!(message.content[index], rainy_protocol::AssistantBlock::Thinking { .. }).then(|| format!("{}:{index}", message.timestamp))
        });
        match live {
            None => self.thinking_since = None,
            Some(key) if self.thinking_since.as_ref().is_none_or(|(known, _)| *known != key) => {
                self.thinking_since = Some((key, std::time::Instant::now()));
            }
            Some(_) => {}
        }
    }

    /// `session.entry`; returns whether anything changed.
    pub fn apply_entry(&mut self, event: SessionEntryEvent) -> bool {
        if self.detached_tail {
            // Never append live tail entries onto a detached historical slice; "Back to latest" reloads the tail.
            if matches!(event.entry, TranscriptEntry::Assistant { .. }) && self.stream.take().is_some() {
                return self.touched();
            }
            return false;
        }
        let id = event.entry.id().to_owned();
        if self.entry_index.contains_key(&id) {
            // Even if this assistant entry was already in the snapshot, receiving it again still settles any stale stream.
            if matches!(event.entry, TranscriptEntry::Assistant { .. }) && self.stream.take().is_some() {
                return self.touched();
            }
            return false;
        }
        // A finished reply leaves the stream when its entry arrives, so the transcript never drops it in between.
        if matches!(event.entry, TranscriptEntry::Assistant { .. }) {
            self.stream = None;
        }
        if let TranscriptEntry::Context { reverted: Some(ids), .. } = &event.entry {
            self.reverted_ids.extend(ids.iter().cloned());
        }
        if let TranscriptEntry::Compaction { id: compaction_id, .. } = &event.entry {
            self.latest_compaction_id = Some(compaction_id.clone());
        }
        let idx = self.snapshot.entries.len();
        self.entry_index.insert(id, idx);
        self.entry_bytes += event.entry.estimated_bytes();
        self.snapshot.entries.push(event.entry);
        push_turn_range(&mut self.turn_ranges, &self.snapshot.entries, idx);
        self.touched()
    }

    /// `session.stream`.
    pub fn apply_stream(&mut self, update: StreamUpdate) -> bool {
        if self.detached_tail {
            return false;
        }
        match update {
            StreamUpdate::Whole(None) => false,
            StreamUpdate::Whole(Some(message)) => {
                // Periodic Host whole-message snapshots that strictly append to the final text/thinking block
                // preserve `tail_since`, keeping `update_stream_tail` on its O(1) incremental path.
                let tail_only = self.stream.as_ref().is_some_and(|prev| whole_extends_tail(prev.message(), &message));
                let since = self.tail_since.unwrap_or(self.revision);
                self.stream = Some(StreamBuffer::new(*message));
                self.touched();
                if tail_only {
                    self.tail_since = Some(since);
                }
                true
            }
            // A patch that does not fit (the chat was loaded between two updates) waits for the next whole message.
            StreamUpdate::Patch(patch) => {
                let Some(buffer) = self.stream.as_mut() else { return false };
                let tail = patch.blocks.is_empty() && matches!(&patch.append[..], [append] if Some(append.index) == buffer.message().content.len().checked_sub(1));
                if !buffer.apply_patch_owned(patch) {
                    return false;
                }
                let since = self.tail_since.unwrap_or(self.revision);
                self.touched();
                self.tail_since = tail.then_some(since);
                true
            }
        }
    }

    /// `session.tool`.
    pub fn apply_tool(&mut self, event: SessionToolEvent) -> bool {
        if event.phase == "end" {
            self.tools.remove(&event.tool_call_id);
        } else {
            let tool = self.tools.entry(event.tool_call_id).or_default();
            tool.tool_name = event.tool_name;
            if event.args.is_some() {
                tool.args = event.args;
            }
            if event.partial.is_some() {
                tool.partial = event.partial;
            }
            if event.details.is_some() {
                tool.details = event.details;
            }
        }
        self.touched()
    }

    /// `session.state`.
    pub fn apply_state(&mut self, event: SessionStateEvent) -> bool {
        let snapshot = &mut self.snapshot;
        snapshot.queue = event.queue;
        snapshot.model = event.model;
        snapshot.context = event.context;
        snapshot.error = event.error;
        snapshot.permission = event.permission;
        snapshot.background = event.background;
        snapshot.retry = event.retry;
        snapshot.summary.awaiting_approval = (!event.approvals.is_empty()).then_some(true);
        snapshot.approvals = event.approvals;
        if event.status == "idle" || event.status == "error" {
            self.tools.clear();
            self.stream = None;
        }
        snapshot.summary.status = event.status;
        self.touched()
    }
}

/// Whether `next` matches `prev` everywhere except for an append onto the already-visible final text/thinking block.
fn whole_extends_tail(prev: &AssistantMessage, next: &AssistantMessage) -> bool {
    if prev.timestamp.to_bits() != next.timestamp.to_bits()
        || prev.stop_reason != next.stop_reason
        || prev.error_message != next.error_message
        || prev.content.is_empty()
        || prev.content.len() != next.content.len()
    {
        return false;
    }
    let last = prev.content.len() - 1;
    if prev.content[..last] != next.content[..last] {
        return false;
    }
    match (&prev.content[last], &next.content[last]) {
        (AssistantBlock::Text { text: a, .. }, AssistantBlock::Text { text: b, .. }) => {
            !a.trim().is_empty() && b.starts_with(a.as_str())
        }
        (AssistantBlock::Thinking { thinking: a, redacted: ra, .. }, AssistantBlock::Thinking { thinking: b, redacted: rb, .. }) => {
            ra.unwrap_or(false) == rb.unwrap_or(false) && (!a.trim().is_empty() || ra.unwrap_or(false)) && b.starts_with(a.as_str())
        }
        _ => false,
    }
}

/// The board sends a digest with a roster to the coordinator and one post to a worker. Only the
/// author and message body belong in the expanded row. The roster is available in the swarm pane.
pub fn board_posts(text: &str) -> Vec<(&str, &str)> {
    static HEADER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:\A|\n\n)(@[a-z0-9][a-z0-9-]{0,23}) → @[a-z0-9-]+(?: @[a-z0-9-]+)*(?: \(turn report\))?:\n").unwrap()
    });
    if let Some((sender, body)) = text.strip_prefix("[Swarm board · from ").and_then(|rest| rest.split_once("]\n")) {
        if let Some(name) = sender.strip_prefix('@')
            && (1..=24).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !body.trim().is_empty()
        {
            return vec![(sender, body)];
        }
        return Vec::new();
    }
    let Some((digest, _)) = text.strip_prefix("[Swarm board]\n").and_then(|rest| rest.rsplit_once("\n\nMembers:\n")) else { return Vec::new() };
    let mut headers = HEADER.captures_iter(digest).peekable();
    let mut posts = Vec::new();
    while let Some(header) = headers.next() {
        let (Some(line), Some(sender)) = (header.get(0), header.get(1)) else { continue };
        if posts.is_empty() && line.start() != 0 {
            return Vec::new();
        }
        let end = headers.peek().and_then(|next| next.get(0)).map_or(digest.len(), |next| next.start());
        posts.push((sender.as_str(), &digest[line.end()..end]));
    }
    posts
}

/// Older Hosts saved deliveries as user entries. Only recognize complete envelopes for the receiving role
/// in a loaded swarm. Live user input stays literal, and the chat file is untouched.
fn restore_board_context(entry: &mut TranscriptEntry, coordinator: bool) {
    let TranscriptEntry::User { id, ts, text, images: None } = entry else { return };
    if coordinator == text.starts_with("[Swarm board]\n") && !board_posts(text).is_empty() {
        *entry = TranscriptEntry::Context { id: std::mem::take(id), ts: *ts, label: "swarm".into(), text: std::mem::take(text), reverted: None };
    }
}

fn push_turn_range(turns: &mut Vec<TurnRange>, entries: &[TranscriptEntry], idx: usize) {
    let entry = &entries[idx];
    if matches!(entry, TranscriptEntry::User { .. }) {
        turns.push(TurnRange { user: Some(idx), items: (idx + 1)..(idx + 1) });
    } else if matches!(entry, TranscriptEntry::Context { label, .. } if label == "swarm")
        && idx > 0 && matches!(entries[idx - 1], TranscriptEntry::Turn { .. })
    {
        // An idle coordinator woke up. Keep the preceding answer, usage and fork point on its own row.
        turns.push(TurnRange { user: None, items: idx..(idx + 1) });
    } else if let Some(last) = turns.last_mut() {
        last.items.end = idx + 1;
    } else {
        turns.push(TurnRange { user: None, items: idx..(idx + 1) });
    }
}

/// A turn: a user message and everything after it until the next one.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq)]
pub struct Turn<'a> {
    pub user: Option<&'a TranscriptEntry>,
    pub items: Vec<&'a TranscriptEntry>,
}

/// Entries grouped into the same turns as the incremental view.
#[cfg(test)]
pub fn group_turns(entries: &[TranscriptEntry]) -> Vec<Turn<'_>> {
    let mut turns = Vec::new();
    for idx in 0..entries.len() {
        push_turn_range(&mut turns, entries, idx);
    }
    turns.into_iter().map(|range| Turn { user: range.user.map(|idx| &entries[idx]), items: entries[range.items].iter().collect() }).collect()
}

/// The visible text of an assistant message.
pub fn assistant_text(message: &AssistantMessage) -> String {
    message.content.iter().filter_map(|block| match block {
        rainy_protocol::AssistantBlock::Text { text, .. } => Some(text.as_str()),
        _ => None,
    }).collect::<Vec<_>>().join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use rainy_protocol::parse_stream_event;
    use serde_json::json;

    fn snapshot() -> SessionSnapshot {
        serde_json::from_value(json!({
            "summary": {"id": "s", "workspaceId": null, "cwd": "C:\\p", "title": "t", "createdAt": 1, "updatedAt": 2,
                        "archived": false, "pinned": false, "status": "running"},
            "entries": [{"id": "u1", "kind": "user", "ts": 1, "text": "你好"}],
            "model": {"provider": "deepseek", "model": "deepseek-chat"}, "queue": [], "context": null,
            "streaming": null, "runningTools": ["c0"], "permission": "ask", "approvals": [], "background": []
        }))
        .unwrap()
    }

    fn assistant(id: &str, text: &str) -> TranscriptEntry {
        serde_json::from_value(json!({"id": id, "kind": "assistant", "ts": 2, "message": {
            "role": "assistant", "content": [{"type": "text", "text": text}], "api": "x", "provider": "p", "model": "m",
            "stopReason": "stop", "timestamp": 2,
            "usage": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
                      "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}}}}))
        .unwrap()
    }

    #[test]
    fn streams_then_settles_into_an_entry() {
        let mut chat = ChatView::new(snapshot(), false);
        assert!(chat.tools.contains_key("c0"));
        let (_, whole) = parse_stream_event(&json!({"sessionId": "s", "message": {
            "role": "assistant", "content": [{"type": "text", "text": "你"}], "api": "x", "provider": "p", "model": "m",
            "stopReason": "pending", "timestamp": 2,
            "usage": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
                      "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}}}}))
        .unwrap();
        assert!(chat.apply_stream(whole));
        let (_, patch) = parse_stream_event(&json!({"sessionId": "s", "patch": {"append": [{"index": 0, "at": 1, "text": "好"}]}})).unwrap();
        assert!(chat.apply_stream(patch));
        assert_eq!(assistant_text(chat.streaming().unwrap()), "你好");
        // A patch that does not fit is ignored.
        let (_, stale) = parse_stream_event(&json!({"sessionId": "s", "patch": {"append": [{"index": 0, "at": 1, "text": "x"}]}})).unwrap();
        assert!(!chat.apply_stream(stale));
        assert!(chat.apply_entry(SessionEntryEvent { session_id: "s".into(), entry: assistant("a1", "你好") }));
        assert!(chat.streaming().is_none());
        assert!(!chat.apply_entry(SessionEntryEvent { session_id: "s".into(), entry: assistant("a1", "你好") }));
        assert_eq!(chat.snapshot.entries.len(), 2);
    }

    #[test]
    fn idle_clears_tools_and_stream() {
        let mut chat = ChatView::new(snapshot(), false);
        let state: SessionStateEvent = serde_json::from_value(json!({"sessionId": "s", "status": "idle", "queue": [],
            "model": null, "context": null, "permission": "auto", "approvals": [], "background": []})).unwrap();
        chat.apply_state(state);
        assert!(chat.tools.is_empty());
        assert_eq!(chat.snapshot.permission, "auto");
        assert!(!chat.busy());
    }

    #[test]
    fn loading_history_keeps_live_events_and_joins_a_split_turn() {
        let mut tail = snapshot();
        let head = tail.entries.pop().unwrap();
        tail.entries.push(assistant("reply", "ok"));
        tail.has_earlier = Some(true);
        let mut view = ChatView::new(tail, false);
        assert!(view.truncated);
        let turn: TranscriptEntry = serde_json::from_value(json!({"id":"t", "kind":"turn"})).unwrap();
        view.apply_entry(SessionEntryEvent { session_id: "s".into(), entry: turn });
        let bytes = view.entry_bytes + head.estimated_bytes();
        view.prepend(rainy_protocol::HistoryPage { entries: vec![head], has_earlier: false, earlier_count: Some(0) });
        assert_eq!(view.entry_bytes, bytes);
        assert_eq!(view.earlier_count, Some(0));
        assert_eq!(view.turn_ranges(), &[TurnRange { user: Some(0), items: 1..3 }]);
        assert!(view.has_entry("t") && view.has_entry("u1"));
        assert!(!view.truncated && view.busy());
    }

    #[test]
    fn a_full_window_has_older_entries() {
        let mut long = snapshot();
        long.entries = (0..INITIAL_ENTRIES).map(|index| assistant(&format!("a{index}"), "答")).collect();
        assert!(ChatView::new(long.clone(), false).truncated);
        assert!(!ChatView::new(long, true).truncated);
        assert!(!ChatView::new(snapshot(), false).truncated);
    }

    #[test]
    fn board_digest_shows_each_author_without_repeating_the_roster() {
        let text = "[Swarm board]\n@a → @coordinator @b:\npart one\n\nMembers:\ninside the post\n\n@b → @coordinator (turn report):\npart two\n\nMembers:\n@b — idle";
        assert_eq!(board_posts(text), [("@a", "part one\n\nMembers:\ninside the post"), ("@b", "part two")]);
        assert_eq!(board_posts("[Swarm board · from @coordinator]\nwork"), [("@coordinator", "work")]);
        assert!(board_posts("[Swarm board]\nwhy is this here?").is_empty());
    }

    #[test]
    fn only_restore_legacy_deliveries_for_the_matching_swarm_role() {
        let mut snapshot = snapshot();
        let post = "[Swarm board · from @coordinator]\ncheck";
        snapshot.entries = serde_json::from_value(json!([
            {"id": "a", "kind": "user", "text": post},
            {"id": "b", "kind": "user", "text": "[Swarm board]\nwhy is this here?"},
            {"id": "c", "kind": "user", "text": "[Swarm board · from @coordinator]"}
        ])).unwrap();
        assert_eq!(ChatView::new(snapshot.clone(), true).turn_ranges().len(), 3);
        snapshot.summary.swarm = Some(rainy_protocol::SwarmLink { coordinator: "lead".into(), name: "parser".into() });
        let mut view = ChatView::new(snapshot, true);
        assert!(matches!(&view.snapshot.entries[0], TranscriptEntry::Context { label, .. } if label == "swarm"));
        assert!(view.snapshot.entries[1..].iter().all(|entry| matches!(entry, TranscriptEntry::User { .. })));
        let typed = serde_json::from_value(json!({"id": "d", "kind": "user", "text": post})).unwrap();
        view.apply_entry(SessionEntryEvent { session_id: "s".into(), entry: typed });
        assert_eq!(view.turn_ranges().last().unwrap().user, Some(3));
    }

    #[test]
    fn groups_turns() {
        let entries = vec![assistant("a0", "前言"), snapshot().entries[0].clone(), assistant("a1", "答")];
        let turns = group_turns(&entries);
        assert_eq!(turns.len(), 2);
        assert!(turns[0].user.is_none());
        assert_eq!(turns[1].items.len(), 1);
    }

    #[test]
    fn maintains_incremental_turn_ranges_and_reverted_ids() {
        let mut chat = ChatView::new(snapshot(), false);
        assert_eq!(chat.turn_ranges().len(), 1);
        assert_eq!(chat.turn_ranges()[0].user, Some(0));
        assert!(chat.turn_ranges()[0].items.is_empty());
        assert!(chat.apply_entry(SessionEntryEvent { session_id: "s".into(), entry: assistant("a1", "第一轮答复") }));
        assert_eq!(chat.turn_ranges().len(), 1);
        assert_eq!(chat.turn_ranges()[0].items, 1..2);
        let ctx_entry: TranscriptEntry = serde_json::from_value(json!({
            "id": "x1", "kind": "context", "ts": 3, "label": "notice", "text": "undone", "reverted": ["c0"]
        }))
        .unwrap();
        assert!(chat.apply_entry(SessionEntryEvent { session_id: "s".into(), entry: ctx_entry }));
        assert!(chat.reverted_ids().contains("c0"));
        let user2: TranscriptEntry = serde_json::from_value(json!({
            "id": "u2", "kind": "user", "ts": 4, "text": "第二问"
        }))
        .unwrap();
        assert!(chat.apply_entry(SessionEntryEvent { session_id: "s".into(), entry: user2 }));
        assert_eq!(chat.turn_ranges().len(), 2);
        assert_eq!(chat.turn_ranges()[1].user, Some(3));
        assert_eq!(chat.turn_ranges()[1].items, 4..4);
    }

    #[test]
    fn tail_extending_whole_stream_snapshot_preserves_tail_since() {
        let make_msg = |blocks: Value| -> Box<AssistantMessage> {
            Box::new(serde_json::from_value(json!({
                "role": "assistant", "content": blocks, "api": "x", "provider": "p", "model": "m",
                "stopReason": "pending", "timestamp": 2,
                "usage": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
                          "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}}
            })).unwrap())
        };
        let mut chat = ChatView::new(snapshot(), false);
        assert!(chat.apply_stream(StreamUpdate::Whole(Some(make_msg(json!([
            {"type": "thinking", "thinking": "plan"},
            {"type": "text", "text": "hello"}
        ]))))));
        let baseline = chat.revision;
        assert!(chat.apply_stream(StreamUpdate::Patch(rainy_protocol::StreamPatch {
            append: vec![rainy_protocol::PatchAppend { index: 1, at: 5, text: " world".into() }],
            blocks: Vec::new(),
        })));
        assert!(chat.only_tail_grew_since(baseline));

        // Periodic whole snapshot extending only the final text block preserves `tail_since`.
        assert!(chat.apply_stream(StreamUpdate::Whole(Some(make_msg(json!([
            {"type": "thinking", "thinking": "plan"},
            {"type": "text", "text": "hello world!"}
        ]))))));
        assert!(chat.only_tail_grew_since(baseline));

        // A whole snapshot that changes a preceding block resets `tail_since`.
        assert!(chat.apply_stream(StreamUpdate::Whole(Some(make_msg(json!([
            {"type": "thinking", "thinking": "plan updated"},
            {"type": "text", "text": "hello world!"}
        ]))))));
        assert!(!chat.only_tail_grew_since(baseline));

        // Whitespace-only initial text transitioning to visible text must rebuild to create the block.
        let mut fresh = ChatView::new(snapshot(), false);
        assert!(fresh.apply_stream(StreamUpdate::Whole(Some(make_msg(json!([{"type": "text", "text": "   "}]))))));
        let rev = fresh.revision;
        assert!(fresh.apply_stream(StreamUpdate::Whole(Some(make_msg(json!([{"type": "text", "text": "   hi"}]))))));
        assert!(!fresh.only_tail_grew_since(rev));
    }

    #[test]
    fn trim_head_to_budget_cuts_on_turn_boundaries_and_enables_load_older() {
        let mut snap = snapshot();
        snap.entries.clear();
        snap.has_earlier = Some(false);
        let big = "x".repeat(4096);
        for i in 0..10 {
            snap.entries.push(serde_json::from_value(json!({"id": format!("u{i}"), "kind": "user", "ts": i, "text": format!("q{i}")})).unwrap());
            snap.entries.push(assistant(&format!("a{i}"), &big));
        }
        let mut view = ChatView::new(snap, false);
        assert!(!view.truncated);
        let original_len = view.snapshot.entries.len();
        // Trim down under a 20 KiB cap while keeping at least 6 entries (3 turns).
        let removed = view.trim_head_to_budget(20_000, 100, 6);
        assert!(removed > 0 && removed.is_multiple_of(2), "must cut cleanly at user turn boundaries, removed={removed}");
        assert!(view.truncated);
        assert_eq!(view.snapshot.has_earlier, Some(true));
        assert_eq!(view.earlier_count, Some(removed));
        assert_eq!(view.snapshot.earlier_count, Some(removed));
        assert_eq!(view.snapshot.entries.len(), original_len - removed);
        assert!(view.snapshot.entries.len() >= 6);
        assert!(matches!(view.snapshot.entries.first(), Some(TranscriptEntry::User { .. })));
        // Entry index and turn ranges stay consistent after head trim.
        assert!(!view.has_entry("u0"));
        assert!(view.has_entry("u9"));
        assert!(view.entry("a9").is_some());
        assert_eq!(view.turn_ranges().first().and_then(|t| t.user), Some(0));
    }

    #[test]
    fn apply_around_stitches_overlapping_tail_and_detaches_distant_history() {
        let mut snap = snapshot();
        snap.entries = (5..10)
            .map(|i| serde_json::from_value(json!({"id": format!("u{i}"), "kind": "user", "ts": i, "text": format!("msg {i}")})).unwrap())
            .collect();
        snap.has_earlier = Some(true);
        snap.earlier_count = Some(5);
        let mut view = ChatView::new(snap, false);
        assert!(!view.detached_tail);
        assert_eq!(view.earlier_count, Some(5));

        // Overlapping around window stitches onto the live tail without detaching.
        let overlap_entries: Vec<TranscriptEntry> = (3..7)
            .map(|i| serde_json::from_value(json!({"id": format!("u{i}"), "kind": "user", "ts": i, "text": format!("msg {i}")})).unwrap())
            .collect();
        view.apply_around(rainy_protocol::HistoryPage { entries: overlap_entries, has_earlier: true, earlier_count: Some(3) });
        assert!(!view.detached_tail);
        assert_eq!(view.earlier_count, Some(3));
        assert_eq!(view.snapshot.entries.len(), 7);
        assert_eq!(view.snapshot.entries.first().unwrap().id(), "u3");
        assert_eq!(view.snapshot.entries.last().unwrap().id(), "u9");

        // Distant around window detaches from tail and suppresses gap-creating live appends.
        let distant_entries: Vec<TranscriptEntry> = (0..2)
            .map(|i| serde_json::from_value(json!({"id": format!("u{i}"), "kind": "user", "ts": i, "text": format!("msg {i}")})).unwrap())
            .collect();
        view.apply_around(rainy_protocol::HistoryPage { entries: distant_entries, has_earlier: false, earlier_count: Some(0) });
        assert!(view.detached_tail);
        assert!(!view.truncated);
        assert_eq!(view.earlier_count, Some(0));
        assert_eq!(view.snapshot.entries.len(), 2);
        assert!(!view.apply_entry(SessionEntryEvent { session_id: "s".into(), entry: assistant("live_new", "hi") }));
        assert_eq!(view.snapshot.entries.len(), 2);
    }
}
