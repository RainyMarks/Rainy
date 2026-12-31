//! Native agent run loop, recovery/retry waiting, context compaction, and `run::Hooks` glue for [`Session`].

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use rainy_protocol::chat::{AssistantMessage, ContextUsage, RetryWait, TranscriptEntry, UsageSummary};
use serde_json::Value;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::super::budget::{Budget, calibration_key, estimate_added, estimate_messages_incremental, resolve_budget};
use super::super::compaction::{self, CompactionRequest, SHARED_CACHE_WINDOW_MS, Strategy, add_usage};
use super::super::context::{Item, build_context, cleared_ids};
use super::super::hooks;
use super::super::llm::{self, Message, context_overflow};
use super::super::models::Resolved;
use super::super::orchestrate::Phase;
use super::super::retry::{self, AUTO_RETRIES, is_passing_failure};
use super::super::run::{self, Blocked, Event, Hooks, State};
use super::super::swarm::TurnEnd;
use super::super::tools::ToolOutput;
use super::messaging::settle_steering;
use super::{Inner, Meta, RunInfo, Session, StartGuard, busy, fallback_title, is_busy, jitter, no_model, request_key, take_queued, tool_style};
use crate::error::{HostError, HostResult};
use crate::locale::l;
use crate::text::now_ms;

impl Session {
    /// Compact the chat now (`/compact`); a message for the user.
    pub async fn compact_now(self: &Arc<Self>) -> HostResult<String> {
        if self.chat().external_backend.is_some() {
            return Err(HostError::invalid(l(
                "外部 Agent 对话的上下文压缩由外部 CLI 自行处理。",
                "Context compaction for external agent chats is managed by the external CLI.",
            )));
        }
        let resolved = self.resolved().ok_or_else(no_model)?;
        let cancel = CancellationToken::new();
        let (entries_before, previous_status) = {
            let mut inner = self.inner.lock().unwrap();
            if inner.closing {
                return Err(HostError::new("closed", l("对话正在关闭。", "This chat is closing.")));
            }
            if is_busy(&inner) {
                return Err(busy("请等待当前任务结束后再压缩。", "Wait for the current task to finish before compacting."));
            }
            let prev = inner.status;
            inner.status = "compacting";
            inner.compact_cancel = Some(cancel.clone());
            (Arc::clone(&inner.entries), prev)
        };
        let before = build_context(&entries_before).len();
        drop(entries_before);
        self.publish_state();
        self.services.rpc.emit("sessions.changed", self.summary());
        let result = self.compact(&resolved, "manual", Some(cancel.clone()), None).await;
        // A message sent while compacting was queued; it starts now, claimed under the same lock as the status change.
        let next = {
            let mut inner = self.inner.lock().unwrap();
            inner.compact_cancel = None;
            if inner.status == "compacting" {
                inner.status = if previous_status == "error" && inner.error.is_some() { "error" } else { "idle" };
            }
            let next = if inner.closing || is_busy(&inner) { None } else { take_queued(&mut inner) };
            if next.is_some() {
                inner.starting = true;
            }
            next
        };
        self.publish_state();
        self.services.rpc.emit("sessions.changed", self.summary());
        if let Some(prompts) = next {
            let this = self.clone();
            tokio::spawn(async move {
                let guard = StartGuard::new(&this);
                if let Err(error) = this.start_run_claimed(prompts, guard).await {
                    log::warn!("[chat {}] starting the message queued during compaction failed: {error}", this.id);
                }
            });
        }
        let Some(TranscriptEntry::Compaction { tokens_before, .. }) = result? else {
            if cancel.is_cancelled() {
                return Err(HostError::new("aborted", l("已取消压缩。", "Compaction cancelled.")));
            }
            return Ok(l("还没有可以压缩的历史。", "There is no history to compact yet."));
        };
        let entries_after = Arc::clone(&self.inner.lock().unwrap().entries);
        let after = build_context(&entries_after).len();
        let items = (before + 1).saturating_sub(after);
        Ok(l(&format!("已压缩 {items} 条历史（约 {tokens_before} tokens）。"), &format!("Compacted {items} history items (~{tokens_before} tokens).")))
    }

    /// Prepare the initial state of one run iteration (used both when starting fresh and when continuing seamlessly
    /// into the next queued message inside the same `drive` task).
    pub(super) async fn prepare_run(self: &Arc<Self>, prompts: Vec<(Message, Meta)>) -> HostResult<(State, Vec<(Message, Meta)>, Resolved, HashSet<String>, CancellationToken)> {
        if self.inner.lock().unwrap().closing {
            return Err(HostError::new("closed", l("对话正在关闭。", "This chat is closing.")));
        }
        self.services.activity.assert_can_start()?;
        let resolved = self.resolved().ok_or_else(no_model)?;
        let first_text = prompts.first().and_then(|(_, meta)| if let Meta::User { text, .. } = meta { Some(text.clone()) } else { None });
        if self.chat().title.is_empty() {
            let chat = self.services.store.set_default_title(&self.id, &fallback_title(first_text.as_deref().unwrap_or_default())).await?;
            self.inner.lock().unwrap().chat = chat;
        }
        // A new message keeps what the agent changed before it, unless the user keeps or undoes each change.
        if first_text.is_some() && self.services.settings.prefs().get("autoKeepChanges").and_then(Value::as_bool) == Some(true) {
            let ids: Vec<String> = self.pending_changes().await.into_iter().flat_map(|group| group.calls.into_iter().map(|call| call.id)).collect();
            if let Err(error) = self.keep(&ids).await {
                log::warn!("[review] {error}");
            }
        }
        let reset_phase = {
            let mut inner = self.inner.lock().unwrap();
            let reset = if first_text.is_some() {
                let changed = inner.phase != Phase::Plan || inner.phase_note.is_some();
                inner.phase = Phase::Plan;
                inner.tool_errors = 0;
                inner.phase_note = None;
                changed
            } else {
                false
            };
            inner.phase_sent = Some(inner.phase);
            reset
        };
        if reset_phase {
            self.persist_orchestrate_phase(Phase::Plan, None);
        }
        let injections = self.first_request_context(&resolved).await?;
        let tools = self.tools();
        let mcp_tools: HashSet<String> = self.services.mcp.tools(None).iter().map(|tool| tool.spec().name.clone()).collect();
        let system = self.system_prompt(&tools);
        let cancel = CancellationToken::new();
        let entries = {
            let mut inner = self.inner.lock().unwrap();
            if inner.closing {
                return Err(HostError::new("closed", l("对话正在关闭。", "This chat is closing.")));
            }
            inner.run = Some(RunInfo {
                started: now_ms(),
                from: inner.entries.len(),
                requests: 0,
                usage: UsageSummary::default(),
                aborted: false,
                overflow_retried: false,
                retries: 0,
                cancel: cancel.clone(),
            });
            inner.error = None;
            Arc::clone(&inner.entries)
        };
        let messages: Vec<Message> = build_context(&entries).into_iter().map(|item| item.message).collect();
        drop(entries);
        self.set_status("running");
        self.services.memory.interrupt();
        let state = State {
            model: resolved.model.clone(),
            reasoning: resolved.thinking,
            system,
            tools,
            messages,
            session_id: Some(self.id.clone()),
            api_key: self.services.models.api_key(&resolved.setup.provider),
            thread: Some(self.thread.clone()),
        };
        let prompts: Vec<(Message, Meta)> = prompts.into_iter().chain(injections).collect();
        Ok((state, prompts, resolved, mcp_tools, cancel))
    }

