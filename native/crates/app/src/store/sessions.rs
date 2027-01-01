//! Chat list management, bounded LRU chat cache, in-place summary updates, and lossless live event buffering during load.

use std::rc::Rc;

use gpui_kit::*;
use rainy_protocol::{
    RpcError, SessionEntryEvent, SessionSnapshot, SessionStateEvent, SessionSummary, SessionToolEvent, StreamUpdate,
};
use serde_json::json;

use crate::store::chat::{AROUND_ENTRIES, ChatView, INITIAL_ENTRIES};
use crate::store::{ChatModel, Store, StoreEvent};

/// Maximum queued real-time events held while a chat's initial `sessions.get` is in flight.
const MAX_PENDING_EVENTS: usize = 512;

/// Maximum number of inactive chats kept loaded in memory simultaneously.
const MAX_CACHED_CHATS: usize = 24;
const HISTORY_CACHE_BYTES: usize = 48 << 20;

/// A live Host event that arrived for a chat whose snapshot has not returned yet.
#[derive(Clone)]
pub(super) enum PendingChatEvent {
    Entry(SessionEntryEvent),
    Stream(StreamUpdate),
    Tool(SessionToolEvent),
    State(SessionStateEvent),
    Summary(SessionSummary),
}

impl PendingChatEvent {
    pub(super) fn apply(self, view: &mut ChatView) -> bool {
        match self {
            PendingChatEvent::Entry(event) => view.apply_entry(event),
            PendingChatEvent::Stream(update) => view.apply_stream(update),
            PendingChatEvent::Tool(event) => view.apply_tool(event),
            PendingChatEvent::State(event) => view.apply_state(event),
            PendingChatEvent::Summary(summary) => {
                view.snapshot.summary = summary;
                true
            }
        }
    }
}

fn buffer_event(pending: &mut Option<Vec<PendingChatEvent>>, event: &PendingChatEvent) {
    if let Some(queue) = pending {
        if queue.len() < MAX_PENDING_EVENTS {
            queue.push(event.clone());
        } else {
            // Never advance the reconnect anchor past a hole in the event stream.
            *pending = None;
        }
    }
}

/// Replay real-time events buffered while `sessions.get` was in flight without reviving pre-snapshot streams/tools
/// or regressing a settled (`idle`/`error`) snapshot back to stale live state.
fn replay_pending_events(view: &mut ChatView, pending: Vec<PendingChatEvent>) {
    if pending.is_empty() {
        return;
    }
    // Any event up to and including the last Entry whose id is already in the loaded snapshot occurred before/at the
    // snapshot watermark; drop all of them so pre-snapshot Stream/Tool/State events cannot replay onto newer state.
    let start = pending
        .iter()
        .rposition(|event| matches!(event, PendingChatEvent::Entry(ev) if view.has_entry(ev.entry.id())))
        .map_or(0, |idx| idx + 1);
    let snapshot_terminal = !view.busy() && view.streaming().is_none();
    let mut resumed = !snapshot_terminal;
    for event in pending.into_iter().skip(start) {
        match event {
            PendingChatEvent::Entry(ev) => {
                resumed = true;
                view.apply_entry(ev);
            }
            PendingChatEvent::Stream(update) => {
                if resumed {
                    view.apply_stream(update);
                }
            }
            PendingChatEvent::Tool(ev) => {
                if resumed {
                    view.apply_tool(ev);
                }
            }
            PendingChatEvent::State(ev) => {
                // A model or permission change while idle does not append a transcript entry.
                if resumed || ev.status == view.snapshot.summary.status {
                    view.apply_state(ev);
                }
            }
            PendingChatEvent::Summary(summary) => {
                if summary.updated_at >= view.snapshot.summary.updated_at {
                    view.snapshot.summary = summary;
                }
            }
        }
    }
}

/// The previous snapshot may already include events received during the request. Only keep the
/// prefix the Host acknowledged, then replay pending events against its authoritative tail.
fn resume_snapshot(snapshot: &mut SessionSnapshot, previous: &mut ChatView) {
    let Some(anchor) = snapshot.resumed_after.take() else { return };
    let Some(index) = previous.snapshot.entries.iter().rposition(|entry| entry.id() == anchor) else { return };
    let mut entries = std::mem::take(&mut previous.snapshot.entries);
    entries.truncate(index + 1);
    entries.append(&mut snapshot.entries);
    snapshot.entries = entries;
    snapshot.has_earlier = Some(previous.truncated);
    snapshot.earlier_count = previous.earlier_count;
}

