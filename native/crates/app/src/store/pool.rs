//! One foreground workbench and a live connection per visited target. The wire ID follows
//! the process for its lifetime. host_generation changes at each foreground activation.
mod switch;

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::component::{WindowExt as _, notification::Notification};
use gpui_kit::*;
use rainy_carrier::{ConnectionState, ExecutionTarget, HostProcess, RpcClient, RpcEvent, ssh_tunnel::TunnelManager, window_state};
use rainy_protocol::{IdeWorkspace, SessionStateEvent, SessionSummary};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{Store, StoreEvent, ide::Ide, lifecycle::apply_state_to_summaries, sessions::upsert_summary_in_place};
use crate::ui::tr;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Destination {
    #[default]
    Home,
    Project(String),
    NewChat(String),
    Chat(String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TargetOverview {
    pub target: ExecutionTarget,
    #[serde(skip)]
    pub online: bool,
    #[serde(skip)]
    pub connected: bool,
    pub projects: Vec<IdeWorkspace>,
    pub chats: Vec<SessionSummary>,
}

pub(super) struct Runtime {
    pub host: Arc<HostProcess>,
    pub rpc: RpcClient,
    pub tunnels: Arc<TunnelManager>,
    pub wire: u64,
}

impl Runtime {
    pub fn stop(self) {
        self.rpc.close();
        self.tunnels.stop_all();
        self.host.stop();
    }
}

struct Peer {
    runtime: Runtime,
    connection: ConnectionState,
    raw: Rc<Vec<SessionSummary>>,
    archived: HashSet<String>,
    revision: u64,
}

#[derive(Default)]
pub(super) struct Pool {
    pub(super) front: u64,
    peers: HashMap<String, Peer>,
    order: Vec<String>,
    entries: HashMap<String, Rc<TargetOverview>>,
    closing: HashSet<String>,
    landing: Option<(u64, u64, Destination)>,
    pending_write: Option<Task<()>>,
    write_order: Arc<Mutex<u64>>,
    revision: u64,
}

impl Pool {
    pub(super) fn drain(&mut self) -> Vec<Runtime> {
        self.peers.drain().map(|(_, p)| p.runtime).collect()
    }

    pub(super) fn update_hosts(&self) -> Option<Vec<Arc<HostProcess>>> {
        if !self.closing.is_empty() || self.peers.values().any(|p| p.connection != ConnectionState::Open || p.runtime.host.has_exited()) {
            return None;
        }
        Some(self.peers.values().map(|peer| peer.runtime.host.clone()).collect())
    }

    fn record(&mut self, overview: TargetOverview) {
        let id = overview.target.id().to_owned();
        self.order.retain(|target| target != &id);
        self.order.insert(0, id.clone());
        self.entries.insert(id, Rc::new(overview));
    }

    fn forget_live(&mut self, id: &str) -> Option<Runtime> {
        let peer = self.peers.remove(id)?;
        if let Some(entry) = self.entries.get_mut(id) {
            Rc::make_mut(entry).mark_offline();
        }
        Some(peer.runtime)
    }

    fn owner(&self, wire: u64) -> Option<String> {
        self.peers.iter().find(|(_, p)| p.runtime.wire == wire).map(|(id, _)| id.clone())
    }
}

impl TargetOverview {
    fn replace_chats(entry: &mut Rc<Self>, chats: Vec<SessionSummary>) {
        if let Some(row) = Rc::get_mut(entry) {
            row.chats = chats;
        } else {
            *entry = Rc::new(Self {
                target: entry.target.clone(),
                online: entry.online,
                connected: entry.connected,
                projects: entry.projects.clone(),
                chats,
            });
        }
    }

    fn mark_offline(&mut self) {
        self.online = false;
        self.connected = false;
        for chat in &mut self.chats {
            chat.status = "idle".into();
            chat.awaiting_approval = None;
        }
    }
}

fn visible(raw: &[SessionSummary], archived: &HashSet<String>) -> Vec<SessionSummary> {
    let mut members = HashMap::new();
    for summary in raw {
        for link in summary.collaboration.iter().flatten() {
            members.insert(link.session_id.as_str(), summary.id.as_str());
        }
    }
    let approvals: HashSet<_> =
        raw.iter().filter(|s| s.awaiting_approval == Some(true)).filter_map(|s| members.get(s.id.as_str()).copied()).collect();
    let running: HashSet<_> =
        raw.iter().filter(|s| matches!(s.status.as_str(), "running" | "compacting")).filter_map(|s| members.get(s.id.as_str()).copied()).collect();
    raw.iter()
        .filter(|s| !s.archived && !members.contains_key(s.id.as_str()) && !s.workspace_id.as_ref().is_some_and(|id| archived.contains(id)))
        .map(|s| {
            let mut row = s.clone();
            if approvals.contains(row.id.as_str()) {
                row.awaiting_approval = Some(true);
            }
            if running.contains(row.id.as_str()) {
                row.status = "running".into();
            }
            row
        })
        .collect()
}

#[derive(Serialize, Deserialize)]
struct Catalog {
    version: u32,
    targets: Vec<TargetOverview>,
}

/// Keep only navigation metadata. No messages, tool calls, external thread IDs or live
/// status are read back from this cache. The Host always decides what can be opened.
fn for_disk(entry: &TargetOverview) -> TargetOverview {
    let mut cached = TargetOverview {
        target: entry.target.clone(),
        projects: entry.projects.clone(),
        chats: entry
            .chats
            .iter()
            .take(500)
            .map(|s| SessionSummary {
                id: s.id.clone(),
                title: s.title.clone(),
                workspace_id: s.workspace_id.clone(),
                cwd: s.cwd.clone(),
                updated_at: s.updated_at,
                pinned: s.pinned,
                ..Default::default()
            })
            .collect(),
        online: false,
        connected: false,
    };
    cached.mark_offline();
    cached
}

pub fn navigate(target: ExecutionTarget, destination: Destination, window: &mut Window, cx: &mut App) {
    let s = Store::global(cx);
    if s.read(cx).target.as_ref().is_some_and(|t| t.id() == target.id()) && s.read(cx).connection == ConnectionState::Open {
        let project = |id: &str| Ide::global(cx).read(cx).workspaces.iter().find(|p| p.workspace_id == id).cloned();
        match destination {
            Destination::Home => {}
            Destination::Project(id) => {
                if let Some(w) = project(&id) {
                    crate::ui::navigation::open_project(w, window, cx);
                }
            }
            Destination::NewChat(id) => {
                if let Some(w) = project(&id) {
                    crate::ui::navigation::new_in(w, window, cx);
                }
            }
            Destination::Chat(id) => crate::ui::navigation::resume(id, window, cx),
        }
        return;
    }
    s.update(cx, |s, cx| s.focus_target(target, destination, window.window_handle(), cx));
}

/// Explicit disconnection is the only time a background Host is asked to freeze.
pub fn disconnect(target_id: &str, window: &mut Window, cx: &mut App) {
    let id = target_id.to_owned();
    Store::global(cx).update(cx, |s, cx| {
        let Some(peer) = s.pool.peers.get(&id) else { return };
        if s.reconnecting || matches!(s.updates.phase, super::update::UpdatePhase::Installing { .. }) || !s.pool.closing.insert(id.clone()) {
            return;
        }
        let host = peer.runtime.host.clone();
        let wire = peer.runtime.wire;
        cx.spawn_in(window, async move |this, cx| {
            let idle = cx
                .background_spawn(async move {
                    if matches!(host.inspect_activity("freeze"), Ok(false)) {
                        true
                    } else {
                        let _ = host.inspect_activity("resume");
                        false
                    }
                })
                .await;
            let _ = this.update_in(cx, |s, window, cx| {
                if s.pool.owner(wire).as_ref() == Some(&id) && idle {
                    if let Some(runtime) = s.pool.forget_live(&id) {
                        crate::web::preview::close_wire(runtime.wire);
                        cx.spawn(async move |this, cx| {
                            cx.background_spawn(async move { runtime.stop() }).await;
                            let _ = this.update(cx, |s, cx| {
                                s.pool.closing.remove(&id);
                                cx.notify();
                            });
                        })
                        .detach();
                    }
                    s.catalog_changed(cx);
                } else {
                    s.pool.closing.remove(&id);
                    if !idle {
                        let message = crate::i18n::text(s.locale(), "agent.hostBusy");
                        window.push_notification(Notification::warning(message), cx);
                    }
                }
            });
        })
        .detach();
    });
}

impl Store {
    pub(crate) fn wire_id(&self) -> u64 {
        self.pool.front
    }

    pub(crate) fn has_landing(&self) -> bool {
        self.pool.landing.as_ref().is_some_and(|(host, epoch, _)| *host == self.host_generation && *epoch == self.selections)
    }

    /// A cross-host click beats the previous selection remembered on that host. Wait for both
    /// lists before resolving IDs, and give a newer selection precedence over the delayed click.
    pub(super) fn finish_landing(&mut self, cx: &mut Context<Self>) {
        if !self.has_landing() {
            self.pool.landing = None;
            return;
        }
        let ide = Ide::global(cx).read(cx);
        if !ide.restored || self.pending_summary_edits.is_some() {
            return;
        }
        let Some(window) = ide.window_handle() else { return };
        let Some((host, epoch, destination)) = self.pool.landing.take() else { return };
        let Some(target) = self.target.clone() else { return };
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, cx| {
                let s = Store::global(cx).read(cx);
                if s.host_generation != host || s.selections != epoch {
                    return;
                }
                let ide = Ide::global(cx).read(cx);
                let exists = match &destination {
                    Destination::Project(id) | Destination::NewChat(id) => ide.workspaces.iter().any(|p| p.workspace_id == *id),
                    Destination::Chat(id) => s.history().iter().any(|row| row.id == *id && !row.archived),
                    Destination::Home => true,
                };
                if exists {
                    navigate(target, destination, window, cx);
                } else {
                    window.push_notification(Notification::warning(tr(cx, "agent.destinationGone")), cx);
                }
            });
        });
    }

    pub fn other_targets(&self) -> Vec<Rc<TargetOverview>> {
        self.pool
            .order
            .iter()
            .filter(|id| self.target.as_ref().is_none_or(|target| target.id() != id.as_str()))
            .filter_map(|id| self.pool.entries.get(id).cloned())
            .collect()
    }

    pub(super) fn restore_catalog(&self, cx: &mut Context<Self>) {
        let path = self.paths.user_data.join("targets-v1.bin");
        let settings = self.paths.desktop_settings();
        let task = cx.background_spawn(async move {
            let Some(data) = window_state::load_recovery(&path).ok().flatten() else { return Vec::new() };
            let Ok(mut saved) = serde_json::from_slice::<Catalog>(&data) else { return Vec::new() };
            if saved.version != 1 {
                return Vec::new();
            }
            let mut known = rainy_carrier::targets::wsl_distributions();
            known.push(ExecutionTarget::windows());
            if let Ok(prefs) = rainy_carrier::targets::read_preferences(&settings) {
                known.extend(rainy_carrier::ssh::hosts(&prefs).into_iter().map(|host| host.target));
            }
            saved.targets.retain(|row| known.contains(&row.target));
            saved.targets
        });
        cx.spawn(async move |this, cx| {
            let saved = task.await;
            let _ = this.update(cx, |s, cx| {
                for mut row in saved {
                    let id = row.target.id().to_owned();
                    if s.pool.entries.contains_key(&id) || s.target_id() == id {
                        continue;
                    }
                    row.mark_offline();
                    s.pool.order.push(id.clone());
                    s.pool.entries.insert(id, Rc::new(row));
                }
                cx.emit(StoreEvent::SummariesChanged);
                cx.notify();
            });
        })
        .detach();
    }

    fn catalog_changed(&mut self, cx: &mut Context<Self>) {
        cx.emit(StoreEvent::SummariesChanged);
        cx.notify();
        self.pool.pending_write = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(600)).await;
            let _ = this.update(cx, |s, cx| s.save_catalog(cx));
        }));
    }

    pub(super) fn save_catalog(&mut self, cx: &mut Context<Self>) {
        let mut targets: Vec<_> = self.other_targets().iter().take(32).map(|entry| for_disk(entry)).collect();
        if let Some(target) = self.target.clone()
            && let Some(ide) = Ide::try_global(cx)
            && ide.read(cx).restored
        {
            let active = TargetOverview {
                target,
                online: false,
                connected: false,
                projects: ide.read(cx).workspaces.clone(),
                chats: self.history().iter().filter(|s| !s.archived).take(500).cloned().collect(),
            };
            targets.insert(0, for_disk(&active));
        }
        if targets.is_empty() {
            return;
        }
        let path = self.paths.user_data.join("targets-v1.bin");
        self.pool.revision += 1;
        let revision = self.pool.revision;
        let latest = self.pool.write_order.clone();
        cx.background_spawn(async move {
            let mut previous = latest.lock().unwrap_or_else(|p| p.into_inner());
            if *previous >= revision {
                return;
            }
            if let Ok(data) = serde_json::to_vec(&Catalog { version: 1, targets }) {
                if let Err(error) = window_state::save_recovery(&path, &data) {
                    log::warn!("Target catalog save failed: {error}");
                } else {
                    *previous = revision;
                }
            }
        })
        .detach();
    }

    pub(super) fn background_exited(&mut self, wire: u64, cx: &mut Context<Self>) {
        let Some(id) = self.pool.owner(wire) else { return };
        if let Some(runtime) = self.pool.forget_live(&id) {
            crate::web::preview::close_wire(wire);
            cx.background_spawn(async move {
                runtime.rpc.close();
                runtime.tunnels.stop_all();
            })
            .detach();
        }
        self.catalog_changed(cx);
    }

    pub(super) fn background_event(&mut self, wire: u64, event: RpcEvent, cx: &mut Context<Self>) -> bool {
        if let RpcEvent::Event { name, .. } = &event
            && !matches!(name.as_str(), "session.state" | "sessions.changed" | "sessions.removed" | "collab.changed")
        {
            // The full transcript remains on its original Host. Never replay remote streams
            // through the active chat, even when two targets have an identical session ID.
            return true;
        }
        let Some(id) = self.pool.owner(wire) else { return false };
        let Some(peer) = self.pool.peers.get_mut(&id) else { return false };
        let Some(overview) = self.pool.entries.get_mut(&id) else { return false };
        let refresh = match event {
            RpcEvent::State(state) => {
                peer.connection = state;
                Rc::make_mut(overview).online = state == ConnectionState::Open;
                state == ConnectionState::Open
            }
            RpcEvent::Event { name, data } => {
                if !update_rows(&mut peer.raw, &name, data) {
                    return true;
                }
                peer.revision += 1;
                TargetOverview::replace_chats(overview, visible(&peer.raw, &peer.archived));
                name == "collab.changed"
            }
        };
        if refresh {
            self.refresh_background(wire, cx);
        }
        self.catalog_changed(cx);
        true
    }

    fn refresh_background(&mut self, wire: u64, cx: &mut Context<Self>) {
        let Some(id) = self.pool.owner(wire) else { return };
        let peer = &self.pool.peers[&id];
        let revision = peer.revision;
        let rpc = peer.runtime.rpc.clone();
        cx.spawn(async move |this, cx| {
            let Ok(mut rows) = rpc.request::<Vec<SessionSummary>>("sessions.list", json!({})).await else { return };
            rows.sort_by(|a, b| b.updated_at.total_cmp(&a.updated_at));
            let _ = this.update(cx, |s, cx| {
                let Some(peer) = s.pool.peers.get_mut(&id) else { return };
                if peer.runtime.wire != wire || peer.revision != revision {
                    return;
                }
                peer.raw = Rc::new(rows);
                if let Some(entry) = s.pool.entries.get_mut(&id) {
                    TargetOverview::replace_chats(entry, visible(&peer.raw, &peer.archived));
                }
                s.catalog_changed(cx);
            });
        })
        .detach();
    }
}