    /// Abort startup/continuation cleanly when preparation fails: clears any stranded queue items so the session
    /// never returns to `idle`/`error` with zombie queued messages.
    pub(super) fn abort_pending_after_prepare_error(&self, error_message: String) {
        let changed = {
            let mut inner = self.inner.lock().unwrap();
            inner.run = None;
            inner.starting = false;
            inner.queue.clear();
            inner.pending.clear();
            inner.steering.clear();
            let target = if inner.closing {
                "idle"
            } else {
                inner.error = Some(error_message);
                "error"
            };
            let changed = inner.status != target;
            inner.status = target;
            changed
        };
        self.publish_state();
        if changed {
            self.services.rpc.emit("sessions.changed", self.summary());
        }
    }

    /// Launch a run after the caller has atomically set `Inner::starting = true`.
    pub(super) async fn start_run_claimed(self: &Arc<Self>, prompts: Vec<(Message, Meta)>, guard: StartGuard<'_>) -> HostResult<()> {
        match self.prepare_run(prompts).await {
            Ok((state, prompts, resolved, mcp_tools, cancel)) => {
                // Keep lock order `inner -> task` so `drive` cannot finish or race ahead before `task` is recorded
                // and `starting` is cleared, and re-check `closing` atomically before spawning.
                let closed = {
                    let mut inner = self.inner.lock().unwrap();
                    if inner.closing {
                        inner.run = None;
                        inner.starting = false;
                        inner.queue.clear();
                        inner.pending.clear();
                        inner.steering.clear();
                        inner.status = "idle";
                        true
                    } else {
                        let this = self.clone();
                        let task = tokio::spawn(async move { this.drive(state, prompts, resolved, mcp_tools, cancel).await });
                        *self.task.lock().unwrap() = Some(task);
                        inner.starting = false;
                        false
                    }
                };
                guard.disarm();
                if closed {
                    self.publish_state();
                    self.services.rpc.emit("sessions.changed", self.summary());
                    return Err(HostError::new("closed", l("对话正在关闭。", "This chat is closing.")));
                }
                Ok(())
            }
            Err(error) => {
                // Atomically spawn a relay for any concurrent queued message under `inner -> task`, or clear `starting`.
                let mut inner = self.inner.lock().unwrap();
                if inner.closing {
                    inner.run = None;
                    inner.starting = false;
                    inner.queue.clear();
                    inner.pending.clear();
                    inner.steering.clear();
                    inner.status = "idle";
                } else {
                    let next_id = inner.queue.iter().find(|item| inner.pending.contains_key(&item.id)).map(|item| item.id.clone());
                    let next = next_id.and_then(|id| {
                        inner.queue.retain(|item| item.id != id);
                        inner.pending.remove(&id)
                    });
                    if let Some(next_messages) = next {
                        let this = self.clone();
                        // Keep `inner.starting = true` until `relay` either finishes `prepare_run` or cleans up.
                        let relay = tokio::spawn(async move {
                            let relay_guard = StartGuard::new(&this);
                            match this.prepare_run(next_messages).await {
                                Ok((state, prompts, resolved, mcp_tools, cancel)) => {
                                    let closed = {
                                        let mut inner = this.inner.lock().unwrap();
                                        inner.starting = false;
                                        if inner.closing {
                                            inner.run = None;
                                            inner.queue.clear();
                                            inner.pending.clear();
                                            inner.steering.clear();
                                            inner.status = "idle";
                                            true
                                        } else {
                                            false
                                        }
                                    };
                                    relay_guard.disarm();
                                    if closed {
                                        this.publish_state();
                                        this.services.rpc.emit("sessions.changed", this.summary());
                                    } else {
                                        this.drive(state, prompts, resolved, mcp_tools, cancel).await;
                                    }
                                }
                                Err(relay_err) => {
                                    relay_guard.disarm();
                                    this.abort_pending_after_prepare_error(relay_err.message);
                                }
                            }
                        });
                        *self.task.lock().unwrap() = Some(relay);
                    } else {
                        inner.run = None;
                        inner.starting = false;
                        if inner.status == "running" {
                            inner.status = if inner.error.is_some() { "error" } else { "idle" };
                        }
                    }
                }
                drop(inner);
                guard.disarm();
                self.publish_state();
                Err(error)
            }
        }
    }