/// Whether `sessions.history { around }` may safely run without clobbering an in-flight `sessions.get`.
fn can_load_around(fetching: bool, has_view: bool) -> bool {
    !fetching && has_view
}

/// Insert or replace `summary` in-place while maintaining descending `updated_at` order without cloning the list.
pub(super) fn upsert_summary_in_place(summaries: &mut Vec<SessionSummary>, summary: SessionSummary) {
    if let Some(pos) = summaries.iter().position(|s| s.id == summary.id) {
        let same_ts = summaries[pos].updated_at.to_bits() == summary.updated_at.to_bits();
        summaries[pos] = summary;
        if same_ts {
            return;
        }
        // Move modified entry toward its sorted position in O(N) without extra allocation.
        let mut idx = pos;
        while idx > 0 && summaries[idx].updated_at.total_cmp(&summaries[idx - 1].updated_at).is_gt() {
            summaries.swap(idx, idx - 1);
            idx -= 1;
        }
        while idx + 1 < summaries.len() && summaries[idx].updated_at.total_cmp(&summaries[idx + 1].updated_at).is_lt() {
            summaries.swap(idx, idx + 1);
            idx += 1;
        }
    } else {
        let pos = summaries
            .iter()
            .position(|existing| summary.updated_at.total_cmp(&existing.updated_at).is_gt())
            .unwrap_or(summaries.len());
        summaries.insert(pos, summary);
    }
}

impl Store {
    pub fn team_parent(&self, member: &str) -> Option<&SessionSummary> {
        self.summaries.iter().find(|s| s.collaboration.as_ref().is_some_and(|chats| chats.iter().any(|c| c.session_id == member)))
    }

    /// History, search, archive and bulk actions use the same rows. Keep the actual member chats
    /// available to the transcript and approval controls without listing them a second time.
    pub fn history(&self) -> Rc<Vec<SessionSummary>> {
        self.history.get_or_init(|| {
            let mut members = std::collections::HashMap::new();
            for s in self.summaries.iter() {
                if let Some(links) = &s.collaboration {
                    for link in links { members.insert(link.session_id.as_str(), s.id.as_str()); }
                }
            }
            if members.is_empty() && self.archived_projects.is_empty() { return self.summaries.clone(); }
            let waiting: std::collections::HashSet<_> = self.summaries.iter()
                .filter(|s| s.awaiting_approval == Some(true)).filter_map(|s| members.get(s.id.as_str()).copied()).collect();
            let mut visible = Vec::new();
            for s in self.summaries.iter() {
                if members.contains_key(s.id.as_str()) || self.archived_projects.iter().any(|w| s.workspace_id.as_ref() == Some(&w.workspace_id)) { continue; }
                let mut row = s.clone();
                if waiting.contains(s.id.as_str()) { row.awaiting_approval = Some(true); }
                visible.push(row);
            }
            Rc::new(visible)
        }).clone()
    }

    pub(super) fn projects_changed(&mut self, cx: &mut Context<Self>) {
        self.history.take();
        cx.emit(StoreEvent::SummariesChanged);
        cx.notify();
    }

    pub(super) fn set_summaries(&mut self, mut summaries: Vec<SessionSummary>, cx: &mut Context<Self>) {
        self.history.take();
        if let Some(edits) = self.pending_summary_edits.take().filter(|ids| !ids.is_empty()) {
            summaries.retain(|s| !edits.contains(&s.id));
            summaries.extend(self.summaries.iter().filter(|s| edits.contains(&s.id)).cloned());
        }
        summaries.sort_by(|a, b| b.updated_at.total_cmp(&a.updated_at));
        self.summaries = Rc::new(summaries);
        cx.emit(StoreEvent::SummariesChanged);
        self.mark_read(cx);
    }

    pub(super) fn upsert_summary(&mut self, summary: SessionSummary, cx: &mut Context<Self>) {
        self.history.take();
        let leave = summary.archived && self.selected.as_ref().is_some_and(|id| id == &summary.id
            || summary.collaboration.as_ref().is_some_and(|links| links.iter().any(|s| &s.session_id == id)))
            && self.summaries.iter().any(|old| old.id == summary.id && !old.archived);
        if self.selected.as_ref() == Some(&summary.id) {
            self.draft.workspace.clone_from(&summary.workspace_id);
        }
        if let Some(edits) = &mut self.pending_summary_edits {
            edits.insert(summary.id.clone());
        }
        upsert_summary_in_place(Rc::make_mut(&mut self.summaries), summary);
        if leave { self.select(None, cx); }
        cx.emit(StoreEvent::SummariesChanged);
        self.mark_read(cx);
    }

