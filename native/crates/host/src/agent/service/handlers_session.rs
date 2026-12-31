//! Session lifecycle (`sessions.*`, `usage.stats`) and chat interaction (`chat.*`, `swarm.*`, `external.team*`) RPC handlers.

use std::path::Path;
use std::sync::Arc;

use rainy_protocol::chat::{SessionCreateRequest, SessionSummary, standalone_permission};
use serde_json::{Value, json};

use super::params::{
    ApproveParams, ArchiveParams, BranchParams, BulkParams, CallsParams, CompleteParams, ForkParams, GetParams, ItemParams, ListParams, ModeSessionParams,
    OrchestrateParams, PathParams, PinParams, RenameParams, SearchParams, SendParams, SessionRef, SetModelParams, TeamMemberParams, TeamParams,
};
use super::{Agent, no_worktree, not_found_chat, permission_mode};
use crate::agent::complete;
use crate::agent::external::team::AntigravityTeam;
use crate::agent::external::{check_backend_ref, external_provider_id};
use crate::agent::session::{Session, summary_of};
use crate::agent::store::{ChatFile, MetaPatch, NewChat, Parent, valid_id};
use crate::error::{HostError, HostResult};
use crate::locale::l;
use crate::settings::ModelSelection;

/// The most chats one `sessions.bulk` request takes.
const MAX_BULK: usize = 1000;
const DEFAULT_ENTRY_SEARCH_LIMIT: usize = 100;
const MAX_ENTRY_SEARCH_LIMIT: usize = 500;
const MAX_ENTRY_SEARCH_QUERY_CHARS: usize = 500;

/// Minimal seam over [`AntigravityTeam`] so idle-team refresh ordering is unit-testable without mutating `HOME`.
trait IdleTeamReader {
    fn refresh(&mut self) -> bool;
    fn has_members(&self) -> bool;
    fn snapshot(&self, after: Option<u64>) -> rainy_protocol::chat::ExternalTeam;
    fn activity(&self, member_id: &str, limit: usize) -> Option<Vec<rainy_protocol::chat::TeamActivity>>;
}

impl IdleTeamReader for AntigravityTeam {
    fn refresh(&mut self) -> bool {
        AntigravityTeam::refresh(self)
    }

    fn has_members(&self) -> bool {
        AntigravityTeam::has_members(self)
    }

    fn snapshot(&self, after: Option<u64>) -> rainy_protocol::chat::ExternalTeam {
        AntigravityTeam::snapshot(self, after)
    }

    fn activity(&self, member_id: &str, limit: usize) -> Option<Vec<rainy_protocol::chat::TeamActivity>> {
        AntigravityTeam::activity(self, member_id, limit)
    }
}

/// Populate and snapshot an idle Antigravity team from disk without opening a full [`Session`].
fn load_idle_antigravity_team(mut team: impl IdleTeamReader, session_id: String, after: Option<u64>) -> Option<rainy_protocol::chat::ExternalTeam> {
    team.refresh();
    if !team.has_members() {
        return None;
    }
    let mut snapshot = team.snapshot(after);
    snapshot.session_id = session_id;
    Some(snapshot)
}

/// Populate an idle Antigravity team from disk and read one member's recent activity steps.
fn load_idle_antigravity_member(mut team: impl IdleTeamReader, member_id: &str) -> Option<Vec<rainy_protocol::chat::TeamActivity>> {
    team.refresh();
    team.activity(member_id, 120)
}

impl Agent {
    /// Archives or restores a chat; archiving stops a reply that is still running.
    pub(super) async fn archive_chat(&self, id: &str, archived: bool) -> HostResult<SessionSummary> {
        if archived && let Some(session) = self.live(id) {
            session.abort();
        }
        self.set_meta(id, MetaPatch { archived: Some(archived), ..MetaPatch::default() }).await
    }

    /// Deletes a chat with its worktree, snapshots and spilled output; a coordinator takes its swarm workers' live sessions with it.
    pub(super) async fn delete_chat(&self, id: &str) -> HostResult<()> {
        let _opening = self.opening.lock().await;
        if let Some((workspace, topic)) = rainy_protocol::team_key(id) {
            return self.delete_team(workspace, topic).await;
        }
        self.delete_chat_record(id, true).await
    }

    /// Caller holds `opening` for the whole operation, including any member chats.
    pub(super) async fn delete_chat_record(&self, id: &str, remove_worktree: bool) -> HostResult<()> {
        if !valid_id(id) {
            return Err(not_found_chat());
        }
        let stored = self.services.store.get(id);
        let is_coordinator = stored.as_ref().and_then(|chat| chat.swarm.as_ref()).is_some_and(|link| link.coordinator == id);
        if is_coordinator {
            let workers = self.services.swarm.worker_ids(id);
            self.services.swarm.cleanup_coordinator(id);
            for worker_id in workers {
                let worker = self.sessions.lock().unwrap().remove(&worker_id);
                if let Some(worker) = worker {
                    worker.session.close().await;
                }
            }
        }
        let live = self.sessions.lock().unwrap().remove(id);
        if let Some(entry) = live {
            entry.session.close().await;
        }
        let worktree = stored.and_then(|chat| chat.worktree);
        self.services.store.delete(id).await?;
        if remove_worktree && let Some(worktree) = worktree {
            self.git.worktree_remove(&worktree).await;
        }
        self.services.snapshots.remove(id);
        let _ = std::fs::remove_dir_all(self.services.env.home.join("spill").join(id));
        self.services.rpc.emit("sessions.removed", json!({ "sessionId": id }));
        Ok(())
    }

