//! In-chat search bar (`Ctrl+F`, backed by `sessions.searchEntries` + `sessions.history` `around`)
//! and Turn Timeline / Outline popover for quick navigation across long conversations.

use std::collections::HashSet;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::base::GlobalState;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rainy_protocol::{SessionEntryMatch, TranscriptEntry};

use super::ChatPane;
use crate::i18n::{self, Locale};
use crate::ui::transcript::{Block, TurnRow};
use crate::ui::{format_tokens, tr, trf};

/// Maximum matches requested from `sessions.searchEntries` per query.
const SEARCH_RESULT_LIMIT: usize = 200;
/// Debounce delay before issuing `sessions.searchEntries` while typing.
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(120);
/// Maximum character count for single-line outline previews.
const OUTLINE_SNIPPET_CHARS: usize = 88;

/// Pending jump waiting either for an active `sessions.get` fetch to finish or for a `sessions.history` `around` page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PendingJump {
    WaitingForFetch(String),
    LoadingAround(String),
}

impl PendingJump {
    pub(super) fn entry_id(&self) -> &str {
        match self {
            Self::WaitingForFetch(id) | Self::LoadingAround(id) => id,
        }
    }
}

/// State of the inline in-chat search bar (`Ctrl+F`).
pub(super) struct ChatSearch {
    pub open: bool,
    pub input: Entity<InputState>,
    pub query: String,
    pub matches: Vec<SessionEntryMatch>,
    pub truncated: bool,
    pub active: usize,
    pub loading: bool,
    pub seq: u64,
    pub task: Option<Task<()>>,
    /// Suppresses `InputEvent::Change` when resetting the field programmatically on chat switch.
    pub suppress_change: bool,
}

impl ChatSearch {
    pub fn new(window: &mut Window, cx: &mut Context<ChatPane>) -> (Self, Subscription) {
        let placeholder = tr(cx, "chat.searchPlaceholder");
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let sub = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::Change => {
                if !this.search.suppress_change {
                    this.on_search_input_change(window, cx);
                }
            }
            InputEvent::PressEnter { shift, .. } => {
                this.step_search(if *shift { -1 } else { 1 }, window, cx);
            }
            _ => {}
        });
        (
            Self {
                open: false,
                input,
                query: String::new(),
                matches: Vec::new(),
                truncated: false,
                active: 0,
                loading: false,
                seq: 0,
                task: None,
                suppress_change: false,
            },
            sub,
        )
    }
}

/// Kind of anchor listed in the Turn Timeline / Outline popover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum OutlineKind {
    User { turn_number: usize },
    Compaction { is_latest: bool },
    Error,
}

/// One navigable row in the Turn Timeline / Outline popover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct OutlineAnchor {
    pub entry_id: String,
    pub kind: OutlineKind,
    pub label: String,
}

/// Collapse whitespace to a clean single-line snippet (plain text only, safe for untrusted content).
fn single_line_snippet(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    let mut prev_ws = true;
    for ch in raw.chars() {
        if ch.is_whitespace() || ch.is_control() {
            if !prev_ws && count < max_chars {
                out.push(' ');
                count += 1;
            }
            prev_ws = true;
            continue;
        }
        if count >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
        count += 1;
        prev_ws = false;
    }
    out.trim_end().to_owned()
}

/// Build the chronological Turn Timeline / Outline anchors from loaded transcript entries.
pub(super) fn build_outline(entries: &[TranscriptEntry], latest_compaction: Option<&str>, locale: Locale) -> Vec<OutlineAnchor> {
    let mut anchors = Vec::new();
    let mut turn_number = 0usize;
    for entry in entries {
        match entry {
            TranscriptEntry::User { id, text, images, .. } => {
                turn_number += 1;
                let preview = single_line_snippet(text, OUTLINE_SNIPPET_CHARS);
                let label = if !preview.is_empty() {
                    preview
                } else if images.as_ref().is_some_and(|imgs| !imgs.is_empty()) {
                    format!("🖼 × {}", images.as_ref().map_or(0, Vec::len))
                } else {
                    i18n::format(locale, "chat.outlineTurn", &[("index", &turn_number)])
                };
                anchors.push(OutlineAnchor {
                    entry_id: id.clone(),
                    kind: OutlineKind::User { turn_number },
                    label,
                });
            }
            TranscriptEntry::Compaction { id, tokens_before, request, .. } => {
                let is_latest = latest_compaction == Some(id.as_str());
                let is_recall = request.as_ref().and_then(|req| req["mode"].as_str()) == Some("recall");
                let tokens = format_tokens(*tokens_before);
                let base = if is_recall {
                    i18n::format(locale, "chat.compactionRecall", &[("tokens", &tokens)])
                } else {
                    i18n::format(locale, "chat.compaction", &[("tokens", &tokens)])
                };
                anchors.push(OutlineAnchor {
                    entry_id: id.clone(),
                    kind: OutlineKind::Compaction { is_latest },
                    label: single_line_snippet(&base, OUTLINE_SNIPPET_CHARS),
                });
            }
            TranscriptEntry::Assistant { id, message, .. } if message.stop_reason == "error" => {
                let detail = message
                    .error_message
                    .as_deref()
                    .map(|msg| single_line_snippet(msg, OUTLINE_SNIPPET_CHARS))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| i18n::text(locale, "chat.errorTitle").to_owned());
                anchors.push(OutlineAnchor {
                    entry_id: id.clone(),
                    kind: OutlineKind::Error,
                    label: detail,
                });
            }
            TranscriptEntry::Notice { id, level, text, .. } if level == "error" => {
                let detail = single_line_snippet(text, OUTLINE_SNIPPET_CHARS);
                let label = if detail.is_empty() {
                    i18n::text(locale, "chat.errorTitle").to_owned()
                } else {
                    detail
                };
                anchors.push(OutlineAnchor {
                    entry_id: id.clone(),
                    kind: OutlineKind::Error,
                    label,
                });
            }
            _ => {}
        }
    }
    anchors
}