    pub(super) fn remove_session(&mut self, id: &str, cx: &mut Context<Self>) {
        self.history.take();
        if let Some(edits) = &mut self.pending_summary_edits {
            edits.insert(id.to_owned());
        }
        Rc::make_mut(&mut self.summaries).retain(|s| s.id != id);
        self.chats.remove(id);
        self.chat_used.remove(id);
        self.reading.remove(id);
        self.clear_team(id);
        if self.selected.as_deref() == Some(id) {
            self.selected = None;
            self.selections += 1;
            cx.emit(StoreEvent::SelectionChanged);
        }
        cx.emit(StoreEvent::SummariesChanged);
        cx.notify();
    }

    /// Record that the shown chat's replies were seen once it stops, so the sidebar marks only replies that came while
    /// another chat was shown.
    fn mark_read(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected.clone() else { return };
        let Some(summary) = self.summaries.iter().find(|summary| summary.id == id) else { return };
        if summary.status != "idle" || summary.read_at.is_some_and(|read| read >= summary.updated_at) || !self.reading.insert(id.clone()) {
            return;
        }
        let generation = self.host_generation;
        let call = self.call("sessions.read", json!({ "sessionId": id }));
        cx.spawn(async move |this: WeakEntity<Store>, cx: &mut AsyncApp| {
            let _ = call.await;
            let _ = this.update(cx, |store, _| {
                if store.host_generation == generation { store.reading.remove(&id); }
            });
        })
        .detach();
    }