fn update_rows(raw: &mut Rc<Vec<SessionSummary>>, name: &str, data: serde_json::Value) -> bool {
    match name {
        "session.state" => {
            let Ok(event) = serde_json::from_value::<SessionStateEvent>(data) else { return false };
            apply_state_to_summaries(raw, &event.session_id, &event.status, !event.approvals.is_empty())
        }
        "sessions.changed" => {
            let Ok(summary) = serde_json::from_value::<SessionSummary>(data) else { return false };
            upsert_summary_in_place(Rc::make_mut(raw), summary);
            true
        }
        "sessions.removed" => {
            let Some(id) = data["sessionId"].as_str() else { return false };
            Rc::make_mut(raw).retain(|s| s.id != id);
            true
        }
        "collab.changed" => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    fn sample(id: &str) -> SessionSummary {
        SessionSummary { id: id.into(), title: id.into(), workspace_id: Some("same-project".into()), status: "idle".into(), ..Default::default() }
    }

    #[test]
    fn jobs_with_the_same_session_id_update_only_the_origin() {
        let a = Rc::new(vec![sample("same-id")]);
        let mut b = a.clone();
        let state = json!({"sessionId":"same-id","status":"running","approvals":[]});
        assert!(update_rows(&mut b, "session.state", state.clone()));
        assert!(!update_rows(&mut b, "session.state", state));
        assert_eq!(a[0].status, "idle");
        assert_eq!(b[0].status, "running");
        assert!(!update_rows(&mut b, "session.stream", json!({"sessionId":"same-id"})));
        assert!(update_rows(&mut b, "sessions.removed", json!({"sessionId":"same-id"})));
        assert!(b.is_empty());
        assert_eq!(a.len(), 1);
    }

    #[test]
    fn team_approval_and_activity_roll_up_only_in_their_own_project() {
        let mut parent = sample("team");
        parent.collaboration = Some(vec![rainy_protocol::CollabSpeaker { name: "test".into(), session_id: "child".into() }]);
        let mut child = sample("child");
        child.awaiting_approval = Some(true);
        child.status = "running".into();
        let mut archived = sample("archived");
        archived.archived = true;
        let raw = vec![child, parent, archived];
        let rows = visible(&raw, &HashSet::new());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "team");
        assert_eq!(rows[0].status, "running");
        assert_eq!(rows[0].awaiting_approval, Some(true));
        assert!(visible(&raw, &HashSet::from(["same-project".into()])).is_empty());
    }

    #[test]
    fn offline_catalog_is_not_a_live_connection_or_an_agent_transcript() {
        let mut chat = sample("shared");
        chat.external_thread_id = Some("never-cache-thread".into());
        chat.status = "running".into();
        chat.awaiting_approval = Some(true);
        let live = TargetOverview { target: ExecutionTarget::windows(), projects: Vec::new(), online: true, connected: true, chats: vec![chat] };
        let encoded = serde_json::to_string(&for_disk(&live)).unwrap();
        assert!(!encoded.contains("never-cache-thread"));
        let restored: TargetOverview = serde_json::from_str(&encoded).unwrap();
        assert!(!restored.online && !restored.connected);
        assert_eq!(restored.chats[0].status, "idle");
        assert_eq!(restored.chats[0].awaiting_approval, None);
        assert_eq!(live.chats[0].status, "running");
    }
}