/// Target row inside `ChatPane::rows` matching `entry_id`, plus any fold keys to expand so the target is visible.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct EntryTarget {
    pub row_index: usize,
    pub expand_keys: Vec<SharedString>,
}

fn block_matches_entry(block: &Block, entry_id: &str, expand_keys: &mut Vec<SharedString>) -> bool {
    match block {
        Block::Text { key, .. } => key.strip_prefix(entry_id).is_some_and(|rest| rest.starts_with(':')),
        Block::Compaction { key, .. } | Block::SwarmPost { key, .. } => key.as_ref() == entry_id,
        Block::Thinking { entry_id: owner, .. }
        | Block::Notice { entry_id: owner, .. }
        | Block::Muted { entry_id: owner, .. }
        | Block::Cleared { entry_id: owner, .. }
        | Block::Error { entry_id: owner, .. } => owner.as_ref() == entry_id,
        Block::Tool(tool) => {
            tool.entry_id.as_ref() == entry_id
                || tool.result.as_ref().is_some_and(|result| result.entry.as_ref() == entry_id)
        }
        Block::Swarm(run) => {
            if run.blocks.iter().any(|child| block_matches_entry(child, entry_id, expand_keys)) {
                expand_keys.push(run.key.clone());
                true
            } else {
                false
            }
        }
    }
}

/// Locate the exact virtualized `TurnRow` chunk for `entry_id` and compute any fold keys that must open
/// (such as compact turn steps or a folded swarm group) so the scrolled-to content is revealed.
pub(super) fn find_row_for_entry(rows: &[TurnRow], entry_id: &str) -> Option<EntryTarget> {
    let mut fallback: Option<usize> = None;
    for (row_index, row) in rows.iter().enumerate() {
        if !row.source.entries.iter().any(|id| id.as_ref() == entry_id) {
            continue;
        }
        if fallback.is_none() {
            fallback = Some(row_index);
        }
        // User prompt lives on chunk 0 (`row.turn_key == entry_id` or `row.user.is_some()` with first source entry).
        if row.chunk_index == 0 && row.user.is_some() && row.source.entries.first().is_some_and(|id| id.as_ref() == entry_id) {
            return Some(EntryTarget { row_index, expand_keys: Vec::new() });
        }
        for (pos, block) in row.blocks.iter().enumerate() {
            let mut expand_keys = Vec::new();
            if block_matches_entry(block, entry_id, &mut expand_keys) {
                if !row.live && row.work_steps > 0 && row.block_offset + pos < row.answer_from {
                    expand_keys.push(format!("steps:{}", row.turn_key).into());
                }
                return Some(EntryTarget { row_index, expand_keys });
            }
        }
    }
    fallback.map(|row_index| {
        let mut expand_keys = Vec::new();
        let row = &rows[row_index];
        // A thinking or tool-call entry that sits inside folded work steps should expand the fold when jumped to.
        if !row.live && row.work_steps > 0 && row.source.entries.first().is_none_or(|id| id.as_ref() != entry_id) {
            expand_keys.push(format!("steps:{}", row.turn_key).into());
        }
        EntryTarget { row_index, expand_keys }
    })
}

/// Format the compact search counter (`"3 / 12"`, `"3 / 200+"`, or empty when not applicable).
pub(super) fn format_match_counter(active: usize, total: usize, truncated: bool) -> String {
    if total == 0 {
        return String::new();
    }
    let current = active.min(total - 1) + 1;
    if truncated {
        format!("{current} / {total}+")
    } else {
        format!("{current} / {total}")
    }
}