    /// Chats whose messages hold every word of `query`, newest first, with a line around the match.
    pub fn search_chats(&self, query: &str, cx: &mut Context<Self>) -> Task<Vec<(String, String)>> {
        let call = self.call("sessions.search", json!({ "query": query }));
        cx.spawn(async move |_: WeakEntity<Store>, _: &mut AsyncApp| {
            let Ok(found) = call.await else { return Vec::new() };
            found
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|item| Some((item["sessionId"].as_str()?.to_owned(), item["snippet"].as_str().unwrap_or_default().to_owned())))
                .collect()
        })
    }

    /// Apply a live Host event to a loaded chat, and keep it while a `sessions.get` is in flight so the snapshot that
    /// replaces the view gets it too.
    pub(super) fn deliver_chat_event(&mut self, id: &str, event: PendingChatEvent, cx: &mut Context<Self>) {
        let Some(chat) = self.chats.get(id) else { return };
        let settled = matches!(&event, PendingChatEvent::State(state) if matches!(state.status.as_str(), "idle" | "error"));
        chat.update(cx, |chat, cx| {
            if chat.fetching {
                buffer_event(&mut chat.pending_events, &event);
            }
            if let Some(view) = chat.view.as_mut()
                && event.apply(view)
            {
                cx.notify();
            }
        });
        if settled {
            self.evict_lru_chats("", cx);
        }
    }

    fn touch_chat(&mut self, id: &str) {
        self.chat_tick = self.chat_tick.wrapping_add(1);
        self.chat_used.insert(id.to_owned(), self.chat_tick);
    }

    fn evict_lru_chats(&mut self, keep_id: &str, cx: &App) {
        let budget = if rainy_carrier::diagnostics::low_memory() { HISTORY_CACHE_BYTES / 4 } else { HISTORY_CACHE_BYTES };
        let mut bytes: usize = self.chats.values().filter_map(|chat| chat.read(cx).view.as_ref().map(|v| v.entry_bytes)).sum();
        while self.chats.len() > MAX_CACHED_CHATS || bytes > budget {
            let victim = self
                .chats
                .iter()
                .filter(|(id, model)| {
                    if id.as_str() == keep_id || self.selected.as_deref() == Some(id.as_str()) {
                        return false;
                    }
                    let pinned = self.summaries.iter().any(|s| s.id == **id && s.pinned);
                    if pinned && bytes <= budget {
                        return false;
                    }
                    let active = model.read(cx).view.as_ref().is_some_and(|v| v.busy() || !v.snapshot.approvals.is_empty());
                    !active
                })
                .min_by_key(|(id, _)| self.chat_used.get(id.as_str()).copied().unwrap_or(0))
                .map(|(id, _)| id.clone());
            let Some(victim) = victim else { break };
            if let Some(chat) = self.chats.remove(&victim) {
                bytes = bytes.saturating_sub(chat.read(cx).view.as_ref().map_or(0, |v| v.entry_bytes));
            }
            self.chat_used.remove(&victim);
            self.reading.remove(&victim);
            self.clear_team(&victim);
        }
    }

    /// The chat with this id, loading it the first time.
    pub fn chat(&mut self, id: &str, cx: &mut Context<Self>) -> Entity<ChatModel> {
        self.touch_chat(id);
        if let Some(chat) = self.chats.get(id) {
            return chat.clone();
        }
        let chat = cx.new(|_| ChatModel {
            id: id.to_owned(),
            view: None,
            error: None,
            loading_older: false,
            loaded: 0,
            prepended: 0,
            load: 0,
            fetching: false,
            pending_events: None,
        });
        self.chats.insert(id.to_owned(), chat.clone());
        self.load_chat(id, false, cx);
        self.evict_lru_chats(id, cx);
        chat
    }

    /// Inactive cached views are cheap to reopen on demand. Keep live work, approvals and the
    /// current conversation during reconnect, including any pages the reader already loaded.
    pub(super) fn resume_chats(&mut self, cx: &mut Context<Self>) {
        let mut ids: Vec<_> = self.chats.keys().cloned().collect();
        ids.sort_by_key(|id| self.selected.as_ref() != Some(id));
        for id in ids {
            let active = self.chats[&id].read(cx).view.as_ref().is_some_and(|v| v.busy() || !v.snapshot.approvals.is_empty());
            if self.selected.as_ref() == Some(&id) || active {
                self.load_chat(&id, false, cx);
            } else {
                self.chats.remove(&id);
                self.chat_used.remove(&id);
                self.clear_team(&id);
            }
        }
    }

    /// An earlier page never takes over a live snapshot. An older Host without paging can still
    /// answer an explicit request for the complete history.
    pub fn load_older(&mut self, id: &str, cx: &mut Context<Self>) {
        let (Some(rpc), Some(chat)) = (self.rpc.clone(), self.chats.get(id).cloned()) else { return };
        let state = chat.read(cx);
        let Some(view) = state.view.as_ref() else { return };
        if state.fetching || state.loading_older || !view.truncated {
            return;
        }
        if view.snapshot.has_earlier.is_none() {
            return self.load_chat(id, true, cx);
        }
        let Some(first) = view.snapshot.entries.first() else { return };
        let params = rainy_protocol::HistoryRequest {
            session_id: id.to_owned(),
            before: Some(first.id().to_owned()),
            around: None,
            limit: INITIAL_ENTRIES,
        };
        let request = rpc.request::<rainy_protocol::HistoryPage>("sessions.history", json!(params));
        let load = chat.update(cx, |chat, cx| {
            chat.load += 1;
            chat.loading_older = true;
            cx.notify();
            chat.load
        });
        let locale = self.locale();
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            let result = cx.background_spawn(request).await;
            chat.update(cx, |chat, cx| {
                if chat.load != load {
                    return;
                }
                chat.loading_older = false;
                match result {
                    Ok(page) => {
                        if let Some(view) = &mut chat.view {
                            let added = view.prepend(page);
                            if added > 0 || !view.truncated {
                                chat.prepended += 1;
                            }
                        }
                        chat.error = None;
                    }
                    Err(error) => chat.error = Some(crate::i18n::format(locale, "chat.loadOlderFailed", &[("message", &crate::i18n::error_text(locale, &error))]).into()),
                }
                cx.notify();
            });
            let _ = this.update(cx, |store, cx| store.evict_lru_chats("", cx));
        }).detach();
    }

    /// Load a chronological window centered around `entry_id` so in-chat search / outline jumps can reveal unloaded history.
    /// Returns `Ok(true)` when applied, or `Ok(false)` when deferred because a snapshot `sessions.get` is in flight
    /// (or a newer load superseded it) so `chat.fetching` is never stranded.
    pub fn load_around(&mut self, id: &str, entry_id: String, cx: &mut Context<Self>) -> Task<Result<bool, RpcError>> {
        let disconnected = crate::i18n::text(self.locale(), "app.connectionLost").to_owned();
        let (Some(rpc), Some(chat)) = (self.rpc.clone(), self.chats.get(id).cloned()) else {
            return cx.spawn(async move |_, _| {
                Err(RpcError { code: "disconnected".into(), message: disconnected, data: None })
            });
        };
        let state = chat.read(cx);
        if !can_load_around(state.fetching, state.view.is_some()) {
            return cx.spawn(async move |_, _| Ok(false));
        }
        let params = rainy_protocol::HistoryRequest {
            session_id: id.to_owned(),
            before: None,
            around: Some(entry_id),
            limit: AROUND_ENTRIES,
        };
        let request = rpc.request::<rainy_protocol::HistoryPage>("sessions.history", json!(params));
        let load = chat.update(cx, |chat, cx| {
            chat.load += 1;
            chat.loading_older = true;
            cx.notify();
            chat.load
        });
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            let result = cx.background_spawn(request).await;
            let outcome = chat.update(cx, |chat, cx| {
                if chat.load != load {
                    return Ok(false);
                }
                chat.loading_older = false;
                match result {
                    Ok(page) => {
                        if let Some(view) = &mut chat.view {
                            view.apply_around(page);
                            chat.loaded += 1;
                        }
                        chat.error = None;
                        cx.notify();
                        Ok(true)
                    }
                    Err(error) => {
                        cx.notify();
                        Err(error)
                    }
                }
            });
            let _ = this.update(cx, |store, cx| store.evict_lru_chats("", cx));
            outcome
        })
    }

    /// Reload the authoritative live tail for `id` (used by "Back to latest" when viewing a detached historical window).
    pub fn reload_latest(&mut self, id: &str, cx: &mut Context<Self>) {
        self.load_chat(id, false, cx);
    }

    /// Search all persisted entries of one chat via `sessions.searchEntries`.
    pub fn search_entries(
        &self,
        id: &str,
        query: &str,
        limit: usize,
        cx: &mut Context<Self>,
    ) -> Task<Result<rainy_protocol::SessionSearchEntriesResponse, RpcError>> {
        let disconnected = crate::i18n::text(self.locale(), "app.connectionLost").to_owned();
        let Some(rpc) = self.rpc.clone() else {
            return cx.spawn(async move |_, _| {
                Err(RpcError { code: "disconnected".into(), message: disconnected, data: None })
            });
        };
        let params = rainy_protocol::SessionSearchEntriesRequest {
            session_id: id.to_owned(),
            query: query.to_owned(),
            limit: Some(limit),
        };
        let request = rpc.request::<rainy_protocol::SessionSearchEntriesResponse>("sessions.searchEntries", json!(params));
        cx.spawn(async move |_, cx: &mut AsyncApp| cx.background_spawn(request).await)
    }

    fn load_chat(&mut self, id: &str, whole: bool, cx: &mut Context<Self>) {
        let (Some(rpc), Some(chat)) = (self.rpc.clone(), self.chats.get(id).cloned()) else { return };
        let (load, after) = chat.update(cx, |chat, cx| {
            // A failed, interrupted, or detached-history sync must request an authoritative tail without `after`.
            let reliable = !chat.fetching && chat.error.is_none() && chat.view.as_ref().is_none_or(|v| !v.detached_tail);
            let after = if reliable { chat.view.as_ref().and_then(|v| v.snapshot.entries.last()).map(|entry| entry.id().to_owned()) } else { None };
            chat.load += 1;
            chat.fetching = true;
            chat.loading_older = whole;
            chat.pending_events = Some(Vec::new());
            cx.notify();
            (chat.load, after)
        });
        let mut params = json!({ "sessionId": id });
        if !whole {
            params["limit"] = json!(INITIAL_ENTRIES);
            params["after"] = json!(after);
        }
        let request = rpc.request::<SessionSnapshot>("sessions.get", params);
        let locale = self.locale();
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            let result = cx.background_spawn(request).await;
            let overflow = chat.update(cx, |chat, cx| {
                if chat.load != load {
                    return false;
                }
                if result.is_ok() && chat.pending_events.is_none() {
                    // Keep fetching set so the retry requests an authoritative tail without 'after'.
                    return true;
                }
                chat.fetching = false;
                chat.loading_older = false;
                let pending = chat.pending_events.take().unwrap_or_default();
                match result {
                    Ok(mut snapshot) => {
                        if let Some(previous) = &mut chat.view {
                            resume_snapshot(&mut snapshot, previous);
                        }
                        let mut view = ChatView::new(snapshot, whole);
                        replay_pending_events(&mut view, pending);
                        chat.view = Some(view);
                        chat.loaded += 1;
                        chat.error = None;
                    }
                    Err(error) => {
                        // A failed whole load leaves the window shown and can be asked for again.
                        let key = if whole && chat.view.is_some() { "chat.loadOlderFailed" } else { "chat.chatLoadFailed" };
                        chat.error = Some(crate::i18n::format(locale, key, &[("message", &crate::i18n::error_text(locale, &error))]).into());
                    }
                }
                cx.notify();
                false
            });
            let _ = this.update(cx, |store, cx| {
                if overflow {
                    let id = chat.read(cx).id.clone();
                    if store.chats.get(&id) == Some(&chat) {
                        log::warn!("Snapshot event buffer filled, reloading chat history");
                        store.load_chat(&id, whole, cx);
                    }
                }
                store.evict_lru_chats("", cx);
            });
        })
        .detach();
    }

    pub fn select(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        if let Some(selected) = id.as_ref() {
            self.carry_draft = false;
            self.draft_team = None;
            self.draft = self.summaries.iter().find(|s| s.id == *selected).and_then(|s| s.workspace_id.clone())
                .or_else(|| rainy_protocol::team_key(selected).map(|(workspace, _)| workspace.to_owned()))
                .map(super::navigation::DraftRoute::project).unwrap_or_default();
        }
        if let Some(id) = &id && rainy_protocol::team_key(id).is_none() {
            self.chat(id, cx);
            // An external agent's chat may run a team (a swarm, teamwork, sub-agents); a chat just made may not be
            // listed yet, and is asked as well.
            if !self.summaries.iter().any(|summary| summary.id == *id && summary.external_backend.is_none()) {
                self.fetch_team(id.clone(), cx);
            }
        }
        let changed = self.selected != id;
        if changed {
            self.selections += 1;
        }
        self.selected = id;
        self.record_navigation();
        if changed {
            self.evict_lru_chats("", cx);
        }
        cx.emit(StoreEvent::SelectionChanged);
        self.mark_read(cx);
        cx.notify();
    }

    /// Start a chat in a project, or outside any project, in the mode picked for it (`pending_permission`, used up
    /// once the chat exists); resolves with its id. The caller selects it, unless `selections` moved on meanwhile: a
    /// user who went to another chat stays there.
    pub fn create_chat(&mut self, workspace_id: Option<String>, cx: &mut Context<Self>) -> Task<Result<String, RpcError>> {
        let mut params = json!({ "workspaceId": workspace_id, "standalone": workspace_id.is_none() });
        let generation = self.host_generation;
        let since = self.selections;
        if self.pending_external.is_none() && let Some(model) = &self.draft_model {
            params["model"] = json!(model);
        }
        if let Some(mode) = &self.pending_permission {
            params["permission"] = json!(mode);
        }
        if self.pending_worktree && workspace_id.is_some() {
            params["worktree"] = json!(true);
        }
        let external = self.pending_external.clone();
        let external_model = self.pending_external_model.clone();
        if let Some(backend) = &external
            && let Ok(val) = serde_json::to_value(backend)
        {
            params["externalBackend"] = val;
        }
        if external.is_some()
            && let Some(model) = &external_model
            && let Ok(val) = serde_json::to_value(model)
        {
            params["model"] = val;
        }
        // The whole send, including orchestration, belongs to the Host the user chose.
        let rpc = self.rpc.clone();
        let request = self.call("sessions.create", params);
        // Orchestration applies only to built-in model chats.
        let orchestrate = if external.is_some() { None } else { self.pending_orchestrate.clone() };
        cx.spawn(async move |this: WeakEntity<Store>, cx: &mut AsyncApp| {
            let mut summary = serde_json::from_value::<SessionSummary>(request.await?)
                .map_err(|error| RpcError { code: "invalid-response".into(), message: error.to_string(), data: None })?;
            let id = summary.id.clone();
            // Orchestration picked before the first message is set before that message goes out.
            if let Some(executor) = orchestrate
                && let Some(rpc) = rpc
                && rpc.call("chat.setOrchestrate", json!({ "sessionId": id, "executor": executor })).await.is_ok()
            {
                summary.orchestrate = Some(executor);
            }
            let _ = this.update(cx, |store, cx| {
                if store.host_generation != generation { return; }
                if store.selections == since {
                    store.pending_permission = None;
                    store.pending_worktree = false;
                    store.pending_orchestrate = None;
                    store.pending_external = None;
                    store.pending_external_model = None;
                    store.draft_model = None;
                }
                store.upsert_summary(summary, cx);
                cx.notify();
            });
            Ok(id)
        })
    }
}

