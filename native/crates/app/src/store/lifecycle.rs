//! Store startup, Host event pump, `on_open` bootstrap, preferences sync, maintenance, quit and restart.

use std::sync::{Arc, mpsc};

use gpui_kit::*;
use rainy_carrier::{ConnectionState, ExecutionTarget, RpcClient, RpcEvent};
use rainy_protocol::{
    AppInfo, ExternalStatusResponse, ModelsStatus, SessionEntryEvent, SessionStateEvent, SessionSummary, SessionToolEvent, UiPreferences, parse_stream_event,
};
use serde_json::{Value, json};

use crate::boot::{self, CarrierEvents};
use crate::i18n::Locale;
use crate::store::sessions::PendingChatEvent;
use crate::store::{QUIT_FLUSH_TIMEOUT, Phase, RuntimePrompt, Shutdown, SshAutoReconnect, Store, StoreEvent, hide_windows, ide, update};

impl Store {
    pub(super) fn wire_carrier_events(&self, wire: u64, cx: &mut Context<Self>) -> (Arc<CarrierEvents>, async_channel::Receiver<Option<i32>>) {
        let events = CarrierEvents::new(&self.paths);
        // A Host that ends after startup is reported once, unless Rainy is quitting.
        let (exit_tx, exit_rx) = async_channel::bounded::<Option<i32>>(1);
        *events.on_exit.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Box::new(move |code| {
            let _ = exit_tx.try_send(code);
        }));
        // The agent's preview commands run in the window, one after another.
        let (preview_tx, preview_rx) = async_channel::unbounded::<(Value, mpsc::Sender<Value>)>();
        *events.preview.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(preview_tx);
        cx.spawn(async move |_, cx: &mut AsyncApp| {
            while let Ok((command, reply)) = preview_rx.recv().await {
                let window = cx.update(|cx| cx.windows().first().copied());
                let answer = match window {
                    Some(window) => crate::web::preview::handle(wire, command, window, cx).await,
                    None => json!({ "error": "The preview window is unavailable." }),
                };
                let _ = reply.send(answer);
            }
        })
        .detach();
        // DPAPI credential warnings/errors surface explicitly in the window rather than being swallowed.
        let (alert_tx, alert_rx) = async_channel::unbounded::<boot::CredentialAlert>();
        *events.credential_alert.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(alert_tx);
        cx.spawn(async move |this: WeakEntity<Store>, cx: &mut AsyncApp| {
            while let Ok(alert) = alert_rx.recv().await {
                let _ = this.update(cx, |store, cx| {
                    store.pending_credential_alerts.push(alert.clone());
                    cx.emit(StoreEvent::CredentialAlert(alert));
                    cx.notify();
                });
            }
        })
        .detach();
        (events, exit_rx)
    }

    pub(super) fn spawn_exit_watcher(&self, generation: u64, exit_rx: async_channel::Receiver<Option<i32>>, cx: &mut Context<Self>) {
        cx.spawn(async move |this: WeakEntity<Store>, cx: &mut AsyncApp| {
            if let Ok(code) = exit_rx.recv().await {
                let _ = this.update(cx, |store, cx| {
                    if store.stopping { return; }
                    if store.wire_id() != generation {
                        store.background_exited(generation, cx);
                    } else if store.host.is_some() {
                        crate::web::preview::close_wire(generation);
                        // Nothing answers any more: requests fail at once instead of waiting for a reconnect that
                        // never comes, also after "Later" in the dialog.
                        if let Some(rpc) = &store.rpc {
                            rpc.close();
                        }
                        cx.emit(StoreEvent::HostExited(code));
                    }
                });
            }
        })
        .detach();
    }

    pub(super) fn spawn_rpc_pump(&mut self, generation: u64, events: async_channel::Receiver<RpcEvent>, cx: &mut Context<Self>) {
        self.pool.front = generation;
        cx.spawn(async move |this: WeakEntity<Store>, cx: &mut AsyncApp| {
            while let Ok(event) = events.recv().await {
                let active = this
                    .update(cx, |store, cx| {
                        if store.stopping { return false; }
                        if store.wire_id() != generation { return store.background_event(generation, event, cx); }
                        store.handle(event, cx);
                        true
                    })
                    .unwrap_or(false);
                if !active {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn start(&mut self, cx: &mut Context<Self>) {
        self.host_generation = self.host_generation.wrapping_add(1);
        let generation = self.host_generation;
        self.pool.front = generation;
        let paths = self.paths.clone();
        let (events, exit_rx) = self.wire_carrier_events(generation,cx);
        let (progress_tx, progress_rx) = async_channel::unbounded::<boot::Step>();
        let askpass = self.askpass.clone();
        let (modules, prompt) = (self.modules.manager.clone(), self.prompt.clone());
        let (accepted_tx, accepted) = async_channel::bounded::<()>(1);
        // Nothing from the resources runs before they are accepted.
        let started = cx.background_spawn(async move {
            let report = |step: boot::Step| {
                let _ = progress_tx.try_send(step);
            };
            let ask = |error: String| {
                let (reply, answer) = mpsc::channel();
                if prompt.send_blocking(RuntimePrompt { error, reply }).is_err() {
                    return boot::RuntimeChoice::Quit;
                }
                answer.recv().unwrap_or(boot::RuntimeChoice::Quit)
            };
            let integrity = boot::verify_resources(&paths, &report)?;
            let _ = accepted_tx.try_send(());
            let started = boot::start(&paths, events, askpass.as_ref(), &modules, &ask, &report)?;
            anyhow::Ok((started.target, Arc::new(started.host), started.prune, integrity))
        });
        // The modules' descriptor is read only once the resources were accepted.
        cx.spawn(async move |this: WeakEntity<Store>, cx: &mut AsyncApp| {
            if accepted.recv().await.is_ok() {
                let _ = this.update(cx, |store, cx| store.modules_ready(cx));
            }
        })
        .detach();
        self.spawn_exit_watcher(generation, exit_rx, cx);
        // Startup steps (starting WSL, installing the runtime) are shown while they run.
        cx.spawn(async move |this: WeakEntity<Store>, cx: &mut AsyncApp| {
            while let Ok(step) = progress_rx.recv().await {
                let _ = this.update(cx, |store, cx| {
                    if matches!(store.phase, Phase::Starting(..)) {
                        store.phase = Phase::Starting(step.text.into(), step.fraction);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
        let task = cx.spawn(async move |this: WeakEntity<Store>, cx: &mut AsyncApp| {
            let (target, host, prune, integrity) = match started.await {
                Ok(started) => started,
                Err(error) => {
                    let _ = this.update(cx, |store, cx| {
                        if store.host_generation == generation {
                            store.phase = Phase::Failed(format!("{error:#}").into());
                            cx.notify();
                        }
                    });
                    return;
                }
            };
            let connected = RpcClient::connect(host.ready());
            let (rpc, events) = match connected {
                Ok(pair) => pair,
                Err(error) => {
                    cx.background_spawn(async move { host.stop(); }).detach();
                    let _ = this.update(cx, |store, cx| {
                        if store.host_generation == generation {
                            store.phase = Phase::Failed(format!("{error:#}").into());
                            cx.notify();
                        }
                    });
                    return;
                }
            };
            let host_fallback = host.clone();
            let rpc_fallback = rpc.clone();
            let installed = this
                .update(cx, |store, cx| {
                    if store.stopping || store.quitting || store.host_generation != generation {
                        return false;
                    }
                    let is_ssh = matches!(target, ExecutionTarget::Ssh { .. });
                    store.host = Some(host);
                    store.target = Some(target);
                    store.rpc = Some(rpc);
                    store.integrity = integrity.map(Arc::new);
                    store.prune = prune;
                    store.spawn_rpc_pump(generation, events, cx);
                    if is_ssh {
                        store.start_auto_tunnels(cx);
                    }
                    cx.notify();
                    true
                })
                .unwrap_or(false);
            if !installed {
                rpc_fallback.close();
                cx.background_spawn(async move { host_fallback.stop(); }).detach();
            }
        });
        self.startup_task = Some(task);
    }

    /// A minute after the workbench is first ready, as 3.x did: the daily recheck of the installed files, then removing
    /// what earlier versions left behind and the Linux runtimes they installed. Nothing starts while Rainy is quitting.
    fn schedule_maintenance(&mut self, cx: &mut Context<Self>) {
        if self.maintenance_scheduled {
            return;
        }
        self.maintenance_scheduled = true;
        let (paths, integrity, prune, modules) = (self.paths.clone(), self.integrity.clone(), self.prune.take(), self.modules.manager.clone());
        let task = cx.spawn(async move |this: WeakEntity<Store>, cx: &mut AsyncApp| {
            cx.background_executor().timer(boot::MAINTENANCE_DELAY).await;
            let stopping = |cx: &mut AsyncApp| this.update(cx, |store, _| store.stopping).unwrap_or(true);
            if let Some(integrity) = integrity.clone() {
                if stopping(cx) {
                    return;
                }
                if let Some(error) = cx.background_spawn(async move { boot::recheck_resources(&integrity) }).await {
                    let _ = this.update(cx, |_, cx| cx.emit(StoreEvent::ResourcesDamaged(error)));
                    // The cleanup trusts lists among the damaged files (`runtime.json` names what may stay); the next
                    // start checks every file first.
                    return;
                }
            }
            if stopping(cx) {
                return;
            }
            cx.background_spawn(async move { boot::clean_up(&paths, integrity.as_deref(), prune, &modules) }).await;
        });
        self._tasks.push(task);
    }

    /// Stop taking work and hand over what still has to stop: run [`Shutdown::finish`] off the interface thread. A
    /// second call has nothing left to stop.
    pub fn shutdown(&mut self) -> Shutdown {
        self.stopping = true;
        self.startup_task = None;
        self.active_swap_task = None;
        self.ssh_reconnect_task = None;
        self.ssh_retry_now = None;
        self.ssh_reconnect = SshAutoReconnect::Idle;
        crate::web::preview::close();
        // A download stops; what it received is kept for the next attempt.
        self.modules.manager.close();
        self.updates.cancel();
        if let Some(rpc) = self.rpc.take() {
            rpc.close();
        }
        Shutdown {
            peers: self.pool.drain(),
            host: self.host.take(),
            modules: self.modules.manager.clone(),
            tunnels: self.tunnels.clone(),
        }
    }

    /// Keep the window available if a recovery write failed. An explicit discard bypasses
    /// the automatic updater and follows the normal app-quit shutdown hook.
    fn keep_window(this: &WeakEntity<Store>, cx: &mut AsyncApp) {
        use gpui_kit::component::WindowExt as _;
        use crate::ui::tr;
        let _ = this.update(cx, |store,cx| {
            store.quitting = false;
            cx.notify();
        });
        let handle = cx.update(|cx| ide::Ide::global(cx).read(cx).window_handle());
        if let Some(handle) = handle {
            let _ = handle.update(cx, |_,window,cx| {
                window.activate_window();
                window.open_alert_dialog(cx, |alert,_,cx| {
                    alert.title(tr(cx,"ide.ideRecoveryFailed")).description(tr(cx,"ide.ideUnsafeQuit"))
                        .ok_text(tr(cx,"ide.ideQuitAnyway")).cancel_text(tr(cx,"chat.cancel")).show_cancel(true)
                        .on_ok(|_,_,cx| { cx.quit(); true })
                });
            });
        }
    }

    /// Store the editor and drafts first. Nothing blocks the interface thread while we wait.
    pub fn quit(&mut self, cx: &mut Context<Self>) {
        if self.quitting {
            return;
        }
        self.quitting = true;
        log::info!("Quitting: saving the editor state and stopping the Host");
        self.save_catalog(cx);
        crate::placement::save(cx);
        let flush = self.rpc.is_some() && self.host.as_ref().is_some_and(|host| !host.has_exited());
        // A downloaded update installs once everything stopped, so the next start is the new version.
        let update = update::on_quit(&self.updates);
        cx.spawn(async move |this: WeakEntity<Store>, cx: &mut AsyncApp| {
            // Asked here rather than while the store is being updated: saving reads the store (the interface language).
            let flush = cx.update(|cx| ide::Ide::global(cx).update(cx, |ide, cx| {
                if flush { ide.flush_now(cx) } else { ide.flush_resume(cx) }
            }));
            if !matches!(flush.with_timeout(QUIT_FLUSH_TIMEOUT, cx.background_executor()).await, Ok(Ok(()))) {
                log::warn!("Quit paused because workbench recovery could not be saved");
                Self::keep_window(&this,cx);
                return;
            }
            hide_windows();
            if let Ok(shutdown) = this.update(cx, |store, _| store.shutdown()) {
                let stopped = cx.background_spawn(async move { shutdown.finish() }).await;
                match &update {
                    Some(prepared) if stopped => cx.background_spawn({
                        let prepared = prepared.clone();
                        async move { update::install_on_quit(&prepared) }
                    })
                    .await,
                    Some(prepared) => log::warn!("Update {}: not installed on quit, a component operation had not stopped", prepared.version),
                    None => {}
                }
            }
            cx.update(|cx| cx.quit());
        })
        .detach();
    }

    /// Start Rainy again with this run's switches, then quit. The window goes at once and the Host stops off the
    /// interface thread. The new process waits for this one to exit before it takes the single-instance lock, and opens
    /// none of the paths this run was launched with.
    pub fn restart(&mut self, cx: &mut Context<Self>) {
        if self.quitting {
            return;
        }
        self.quitting = true;
        crate::placement::save(cx);
        cx.spawn(async move |this: WeakEntity<Store>, cx: &mut AsyncApp| {
            let save = cx.update(|cx| ide::Ide::global(cx).update(cx, |ide, cx| ide.flush_now(cx)));
            if !matches!(save.with_timeout(QUIT_FLUSH_TIMEOUT, cx.background_executor()).await, Ok(Ok(()))) {
                log::warn!("Restart paused because workbench recovery could not be saved");
                Self::keep_window(&this,cx);
                return;
            }
            hide_windows();
            let Ok(shutdown) = this.update(cx, |store, _| store.shutdown()) else { return };
            cx.background_spawn(async move { shutdown.finish() }).await;
            if let Ok(exe) = std::env::current_exe() {
                let arguments = rainy_carrier::launch::relaunch_arguments(&std::env::args_os().collect::<Vec<_>>(), std::process::id());
                if let Err(error) = std::process::Command::new(exe).args(arguments).spawn() {
                    log::warn!("Rainy could not start again: {error}");
                }
            }
            cx.update(|cx| cx.quit());
        })
        .detach();
    }

    pub(super) fn handle(&mut self, event: RpcEvent, cx: &mut Context<Self>) {
        match event {
            RpcEvent::State(state) => {
                let reopened = state == ConnectionState::Open;
                self.connection = state;
                if reopened {
                    if self.pending_reconnected {
                        self.pending_reconnected = false;
                        if let Some(rpc) = self.rpc.clone() {
                            cx.emit(StoreEvent::HostReconnected(rpc));
                        }
                    }
                    self.on_open(cx);
                }
                cx.notify();
            }
            RpcEvent::Event { name, data } => self.on_event(&name, data, cx),
        }
    }

    /// Only app.info and preferences gate the composer. Models, summaries and external discovery
    /// may take longer, especially over SSH.
    fn on_open(&mut self, cx: &mut Context<Self>) {
        let Some(rpc) = self.rpc.clone() else { return };
        self.bootstrap = self.bootstrap.wrapping_add(1);
        let bootstrap = self.bootstrap;
        self.pending_summary_edits = Some(Default::default());
        self.models_updated = false;
        let generation = self.host_generation;
        // Pin the last known entry before any event from this connection can overtake the snapshot.
        self.resume_chats(cx);
        let rpc_external = rpc.clone();
        let revision = self.external_revision;
        cx.spawn(async move |this: WeakEntity<Store>, cx: &mut AsyncApp| {
            match rpc_external.request::<ExternalStatusResponse>("external.status", json!({})).await {
                Ok(external) => {
                    let payload = serde_json::to_value(&external).unwrap_or(Value::Null);
                    let _ = this.update(cx, |store, cx| {
                        if store.host_generation != generation || store.bootstrap != bootstrap || store.external_revision != revision {
                            return;
                        }
                        store.external_agents = external.agents;
                        cx.emit(StoreEvent::Host { name: "external.changed".to_owned(), data: payload });
                        cx.notify();
                    });
                }
                Err(error) => {
                    log::debug!("external.status unavailable: {} {}", error.code, error.message);
                }
            }
        })
        .detach();

        cx.spawn(async move |this: WeakEntity<Store>, cx: &mut AsyncApp| {
            let info_task = cx.background_spawn({
                let rpc = rpc.clone();
                async move { rpc.request::<AppInfo>("app.info", Value::Null).await }
            });
            let prefs_task = cx.background_spawn({
                let rpc = rpc.clone();
                async move { rpc.request::<UiPreferences>("prefs.get", Value::Null).await }
            });
            let models_task = cx.background_spawn({
                let rpc = rpc.clone();
                async move { rpc.request::<ModelsStatus>("models.status", Value::Null).await }
            });
            let summaries_task = cx.background_spawn({
                let rpc = rpc.clone();
                async move { rpc.request::<Vec<SessionSummary>>("sessions.list", json!({})).await }
            });
            let (info, prefs) = (info_task.await, prefs_task.await);
            let _ = this.update(cx, |store, cx| {
                if store.host_generation != generation || store.bootstrap != bootstrap {
                    return;
                }
                match (&info, &prefs) {
                    (Ok(_), Ok(_)) => {
                        store.phase = Phase::Ready;
                        log::info!("Workbench ready");
                        store.schedule_maintenance(cx);
                        store.schedule_shell(cx);
                        store.schedule_update_check(cx);
                    }
                    (Err(error), _) | (_, Err(error)) => {
                        log::warn!("Workbench startup failed: {} {}", error.code, error.message);
                        store.phase = Phase::Failed(crate::i18n::error_text(boot::saved_locale(&store.paths.user_data), error).into());
                    }
                }
                if let Ok(info) = info {
                    store.info = Some(info);
                }
                if let Ok(prefs) = prefs {
                    store.set_prefs(prefs, cx);
                }
                cx.notify();
            });
            let target = this.clone();
            cx.spawn(async move |cx| {
                let models = models_task.await;
                let _ = target.update(cx, |store, cx| {
                    if store.host_generation != generation || store.bootstrap != bootstrap || store.models_updated {
                        return;
                    }
                    match models {
                        Ok(models) => {
                            store.models = Some(models);
                            cx.emit(StoreEvent::Host { name: "models.changed".to_owned(), data: Value::Null });
                            cx.notify();
                        }
                        Err(error) => log::warn!("models.status failed: {} {}", error.code, error.message),
                    }
                });
            }).detach();
            let summaries = summaries_task.await;
            let _ = this.update(cx, |store, cx| {
                if store.host_generation != generation || store.bootstrap != bootstrap {
                    return;
                }
                match summaries {
                    Ok(summaries) => {
                        store.set_summaries(summaries, cx);
                        cx.notify();
                    }
                    Err(error) => {
                        store.pending_summary_edits = None;
                        cx.emit(StoreEvent::SummariesChanged);
                        log::warn!("sessions.list failed: {} {}", error.code, error.message);
                    }
                }
                store.finish_landing(cx);
            });
        })
        .detach();
    }

    fn on_event(&mut self, name: &str, data: Value, cx: &mut Context<Self>) {
        let session = |data: &Value| data.get("sessionId").and_then(Value::as_str).map(str::to_owned);
        match name {
            "session.entry" => {
                if let Ok(event) = serde_json::from_value::<SessionEntryEvent>(data) {
                    let id = event.session_id.clone();
                    self.deliver_chat_event(&id, PendingChatEvent::Entry(event), cx);
                }
            }
            "session.stream" => {
                if let Some((id, update)) = parse_stream_event(&data) {
                    self.deliver_chat_event(&id, PendingChatEvent::Stream(update), cx);
                }
            }
            "session.tool" => {
                if let Ok(event) = serde_json::from_value::<SessionToolEvent>(data) {
                    let id = event.session_id.clone();
                    self.deliver_chat_event(&id, PendingChatEvent::Tool(event), cx);
                }
            }
            "session.state" => {
                if let Ok(event) = serde_json::from_value::<SessionStateEvent>(data) {
                    let id = event.session_id.clone();
                    let status = event.status.clone();
                    let awaiting = !event.approvals.is_empty();
                    self.deliver_chat_event(&id, PendingChatEvent::State(event), cx);
                    if apply_state_to_summaries(&mut self.summaries, &id, &status, awaiting) {
                        self.history.take();
                        if let Some(edits) = &mut self.pending_summary_edits {
                            edits.insert(id);
                        }
                        cx.emit(StoreEvent::SummariesChanged);
                        cx.notify();
                    }
                }
            }
            "sessions.changed" => {
                if let Ok(summary) = serde_json::from_value::<SessionSummary>(data) {
                    let id = summary.id.clone();
                    self.deliver_chat_event(&id, PendingChatEvent::Summary(summary.clone()), cx);
                    self.upsert_summary(summary, cx);
                    cx.notify();
                }
            }
            "sessions.removed" => {
                if let Some(id) = session(&data) {
                    self.remove_session(&id, cx);
                }
            }
            "prefs.changed" => {
                if let Ok(prefs) = serde_json::from_value::<UiPreferences>(data) {
                    self.set_prefs(prefs, cx);
                    cx.notify();
                }
            }
            "models.changed" => {
                if let Ok(models) = serde_json::from_value::<ModelsStatus>(data.clone()) {
                    self.models_updated = true;
                    self.models = Some(models);
                    cx.emit(StoreEvent::Host { name: name.to_owned(), data });
                    cx.notify();
                }
            }
            "external.changed" => {
                if let Ok(status) = serde_json::from_value::<ExternalStatusResponse>(data.clone()) {
                    self.external_revision = self.external_revision.wrapping_add(1);
                    self.external_agents = status.agents;
                    cx.notify();
                }
                cx.emit(StoreEvent::Host { name: name.to_owned(), data });
            }
            "external.commands" => {
                // The slash commands an external agent offers (Antigravity's /swarm, /teamwork…), for the composer.
                if let Some(kind) = data["kind"].as_str()
                    && let Ok(commands) = serde_json::from_value::<Vec<rainy_protocol::ExternalCommand>>(data["commands"].clone())
                    && let Some(agent) = self.external_agents.iter_mut().find(|agent| agent.kind == kind)
                {
                    agent.commands = commands;
                    cx.emit(StoreEvent::Host { name: name.to_owned(), data });
                    cx.notify();
                }
            }
            "external.teamChanged" => {
                // Read only for the chat shown and teams already open; the others are read when shown.
                if let Some(id) = data["sessionId"].as_str()
                    && (self.selected.as_deref() == Some(id) || self.teams.contains_key(id))
                    && self.teams.get(id).is_none_or(|team| data["revision"].as_u64() != Some(team.revision))
                {
                    self.fetch_team(id.to_owned(), cx);
                }
            }
            _ => cx.emit(StoreEvent::Host { name: name.to_owned(), data }),
        }
    }

    /// New interface preferences; the language is also recorded for messages shown before the next start's Host answers.
    pub(super) fn set_prefs(&mut self, prefs: UiPreferences, cx: &mut Context<Self>) {
        let changed = prefs.locale != self.prefs.locale || boot::saved_locale(&self.paths.user_data) != Locale::from_code(&prefs.locale);
        self.prefs = prefs;
        rainy_carrier::locale::set_chinese(self.locale() == Locale::Zh);
        self.follow_shell_language(cx);
        if changed {
            let (settings, locale) = (self.paths.desktop_settings(), self.prefs.locale.clone());
            cx.background_spawn(async move {
                if let Err(error) = rainy_carrier::targets::save_locale(&settings, &locale) {
                    log::warn!("The interface language was not recorded: {error:#}");
                }
            })
            .detach();
        }
        cx.emit(StoreEvent::PrefsChanged);
    }
}

/// Update a chat's cached summary status/approval badge only when either field actually changed, avoiding
/// spurious `Rc::make_mut` clones and `StoreEvent::SummariesChanged` fan-outs on high-frequency `session.state` ticks.
pub(super) fn apply_state_to_summaries(
    summaries: &mut std::rc::Rc<Vec<SessionSummary>>,
    id: &str,
    status: &str,
    awaiting: bool,
) -> bool {
    let next_awaiting = awaiting.then_some(true);
    let Some(idx) = summaries.iter().position(|s| s.id == id) else {
        return false;
    };
    if summaries[idx].status == status && summaries[idx].awaiting_approval == next_awaiting {
        return false;
    }
    let summary = &mut std::rc::Rc::make_mut(summaries)[idx];
    summary.status = status.to_owned();
    summary.awaiting_approval = next_awaiting;
    true
}

#[cfg(test)]
mod tests {
    use ::core::prelude::v1::test;
    use std::rc::Rc;

    use serde_json::json;

    use super::*;

    fn summary(id: &str, status: &str, awaiting: Option<bool>) -> SessionSummary {
        serde_json::from_value(json!({
            "id": id, "workspaceId": null, "cwd": "/p", "title": id, "createdAt": 1, "updatedAt": 2,
            "archived": false, "pinned": false, "status": status, "awaitingApproval": awaiting
        }))
        .unwrap()
    }

    #[test]
    fn state_update_guards_spurious_summary_mutations() {
        let mut summaries = Rc::new(vec![summary("s1", "running", None), summary("s2", "idle", None)]);
        let shared = Rc::clone(&summaries);

        // Identical status and approval state must not clone `Rc` or report a change.
        assert!(!apply_state_to_summaries(&mut summaries, "s1", "running", false));
        assert!(Rc::ptr_eq(&summaries, &shared));

        // Unknown session id is a no-op.
        assert!(!apply_state_to_summaries(&mut summaries, "missing", "running", true));
        assert!(Rc::ptr_eq(&summaries, &shared));

        // Approval flag change mutates and reports true.
        assert!(apply_state_to_summaries(&mut summaries, "s1", "running", true));
        assert_eq!(summaries[0].awaiting_approval, Some(true));
        let after_approval = Rc::clone(&summaries);
        assert!(!apply_state_to_summaries(&mut summaries, "s1", "running", true));
        assert!(Rc::ptr_eq(&summaries, &after_approval));

        // Status transition mutates and clears approval when false.
        assert!(apply_state_to_summaries(&mut summaries, "s1", "idle", false));
        assert_eq!(summaries[0].status, "idle");
        assert_eq!(summaries[0].awaiting_approval, None);
    }
}