    async fn drive(self: Arc<Self>, mut state: State, mut prompts: Vec<(Message, Meta)>, mut resolved: Resolved, mut mcp_tools: HashSet<String>, mut cancel: CancellationToken) {
        loop {
            let hooks = RunHooks { session: self.clone(), mcp_tools, resolved: resolved.clone() };
            loop {
                run::run(&self.services.models.llm, &mut state, std::mem::take(&mut prompts), &hooks, &cancel).await;
                if !self.recover(&resolved, &mut state).await {
                    break;
                }
            }
            match self.finish_run(&resolved).await {
                Some(next_messages) => {
                    let guard = StartGuard::new(&self);
                    match self.prepare_run(next_messages).await {
                        Ok((next_state, next_prompts, next_resolved, next_mcp, next_cancel)) => {
                            let closed = {
                                let mut inner = self.inner.lock().unwrap();
                                inner.starting = false;
                                if inner.closing {
                                    inner.run = None;
                                    inner.queue.clear();
                                    inner.pending.clear();
                                    inner.steering.clear();
                                    inner.status = "idle";
                                    true
                                } else {
                                    false
                                }
                            };
                            guard.disarm();
                            if closed {
                                self.publish_state();
                                self.services.rpc.emit("sessions.changed", self.summary());
                                break;
                            }
                            state = next_state;
                            prompts = next_prompts;
                            resolved = next_resolved;
                            mcp_tools = next_mcp;
                            cancel = next_cancel;
                        }
                        Err(error) => {
                            guard.disarm();
                            self.abort_pending_after_prepare_error(error.message);
                            break;
                        }
                    }
                }
                None => break,
            }
        }
    }

    /// After a failed request: compact and ask again when the context overflowed, or wait and ask again when the
    /// failure is passing. Whether the run continues.
    async fn recover(&self, resolved: &Resolved, state: &mut State) -> bool {
        let last = |inner: &Inner| {
            inner.entries.iter().enumerate().rev().find_map(|(index, entry)| if let TranscriptEntry::Assistant { message, .. } = entry { Some((index, message.clone())) } else { None })
        };
        let (overflow, run_cancel, last) = {
            let mut inner = self.inner.lock().unwrap();
            let last = last(&inner);
            let Some(run) = &mut inner.run else { return false };
            // Only a failed request is compacted and asked again (3.x); a reply that ended normally keeps the chat.
            let overflow = !run.aborted
                && !run.overflow_retried
                && last.as_ref().is_some_and(|(_, message)| message.stop_reason == "error" && context_overflow(message, resolved.model.context_window));
            if overflow {
                run.overflow_retried = true;
            }
            (overflow, run.cancel.clone(), last)
        };
        // The provider refused the request as too long, so it counts as filling the whole window.
        let budget = resolve_budget(resolved.model.context_window, Some(resolved.model.max_tokens));
        if overflow
            && let Ok(budget) = budget
            && matches!(self.free_context(resolved, &budget, budget.context_window, "overflow", Some(run_cancel), None).await, Ok(true))
        {
            self.notice("overflow-retry", l("上下文超出模型窗口，已自动压缩并重试。", "The context exceeded the model window, so the chat was compacted and the request retried.")).await;
            if self.resume(state, true) {
                return true;
            }
        }
        let Some((index, message)) = last else { return false };
        let attempt = {
            let mut inner = self.inner.lock().unwrap();
            let Some(run) = &mut inner.run else { return false };
            if run.aborted || run.retries >= AUTO_RETRIES || index < run.from || !is_passing_failure(&message) {
                return false;
            }
            run.retries + 1
        };
        let reason = message.error_message.clone().unwrap_or_default();
        let Some(wait) = retry::delay(attempt, &reason, jitter()) else { return false };
        if let Some(run) = &mut self.inner.lock().unwrap().run {
            run.retries = attempt;
        }
        let go = self.wait_to_retry(RetryWait { attempt, max: AUTO_RETRIES, at: (now_ms() + wait) as f64, reason }).await;
        if !go || self.inner.lock().unwrap().run.as_ref().is_none_or(|run| run.aborted) {
            return false;
        }
        self.notice("auto-retry", l(&format!("请求失败，已自动重试（第 {attempt} 次）。"), &format!("The request failed, so it was retried automatically (attempt {attempt})."))).await;
        // Preserve `inner.reported` on transient network retries when no compaction/clearing occurred;
        // `Reported::covers` already validates prefix timestamps, system prompt length, and tool count.
        self.resume(state, false)
    }

    /// Ask again from the transcript as it stands; whether there is anything to ask (not when it ends with a reply).
    fn resume(&self, state: &mut State, clear_reported: bool) -> bool {
        let entries = Arc::clone(&self.inner.lock().unwrap().entries);
        let history: Vec<Message> = build_context(&entries).into_iter().map(|item| item.message).collect();
        drop(entries);
        if matches!(history.last(), Some(Message::Assistant(_))) {
            return false;
        }
        state.tools = self.tools();
        state.system = self.system_prompt(&state.tools);
        state.messages = history;
        if clear_reported {
            let mut inner = self.inner.lock().unwrap();
            inner.reported = None;
            inner.last_estimate_prefix = None;
        }
        true
    }

    /// Wait for an automatic retry while the page shows a countdown: `true` to retry (time is up, or [`Self::retry`]
    /// asked for it now), `false` when the run was stopped.
    pub(super) async fn wait_to_retry(&self, wait: RetryWait) -> bool {
        let (wake, woken) = oneshot::channel();
        let delay = Duration::from_millis((wait.at as u64).saturating_sub(now_ms()));
        let run_cancel = {
            let mut inner = self.inner.lock().unwrap();
            let Some(run) = &inner.run else { return false };
            if run.aborted || run.cancel.is_cancelled() || inner.closing {
                return false;
            }
            let cancel = run.cancel.clone();
            inner.retry_wake = Some(wake);
            inner.retry_wait = Some(wait);
            cancel
        };
        self.publish_state();
        let go = tokio::select! {
            _ = tokio::time::sleep(delay) => true,
            answer = woken => answer.unwrap_or(false),
            () = run_cancel.cancelled() => false,
        };
        {
            let mut inner = self.inner.lock().unwrap();
            inner.retry_wake = None;
            inner.retry_wait = None;
        }
        self.publish_state();
        go
    }