#[cfg(test)]
mod tests {
    use ::core::prelude::v1::test;
    use serde_json::json;

    use super::*;

    fn summary(id: &str, updated_at: f64) -> SessionSummary {
        serde_json::from_value(json!({
            "id": id, "workspaceId": null, "cwd": "/p", "title": id, "createdAt": 1, "updatedAt": updated_at,
            "archived": false, "pinned": false, "status": "idle"
        }))
        .unwrap()
    }

    #[test]
    fn permission_changes_while_loading_an_idle_chat_survive_the_snapshot() {
        let snapshot = serde_json::from_value(json!({
            "summary": summary("s", 1.0), "entries": [], "permission": "ask"
        })).unwrap();
        let state = serde_json::from_value(json!({
            "sessionId": "s", "status": "idle", "permission": "read-only"
        })).unwrap();
        let mut view = ChatView::new(snapshot, false);
        replay_pending_events(&mut view, vec![PendingChatEvent::State(state)]);
        assert_eq!(view.snapshot.permission, "read-only");
        assert!(!view.busy());
    }

    #[test]
    fn overflowing_snapshot_invalidates_replay_instead_of_discarding_entries() {
        let mut pending = Some(Vec::new());
        let entry = PendingChatEvent::Entry(serde_json::from_value(json!({
            "sessionId":"s", "entry":{"id":"u1", "kind":"user", "text":"start"}
        })).unwrap());
        buffer_event(&mut pending, &entry);
        let update = PendingChatEvent::Summary(summary("s", 1.0));
        for _ in 1..MAX_PENDING_EVENTS {
            buffer_event(&mut pending, &update);
        }
        assert_eq!(pending.as_ref().unwrap().len(), MAX_PENDING_EVENTS);
        buffer_event(&mut pending, &update);
        buffer_event(&mut pending, &entry);
        assert!(pending.is_none());
    }

