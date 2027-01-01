//! Prepare a candidate without touching the current Host. An activation exchanges the
//! workbench binding only after the candidate answers and outgoing recovery is durable.
use std::sync::{Arc, mpsc};
use std::time::Duration;

use gpui_kit::component::{WindowExt as _, notification::Notification};
use gpui_kit::*;
use rainy_carrier::{ConnectionState, ExecutionTarget, HostProcess, RpcClient, RpcEvent, ssh_tunnel::TunnelManager};
use rainy_protocol::AppInfo;
use serde_json::{Value, json};

use super::{Destination, Peer, Runtime, TargetOverview, visible};
use crate::boot;
use crate::store::{Phase, QUIT_FLUSH_TIMEOUT, RuntimePrompt, SshAutoReconnect, Store, StoreEvent, ide::Ide};

struct Fresh {
    host: Arc<HostProcess>,
    rpc: RpcClient,
    events: async_channel::Receiver<RpcEvent>,
    exit: async_channel::Receiver<Option<i32>>,
}

impl Fresh {
    fn discard(self, cx: &mut AsyncApp) {
        self.rpc.close();
        cx.background_spawn(async move {
            self.host.stop();
        })
        .detach();
    }
}

impl Store {
    pub(crate) fn focus_target(&mut self, target: ExecutionTarget, destination: Destination, window: AnyWindowHandle, cx: &mut Context<Self>) {
        let id = target.id().to_owned();
        if self.stopping
            || self.quitting
            || self.reconnecting
            || self.pool.closing.contains(&id)
            || matches!(self.updates.phase, crate::store::update::UpdatePhase::Installing { .. })
        {
            return;
        }
        if self.target_id() == id && self.host.as_ref().is_some_and(|h| !h.has_exited()) {
            return;
        }
        if let Some(slot) = self.pool.peers.get(&id)
            && slot.runtime.host.has_exited()
        {
            self.background_exited(slot.runtime.wire, cx);
        }
        self.cancel_ssh_auto_reconnect(cx);
        self.reconnecting = true;
        self.swapping_target = Some(target.label().to_owned().into());
        let warm = self.pool.peers.get(&id).map(|peer| (peer.runtime.wire, peer.runtime.rpc.clone()));
        if warm.is_none() && matches!(target, ExecutionTarget::Ssh { .. }) {
            let _ = self.ensure_askpass();
        }
        let paths = self.paths.clone();
        let settings = self.paths.desktop_settings();
        let askpass = self.askpass.clone();
        let modules = self.modules.manager.clone();
        let prompt = self.prompt.clone();
        let origin = self.host_generation;
        let local = self.locale();
        let since = self.selections;
        let startup = warm.is_none().then(|| self.wire_carrier_events(origin.wrapping_add(1), cx));
        cx.notify();
        self.active_swap_task = Some(cx.spawn(async move |this: WeakEntity<Store>, cx: &mut AsyncApp| {
            let fail = |detail: String, cx: &mut AsyncApp| {
                let _ = this.update(cx, |s, cx| {
                    if s.host_generation != origin || s.stopping {
                        return;
                    }
                    s.reconnecting = false;
                    s.swapping_target = None;
                    cx.notify();
                });
                let _ = window.update(cx, |_, window, cx| {
                    let message = crate::i18n::format(local, "ssh.swapFailed", &[("target", &target.label()), ("error", &detail)]);
                    window.push_notification(Notification::error(message), cx);
                });
            };
            let mut fresh = None;
            let mut existing = None;
            let rpc = if let Some((wire, rpc)) = warm {
                existing = Some(wire);
                rpc
            } else {
                let Some((events, exit)) = startup else { return };
                let requested = target.clone();
                let (tx, rx) = async_channel::bounded::<boot::Step>(32);
                let progress_store = this.clone();
                let progress_label = target.label().to_owned();
                cx.spawn(async move |cx| {
                    while let Ok(step) = rx.recv().await {
                        let _ = progress_store.update(cx, |s, cx| {
                            if s.host_generation == origin && s.reconnecting {
                                s.swapping_target = Some(format!("{progress_label} · {}", step.text).into());
                                cx.notify();
                            }
                        });
                    }
                })
                .detach();
                let result = cx
                    .background_spawn(async move {
                        let progress = |step| {
                            let _ = tx.try_send(step);
                        };
                        let fallback = std::sync::atomic::AtomicBool::new(false);
                        let ask = |error: String| {
                            let (reply, answer) = mpsc::channel();
                            if prompt.send_blocking(RuntimePrompt { error, reply }).is_err() {
                                return boot::RuntimeChoice::Quit;
                            }
                            match answer.recv() {
                                Ok(boot::RuntimeChoice::Windows) => {
                                    // Never let a fallback start a second writer in the Windows home.
                                    fallback.store(true, std::sync::atomic::Ordering::Relaxed);
                                    boot::RuntimeChoice::Quit
                                }
                                Ok(choice) => choice,
                                Err(_) => boot::RuntimeChoice::Quit,
                            }
                        };
                        let result = boot::start_target(&paths, requested, events, askpass.as_ref(), &modules, &ask, &progress);
                        (result, fallback.into_inner())
                    })
                    .await;
                let host = match result {
                    (Ok(started), _) => Arc::new(started.host),
                    (Err(_), true) => {
                        let _ = this.update(cx, |s, cx| {
                            s.reconnecting = false;
                            s.swapping_target = None;
                            cx.notify();
                        });
                        let _ = window.update(cx, |_, window, cx| super::navigate(ExecutionTarget::windows(), Destination::Home, window, cx));
                        return;
                    }
                    (Err(error), _) => {
                        fail(format!("{error:#}"), cx);
                        return;
                    }
                };
                let (rpc, events) = match RpcClient::connect(host.ready()) {
                    Ok(pair) => pair,
                    Err(error) => {
                        cx.background_spawn(async move {
                            host.stop();
                        })
                        .detach();
                        fail(format!("{error:#}"), cx);
                        return;
                    }
                };
                fresh = Some(Fresh { host, rpc: rpc.clone(), events, exit });
                rpc
            };
            // The RPC worker queues calls during a reconnect. Bound this probe so a stale
            // socket never takes the foreground away from a working target.
            let info = cx
                .background_spawn(async move { rpc.request::<AppInfo>("app.info", Value::Null).await })
                .with_timeout(Duration::from_secs(15), cx.background_executor())
                .await;
            let Ok(Ok(info)) = info else {
                if let Some(created) = fresh {
                    created.discard(cx);
                }
                fail(crate::i18n::text(local, "app.connectionLost").to_owned(), cx);
                return;
            };
            if let Some(candidate) = &fresh {
                while let Ok(event) = candidate.events.try_recv() {
                    if matches!(event, RpcEvent::State(ConnectionState::Open)) {
                        break;
                    }
                }
            }
            let flush = cx.update(|cx| Ide::global(cx).update(cx, |ide, cx| ide.prepare_switch(cx)));
            if !matches!(flush.with_timeout(QUIT_FLUSH_TIMEOUT, cx.background_executor()).await, Ok(Ok(()))) {
                if let Some(created) = fresh {
                    created.discard(cx);
                }
                fail(crate::i18n::text(local, "ide.ideSwitchSaveFailed").to_owned(), cx);
                return;
            }
            let mut superseded = false;
            let activated = this
                .update(cx, |s, cx| {
                    if s.stopping || s.quitting || s.host_generation != origin {
                        return false;
                    }
                    if s.selections != since || !Ide::global(cx).read(cx).switch_ready(cx) {
                        superseded = true;
                        return false;
                    }
                    if let Some(wire) = existing
                        && !s.pool.peers.get(&id).is_some_and(|peer| {
                            peer.runtime.wire == wire && peer.connection == ConnectionState::Open && !peer.runtime.host.has_exited()
                        })
                    {
                        return false;
                    }
                    if fresh.as_ref().is_some_and(|created| created.host.has_exited()) {
                        return false;
                    }
                    let incoming = s.pool.peers.remove(&id);
                    let previous = s.target_id();
                    let same = previous == id;
                    if !same {
                        s.park_current(cx);
                    }
                    s.pool.entries.remove(&id);
                    s.pool.order.retain(|item| *item != id);
                    s.host_generation = s.host_generation.wrapping_add(1);
                    s.target = Some(target.clone());
                    s.reconnecting = false;
                    s.swapping_target = None;
                    s.ssh_reconnect = SshAutoReconnect::Idle;
                    s.ssh_retry_now = None;
                    s.ssh_reconnect_task = None;
                    s.info = Some(info);
                    s.phase = Phase::Ready;
                    s.pending_reconnected = true;
                    if !same {
                        s.clear_foreground(cx);
                    }
                    s.pool.landing = (destination != Destination::Home).then_some((s.host_generation, s.selections, destination));
                    if let Some(created) = fresh.take() {
                        let wire = s.host_generation;
                        s.host = Some(created.host);
                        s.rpc = Some(created.rpc);
                        s.pool.front = wire;
                        s.spawn_exit_watcher(wire, created.exit, cx);
                        s.spawn_rpc_pump(wire, created.events, cx);
                        s.tunnel_status = s.tunnels.status();
                        if s.is_ssh() {
                            s.start_auto_tunnels(cx);
                        }
                    } else if let Some(peer) = incoming {
                        s.pool.front = peer.runtime.wire;
                        s.host = Some(peer.runtime.host);
                        s.rpc = Some(peer.runtime.rpc);
                        s.tunnels = peer.runtime.tunnels;
                        s.tunnel_status = s.tunnels.status();
                        s.summaries = peer.raw;
                    } else {
                        return false;
                    }
                    s.handle(RpcEvent::State(ConnectionState::Open), cx);
                    cx.emit(StoreEvent::SummariesChanged);
                    cx.notify();
                    true
                })
                .unwrap_or(false);
            if !activated {
                if let Some(created) = fresh {
                    created.discard(cx);
                }
                fail(crate::i18n::text(local, if superseded { "agent.switchSuperseded" } else { "app.connectionLost" }).to_owned(), cx);
                return;
            }
            if let Err(error) = rainy_carrier::targets::save_target(&settings, &target) {
                log::warn!("The selected target could not be saved: {error:#}");
            }
        }));
    }