    pub(super) fn register_sessions(self: &Arc<Self>) {
        self.on("sessions.list", |agent, params: ListParams| async move {
            let teams = agent.team_summaries(params.workspace_id.as_deref()).await;
            let chats = agent.services.store.list();
            let live_summaries: std::collections::HashMap<String, rainy_protocol::chat::SessionSummary> = {
                let sessions = agent.sessions.lock().unwrap();
                sessions.iter().map(|(id, entry)| (id.clone(), entry.session.summary())).collect()
            };
            let list = chats
                .into_iter()
                .filter(|chat| params.workspace_id.is_none() || chat.workspace_id == params.workspace_id)
                .filter(|chat| params.archived.is_none_or(|archived| chat.archived == archived))
                .map(|chat| live_summaries.get(&chat.id).cloned().unwrap_or_else(|| summary_of(&chat, "idle", false)))
                .chain(teams.into_iter().filter(|chat| params.archived.is_none_or(|archived| chat.archived == archived)))
                .collect::<Vec<_>>();
            Ok(list)
        });
        self.on("sessions.create", |agent, params: SessionCreateRequest| async move {
            let _opening = agent.opening.lock().await;
            if params.standalone && (params.workspace_id.is_some() || params.cwd.is_some() || params.worktree) {
                return Err(HostError::invalid(l(
                    "独立对话不能同时指定项目、工作目录或 Git 工作树。",
                    "A standalone chat cannot specify a project, working directory or Git worktree.",
                )));
            }
            if params.workspace_id.as_ref().is_some_and(|id| agent.services.projects.get(id).is_none_or(|p| p.archived())) {
                return Err(crate::projects::missing());
            }
            // Every chat records its mode, so a later change of the default in Settings does not reach it.
            let permission = match params.permission {
                Some(mode) => permission_mode(&mode)?,
                None if params.standalone => standalone_permission(&agent.services.settings.default_permission()).to_owned(),
                None => agent.services.settings.default_permission(),
            };
            let external_backend = match params.external_backend {
                Some(backend) => Some(check_backend_ref(&backend)?),
                None => None,
            };
            let model = match (&external_backend, params.model) {
                (Some(backend), Some(selection)) => Some(ModelSelection {
                    provider: external_provider_id(&backend.kind),
                    model: if selection.model.trim().is_empty() { "default".into() } else { selection.model.trim().to_owned() },
                    thinking: selection.thinking.as_deref().map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned),
                }),
                (Some(_), None) => None,
                (None, sel) => sel,
            };
            let env = &agent.services.env;
            let cwd = if params.standalone {
                env.create_standalone_dir()?
            } else {
                agent.cwd_for(params.workspace_id.as_deref()).or(params.cwd).unwrap_or_else(|| env.home.to_string_lossy().into_owned())
            };
            let (cwd, worktree) = if params.worktree {
                let (worktree, inside) = agent.git.worktree_add(Path::new(&cwd), &env.home.join("worktrees")).await?;
                (inside, Some(worktree))
            } else {
                (cwd, None)
            };
            let chat = agent.services.store.create(NewChat {
                workspace_id: params.workspace_id, cwd: cwd.clone(), model, permission: Some(permission), worktree, external_backend, ..Default::default()
            }).inspect_err(|_| {
                if params.standalone {
                    let _ = std::fs::remove_dir(&cwd);
                }
            })?;
            let created = summary_of(&chat, "idle", false);
            agent.services.rpc.emit("sessions.changed", &created);
            Ok(created)
        });
        self.on("sessions.get", |agent, params: GetParams| async move {
            let id = &params.session_id;
            if let Some(session) = agent.live(id) {
                return Ok(session.page_snapshot(params.limit, params.after.as_deref()));
            }
            if let Some(limit) = params.limit {
                let (page, resumed_after) = agent.services.store.read_window(id, None, limit, params.after.clone()).await?;
                // A send may have started while the file was being read.
                if let Some(session) = agent.live(id) {
                    return Ok(session.page_snapshot(Some(limit), params.after.as_deref()));
                }
                let chat = agent.services.store.get(id).ok_or_else(not_found_chat)?;
                let session = Session::from_file(agent.services.clone(), ChatFile { chat, entries: Vec::new(), kept: Vec::new() });
                let mut snapshot = session.snapshot(None);
                snapshot.entries = page.entries;
                snapshot.has_earlier = Some(page.has_earlier);
                snapshot.earlier_count = page.earlier_count;
                snapshot.resumed_after = resumed_after;
                return Ok(snapshot);
            }
            Ok(agent.session(id).await?.page_snapshot(None, params.after.as_deref()))
        });
        self.on("sessions.history", |agent, params: rainy_protocol::HistoryRequest| async move {
            let valid_anchor = |anchor: Option<&str>| anchor.is_some_and(|s| !s.is_empty() && s.len() <= 1024);
            let has_before = params.before.is_some();
            let has_around = params.around.is_some();
            if !(1..=400).contains(&params.limit) || (has_before == has_around) {
                return Err(HostError::invalid(l("历史记录分页参数无效。", "Invalid history page parameters.")));
            }
            if let Some(around) = params.around {
                if !valid_anchor(Some(&around)) {
                    return Err(HostError::invalid(l("历史记录分页参数无效。", "Invalid history page parameters.")));
                }
                if let Some(session) = agent.live(&params.session_id) {
                    return session.around(&around, params.limit);
                }
                return agent.services.store.read_around(&params.session_id, around, params.limit).await;
            }
            let before = params.before.unwrap_or_default();
            if !valid_anchor(Some(&before)) {
                return Err(HostError::invalid(l("历史记录分页参数无效。", "Invalid history page parameters.")));
            }
            if let Some(session) = agent.live(&params.session_id) {
                session.earlier(&before, params.limit)
            } else {
                Ok(agent.services.store.read_window(&params.session_id, Some(before), params.limit, None).await?.0)
            }
        });
        self.on("sessions.searchEntries", |agent, params: rainy_protocol::SessionSearchEntriesRequest| async move {
            let query = params.query.trim();
            if query.chars().count() > MAX_ENTRY_SEARCH_QUERY_CHARS {
                return Err(HostError::invalid(l("搜索关键词过长。", "Search query is too long.")));
            }
            if query.is_empty() {
                if agent.services.store.get(&params.session_id).is_none() {
                    return Err(not_found_chat());
                }
                return Ok(rainy_protocol::SessionSearchEntriesResponse::default());
            }
            let limit = params.limit.unwrap_or(DEFAULT_ENTRY_SEARCH_LIMIT).clamp(1, MAX_ENTRY_SEARCH_LIMIT);
            if let Some(session) = agent.live(&params.session_id) {
                return Ok(session.search_entries(query, limit));
            }
            agent.services.store.search_entries(&params.session_id, query.to_owned(), limit).await
        });
        self.on("sessions.rename", |agent, params: RenameParams| async move {
            let title = params.title.trim();
            if title.is_empty() || title.len() > 80 {
                return Err(HostError::invalid(l("标题需为 1–80 字节。", "A title must be 1 to 80 bytes long.")));
            }
            agent.set_meta(&params.session_id, MetaPatch { title: Some(title.to_owned()), ..MetaPatch::default() }).await
        });
        self.on("sessions.archive", |agent, params: ArchiveParams| async move { agent.archive_chat(&params.session_id, params.archived).await });
        self.on("sessions.pin", |agent, params: PinParams| async move {
            agent.set_meta(&params.session_id, MetaPatch { pinned: Some(params.pinned), ..MetaPatch::default() }).await
        });
        // One action on many chats, each as its own request would do it; one that fails does not stop the others.
        self.on("sessions.bulk", |agent, params: BulkParams| async move {
            if !matches!(params.action.as_str(), "archive" | "unarchive" | "pin" | "unpin" | "delete") {
                return Err(HostError::invalid(l("不支持这个批量操作。", "This bulk action is not supported.")));
            }
            if params.session_ids.is_empty() || params.session_ids.len() > MAX_BULK {
                return Err(HostError::invalid(l(&format!("一次可以处理 1–{MAX_BULK} 个对话。"), &format!("A bulk action takes 1 to {MAX_BULK} chats."))));
            }
            let mut seen = std::collections::HashSet::new();
            let (mut done, mut failed) = (0usize, Vec::new());
            for id in params.session_ids.into_iter().filter(|id| seen.insert(id.clone())) {
                let result = match params.action.as_str() {
                    "archive" | "unarchive" => agent.archive_chat(&id, params.action == "archive").await.map(drop),
                    "pin" | "unpin" => agent.set_meta(&id, MetaPatch { pinned: Some(params.action == "pin"), ..MetaPatch::default() }).await.map(drop),
                    _ => agent.delete_chat(&id).await,
                };
                match result {
                    Ok(()) => done += 1,
                    Err(error) => failed.push(json!({ "sessionId": id, "message": error.message })),
                }
            }
            Ok(json!({ "done": done, "failed": failed }))
        });
        self.on("sessions.read", |agent, params: SessionRef| async move {
            if let Some((workspace, topic)) = rainy_protocol::team_key(&params.session_id) {
                return agent.team_meta(workspace, topic, MetaPatch { read_at: Some(crate::text::now_ms() as f64), ..Default::default() }).await;
            }
            let chat = agent.services.store.get(&params.session_id).ok_or_else(not_found_chat)?;
            if chat.read_at.is_some_and(|read| read >= chat.updated_at) {
                return agent.summary(&params.session_id);
            }
            let now = (crate::text::now_ms() as f64).max(chat.updated_at);
            // Update `readAt` in memory + debounced `index.json` without appending repetitive `.jsonl` meta lines.
            let updated = agent.services.store.mark_read(&params.session_id, now)?;
            let changed = if let Some(session) = agent.live(&params.session_id) {
                session.sync_chat(updated);
                session.summary()
            } else {
                summary_of(&updated, "idle", false)
            };
            agent.services.rpc.emit("sessions.changed", &changed);
            Ok(changed)
        });
        self.on("sessions.search", |agent, params: SearchParams| async move {
            let words: Vec<String> = params.query.split_whitespace().map(str::to_lowercase).take(8).collect();
            let store = agent.services.store.clone();
            let found = tokio::task::spawn_blocking(move || store.search(&words, 40)).await.map_err(|error| HostError::other(error.to_string()))?;
            Ok(found.into_iter().map(|(id, snippet)| json!({ "sessionId": id, "snippet": snippet })).collect::<Vec<_>>())
        });
        self.on("usage.stats", |agent, params: rainy_protocol::UsageStatsParams| async move {
            if params.workspace_id.as_ref().is_some_and(|id| id.len() > 128) || params.days > 3660 {
                return Err(HostError::new("invalid", l("用量统计的参数无效。", "The usage request is not valid.")));
            }
            let store = agent.services.store.clone();
            let now = crate::text::now_ms() as f64;
            tokio::task::spawn_blocking(move || store.usage_stats(&params, now)).await.map_err(|error| HostError::other(error.to_string()))
        });
        self.on("sessions.branch", |agent, params: BranchParams| async move {
            let chat = agent.services.store.get(&params.session_id).ok_or_else(not_found_chat)?;
            let mut worktree = chat.worktree.ok_or_else(no_worktree)?;
            agent.git.worktree_branch(&worktree, &params.name).await?;
            worktree.branch = Some(params.name.trim().to_owned());
            agent.set_meta(&params.session_id, MetaPatch { worktree: Some(Some(worktree)), ..MetaPatch::default() }).await
        });
        self.on("sessions.handOff", |agent, params: SessionRef| async move {
            // Serialize under `opening` so no concurrent `session()` / `send()` can reopen or run in the worktree while handing off.
            let _opening = agent.opening.lock().await;
            let chat = agent.services.store.get(&params.session_id).ok_or_else(not_found_chat)?;
            let worktree = chat.worktree.ok_or_else(no_worktree)?;
            if agent.live(&params.session_id).is_some_and(|session| session.running()) {
                return Err(HostError::new("busy", l("对话还在运行，请等它停下再移交。", "The chat is still running. Hand it off once it stops.")));
            }
            let live = agent.sessions.lock().unwrap().remove(&params.session_id);
            if let Some(entry) = live {
                entry.session.close().await;
            }
            let files = agent.git.worktree_hand_off(&worktree, &agent.services.env.home.join("worktrees")).await?;
            let summary = agent.set_meta(&params.session_id, MetaPatch { cwd: Some(worktree.repository.clone()), worktree: Some(None), ..MetaPatch::default() }).await?;
            Ok(json!({ "session": summary, "files": files }))
        });
        self.on("sessions.delete", |agent, params: SessionRef| async move {
            agent.delete_chat(&params.session_id).await?;
            Ok(Value::Null)
        });
        self.on("sessions.fork", |agent, params: ForkParams| async move {
            let file = agent.services.store.read(&params.session_id).await?;
            let index = file.entries.iter().position(|entry| entry.id() == params.entry_id).ok_or_else(|| HostError::new("not-found", l("消息不存在。", "This message does not exist.")))?;
            // Keep the tool results that answer calls in the cut-off reply.
            let end = index + file.entries[index + 1..].iter().take_while(|entry| matches!(entry, rainy_protocol::chat::TranscriptEntry::ToolResult { .. })).count();
            let title = if file.chat.title.is_empty() { l("新对话", "New chat") } else { file.chat.title.clone() };
            let chat = agent.services.store.create(NewChat {
                workspace_id: file.chat.workspace_id.clone(),
                // A branch of a chat in a worktree works in the project's checkout: the worktree stays the first chat's.
                cwd: file.chat.worktree.as_ref().map_or_else(|| file.chat.cwd.clone(), |worktree| worktree.repository.clone()),
                parent: Some(Parent { session_id: params.session_id, entry_id: params.entry_id }),
                entries: file.entries[..=end].to_vec(),
                title: l(&format!("{title}（分支）"), &format!("{title} (branch)")),
                model: file.chat.model.clone(),
                permission: Some(file.chat.permission.clone().unwrap_or_else(|| agent.services.settings.default_permission())),
                worktree: None,
                swarm: None,
                external_backend: file.chat.external_backend.clone(),
            })?;
            let created = summary_of(&chat, "idle", false);
            agent.services.rpc.emit("sessions.changed", &created);
            Ok(created)
        });
    }

    pub(super) fn register_chat(self: &Arc<Self>) {
        self.on("chat.send", |agent, params: SendParams| async move {
            let steer = match params.mode.as_deref() {
                None | Some("queue") => false,
                Some("steer") => true,
                Some(_) => return Err(HostError::invalid("Unknown send mode.")),
            };
            let queued = agent.session(&params.session_id).await?.send(&params.text, params.images.unwrap_or_default(), steer).await?;
            Ok(json!({ "queued": queued }))
        });
        self.on("chat.abort", |agent, params: SessionRef| async move {
            if let Some(session) = agent.live(&params.session_id) {
                session.abort();
            }
            Ok(Value::Null)
        });
        self.on("chat.unqueue", |agent, params: ItemParams| async move { Ok(agent.session(&params.session_id).await?.unqueue(&params.id)) });
        self.on("chat.setModel", |agent, params: SetModelParams| async move { agent.session(&params.session_id).await?.set_model(&params.selection).await });
        self.on("swarm.get", |agent, params: SessionRef| async move {
            let hub = &agent.services.swarm;
            let Some(coordinator) = hub.coordinator_of(&params.session_id) else { return Ok(Value::Null) };
            let title = agent.services.store.get(&coordinator).map(|chat| chat.title).unwrap_or_default();
            Ok(json!({ "coordinatorId": coordinator, "title": title, "posts": hub.posts(&coordinator), "members": hub.members(&coordinator) }))
        });
        self.on("swarm.stop", |agent, params: SessionRef| async move {
            if let Some(coordinator) = agent.services.swarm.coordinator_of(&params.session_id) {
                agent.services.swarm.stop(&coordinator);
            }
            Ok(Value::Null)
        });
        self.on("chat.setOrchestrate", |agent, params: OrchestrateParams| async move {
            agent.session(&params.session_id).await?.set_orchestrate(params.executor.as_ref()).await
        });
        self.on("chat.compact", |agent, params: SessionRef| async move { Ok(json!({ "message": agent.session(&params.session_id).await?.compact_now().await? })) });
        self.on("session.contextBreakdown", |agent, params: SessionRef| async move { agent.session(&params.session_id).await?.context_breakdown() });
        // The team an external agent runs for a chat (an Antigravity swarm or teamwork, Codex sub-agents).
        // Idle chats read lightweight stored metadata directly instead of loading full transcripts into Host RAM.
        self.on("external.team", |agent, params: TeamParams| async move {
            if let Some(session) = agent.live(&params.session_id) {
                return Ok(session.external_team(params.after));
            }
            let chat = agent.services.store.get(&params.session_id).ok_or_else(not_found_chat)?;
            let is_antigravity = chat.external_backend.as_ref().is_some_and(|backend| backend.kind == "antigravity");
            let Some(thread_id) = chat.external_thread_id.filter(|_| is_antigravity) else {
                return Ok(None);
            };
            let session_id = params.session_id;
            let after = params.after;
            tokio::task::spawn_blocking(move || AntigravityTeam::locate(&thread_id).and_then(|team| load_idle_antigravity_team(team, session_id, after)))
                .await
                .map_err(|error| HostError::other(error.to_string()))
        });
        self.on("external.teamMember", |agent, params: TeamMemberParams| async move {
            if let Some(session) = agent.live(&params.session_id) {
                return session.team_activity(&params.member_id).await;
            }
            let not_found_member = || HostError::new("not-found", l("这个成员不在当前对话的团队里。", "This member is not in this chat's team."));
            let chat = agent.services.store.get(&params.session_id).ok_or_else(not_found_chat)?;
            let kind = chat.external_backend.as_ref().map(|backend| backend.kind.as_str());
            let thread_id = chat.external_thread_id.ok_or_else(not_found_member)?;
            if kind == Some("antigravity") {
                let member_id = params.member_id;
                return tokio::task::spawn_blocking(move || {
                    AntigravityTeam::locate(&thread_id).and_then(|team| load_idle_antigravity_member(team, &member_id))
                })
                .await
                .ok()
                .flatten()
                .ok_or_else(not_found_member);
            }
            agent.services.external.codex_activity(&thread_id, &params.member_id, 120).await.ok_or_else(not_found_member)
        });
        self.on("chat.contextBreakdown", |agent, params: SessionRef| async move { agent.session(&params.session_id).await?.context_breakdown() });
        self.on("chat.retry", |agent, params: SessionRef| async move { agent.session(&params.session_id).await?.retry().await.map(|()| Value::Null) });
        self.on("chat.stopCommand", |agent, params: ItemParams| async move { agent.session(&params.session_id).await?.stop_command(params.command_id()?).await });
        self.on("chat.dismissCommand", |agent, params: ItemParams| async move { agent.session(&params.session_id).await?.dismiss_command(params.command_id()?) });
        self.on("chat.setPermission", |agent, params: ModeSessionParams| async move { agent.session(&params.session_id).await?.set_permission(&permission_mode(&params.mode)?).await });
        self.on("chat.approve", |agent, params: ApproveParams| async move {
            if !matches!(params.decision.as_str(), "allow" | "always" | "deny") || params.reason.as_ref().is_some_and(|reason| reason.chars().count() > 4000) {
                return Err(HostError::invalid("Invalid approval."));
            }
            let session = agent.live(&params.session_id).ok_or_else(|| HostError::new("not-found", l("这个操作已不在等待批准。", "This action is no longer waiting for approval.")))?;
            session.approve(&params.tool_call_id, &params.decision, params.reason.as_deref()).map(|()| Value::Null)
        });
        self.on("chat.changes", |agent, params: SessionRef| async move {
            let id = &params.session_id;
            let session = if let Some(session) = agent.live(id) {
                session
            } else {
                let file = agent.services.store.read_review(id).await?;
                // A send may have opened the chat while the review was loading.
                agent.live(id).unwrap_or_else(|| crate::agent::session::Session::from_file(agent.services.clone(), file))
            };
            Ok(session.changes().await)
        });
        self.on("chat.changeBase", |agent, params: PathParams| async move {
            let (base, current) = agent.session(&params.session_id).await?.change_base(&params.path).await?;
            Ok(json!({ "base": base, "current": current }))
        });
        self.on("chat.keep", |agent, params: CallsParams| async move {
            let ids = params.checked()?.to_vec();
            agent.session(&params.session_id).await?.keep(&ids).await?;
            // Clean up kept snapshot records & unreferenced content-addressed blobs when no forked chat inherits this session.
            let has_fork = agent
                .services
                .store
                .list()
                .iter()
                .any(|chat| chat.parent.as_ref().is_some_and(|parent| parent.session_id == params.session_id));
            if !has_fork {
                let snapshots = agent.services.snapshots.clone();
                let session_id = params.session_id;
                let _ = tokio::task::spawn_blocking(move || snapshots.discard(&session_id, &ids)).await;
            }
            Ok(Value::Null)
        });
        self.on("chat.revert", |agent, params: CallsParams| async move {
            let ids = params.checked()?;
            agent.session(&params.session_id).await?.revert(ids).await
        });
        self.on("chat.complete", |agent, params: CompleteParams| async move {
            let chat = params.session_id.as_deref().and_then(|id| agent.services.store.get(id));
            let cwd = chat.map(|chat| chat.cwd).or_else(|| agent.cwd_for(params.workspace_id.as_deref()));
            let query = params.query.clone();
            let mut items = match cwd {
                Some(cwd) => tokio::task::spawn_blocking(move || complete::files(Path::new(&cwd), &query)).await.map_err(|error| HostError::other(error.to_string()))?,
                None => Vec::new(),
            };
            items.extend(complete::chats(&agent.services.store.list(), &params.query, params.session_id.as_deref()));
            Ok(items)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Host;
    use crate::env::HostEnv;
    use rainy_protocol::TranscriptEntry;

    async fn test_agent(root: &Path) -> (Arc<Host>, Arc<Agent>) {
        let env = HostEnv::for_tests(root);
        crate::store::create_private_dir(&env.home).unwrap();
        crate::store::create_private_dir(&env.tmp).unwrap();
        let settings = Arc::new(crate::settings::Settings::load(&env.home, None).unwrap());
        let network = Arc::new(crate::network::Network::new(env.windows, None));
        let projects = Arc::new(crate::projects::Projects::load(env.home.join("projects.json")).unwrap());
        let registry = Arc::new(crate::registry::Registry::new(env.carrier_state_root.clone(), env.target_id.clone()));
        let activity = Arc::new(crate::activity::Activity::default());
        let rpc = Arc::new(crate::rpc::RpcHub::default());
        let server = crate::server::HostServer::new(env.renderer_root(), Vec::new);
        let runtime = crate::runtime::Runtime::new(env.clone(), projects.clone(), registry.clone(), activity.clone()).unwrap();
        let (control, _commands) = crate::control::ControlInput::start();
        let maps = Arc::new(crate::map::ProjectMaps::new(projects.clone()));
        let sysinfo = Arc::new(crate::sysinfo::SysInfo::new());
        let experiments = Arc::new(crate::experiments::Experiments::open(&env.home));
        let host = Arc::new(Host {
            env,
            settings,
            network,
            projects,
            registry,
            activity,
            rpc,
            server,
            runtime,
            control,
            ide: std::sync::OnceLock::new(),
            maps,
            sysinfo,
            experiments,
        });
        let agent = Agent::start(&host, None).await.unwrap();
        (host, agent)
    }

    async fn rpc_call(host: &Host, method: &str, params: Value) -> HostResult<Value> {
        let raw = host.rpc.dispatch_json(method, params).await?;
        Ok(serde_json::from_str(&raw).unwrap())
    }

    #[test]
    fn standalone_chats_have_fresh_directories_and_restore_alongside_legacy_chats() {
        // ControlInput has a blocking stdin reader. Let shutdown_background detach it on Windows.
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let (host, agent) = test_agent(dir.path()).await;
            host.settings.set_default_permission("auto").unwrap();
            let home = &host.env.home;
            // Even if the Host's parent is a Git checkout, only global instructions apply in a fresh chat.
            std::fs::create_dir(dir.path().join(".git")).unwrap();
            std::fs::write(dir.path().join("AGENTS.md"), "previous project").unwrap();
            std::fs::write(home.join("AGENTS.md"), "global").unwrap();
            let project = host.projects.open(dir.path().to_str().unwrap(), None).unwrap();
            host.settings.set_workspace_trusted(&project.id, true).unwrap();
            let bound = rpc_call(&host, "sessions.create", json!({"workspaceId": project.id})).await.unwrap();
            let legacy = rpc_call(&host, "sessions.create", json!({"workspaceId": null})).await.unwrap();
            assert_eq!(bound["cwd"], project.path);
            assert_eq!(legacy["cwd"], json!(home));

            for invalid in [
                json!({"standalone": true, "workspaceId": project.id}),
                json!({"standalone": true, "cwd": dir.path()}),
                json!({"standalone": true, "worktree": true}),
                json!({"standalone": true, "permission": "invalid"}),
            ] {
                assert_eq!(rpc_call(&host, "sessions.create", invalid).await.unwrap_err().code, "invalid-request");
            }
            assert!(!crate::env::standalone_root(home).unwrap().exists());
            let first = rpc_call(&host, "sessions.create", json!({"standalone": true})).await.unwrap();
            let cwd = Path::new(first["cwd"].as_str().unwrap());
            assert!(first["workspaceId"].is_null());
            assert!(!cwd.starts_with(home) && !cwd.starts_with(&host.env.tmp));
            assert!(std::fs::read_dir(cwd).unwrap().next().is_none());
            assert!(!host.settings.is_workspace_trusted(None, Some(cwd)));
            let instructions = crate::agent::instructions::load_baseline(home, cwd).unwrap();
            assert_eq!(instructions.len(), 1);
            assert_eq!(instructions[0].content, "global");
            std::fs::write(cwd.join("notes.txt"), "first chat").unwrap();
            let explicit = rpc_call(&host, "sessions.create", json!({"standalone": true, "permission": "auto"})).await.unwrap();
            let other = Path::new(explicit["cwd"].as_str().unwrap());
            assert_ne!(cwd, other);
            assert!(std::fs::read_dir(other).unwrap().next().is_none());
            assert_eq!(host.projects.list().len(), 1);
            host.settings.set_default_permission("read-only").unwrap();
            let restricted = rpc_call(&host, "sessions.create", json!({"standalone": true})).await.unwrap();

            agent.close().await;
            let store = crate::agent::store::ChatStore::load(home.join("chats")).unwrap();
            for (summary, expected_mode) in [(&bound, "auto"), (&legacy, "auto"), (&first, "ask"), (&explicit, "auto"), (&restricted, "read-only")] {
                let id = summary["id"].as_str().unwrap();
                let restored = store.read(id).await.unwrap().chat;
                assert_eq!(restored.cwd, summary["cwd"].as_str().unwrap());
                assert_eq!(restored.workspace_id.as_deref(), summary["workspaceId"].as_str());
                assert_eq!(restored.permission.as_deref(), Some(expected_mode));
                assert_eq!(store.get(id).unwrap().cwd, restored.cwd);
            }
            assert_eq!(std::fs::read_to_string(cwd.join("notes.txt")).unwrap(), "first chat");
        });
        rt.shutdown_background();
    }

    #[test]
    fn rpc_search_entries_around_earlier_count_idle_team_and_read_at_debounce() {
        // Use an explicit runtime with `shutdown_background` because `ControlInput::start()` spawns a blocking
        // stdin reader task that does not terminate until process exit on Windows.
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let (host, agent) = test_agent(dir.path()).await;
            let created = rpc_call(&host, "sessions.create", json!({ "cwd": dir.path() })).await.unwrap();
            let session_id = created["id"].as_str().unwrap().to_owned();
            let entries: Vec<TranscriptEntry> = (0..25)
                .map(|i| TranscriptEntry::User {
                    id: format!("e{i}"),
                    ts: (1000 + i) as f64,
                    text: if i == 7 || i == 19 { format!("Needle entry {i}") } else { format!("regular message {i}") },
                    images: None,
                })
                .collect();
            agent.services.store.append(&session_id, &entries).await.unwrap();

            // 1. sessions.get returns exact earlierCount on idle paged reads.
            let tail = rpc_call(&host, "sessions.get", json!({ "sessionId": session_id, "limit": 5 })).await.unwrap();
            assert_eq!(tail["entries"].as_array().unwrap().len(), 5);
            assert_eq!(tail["hasEarlier"], true);
            assert_eq!(tail["earlierCount"], 20);

            // 2. sessions.history supports both `before` and `around`, each emitting exact `earlierCount`.
            let before = rpc_call(&host, "sessions.history", json!({ "sessionId": session_id, "before": "e20", "limit": 5 })).await.unwrap();
            assert_eq!(before["entries"][0]["id"], "e15");
            assert_eq!(before["earlierCount"], 15);
            let around = rpc_call(&host, "sessions.history", json!({ "sessionId": session_id, "around": "e7", "limit": 6 })).await.unwrap();
            assert_eq!(around["entries"].as_array().unwrap().len(), 6);
            assert_eq!(around["entries"][0]["id"], "e4");
            assert_eq!(around["earlierCount"], 4);

            // 3. sessions.searchEntries finds matches with snippets and indices.
            let searched = rpc_call(&host, "sessions.searchEntries", json!({ "sessionId": session_id, "query": "needle", "limit": 10 })).await.unwrap();
            assert_eq!(searched["truncated"], false);
            assert_eq!(searched["matches"].as_array().unwrap().len(), 2);
            assert_eq!(searched["matches"][0]["entryId"], "e7");
            assert_eq!(searched["matches"][0]["index"], 7);
            assert_eq!(searched["matches"][1]["entryId"], "e19");
            assert_eq!(searched["matches"][1]["index"], 19);

            // 4. external.team on an idle chat does NOT load the session into live `agent.sessions`.
            assert!(agent.sessions.lock().unwrap().is_empty());
            let team = rpc_call(&host, "external.team", json!({ "sessionId": session_id })).await.unwrap();
            assert!(team.is_null());
            assert!(agent.sessions.lock().unwrap().is_empty(), "idle external.team must not load Session into RAM");

            // 5. sessions.read updates readAt without appending a `.jsonl` meta line.
            let jsonl_path = agent.services.store.chat_path(&session_id);
            let len_before = std::fs::metadata(&jsonl_path).unwrap().len();
            let read_summary = rpc_call(&host, "sessions.read", json!({ "sessionId": session_id })).await.unwrap();
            assert!(read_summary["readAt"].as_f64().is_some());
            assert_eq!(std::fs::metadata(&jsonl_path).unwrap().len(), len_before);

            // 6. Live open session serves identical exact `earlierCount`, `around`, `before`, and `searchEntries` from memory.
            let _live_full = rpc_call(&host, "sessions.get", json!({ "sessionId": session_id })).await.unwrap();
            assert!(agent.live(&session_id).is_some(), "unbounded sessions.get opens live session");
            let live_tail = rpc_call(&host, "sessions.get", json!({ "sessionId": session_id, "limit": 5 })).await.unwrap();
            assert_eq!(live_tail["entries"].as_array().unwrap().len(), 5);
            assert_eq!(live_tail["earlierCount"], 20);
            let live_before = rpc_call(&host, "sessions.history", json!({ "sessionId": session_id, "before": "e20", "limit": 5 })).await.unwrap();
            assert_eq!(live_before["entries"][0]["id"], "e15");
            assert_eq!(live_before["earlierCount"], 15);
            let live_around = rpc_call(&host, "sessions.history", json!({ "sessionId": session_id, "around": "e7", "limit": 6 })).await.unwrap();
            assert_eq!(live_around["entries"].as_array().unwrap().len(), 6);
            assert_eq!(live_around["entries"][0]["id"], "e4");
            assert_eq!(live_around["earlierCount"], 4);
            let live_search = rpc_call(&host, "sessions.searchEntries", json!({ "sessionId": session_id, "query": "needle", "limit": 10 })).await.unwrap();
            assert_eq!(live_search["matches"].as_array().unwrap().len(), 2);
            assert_eq!(live_search["matches"][0]["entryId"], "e7");
            assert_eq!(live_search["matches"][1]["entryId"], "e19");

            agent.close().await;
        });
        rt.shutdown_background();
    }

    #[test]
    fn idle_antigravity_team_helpers_refresh_members_posts_and_member_activity() {
        struct MockIdleTeam {
            refreshed: bool,
            populate_on_refresh: bool,
            last_after: std::cell::Cell<Option<u64>>,
            last_limit: std::cell::Cell<Option<usize>>,
        }

        impl IdleTeamReader for MockIdleTeam {
            fn refresh(&mut self) -> bool {
                self.refreshed = true;
                self.populate_on_refresh
            }

            fn has_members(&self) -> bool {
                self.refreshed && self.populate_on_refresh
            }

            fn snapshot(&self, after: Option<u64>) -> rainy_protocol::chat::ExternalTeam {
                assert!(self.refreshed, "snapshot must only be read after refresh()");
                self.last_after.set(after);
                let mut posts = vec![
                    rainy_protocol::chat::TeamPost {
                        seq: 1,
                        from: "coordinator".into(),
                        to: vec!["parser".into()],
                        text: "@parser go".into(),
                        ts: 0.0,
                        time: None,
                    },
                    rainy_protocol::chat::TeamPost {
                        seq: 2,
                        from: "parser".into(),
                        to: vec!["coordinator".into()],
                        text: "@coordinator done".into(),
                        ts: 0.0,
                        time: None,
                    },
                ];
                if let Some(after) = after {
                    posts.retain(|post| post.seq > after);
                }
                rainy_protocol::chat::ExternalTeam {
                    session_id: "raw-acp-thread".into(),
                    source: "antigravity".into(),
                    members: vec![
                        rainy_protocol::chat::TeamMember {
                            id: "lead-idle-1".into(),
                            name: "lead".into(),
                            kind: "lead".into(),
                            status: "idle".into(),
                            ..Default::default()
                        },
                        rainy_protocol::chat::TeamMember {
                            id: "w1".into(),
                            name: "parser".into(),
                            kind: "worker".into(),
                            status: "waiting".into(),
                            ..Default::default()
                        },
                    ],
                    posts,
                    ..Default::default()
                }
            }

            fn activity(&self, member_id: &str, limit: usize) -> Option<Vec<rainy_protocol::chat::TeamActivity>> {
                assert!(self.refreshed, "activity must only be read after refresh()");
                self.last_limit.set(Some(limit));
                (self.populate_on_refresh && member_id == "w1").then(|| {
                    vec![rainy_protocol::chat::TeamActivity {
                        kind: "tool".into(),
                        title: "Read a.rs".into(),
                        detail: None,
                        ts: 0.0,
                    }]
                })
            }
        }

        let snap = load_idle_antigravity_team(
            MockIdleTeam { refreshed: false, populate_on_refresh: true, last_after: std::cell::Cell::new(None), last_limit: std::cell::Cell::new(None) },
            "rainy-s1".into(),
            Some(1),
        )
        .expect("idle team should refresh before checking has_members");
        assert_eq!(snap.session_id, "rainy-s1");
        assert_eq!(snap.members.len(), 2);
        assert_eq!(snap.members[1].name, "parser");
        assert_eq!(snap.posts.len(), 1);
        assert_eq!(snap.posts[0].seq, 2);

        let empty = load_idle_antigravity_team(
            MockIdleTeam { refreshed: false, populate_on_refresh: false, last_after: std::cell::Cell::new(None), last_limit: std::cell::Cell::new(None) },
            "rainy-s1".into(),
            None,
        );
        assert!(empty.is_none());

        let activity = load_idle_antigravity_member(
            MockIdleTeam { refreshed: false, populate_on_refresh: true, last_after: std::cell::Cell::new(None), last_limit: std::cell::Cell::new(None) },
            "w1",
        )
        .expect("idle member activity should refresh before calling activity");
        assert_eq!(activity.len(), 1);
        assert_eq!(activity[0].kind, "tool");
    }
}