    #[test]
    fn reconnect_keeps_loaded_history_without_duplicating_in_flight_events() {
        let mut snapshot: SessionSnapshot = serde_json::from_value(json!({
            "summary": summary("s", 1.0),
            "entries": [{"id":"u1","kind":"user","text":"start"}, {"id":"u2","kind":"user","text":"next"}],
            "hasEarlier": true
        })).unwrap();
        let mut previous = ChatView::new(snapshot.clone(), false);
        snapshot.entries.remove(0);
        snapshot.resumed_after = Some("u1".into());
        snapshot.has_earlier = Some(false);
        resume_snapshot(&mut snapshot, &mut previous);
        assert_eq!(snapshot.entries.iter().map(|entry| entry.id()).collect::<Vec<_>>(), ["u1", "u2"]);
        assert_eq!(snapshot.has_earlier, Some(true));
    }

    #[test]
    fn upserts_summaries_in_place_descending() {
        let mut list = vec![summary("c", 30.), summary("b", 20.), summary("a", 10.)];
        // Update middle item to newest -> bubbles to front.
        upsert_summary_in_place(&mut list, summary("b", 40.));
        assert_eq!(list.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["b", "c", "a"]);
        // Update same timestamp -> stays put.
        upsert_summary_in_place(&mut list, summary("c", 30.));
        assert_eq!(list.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["b", "c", "a"]);
        // Insert new item in the middle.
        upsert_summary_in_place(&mut list, summary("d", 25.));
        assert_eq!(list.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["b", "c", "d", "a"]);
    }