    /// Finish one run iteration and return the next queued message batch to run inside the same task, or `None` once
    /// the session transitions atomically to `idle`/`error` (eliminating `finish_run` → `start_next` vs `send`/`close` races).
    pub(super) async fn finish_run(self: &Arc<Self>, resolved: &Resolved) -> Option<Vec<(Message, Meta)>> {
        let run = {
            let mut inner = self.inner.lock().unwrap();
            inner.streaming = None;
            inner.stream_sent = None;
            inner.running_tools.clear();
            inner.stop_after_step = false;
            inner.refused.clear();
            let run = inner.run.take();
            // Read now: once the next queued turn starts, the transcript's tail is no longer this turn's.
            let (reply, failure) = run.as_ref().map(|run| turn_outcome(&inner.entries[run.from.min(inner.entries.len())..])).unwrap_or_default();
            let (steering, inner) = (std::mem::take(&mut inner.steering), &mut *inner);
            settle_steering(steering, &mut inner.queue, &mut inner.pending, run.as_ref().is_some_and(|run| run.aborted));
            (run, reply, failure)
        };
        let (run, reply, failure) = run;
        let aborted = run.as_ref().is_some_and(|run| run.aborted);
        // A stopped turn's requests were paid for too: the swarm's budget counts them.
        let turn_usage = run.as_ref().filter(|r| r.requests > 0).map(|r| r.usage.clone());
        let turn_end = TurnEnd { aborted, usage: turn_usage, reply, failure };
        if let Some(run) = run {
            if run.aborted {
                self.notice("stopped", l("已停止。", "Stopped.")).await;
            } else if run.requests > 0 {
                self.append(TranscriptEntry::Turn {
                    id: uuid::Uuid::new_v4().to_string(),
                    ts: now_ms() as f64,
                    duration_ms: now_ms().saturating_sub(run.started) as f64,
                    usage: run.usage,
                    provider: resolved.setup.provider.clone(),
                    model: resolved.setup.model.clone(),
                    requests: f64::from(run.requests),
                })
                .await;
                let (memory, id, workspace) = (self.services.memory.clone(), self.id.clone(), self.chat().workspace_id);
                tokio::spawn(async move {
                    if let Err(error) = memory.turn_completed(&id, workspace.as_deref()).await {
                        log::warn!("[memory] {error}");
                    }
                });
            }
        }
        // Run declarative `Stop` hooks (trusted project + global), cancelled immediately if `close()`/`abort()` fires.
        if !self.inner.lock().unwrap().closing {
            let stop_rules = self.effective_hooks();
            if stop_rules.iter().any(|r| r.enabled && r.event == "Stop") {
                let stop_cancel = CancellationToken::new();
                {
                    let mut inner = self.inner.lock().unwrap();
                    if inner.closing {
                        stop_cancel.cancel();
                    } else {
                        inner.stop_cancel = Some(stop_cancel.clone());
                    }
                }
                if !stop_cancel.is_cancelled() {
                    let ctx = self.hook_context();
                    hooks::run_stop_cancellable(&stop_rules, &ctx, aborted, Some(&stop_cancel)).await;
                }
                self.inner.lock().unwrap().stop_cancel = None;
            }
        }
        self.services.memory.resume();
        self.services.model_activity.store(now_ms(), Ordering::SeqCst);

        // Decide atomically whether any queued message awaits (including a message sent after `abort()` cleared old queues)
        // before transitioning to `idle`/`error` under the same lock so no concurrent `send()` can be stranded.
        let (next, transitioned) = {
            let mut inner = self.inner.lock().unwrap();
            super::messaging::finish_collaboration(&mut inner, aborted, &turn_end.reply, turn_end.failure.as_deref());
            let next = if inner.closing { None } else { take_queued(&mut inner) };
            if next.is_some() {
                inner.starting = true;
                (next, false)
            } else {
                let target = if inner.error.is_some() { "error" } else { "idle" };
                let changed = inner.status != target;
                inner.status = target;
                (None, changed)
            }
        };

        if next.is_some() {
            self.publish_state();
            if self.chat().swarm.is_some() {
                let (hub, chat) = (self.services.swarm.clone(), self.chat());
                tokio::spawn(async move { hub.turn_ended(&chat, turn_end).await });
            }
            return next;
        }

        if transitioned {
            self.publish_state();
            self.services.rpc.emit("sessions.changed", self.summary());
        }
        if self.chat().swarm.is_some() {
            let (hub, chat) = (self.services.swarm.clone(), self.chat());
            tokio::spawn(async move { hub.turn_ended(&chat, turn_end).await });
        }
        let _ = self.services.trim_history.try_send(());
        None
    }

    pub(super) async fn prepare_request(&self, initial: &Resolved, state: &mut State, cancel: &CancellationToken) {
        // The chat's model may have changed since the run started; another family works with other tools and text.
        let latest = self.request_resolved().unwrap_or_else(|| initial.clone());
        let orchestrated = self.chat().orchestrate.is_some();
        let phase_changed = {
            let mut inner = self.inner.lock().unwrap();
            let phase = inner.phase;
            inner.phase_sent.replace(phase) != Some(phase) && orchestrated
        };
        let refit = phase_changed || latest.model.id != state.model.id || tool_style(&latest.model) != tool_style(&state.model);
        state.model = latest.model.clone();
        if refit {
            state.tools = self.tools();
            state.system = self.system_prompt(&state.tools);
            let mut inner = self.inner.lock().unwrap();
            inner.reported = None;
            inner.last_estimate_prefix = None;
        }
        // Defer mid-turn thinking-level changes on `openai-responses` until the next user turn: DeepSeek and
        // reasoning-aware Responses endpoints reject prior tool-call turns in the active turn that lack `reasoning_text`
        // (HTTP 400), and toggling mid-turn also busts the prompt cache.
        let mid_turn = state
            .messages
            .iter()
            .rposition(|message| matches!(message, Message::User { .. }))
            .is_some_and(|last_user| state.messages[last_user + 1..].iter().any(|message| matches!(message, Message::Assistant(_))));
        if refit || state.model.api != llm::Api::Responses || !mid_turn {
            state.reasoning = latest.thinking;
        }
        state.api_key = self.services.models.api_key(&latest.setup.provider);
        let Ok(budget) = resolve_budget(state.model.context_window, Some(state.model.max_tokens)) else { return };
        let specs = state.specs();
        let model_key = calibration_key(&state.model, state.reasoning);
        let prev_prefix = self.inner.lock().unwrap().last_estimate_prefix;
        let (estimate, next_prefix) = estimate_messages_incremental(&state.system, &specs, &state.messages, prev_prefix.as_ref());
        let (ratio, running, reported) = {
            let mut inner = self.inner.lock().unwrap();
            inner.last_estimate = estimate;
            inner.last_estimate_prefix = next_prefix;
            inner.last_model_key = model_key.clone();
            inner.last_sent = (state.messages.len(), state.system.len(), specs.len());
            (inner.calibration.factor_for(&model_key), inner.run.is_some(), inner.reported)
        };
        let mut tokens = match reported.as_ref().filter(|reported| reported.covers(&state.system, &specs, &state.messages)) {
            Some(reported) => reported.tokens + (estimate_added(&state.messages[reported.covered..]) as f64 * ratio).ceil() as u64,
            None => (estimate as f64 * ratio).ceil() as u64,
        };
        let key = request_key(&state.model, state.reasoning);
        if tokens >= budget.compact_at && running {
            let mut effective = latest.clone();
            effective.thinking = state.reasoning;
            match self.free_context(&effective, &budget, tokens, "auto", Some(cancel.clone()), Some(&state.messages)).await {
                Ok(true) => {
                    let entries = Arc::clone(&self.inner.lock().unwrap().entries);
                    let rebuilt: Vec<Message> = build_context(&entries).into_iter().map(|item| item.message).collect();
                    drop(entries);
                    let (estimate, next_prefix) = estimate_messages_incremental(&state.system, &specs, &rebuilt, None);
                    tokens = (estimate as f64 * ratio).ceil() as u64;
                    let mut inner = self.inner.lock().unwrap();
                    inner.last_estimate = estimate;
                    inner.last_estimate_prefix = next_prefix;
                    inner.last_sent = (rebuilt.len(), state.system.len(), specs.len());
                    inner.reported = None;
                    state.messages = rebuilt;
                }
                Ok(false) => {}
                Err(error) => log::warn!("[chat {}] freeing context failed: {error}", self.id),
            }
        }
        {
            let mut inner = self.inner.lock().unwrap();
            inner.context = Some(ContextUsage {
                tokens: tokens as f64,
                context_window: budget.context_window as f64,
                input_limit: budget.input_limit as f64,
                output_tokens: budget.output_tokens as f64,
                compact_at: budget.compact_at as f64,
                kind: "estimated".into(),
            });
            inner.last_request = Some((now_ms(), key));
        }
        self.publish_state();
    }

