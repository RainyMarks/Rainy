//! One chat as the interface sees it, kept current from Host events (`src/renderer/chat/chat-store.ts`).

use std::collections::{BTreeMap, HashSet};
use std::ops::Range;
use std::sync::LazyLock;

use rainy_protocol::{
    AssistantMessage, SessionEntryEvent, SessionSnapshot, SessionStateEvent, SessionToolEvent, StreamUpdate,
    StreamBuffer, TranscriptEntry,
};
use regex::Regex;
use serde_json::Value;

/// Entries loaded when a chat opens; older ones load on demand.
pub const INITIAL_ENTRIES: usize = 400;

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
    /// O(1) entry-id membership set for incremental deduplication.
    entry_ids: HashSet<String>,
    /// Tool call ids undone by `context` entries, maintained incrementally to avoid O(N) scans during streaming.
    reverted_ids: HashSet<String>,
    /// Incrementally maintained turn boundaries over `snapshot.entries`.
    turn_ranges: Vec<TurnRange>,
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
        let entry_bytes = snapshot.entries.iter().map(TranscriptEntry::estimated_bytes).sum();
        let mut entry_ids = HashSet::with_capacity(snapshot.entries.len());
        let mut reverted_ids = HashSet::new();
        let mut turn_ranges: Vec<TurnRange> = Vec::new();
        for (idx, entry) in snapshot.entries.iter().enumerate() {
            entry_ids.insert(entry.id().to_owned());
            if let TranscriptEntry::Context { reverted: Some(ids), .. } = entry {
                reverted_ids.extend(ids.iter().cloned());
            }
            push_turn_range(&mut turn_ranges, &snapshot.entries, idx);
        }
        let stream = snapshot.streaming.take().map(StreamBuffer::new);
        Self { snapshot, tools, truncated, entry_bytes, revision: 0, stream, tail_since: None, thinking_since: None, changed_at: std::time::Instant::now(), entry_ids, reverted_ids, turn_ranges }
    }

    pub fn streaming(&self) -> Option<&AssistantMessage> {
        self.stream.as_ref().map(StreamBuffer::message)
    }

    pub fn only_tail_grew_since(&self, revision: u64) -> bool {
        self.tail_since.is_some_and(|first| first <= revision && revision < self.revision)
    }

    pub fn has_entry(&self, id: &str) -> bool {
        self.entry_ids.contains(id)
    }

    /// Earlier pages never replace the live tail, running tools, approval state or streaming offsets.
    pub fn prepend(&mut self, mut page: rainy_protocol::HistoryPage) {
        page.entries.retain(|entry| self.entry_ids.insert(entry.id().to_owned()));
        self.truncated = page.has_earlier && !page.entries.is_empty();
        self.snapshot.has_earlier = Some(self.truncated);
        for entry in &mut page.entries {
            if let Some(link) = &self.snapshot.summary.swarm {
                restore_board_context(entry, link.coordinator == self.snapshot.summary.id);
            }
            if let TranscriptEntry::Context { reverted: Some(ids), .. } = entry {
                self.reverted_ids.extend(ids.iter().cloned());
            }
            self.entry_bytes += entry.estimated_bytes();
        }
        page.entries.append(&mut self.snapshot.entries);
        self.snapshot.entries = page.entries;
        self.turn_ranges.clear();
        for idx in 0..self.snapshot.entries.len() {
            push_turn_range(&mut self.turn_ranges, &self.snapshot.entries, idx);
        }
        self.tail_since = None;
        self.revision += 1;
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
        let id = event.entry.id().to_owned();
        if !self.entry_ids.insert(id) {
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
        let idx = self.snapshot.entries.len();
        self.entry_bytes += event.entry.estimated_bytes();
        self.snapshot.entries.push(event.entry);
        push_turn_range(&mut self.turn_ranges, &self.snapshot.entries, idx);
        self.touched()
    }

    /// `session.stream`.
    pub fn apply_stream(&mut self, update: StreamUpdate) -> bool {
        match update {
            StreamUpdate::Whole(None) => false,
            StreamUpdate::Whole(Some(message)) => {
                self.stream = Some(StreamBuffer::new(*message));
                self.touched()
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
        view.prepend(rainy_protocol::HistoryPage { entries: vec![head], has_earlier: false });
        assert_eq!(view.entry_bytes, bytes);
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
}