    #[test]
    fn buffered_pending_events_replay_idempotently_onto_loaded_view() {
        let snapshot: SessionSnapshot = serde_json::from_value(json!({
            "summary": {"id": "s", "workspaceId": null, "cwd": "/p", "title": "t", "createdAt": 1, "updatedAt": 2,
                        "archived": false, "pinned": false, "status": "running"},
            "entries": [{"id": "u1", "kind": "user", "ts": 1, "text": "hi"}],
            "model": null, "queue": [], "context": null, "streaming": null,
            "runningTools": [], "permission": "ask", "approvals": [], "background": []
        }))
        .unwrap();
        let entry: SessionEntryEvent = serde_json::from_value(json!({
            "sessionId": "s",
            "entry": {"id": "a1", "kind": "assistant", "ts": 2, "message": {
                "role": "assistant", "content": [{"type": "text", "text": "hello"}], "api": "x", "provider": "p", "model": "m",
                "stopReason": "stop", "timestamp": 2,
                "usage": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
                          "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}}
            }}
        }))
        .unwrap();
        let mut view = ChatView::new(snapshot, false);
        let pending = vec![PendingChatEvent::Entry(entry.clone()), PendingChatEvent::Entry(entry)];
        replay_pending_events(&mut view, pending);
        assert_eq!(view.snapshot.entries.len(), 2);
    }