impl ChatPane {
    /// Open (or re-focus) the inline in-chat search bar (`Ctrl+F`).
    pub fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.chat.is_none() || self.collab_visible {
            return;
        }
        self.outline_open = false;
        let was_open = self.search.open;
        self.search.open = true;
        let input = self.search.input.clone();
        input.update(cx, |state, cx| state.focus(window, cx));
        let query = self.search.input.read(cx).value().trim().to_owned();
        if !was_open {
            if !query.is_empty() {
                self.run_search_query(query, false, window, cx);
                return;
            }
        } else if !self.search.query.is_empty() && !self.search.matches.is_empty() {
            let entry_id = self.search.matches[self.search.active.min(self.search.matches.len() - 1)].entry_id.clone();
            self.jump_to_entry(entry_id, false, window, cx);
        }
        cx.notify();
    }

    /// Close the inline search bar, cancel pending searches, clear highlight, and return focus to the composer.
    pub fn close_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.search.open {
            return;
        }
        self.search.open = false;
        self.search.loading = false;
        self.search.matches.clear();
        self.search.truncated = false;
        self.search.active = 0;
        self.search.task = None;
        self.search.seq = self.search.seq.wrapping_add(1);
        self.highlighted_entry = None;
        self.pending_jump = None;
        self.focus_composer(window, cx);
        cx.notify();
    }

    /// Toggle the Turn Timeline / Outline popover for the active chat.
    pub fn toggle_outline(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.chat.is_none() || self.collab_visible {
            return;
        }
        self.outline_open = !self.outline_open;
        if self.outline_open {
            self.outline_scroll.scroll_to_item(0);
        }
        cx.notify();
    }

    /// Clear in-chat search & outline state when switching to another chat.
    pub(super) fn reset_search_and_outline(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.open = false;
        self.search.query.clear();
        self.search.matches.clear();
        self.search.truncated = false;
        self.search.active = 0;
        self.search.loading = false;
        self.search.task = None;
        self.search.seq = self.search.seq.wrapping_add(1);
        self.search.suppress_change = true;
        self.search.input.update(cx, |state, cx| state.set_value("", window, cx));
        self.search.suppress_change = false;
        self.outline_open = false;
        self.highlighted_entry = None;
        self.pending_jump = None;
    }

    /// Keep the search input placeholder localized when language preferences change.
    pub(super) fn update_search_placeholder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let placeholder = tr(cx, "chat.searchPlaceholder");
        self.search.input.update(cx, |state, cx| state.set_placeholder(placeholder, window, cx));
    }

    /// Handle Escape inside the in-chat search input or while the outline popover is open.
    pub(super) fn intercept_search_and_outline(&mut self, keystroke: &Keystroke, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if keystroke.key == "escape" && !keystroke.modifiers.modified() {
            if self.outline_open {
                self.outline_open = false;
                cx.stop_propagation();
                cx.notify();
                return true;
            }
            if self.search.open && self.search.input.read(cx).focus_handle(cx).is_focused(window) {
                self.close_search(window, cx);
                cx.stop_propagation();
                return true;
            }
        }
        false
    }

    /// Debounced `sessions.searchEntries` trigger whenever the search query text changes.
    fn on_search_input_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.search.input.read(cx).value().trim().to_owned();
        self.run_search_query(query, true, window, cx);
    }

    /// Execute `sessions.searchEntries` for `query` (optionally debounced) with monotonic sequence cancellation.
    fn run_search_query(&mut self, query: String, debounce: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.search.seq = self.search.seq.wrapping_add(1);
        let seq = self.search.seq;
        self.search.query = query.clone();
        if query.is_empty() {
            self.search.task = None;
            self.search.loading = false;
            self.search.matches.clear();
            self.search.truncated = false;
            self.search.active = 0;
            self.highlighted_entry = None;
            self.pending_jump = None;
            cx.notify();
            return;
        }
        let Some(session_id) = self.session_id(cx) else { return };
        self.search.loading = true;
        let store = self.store.clone();
        self.search.task = Some(cx.spawn_in(window, async move |this: WeakEntity<Self>, cx: &mut AsyncWindowContext| {
            if debounce {
                cx.background_executor().timer(SEARCH_DEBOUNCE).await;
            }
            let still_current = this.read_with(cx, |this, cx| this.search.seq == seq && this.session_id(cx).as_deref() == Some(session_id.as_str())).unwrap_or(false);
            if !still_current {
                return;
            }
            let task = store.update(cx, |store, cx| store.search_entries(&session_id, &query, SEARCH_RESULT_LIMIT, cx));
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.search.seq != seq || this.session_id(cx).as_deref() != Some(session_id.as_str()) {
                    return;
                }
                this.search.loading = false;
                match result {
                    Ok(response) => {
                        this.search.matches = response.matches;
                        this.search.truncated = response.truncated;
                        this.search.active = 0;
                        if let Some(first) = this.search.matches.first() {
                            let target_id = first.entry_id.clone();
                            this.jump_to_entry(target_id, false, window, cx);
                        } else {
                            this.highlighted_entry = None;
                            this.pending_jump = None;
                        }
                    }
                    Err(error) => {
                        this.search.matches.clear();
                        this.search.truncated = false;
                        window.push_notification(Notification::error(crate::ui::error_text(cx, &error)), cx);
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Move to the next (`+1`) or previous (`-1`) search match and jump to it, keeping keyboard focus in the search box.
    pub(super) fn step_search(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let len = self.search.matches.len();
        if len == 0 {
            return;
        }
        let next = (self.search.active as isize + delta).rem_euclid(len as isize) as usize;
        self.search.active = next;
        let entry_id = self.search.matches[next].entry_id.clone();
        self.jump_to_entry(entry_id, false, window, cx);
        if self.search.open {
            self.search.input.update(cx, |state, cx| state.focus(window, cx));
        }
        cx.notify();
    }

    /// Jump to `entry_id`: scroll directly when already in `self.rows`, or load a centered `around` window
    /// from the Host via `sessions.history` and scroll once rebuilt.
    pub(super) fn jump_to_entry(&mut self, entry_id: String, close_outline: bool, window: &mut Window, cx: &mut Context<Self>) {
        if close_outline {
            self.outline_open = false;
        }
        self.highlighted_entry = Some(SharedString::from(entry_id.clone()));
        if self.scroll_to_loaded_entry(&entry_id, cx) {
            self.pending_jump = None;
            return;
        }
        let Some(session_id) = self.session_id(cx) else { return };
        self.pending_jump = Some(PendingJump::LoadingAround(entry_id.clone()));
        let task = self.store.update(cx, |store, cx| store.load_around(&session_id, entry_id.clone(), cx));
        cx.spawn_in(window, async move |this: WeakEntity<Self>, cx: &mut AsyncWindowContext| {
            match task.await {
                Ok(true) => {}
                Ok(false) => {
                    // Snapshot `sessions.get` was in flight; wait for it to settle before deciding whether `around` is needed.
                    let _ = this.update(cx, |this, cx| {
                        if this.pending_jump.as_ref().is_some_and(|p| p.entry_id() == entry_id.as_str()) {
                            this.pending_jump = Some(PendingJump::WaitingForFetch(entry_id.clone()));
                            this.resolve_pending_jump(cx);
                        }
                    });
                }
                Err(error) => {
                    let _ = this.update_in(cx, |this, window, cx| {
                        if this.pending_jump.as_ref().is_some_and(|p| p.entry_id() == entry_id.as_str()) {
                            this.pending_jump = None;
                        }
                        let msg = trf(cx, "chat.searchJumpFailed", &[("message", &crate::ui::error_text(cx, &error))]);
                        window.push_notification(Notification::error(msg), cx);
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    /// Resolve a pending jump after `rebuild_rows` finishes (scrolling immediately if present, or issuing one
    /// deferred `load_around` once an in-flight `sessions.get` completes).
    pub(super) fn resolve_pending_jump(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(pending) = self.pending_jump.clone() else {
            return false;
        };
        if self.scroll_to_loaded_entry(pending.entry_id(), cx) {
            self.pending_jump = None;
            return true;
        }
        if let PendingJump::WaitingForFetch(entry_id) = pending
            && let Some(chat) = &self.chat
            && !chat.read(cx).fetching()
            && chat.read(cx).view.is_some()
            && let Some(session_id) = self.session_id(cx)
        {
            self.pending_jump = Some(PendingJump::LoadingAround(entry_id.clone()));
            let task = self.store.update(cx, |store, cx| store.load_around(&session_id, entry_id.clone(), cx));
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                if !matches!(task.await, Ok(true)) {
                    let _ = this.update(cx, |this, cx| {
                        if this.pending_jump.as_ref().is_some_and(|p| p.entry_id() == entry_id.as_str()) {
                            this.pending_jump = None;
                            cx.notify();
                        }
                    });
                }
            })
            .detach();
        }
        false
    }

    /// Scroll the transcript list to `entry_id` when it is present in `self.rows`, expanding any collapsed step fold.
    pub(super) fn scroll_to_loaded_entry(&mut self, entry_id: &str, cx: &mut Context<Self>) -> bool {
        let Some(target) = find_row_for_entry(&self.rows, entry_id) else {
            return false;
        };
        if !target.expand_keys.is_empty() {
            let mut expanded: HashSet<SharedString> = (*self.expanded).clone();
            let mut changed = false;
            for key in &target.expand_keys {
                if expanded.insert(key.clone()) {
                    changed = true;
                }
            }
            if changed {
                self.expanded = Rc::new(expanded);
                let turn_key = self.rows[target.row_index].turn_key.clone();
                if let Some(start) = self.rows.iter().position(|r| r.turn_key == turn_key) {
                    let mut end = start + 1;
                    while self.rows.get(end).is_some_and(|r| r.turn_key == turn_key) {
                        end += 1;
                    }
                    self.list.remeasure_items(self.header + start..self.header + end);
                }
            }
        }
        let item_ix = target.row_index + self.header;
        if item_ix < self.list.item_count() {
            self.list.set_follow_mode(FollowMode::Normal);
            self.list.scroll_to(ListOffset { item_ix, offset_in_item: px(0.) });
            self.scrolled_up = true;
        }
        cx.notify();
        true
    }

    /// Return to the live tail of the conversation (reloading the authoritative tail if viewing a detached window).
    pub(super) fn back_to_latest(&mut self, cx: &mut Context<Self>) {
        let detached = self.is_detached_tail(cx);
        self.pending_jump = None;
        self.anchor = None;
        if detached {
            self.highlighted_entry = None;
            if let Some(id) = self.session_id(cx) {
                self.store.update(cx, |store, cx| store.reload_latest(&id, cx));
            }
        }
        self.list.set_follow_mode(FollowMode::Tail);
        self.list.scroll_to_end();
        self.scrolled_up = false;
        cx.notify();
    }

    /// Whether the currently open chat view is inspecting an `around` slice detached from the live tail.
    pub(super) fn is_detached_tail(&self, cx: &App) -> bool {
        self.chat
            .as_ref()
            .and_then(|chat| chat.read(cx).view.as_ref().map(|v| v.detached_tail))
            .unwrap_or(false)
    }

    /// Render the inline in-chat search bar (`Ctrl+F`) at the top of `ChatPane`.
    pub(super) fn render_search_bar(&self, locale: Locale, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.search.open || self.chat.is_none() || self.collab_visible {
            return None;
        }
        let (border, secondary, muted_foreground, radius) = {
            let theme = cx.theme();
            (theme.border, theme.secondary, theme.muted_foreground, theme.radius)
        };
        let has_matches = !self.search.matches.is_empty();
        let status: SharedString = if self.search.loading {
            i18n::text(locale, "chat.searchLoading").into()
        } else if !self.search.query.is_empty() && !has_matches {
            i18n::text(locale, "chat.searchNoMatches").into()
        } else {
            format_match_counter(self.search.active, self.search.matches.len(), self.search.truncated).into()
        };
        let inner = h_flex()
            .w_full()
            .when(self.wide, |this| this.max_w(px(crate::ui::agent::COLUMN)))
            .px_3()
            .py_1p5()
            .gap_1p5()
            .items_center()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        Input::new(&self.search.input)
                            .small()
                            .cleanable(true)
                            .prefix(Icon::new(IconName::Search).xsmall().text_color(muted_foreground)),
                    ),
            )
            .when(!status.is_empty(), |this| {
                this.child(
                    div()
                        .flex_shrink_0()
                        .px_1p5()
                        .py_0p5()
                        .rounded(radius)
                        .text_xs()
                        .text_color(muted_foreground)
                        .child(status),
                )
            })
            .child(
                Button::new("chat-search-prev")
                    .ghost()
                    .xsmall()
                    .icon(IconName::ArrowUp)
                    .tooltip(i18n::text(locale, "chat.searchPrev"))
                    .disabled(!has_matches)
                    .on_click(cx.listener(|this, _, window, cx| this.step_search(-1, window, cx))),
            )
            .child(
                Button::new("chat-search-next")
                    .ghost()
                    .xsmall()
                    .icon(IconName::ArrowDown)
                    .tooltip(i18n::text(locale, "chat.searchNext"))
                    .disabled(!has_matches)
                    .on_click(cx.listener(|this, _, window, cx| this.step_search(1, window, cx))),
            )
            .child(
                Button::new("chat-search-close")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Close)
                    .tooltip(i18n::text(locale, "chat.searchClose"))
                    .on_click(cx.listener(|this, _, window, cx| this.close_search(window, cx))),
            );
        Some(
            h_flex()
                .w_full()
                .flex_shrink_0()
                .justify_center()
                .bg(secondary)
                .border_b_1()
                .border_color(border)
                .child(inner)
                .into_any_element(),
        )
    }

    /// Subtle banner displayed while viewing a detached historical `around` window.
    pub(super) fn render_detached_banner(&self, locale: Locale, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.is_detached_tail(cx) || self.collab_visible {
            return None;
        }
        let (border, muted, muted_foreground) = {
            let theme = cx.theme();
            (theme.border, theme.muted, theme.muted_foreground)
        };
        let row = h_flex()
            .w_full()
            .when(self.wide, |this| this.max_w(px(crate::ui::agent::COLUMN)))
            .px_3()
            .py_1()
            .gap_2()
            .items_center()
            .justify_between()
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .text_xs()
                    .text_color(muted_foreground)
                    .child(Icon::new(gpui_kit::assets::IconName::Clock).xsmall())
                    .child(i18n::text(locale, "chat.viewingHistoryBanner")),
            )
            .child(
                Button::new("detached-back-latest")
                    .outline()
                    .xsmall()
                    .icon(IconName::ArrowDown)
                    .label(i18n::text(locale, "chat.backToLatest"))
                    .on_click(cx.listener(|this, _, _, cx| this.back_to_latest(cx))),
            );
        Some(
            h_flex()
                .w_full()
                .flex_shrink_0()
                .justify_center()
                .bg(muted.opacity(0.6))
                .border_b_1()
                .border_color(border)
                .child(row)
                .into_any_element(),
        )
    }

    /// Render the floating Turn Timeline / Outline popover anchored at the top-right of `ChatPane`.
    pub(super) fn render_outline_popover(&self, locale: Locale, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.outline_open || self.collab_visible {
            return None;
        }
        let (anchors, truncated, earlier_count) = self
            .chat
            .as_ref()
            .and_then(|chat| {
                let view = chat.read(cx).view.as_ref()?;
                Some((
                    build_outline(&view.snapshot.entries, view.latest_compaction_id(), locale),
                    view.truncated,
                    view.earlier_count,
                ))
            })
            .unwrap_or_default();
        let (popover, border, radius_lg, radius, muted, muted_foreground, foreground, list_hover, list_active, primary, danger) = {
            let theme = cx.theme();
            (
                theme.popover,
                theme.border,
                theme.radius_lg,
                theme.radius,
                theme.muted,
                theme.muted_foreground,
                theme.foreground,
                theme.list_hover,
                theme.list_active,
                theme.primary,
                theme.danger,
            )
        };
        let highlighted = self.highlighted_entry.clone();
        let mut items: Vec<AnyElement> = Vec::with_capacity(anchors.len() + 1);
        if truncated {
            let hint: SharedString = match earlier_count.filter(|&n| n > 0) {
                Some(count) => i18n::format(locale, "chat.outlineEarlierHint", &[("count", &count)]).into(),
                None => i18n::text(locale, "chat.outlineEarlierHintUnknown").into(),
            };
            items.push(
                h_flex()
                    .w_full()
                    .px_2()
                    .py_1p5()
                    .mb_1()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .rounded(radius)
                    .bg(muted.opacity(0.6))
                    .child(div().flex_1().min_w_0().truncate().text_xs().text_color(muted_foreground).child(hint))
                    .child(
                        Button::new("outline-search-all")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Search)
                            .label(i18n::text(locale, "chat.outlineSearchAll"))
                            .on_click(cx.listener(|this, _, window, cx| this.open_search(window, cx))),
                    )
                    .into_any_element(),
            );
        }
        for (idx, anchor) in anchors.into_iter().enumerate() {
            let entry_id = anchor.entry_id.clone();
            let active = highlighted.as_deref() == Some(anchor.entry_id.as_str());
            let (badge, text_color) = match anchor.kind {
                OutlineKind::User { turn_number } => (
                    div()
                        .flex_shrink_0()
                        .px_1p5()
                        .py_0p5()
                        .rounded(radius)
                        .bg(muted)
                        .text_xs()
                        .text_color(muted_foreground)
                        .child(format!("#{turn_number}"))
                        .into_any_element(),
                    foreground,
                ),
                OutlineKind::Compaction { is_latest } => (
                    div()
                        .flex_shrink_0()
                        .px_1p5()
                        .py_0p5()
                        .rounded(radius)
                        .bg(if is_latest { primary.opacity(0.15) } else { muted })
                        .text_xs()
                        .text_color(if is_latest { primary } else { muted_foreground })
                        .child(i18n::text(
                            locale,
                            if is_latest { "chat.activeContextStartsHere" } else { "chat.outlineCompaction" },
                        ))
                        .into_any_element(),
                    muted_foreground,
                ),
                OutlineKind::Error => (
                    h_flex()
                        .flex_shrink_0()
                        .gap_1()
                        .items_center()
                        .px_1p5()
                        .py_0p5()
                        .rounded(radius)
                        .bg(danger.opacity(0.12))
                        .text_xs()
                        .text_color(danger)
                        .child(Icon::new(IconName::TriangleAlert).xsmall())
                        .child(i18n::text(locale, "chat.outlineError"))
                        .into_any_element(),
                    danger,
                ),
            };
            items.push(
                h_flex()
                    .id(("chat-outline-item", idx))
                    .w_full()
                    .px_2()
                    .py_1p5()
                    .gap_2()
                    .items_center()
                    .rounded(radius)
                    .cursor_pointer()
                    .when(active, |this| this.bg(list_active))
                    .hover(move |style| style.bg(list_hover))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        GlobalState::suppress_text_selection(cx);
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.jump_to_entry(entry_id.clone(), true, window, cx);
                    }))
                    .child(badge)
                    .child(div().flex_1().min_w_0().truncate().text_xs().text_color(text_color).child(anchor.label))
                    .into_any_element(),
            );
        }
        let empty = items.is_empty();
        let card = v_flex()
            .id("chat-outline-popover")
            .w(px(340.))
            .max_w(relative(0.92))
            .rounded(radius_lg)
            .border_1()
            .border_color(border)
            .bg(popover)
            .shadow_lg()
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                GlobalState::suppress_text_selection(cx);
                cx.stop_propagation();
            })
            .child(
                canvas(|bounds, _, cx| crate::web::mark_overlay_bounds(bounds, cx), |_, _, _, _| {})
                    .absolute()
                    .inset_0(),
            )
            .child(
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .text_xs()
                            .font_semibold()
                            .child(Icon::new(gpui_kit::assets::IconName::ListTree).xsmall().text_color(muted_foreground))
                            .child(i18n::text(locale, "chat.outline")),
                    )
                    .child(
                        Button::new("chat-outline-close")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.outline_open = false;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .relative()
                    .child(
                        v_flex()
                            .id("chat-outline-list")
                            .p_1p5()
                            .max_h(px(360.))
                            .overflow_y_scroll()
                            .track_scroll(&self.outline_scroll)
                            .gap_0p5()
                            .children(items)
                            .when(empty, |this| {
                                this.child(div().p_3().text_xs().text_color(muted_foreground).child(i18n::text(locale, "chat.outlineEmpty")))
                            }),
                    )
                    .vertical_scrollbar(&self.outline_scroll),
            );
        Some(
            div()
                .id("chat-outline-backdrop")
                .absolute()
                .inset_0()
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                    GlobalState::suppress_text_selection(cx);
                    cx.stop_propagation();
                    this.outline_open = false;
                    cx.notify();
                }))
                .child(div().absolute().top_2().right_3().child(card))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use ::core::prelude::v1::test;
    use serde_json::json;

    use super::*;
    use crate::store::chat::ChatView;
    use crate::ui::transcript::build_rows;

    #[test]
    fn build_outline_extracts_user_prompts_compactions_and_errors() {
        let entries: Vec<TranscriptEntry> = serde_json::from_value(json!([
            { "id": "u1", "kind": "user", "ts": 1, "text": "First question\nwith newline" },
            { "id": "a1", "kind": "assistant", "ts": 2, "message": {
                "content": [{ "type": "text", "text": "ok" }], "stopReason": "stop", "timestamp": 2
            }},
            { "id": "c1", "kind": "compaction", "ts": 3, "firstId": "u1", "lastId": "a1", "summary": "idx", "tokensBefore": 50000, "trigger": "auto", "request": { "mode": "recall" } },
            { "id": "u2", "kind": "user", "ts": 4, "text": "Second question" },
            { "id": "a2", "kind": "assistant", "ts": 5, "message": {
                "content": [], "stopReason": "error", "errorMessage": "Upstream 502 error", "timestamp": 5
            }},
            { "id": "n1", "kind": "notice", "ts": 6, "level": "error", "text": "Rate limited" }
        ]))
        .unwrap();

        let outline = build_outline(&entries, Some("c1"), Locale::En);
        assert_eq!(outline.len(), 5);
        assert_eq!(outline[0].entry_id, "u1");
        assert_eq!(outline[0].kind, OutlineKind::User { turn_number: 1 });
        assert_eq!(outline[0].label, "First question with newline");
        assert_eq!(outline[1].entry_id, "c1");
        assert_eq!(outline[1].kind, OutlineKind::Compaction { is_latest: true });
        assert_eq!(outline[2].entry_id, "u2");
        assert_eq!(outline[2].kind, OutlineKind::User { turn_number: 2 });
        assert_eq!(outline[3].entry_id, "a2");
        assert_eq!(outline[3].kind, OutlineKind::Error);
        assert_eq!(outline[3].label, "Upstream 502 error");
        assert_eq!(outline[4].entry_id, "n1");
        assert_eq!(outline[4].kind, OutlineKind::Error);
    }

    #[test]
    fn find_row_for_entry_targets_exact_chunk_and_expands_folded_steps() {
        let mut entries = vec![json!({ "id": "u1", "kind": "user", "ts": 1, "text": "run many tools" })];
        let mut calls = Vec::new();
        for i in 0..16 {
            calls.push(json!({ "type": "toolCall", "id": format!("tc{i}"), "name": "read", "arguments": { "file_path": format!("f{i}.rs") } }));
        }
        entries.push(json!({ "id": "a1", "kind": "assistant", "ts": 2, "message": {
            "content": calls, "stopReason": "toolUse", "timestamp": 2
        }}));
        for i in 0..16 {
            entries.push(json!({ "id": format!("tr{i}"), "kind": "toolResult", "ts": 3, "toolCallId": format!("tc{i}"), "toolName": "read", "content": [{ "type": "text", "text": "ok" }] }));
        }
        entries.push(json!({ "id": "a2", "kind": "assistant", "ts": 4, "message": {
            "content": [{ "type": "text", "text": "Final answer" }], "stopReason": "stop", "timestamp": 4
        }}));
        let view = ChatView::new(
            serde_json::from_value(json!({
                "summary": { "id": "s", "cwd": "/p", "title": "t", "status": "idle" },
                "entries": entries
            }))
            .unwrap(),
            true,
        );
        let rows = build_rows(&view, Locale::En);
        assert!(rows.len() >= 2, "16 tool calls + final text must split into >=2 chunks");

        // User prompt maps to chunk 0 with no step expansion needed.
        let u1 = find_row_for_entry(&rows, "u1").unwrap();
        assert_eq!(u1.row_index, 0);
        assert!(u1.expand_keys.is_empty());

        // Tool result #14 lives in chunk 1 (index 1) and sits before `answer_from`, so `steps:u1` is expanded.
        let tr14 = find_row_for_entry(&rows, "tr14").unwrap();
        assert_eq!(tr14.row_index, 1);
        assert_eq!(tr14.expand_keys, vec![SharedString::from("steps:u1")]);

        // Final answer text lives in chunk 1 and is NOT folded, so no step expansion is needed.
        let a2 = find_row_for_entry(&rows, "a2").unwrap();
        assert_eq!(a2.row_index, 1);
        assert!(a2.expand_keys.is_empty());
    }

    #[test]
    fn find_row_for_entry_targets_error_notice_thinking_and_tool_call_in_split_turn_chunks() {
        let mut entries = vec![json!({ "id": "u1", "kind": "user", "ts": 1, "text": "long split turn" })];
        // Chunk 0: 12 tool calls from `a1`.
        let calls_first: Vec<serde_json::Value> = (0..12)
            .map(|i| json!({ "type": "toolCall", "id": format!("tc{i}"), "name": "read", "arguments": { "file_path": format!("a{i}.rs") } }))
            .collect();
        entries.push(json!({ "id": "a1", "kind": "assistant", "ts": 2, "message": {
            "content": calls_first, "stopReason": "toolUse", "timestamp": 2
        }}));
        for i in 0..12 {
            entries.push(json!({ "id": format!("tr{i}"), "kind": "toolResult", "ts": 3, "toolCallId": format!("tc{i}"), "toolName": "read", "content": [{ "type": "text", "text": "ok" }] }));
        }
        // Chunk 1 (indices >= 12): thinking + toolCall from `a_think` (still work steps), then `a_err` (answer/error), then error `n_err`.
        entries.push(json!({ "id": "a_think", "kind": "assistant", "ts": 4, "message": {
            "content": [
                { "type": "thinking", "thinking": "deep reasoning in chunk 1" },
                { "type": "toolCall", "id": "tc12", "name": "read", "arguments": { "file_path": "deep.rs" } }
            ],
            "stopReason": "toolUse", "timestamp": 4
        }}));
        entries.push(json!({ "id": "tr12", "kind": "toolResult", "ts": 5, "toolCallId": "tc12", "toolName": "read", "content": [{ "type": "text", "text": "ok" }] }));
        entries.push(json!({ "id": "a_err", "kind": "assistant", "ts": 6, "message": {
            "content": [], "stopReason": "error", "errorMessage": "Backend 502", "timestamp": 6
        }}));
        entries.push(json!({ "id": "n_err", "kind": "notice", "ts": 7, "level": "error", "text": "Retry exhausted" }));

        let view = ChatView::new(
            serde_json::from_value(json!({
                "summary": { "id": "s", "cwd": "/p", "title": "t", "status": "idle" },
                "entries": entries
            }))
            .unwrap(),
            true,
        );
        let rows = build_rows(&view, Locale::En);
        assert!(rows.len() >= 2);

        // Thinking + toolCall entry in chunk 1 hits chunk 1 and expands `steps:u1` (it is before `answer_from`).
        let think_target = find_row_for_entry(&rows, "a_think").unwrap();
        assert_eq!(think_target.row_index, 1);
        assert_eq!(think_target.expand_keys, vec![SharedString::from("steps:u1")]);

        // Error assistant reply in chunk 1 hits chunk 1 and does NOT falsely expand folded work steps.
        let err_target = find_row_for_entry(&rows, "a_err").unwrap();
        assert_eq!(err_target.row_index, 1);
        assert!(err_target.expand_keys.is_empty(), "error answer should not expand folded work steps: {err_target:?}");

        // Error notice after the error reply in chunk 1 hits chunk 1 and does NOT expand folded work steps.
        let notice_target = find_row_for_entry(&rows, "n_err").unwrap();
        assert_eq!(notice_target.row_index, 1);
        assert!(notice_target.expand_keys.is_empty(), "trailing error notice should not expand folded work steps: {notice_target:?}");
    }

    #[test]
    fn format_match_counter_handles_normal_and_truncated() {
        assert_eq!(format_match_counter(0, 0, false), "");
        assert_eq!(format_match_counter(0, 5, false), "1 / 5");
        assert_eq!(format_match_counter(4, 5, false), "5 / 5");
        assert_eq!(format_match_counter(199, 200, true), "200 / 200+");
    }
}