    /// How this chat compacts a span: the `contextStrategy` preference.
    fn strategy(&self) -> Strategy {
        Strategy::from_pref(self.services.settings.prefs().get("contextStrategy").and_then(Value::as_str))
    }

    /// Free context once the chat nears its window (`tokens` expected): clear old tool outputs, oldest first, when
    /// clearing brings context below [`compaction::clear_target_ceiling`] (80% under `Strategy::Summary`, 45% under
    /// `Strategy::Recall` so zero-cost recall compaction is preferred over a cache-busting partial clear); otherwise
    /// compact a span. Builds context once off-lock and drops the `Arc` before appending so writes stay in place.
    async fn free_context(&self, resolved: &Resolved, budget: &Budget, tokens: u64, trigger: &str, cancel: Option<CancellationToken>, prefix: Option<&[Message]>) -> HostResult<bool> {
        let strategy = self.strategy();
        let model_key = calibration_key(&resolved.model, resolved.thinking);
        let (entries, ratio, latest_user, share_cache) = {
            let inner = self.inner.lock().unwrap();
            let latest_user = inner.entries.iter().rev().find_map(|entry| if let TranscriptEntry::User { id, .. } = entry { Some(id.clone()) } else { None });
            let warm = inner.last_request.as_ref().is_some_and(|(at, key)| *key == request_key(&resolved.model, resolved.thinking) && now_ms().saturating_sub(*at) < SHARED_CACHE_WINDOW_MS);
            (Arc::clone(&inner.entries), inner.calibration.factor_for(&model_key), latest_user, warm)
        };
        let items = build_context(&entries);
        let cleared = cleared_ids(&entries);
        let clear_target = match strategy {
            Strategy::Summary => budget.compact_at / 2,
            Strategy::Recall => budget.compact_at * 2 / 5,
        };
        let clear_ceiling = compaction::clear_target_ceiling(strategy, budget.compact_at);
        let need = (tokens.saturating_sub(clear_target) as f64 / ratio).ceil() as u64;
        let (ids, raw_freed) = compaction::select_clearable(&items, &cleared, need);
        let freed = (raw_freed as f64 * ratio) as u64;
        let clear = |ids: Vec<String>, freed_tokens: u64| TranscriptEntry::Cleared {
            id: uuid::Uuid::new_v4().to_string(),
            ts: now_ms() as f64,
            entry_ids: ids,
            tokens_before: tokens as f64,
            tokens_after: tokens.saturating_sub(freed_tokens) as f64,
            trigger: trigger.to_owned(),
        };
        if !ids.is_empty() && tokens.saturating_sub(freed) <= clear_ceiling {
            drop(items);
            drop(cleared);
            drop(entries);
            self.append(clear(ids, freed)).await;
            return Ok(true);
        }
        let compacted = self
            .compute_compaction(resolved, trigger, cancel, prefix, strategy, &items, &entries, latest_user.as_deref(), share_cache, ratio, Some(tokens))
            .await;
        if let Ok(Some(entry)) = compacted {
            drop(items);
            drop(cleared);
            drop(entries);
            self.record_compaction(&entry).await;
            return Ok(true);
        }
        // Clearing still helps when no span could be compacted, or the summary request failed.
        if !ids.is_empty() {
            if let Err(error) = compacted {
                log::warn!("[chat {}] compaction failed, clearing old tool outputs only: {error}", self.id);
            }
            drop(items);
            drop(cleared);
            drop(entries);
            self.append(clear(ids, freed)).await;
            return Ok(true);
        }
        // Last-resort overflow fallback: clear oversized outputs even from the latest step (still recoverable via `recall`).
        if trigger == "overflow" {
            let overflow_need = (tokens.saturating_sub(budget.compact_at / 2) as f64 / ratio).ceil() as u64;
            let (emergency_ids, raw_emergency_freed) = compaction::select_clearable_overflow(&items, &cleared, overflow_need);
            let emergency_freed = (raw_emergency_freed as f64 * ratio) as u64;
            if !emergency_ids.is_empty() {
                drop(items);
                drop(cleared);
                drop(entries);
                self.append(clear(emergency_ids, emergency_freed)).await;
                return Ok(true);
            }
        }
        compacted.map(|_| false)
    }