    #[test]
    fn replay_drops_pre_snapshot_stream_and_prevents_ghost_streaming_copy() {
        let assistant_entry: serde_json::Value = json!({
            "id": "a1", "kind": "assistant", "ts": 2, "message": {
                "role": "assistant", "content": [{"type": "text", "text": "done step 1"}], "api": "x", "provider": "p", "model": "m",
                "stopReason": "toolUse", "timestamp": 2,
                "usage": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
                          "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}}
            }
        });
        // Snapshot already contains `a1` with `streaming: None`, while the run stays `running` for the next tool step.
        let snapshot: SessionSnapshot = serde_json::from_value(json!({
            "summary": {"id": "s", "workspaceId": null, "cwd": "/p", "title": "t", "createdAt": 1, "updatedAt": 3,
                        "archived": false, "pinned": false, "status": "running"},
            "entries": [{"id": "u1", "kind": "user", "ts": 1, "text": "hi"}, assistant_entry.clone()],
            "model": null, "queue": [], "context": null, "streaming": null,
            "runningTools": [], "permission": "ask", "approvals": [], "background": []
        }))
        .unwrap();
        let old_stream: rainy_protocol::AssistantMessage = serde_json::from_value(json!({
            "role": "assistant", "content": [{"type": "text", "text": "done step 1"}], "api": "x", "provider": "p", "model": "m",
            "stopReason": "stop", "timestamp": 2,
            "usage": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
                      "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}}
        }))
        .unwrap();
        let dup_entry: SessionEntryEvent = serde_json::from_value(json!({ "sessionId": "s", "entry": assistant_entry })).unwrap();
        let mut view = ChatView::new(snapshot, false);
        replay_pending_events(&mut view, vec![
            PendingChatEvent::Stream(StreamUpdate::Whole(Some(Box::new(old_stream)))),
            PendingChatEvent::Entry(dup_entry),
        ]);
        assert_eq!(view.snapshot.entries.len(), 2);
        assert!(view.streaming().is_none(), "pre-snapshot stream must not resurrect after duplicate entry");
    }

    #[test]
    fn replay_ignores_stale_stream_and_running_state_on_idle_snapshot_until_new_entry() {
        let snapshot: SessionSnapshot = serde_json::from_value(json!({
            "summary": {"id": "s", "workspaceId": null, "cwd": "/p", "title": "t", "createdAt": 1, "updatedAt": 5,
                        "archived": false, "pinned": false, "status": "idle"},
            "entries": [{"id": "u1", "kind": "user", "ts": 1, "text": "hi"}],
            "model": null, "queue": [], "context": null, "streaming": null,
            "runningTools": [], "permission": "ask", "approvals": [], "background": []
        }))
        .unwrap();
        let stale_stream: rainy_protocol::AssistantMessage = serde_json::from_value(json!({
            "role": "assistant", "content": [{"type": "text", "text": "stale"}], "api": "x", "provider": "p", "model": "m",
            "stopReason": "stop", "timestamp": 4,
            "usage": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
                      "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}}
        }))
        .unwrap();
        let stale_state: SessionStateEvent = serde_json::from_value(json!({
            "sessionId": "s", "status": "running", "permission": "ask", "queue": [], "approvals": [], "background": []
        }))
        .unwrap();
        let stale_tool: SessionToolEvent = serde_json::from_value(json!({
            "sessionId": "s", "toolCallId": "tc1", "toolName": "bash", "phase": "start"
        }))
        .unwrap();
        let mut view = ChatView::new(snapshot, false);
        replay_pending_events(&mut view, vec![
            PendingChatEvent::Stream(StreamUpdate::Whole(Some(Box::new(stale_stream)))),
            PendingChatEvent::Tool(stale_tool),
            PendingChatEvent::State(stale_state),
        ]);
        assert_eq!(view.snapshot.summary.status, "idle");
        assert!(view.streaming().is_none());
        assert!(view.tools.is_empty());

        // Once a genuinely newer entry arrives after the idle snapshot, subsequent running state and stream apply normally.
        let next_user: SessionEntryEvent = serde_json::from_value(json!({
            "sessionId": "s", "entry": {"id": "u2", "kind": "user", "ts": 6, "text": "next"}
        }))
        .unwrap();
        let next_state: SessionStateEvent = serde_json::from_value(json!({
            "sessionId": "s", "status": "running", "permission": "ask", "queue": [], "approvals": [], "background": []
        }))
        .unwrap();
        replay_pending_events(&mut view, vec![PendingChatEvent::Entry(next_user), PendingChatEvent::State(next_state)]);
        assert_eq!(view.snapshot.entries.len(), 2);
        assert_eq!(view.snapshot.summary.status, "running");
    }

    #[test]
    fn load_around_guard_rejects_in_flight_fetch_and_empty_view() {
        assert!(!can_load_around(true, true));
        assert!(!can_load_around(true, false));
        assert!(!can_load_around(false, false));
        assert!(can_load_around(false, true));
    }
}