    fn park_current(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.target.clone() else { return };
        let id = target.id().to_owned();
        let ide = Ide::global(cx).read(cx);
        let projects = ide.workspaces.clone();
        let archived = self.archived_projects.iter().map(|w| w.workspace_id.clone()).collect();
        let raw = self.summaries.clone();
        let mut entry = TargetOverview { target, projects, chats: visible(&raw, &archived), online: false, connected: false };
        let tunnels = std::mem::replace(&mut self.tunnels, Arc::new(TunnelManager::new(self.askpass.clone())));
        let runtime = (self.host.take(), self.rpc.take());
        match runtime {
            (Some(host), Some(rpc)) if !host.has_exited() => {
                // The original RPC pump remains attached. Single-file handles are recreated
                // from the encrypted per-target record, so retire the previous grants.
                for file in ide.tabs.iter().filter_map(|key| ide.single_file(key)) {
                    let release = rpc.call("ide", json!({"op":"files.closeSingle","workspaceId":file.workspace_id}));
                    cx.background_spawn(async move {
                        let _ = release.await;
                    })
                    .detach();
                }
                let wire = self.wire_id();
                let runtime = Runtime { host, rpc, tunnels, wire };
                entry.connected = true;
                entry.online = self.connection == ConnectionState::Open;
                self.pool.peers.insert(id.clone(), Peer { runtime, connection: self.connection, raw, archived, revision: 0 });
                self.refresh_background(wire, cx);
            }
            (host, rpc) => {
                entry.mark_offline();
                cx.background_spawn(async move {
                    if let Some(rpc) = rpc {
                        rpc.close();
                    }
                    tunnels.stop_all();
                    drop(host);
                })
                .detach();
            }
        }
        self.pool.record(entry);
        self.catalog_changed(cx);
    }

    fn clear_foreground(&mut self, cx: &mut Context<Self>) {
        self.summaries = Default::default();
        self.archived_projects.clear();
        self.history.take();
        self.chats.clear();
        self.chat_used.clear();
        self.reading.clear();
        self.selected = None;
        self.navigation = Default::default();
        self.draft = Default::default();
        self.carry_draft = false;
        self.draft_team = None;
        self.draft_model = None;
        self.pending_permission = None;
        self.pending_worktree = false;
        self.pending_orchestrate = None;
        self.selections += 1;
        self.models = None;
        self.external_agents.clear();
        self.pending_external = None;
        self.pending_external_model = None;
        self.clear_all_teams();
        self.host_metrics = None;
        cx.emit(StoreEvent::SelectionChanged);
    }
}