    /// Compact the chat's context with `resolved`; `prefix` is what the next request would send when a run holds it.
    /// The appended compaction entry, or `None` when nothing was worth compacting.
    async fn compact(&self, resolved: &Resolved, trigger: &str, cancel: Option<CancellationToken>, prefix: Option<&[Message]>) -> HostResult<Option<TranscriptEntry>> {
        let strategy = self.strategy();
        let model_key = calibration_key(&resolved.model, resolved.thinking);
        let (entries, latest_user, share_cache, ratio) = {
            let inner = self.inner.lock().unwrap();
            let latest_user = inner.entries.iter().rev().find_map(|entry| if let TranscriptEntry::User { id, .. } = entry { Some(id.clone()) } else { None });
            let warm = inner.last_request.as_ref().is_some_and(|(at, key)| *key == request_key(&resolved.model, resolved.thinking) && now_ms().saturating_sub(*at) < SHARED_CACHE_WINDOW_MS);
            (Arc::clone(&inner.entries), latest_user, warm, inner.calibration.factor_for(&model_key))
        };
        let items = build_context(&entries);
        let result = self
            .compute_compaction(resolved, trigger, cancel, prefix, strategy, &items, &entries, latest_user.as_deref(), share_cache, ratio, None)
            .await;
        drop(items);
        drop(entries);
        if let Ok(Some(entry)) = &result {
            self.record_compaction(entry).await;
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    async fn compute_compaction(
        &self,
        resolved: &Resolved,
        trigger: &str,
        cancel: Option<CancellationToken>,
        prefix: Option<&[Message]>,
        strategy: Strategy,
        items: &[Item],
        entries: &[TranscriptEntry],
        latest_user: Option<&str>,
        share_cache: bool,
        ratio: f64,
        tokens_before: Option<u64>,
    ) -> HostResult<Option<TranscriptEntry>> {
        let previous = self.inner.lock().unwrap().status;
        if previous != "compacting" {
            self.set_status("compacting");
        }
        let tools = self.tools();
        let system = self.system_prompt(&tools);
        let specs: Vec<llm::ToolSpec> = tools.iter().map(|tool| tool.spec().clone()).collect();
        let rebuilt: Vec<Message>;
        let prefix = match prefix {
            Some(prefix) => prefix,
            // Recall indexing never sends a summary LLM request, so avoid cloning `items` into `prefix`.
            None if strategy == Strategy::Recall => &[],
            None => {
                rebuilt = items.iter().map(|item| item.message.clone()).collect();
                &rebuilt
            }
        };
        let result = compaction::compact(CompactionRequest {
            models: &self.services.models,
            resolved,
            system: &system,
            tools: &specs,
            items,
            prefix,
            share_cache,
            session_id: &self.id,
            estimate_ratio: ratio,
            latest_user,
            trigger,
            cancel: cancel.unwrap_or_default(),
            strategy,
            entries,
            tokens_before,
        })
        .await;
        if previous != "compacting" {
            self.set_status(previous);
        }
        result
    }

    async fn record_compaction(&self, entry: &TranscriptEntry) {
        self.append(entry.clone()).await;
        {
            let mut inner = self.inner.lock().unwrap();
            inner.reported = None;
            inner.last_estimate_prefix = None;
        }
        if let TranscriptEntry::Compaction { request: Some(request), .. } = entry
            && let Ok(usage) = serde_json::from_value::<UsageSummary>(request["usage"].clone())
        {
            self.add_run_usage(&usage);
        }
    }

    pub(super) fn add_run_usage(&self, usage: &UsageSummary) {
        if let Some(run) = &mut self.inner.lock().unwrap().run {
            run.usage = add_usage(&run.usage, usage);
        }
    }
}

struct RunHooks {
    session: Arc<Session>,
    mcp_tools: HashSet<String>,
    resolved: Resolved,
}

impl Hooks for RunHooks {
    type Meta = Meta;

    fn steering(&self) -> Vec<(Message, Meta)> {
        std::mem::take(&mut self.session.inner.lock().unwrap().steering)
    }

    async fn event(&self, event: Event<'_, Meta>) {
        self.session.on_event(event).await;
    }

    fn streaming(&self, event: llm::Event, reply: &AssistantMessage) {
        self.session.on_stream(event, reply);
    }

    async fn before_tool(&self, id: &str, name: &str, args: &Value, cancel: &CancellationToken) -> Option<Blocked> {
        self.session.before_tool(&self.mcp_tools, id, name, args, cancel).await
    }

    async fn after_tool(&self, id: &str, name: &str, args: &Value, output: &mut ToolOutput) {
        self.session.after_tool(id, name, args, output).await;
    }

    fn finish_turn(&self) -> bool {
        let mut inner = self.session.inner.lock().unwrap();
        if !inner.stop_after_step {
            return false;
        }
        inner.stop_after_step = false;
        // A message the user steered in still gets its answer.
        inner.steering.is_empty()
    }

    async fn prepare_request(&self, state: &mut State, cancel: &CancellationToken) {
        self.session.prepare_request(&self.resolved, state, cancel).await;
    }
}

/// A turn's latest reply text and, when its last request failed, why: what a swarm worker reports for that turn.
/// `entries` are the turn's own, so an earlier turn's reply is never taken for this one.
pub(super) fn turn_outcome(entries: &[TranscriptEntry]) -> (String, Option<String>) {
    let mut replies = entries.iter().rev().filter_map(|entry| if let TranscriptEntry::Assistant { message, .. } = entry { Some(message) } else { None });
    let Some(last) = replies.next() else { return (String::new(), None) };
    if last.stop_reason == "error" {
        let reason = last.error_message.clone().filter(|text| !text.trim().is_empty()).unwrap_or_else(|| l("请求失败", "the request failed"));
        return (String::new(), Some(reason));
    }
    let reply = std::iter::once(last).chain(replies).map(llm::reply_text).find(|text| !text.trim().is_empty()).unwrap_or_default();
    (reply, None)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn assistant(text: &str, stop: &str, error: Option<&str>) -> TranscriptEntry {
        serde_json::from_value(json!({
            "kind": "assistant",
            "id": uuid::Uuid::new_v4().to_string(),
            "message": { "content": [{ "type": "text", "text": text }], "stopReason": stop, "errorMessage": error },
        }))
        .unwrap()
    }

    #[test]
    fn a_turn_reports_only_its_own_reply() {
        // This turn's entries hold a reply that ended with tool calls only: no reply, never an older turn's.
        assert_eq!(turn_outcome(&[assistant("", "toolUse", None)]), (String::new(), None));
        // The latest non-empty reply of the turn wins.
        assert_eq!(turn_outcome(&[assistant("found it", "toolUse", None), assistant("", "stop", None)]).0, "found it");
        // A turn whose last request failed reports why, even after an earlier reply.
        let (reply, failure) = turn_outcome(&[assistant("halfway", "toolUse", None), assistant("", "error", Some("429 too many requests"))]);
        assert!(reply.is_empty());
        assert_eq!(failure.as_deref(), Some("429 too many requests"));
        assert_eq!(turn_outcome(&[]), (String::new(), None));
    }

    #[tokio::test]
    async fn resume_preserves_reported_on_auto_retry_and_clears_on_overflow() {
        let dir = tempfile::tempdir().unwrap();
        let services = super::super::tests::test_services(dir.path());
        let chat = services
            .store
            .create(super::super::super::store::NewChat { cwd: dir.path().to_string_lossy().into_owned(), ..Default::default() })
            .unwrap();
        let session = Session::open(services, &chat.id).await.unwrap();
        session.append(TranscriptEntry::User { id: "u1".into(), ts: 10.0, text: "hello".into(), images: None }).await;
        let resolved = session.resolved().unwrap();
        let tools = session.tools();
        let system = session.system_prompt(&tools);
        let mut state = State {
            model: resolved.model.clone(),
            reasoning: resolved.thinking,
            system: system.clone(),
            tools,
            messages: vec![Message::User { content: llm::UserContent::Text("hello".into()), timestamp: 10.0 }],
            session_id: Some(chat.id.clone()),
            api_key: None,
            thread: None,
        };
        let specs_len = state.specs().len();
        let rep = super::super::super::budget::Reported { tokens: 1234, covered: 1, last_timestamp: 10.0, system_len: system.len(), tools: specs_len };
        session.inner.lock().unwrap().reported = Some(rep);

        // Transient auto-retry (`clear_reported = false`) keeps `reported`.
        assert!(session.resume(&mut state, false));
        assert_eq!(session.inner.lock().unwrap().reported, Some(rep));

        // Overflow recovery (`clear_reported = true`) clears `reported` and `last_estimate_prefix`.
        assert!(session.resume(&mut state, true));
        assert!(session.inner.lock().unwrap().reported.is_none());
        assert!(session.inner.lock().unwrap().last_estimate_prefix.is_none());
    }

    #[tokio::test]
    async fn prepare_request_defers_mid_turn_thinking_toggle_on_openai_responses() {
        let dir = tempfile::tempdir().unwrap();
        let services = super::super::tests::test_services(dir.path());
        services
            .settings
            .update(|data| {
                data.models.push(crate::settings::ModelSetup {
                    provider: "deepseek".into(),
                    base_url: "https://api.deepseek.com/v1".into(),
                    model: "deepseek-chat".into(),
                    context_window: 128_000,
                    max_tokens: Some(8000),
                    local: true,
                    api: Some("openai-responses".into()),
                    thinking: Some("medium".into()),
                    thinking_format: None,
                    max_tokens_field: None,
                    images: None,
                });
                data.selected = Some(crate::settings::ModelSelection {
                    provider: "deepseek".into(),
                    model: "deepseek-chat".into(),
                    thinking: Some("off".into()),
                });
                Ok(())
            })
            .unwrap();
        let chat = services
            .store
            .create(super::super::super::store::NewChat { cwd: dir.path().to_string_lossy().into_owned(), ..Default::default() })
            .unwrap();
        let session = Session::open(services.clone(), &chat.id).await.unwrap();
        let initial = session.resolved().unwrap();
        let tools = session.tools();
        let system = session.system_prompt(&tools);

        // Mid-turn state: user prompt followed by assistant tool-call + tool result.
        let reply: AssistantMessage = serde_json::from_value(json!({
            "content": [{ "type": "toolCall", "id": "c1", "name": "read", "arguments": {} }],
            "stopReason": "toolUse",
            "timestamp": 2.0
        }))
        .unwrap();
        let mut state = State {
            model: initial.model.clone(),
            reasoning: Some(llm::Level::Off),
            system,
            tools,
            messages: vec![
                Message::User { content: llm::UserContent::Text("check".into()), timestamp: 1.0 },
                Message::Assistant(reply),
            ],
            session_id: Some(chat.id.clone()),
            api_key: None,
            thread: None,
        };

        // User enables thinking mid-turn in settings; on `openai-responses` this must defer until the next user turn.
        services
            .settings
            .update(|data| {
                data.selected = Some(crate::settings::ModelSelection {
                    provider: "deepseek".into(),
                    model: "deepseek-chat".into(),
                    thinking: Some("high".into()),
                });
                Ok(())
            })
            .unwrap();
        let cancel = CancellationToken::new();
        session.prepare_request(&initial, &mut state, &cancel).await;
        assert_eq!(state.reasoning, Some(llm::Level::Off), "mid-turn thinking toggle on openai-responses must be deferred");

        // Once a new user turn arrives, the new thinking level takes effect immediately.
        state.messages.push(Message::User { content: llm::UserContent::Text("next turn".into()), timestamp: 3.0 });
        session.prepare_request(&initial, &mut state, &cancel).await;
        assert_eq!(state.reasoning, Some(llm::Level::High));
    }

    #[tokio::test]
    async fn free_context_recall_skips_partial_cleared_while_summary_clears() {
        let dir = tempfile::tempdir().unwrap();
        let services = super::super::tests::test_services(dir.path());
        let chat = services
            .store
            .create(super::super::super::store::NewChat { cwd: dir.path().to_string_lossy().into_owned(), ..Default::default() })
            .unwrap();
        let session = Session::open(services.clone(), &chat.id).await.unwrap();
        let resolved = session.resolved().unwrap();
        let budget = resolve_budget(100_000, Some(8000)).unwrap(); // compact_at = 70_000

        // Seed multiple turns so both clearable tool results (~20k tokens -> ~71% of compact_at) and a compactable span exist.
        for i in 0..4 {
            session.append(TranscriptEntry::User { id: format!("u{i}"), ts: (i * 10 + 1) as f64, text: "word ".repeat(3500), images: None }).await;
            let call_id = format!("c{i}");
            let reply: AssistantMessage = serde_json::from_value(json!({
                "content": [
                    { "type": "text", "text": "note ".repeat(3000) },
                    { "type": "toolCall", "id": call_id, "name": "read", "arguments": {} }
                ],
                "stopReason": "toolUse",
                "timestamp": (i * 10 + 2) as f64
            }))
            .unwrap();
            session.append(TranscriptEntry::Assistant { id: format!("a{i}"), ts: (i * 10 + 2) as f64, message: reply, duration_ms: None, thinking_ms: None }).await;
            session
                .append(TranscriptEntry::ToolResult {
                    id: format!("r{i}"),
                    ts: (i * 10 + 3) as f64,
                    tool_call_id: format!("c{i}"),
                    tool_name: "read".into(),
                    content: vec![rainy_protocol::chat::ResultContent::Text { text: "out ".repeat(5000) }],
                    is_error: false,
                    details: None,
                    duration_ms: None,
                })
                .await;
        }
        session.append(TranscriptEntry::User { id: "u-latest".into(), ts: 100.0, text: "latest request".into(), images: None }).await;
        let final_reply: AssistantMessage = serde_json::from_value(json!({
            "content": [{ "type": "text", "text": "working" }],
            "stopReason": "stop",
            "timestamp": 101.0
        }))
        .unwrap();
        session.append(TranscriptEntry::Assistant { id: "a-latest".into(), ts: 101.0, message: final_reply, duration_ms: None, thinking_ms: None }).await;

        // Under default Strategy::Recall, clearing ~20K from 71K leaves ~51K (> 45% ceiling = 31.5K),
        // so `free_context` must skip `CLEARED` and emit a `Compaction` (recall) entry directly.
        let changed = session.free_context(&resolved, &budget, 71_000, "auto", None, None).await.unwrap();
        assert!(changed);
        let last = session.inner.lock().unwrap().entries.last().cloned().unwrap();
        assert!(
            matches!(last, TranscriptEntry::Compaction { tokens_before, .. } if tokens_before as u64 == 71_000),
            "expected direct Recall Compaction with tokens_before=71000, got {last:?}"
        );

        // Under Strategy::Summary, clearing ~20K from 71K leaves ~51K (<= 80% ceiling = 56K), so `CLEARED` is still used.
        services
            .settings
            .update(|data| {
                data.ui.insert("contextStrategy".into(), json!("summary"));
                Ok(())
            })
            .unwrap();
        let chat2 = services
            .store
            .create(super::super::super::store::NewChat { cwd: dir.path().to_string_lossy().into_owned(), ..Default::default() })
            .unwrap();
        let session2 = Session::open(services, &chat2.id).await.unwrap();
        for i in 0..3 {
            session2.append(TranscriptEntry::User { id: format!("u{i}"), ts: (i * 10 + 1) as f64, text: "ask".into(), images: None }).await;
            let call_id = format!("c{i}");
            let reply: AssistantMessage = serde_json::from_value(json!({
                "content": [{ "type": "toolCall", "id": call_id, "name": "read", "arguments": {} }],
                "stopReason": "toolUse",
                "timestamp": (i * 10 + 2) as f64
            }))
            .unwrap();
            session2.append(TranscriptEntry::Assistant { id: format!("a{i}"), ts: (i * 10 + 2) as f64, message: reply, duration_ms: None, thinking_ms: None }).await;
            session2
                .append(TranscriptEntry::ToolResult {
                    id: format!("r{i}"),
                    ts: (i * 10 + 3) as f64,
                    tool_call_id: format!("c{i}"),
                    tool_name: "read".into(),
                    content: vec![rainy_protocol::chat::ResultContent::Text { text: "out ".repeat(6000) }],
                    is_error: false,
                    details: None,
                    duration_ms: None,
                })
                .await;
        }
        let tail: AssistantMessage = serde_json::from_value(json!({
            "content": [{ "type": "text", "text": "done" }],
            "stopReason": "stop",
            "timestamp": 100.0
        }))
        .unwrap();
        session2.append(TranscriptEntry::Assistant { id: "a-tail".into(), ts: 100.0, message: tail, duration_ms: None, thinking_ms: None }).await;
        let changed2 = session2.free_context(&resolved, &budget, 71_000, "auto", None, None).await.unwrap();
        assert!(changed2);
        let last2 = session2.inner.lock().unwrap().entries.last().cloned().unwrap();
        assert!(matches!(last2, TranscriptEntry::Cleared { .. }), "expected Summary strategy to keep CLEARED when <= 80%, got {last2:?}");
    }

    #[tokio::test]
    async fn record_compaction_clears_reported_and_estimate_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let services = super::super::tests::test_services(dir.path());
        let chat = services
            .store
            .create(super::super::super::store::NewChat { cwd: dir.path().to_string_lossy().into_owned(), ..Default::default() })
            .unwrap();
        let session = Session::open(services, &chat.id).await.unwrap();
        session.append(TranscriptEntry::User { id: "u1".into(), ts: 10.0, text: "giant".into(), images: None }).await;
        {
            let mut inner = session.inner.lock().unwrap();
            inner.reported = Some(super::super::super::budget::Reported { tokens: 50_000, covered: 1, last_timestamp: 10.0, system_len: 10, tools: 1 });
            inner.last_estimate_prefix = Some(super::super::super::budget::EstimatePrefix { tokens: 45_000, covered: 1, last_timestamp: 10.0, system_len: 10, tools: 1 });
        }
        let compaction = TranscriptEntry::Compaction {
            id: "k1".into(),
            ts: 11.0,
            first_id: "u1".into(),
            last_id: "u1".into(),
            summary: "index".into(),
            tokens_before: 50_000.0,
            trigger: "manual".into(),
            request: Some(json!({ "mode": "recall", "usage": UsageSummary::default() })),
        };
        session.record_compaction(&compaction).await;
        let inner = session.inner.lock().unwrap();
        assert!(inner.reported.is_none(), "record_compaction must clear stale provider-reported count");
        assert!(inner.last_estimate_prefix.is_none(), "record_compaction must clear stale local estimate prefix");
    }
}
