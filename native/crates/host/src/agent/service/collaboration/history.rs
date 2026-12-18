//! A history row is a projection of one board topic, never a second copy of the conversation.
use super::{Agent, Board, CollabSpeaker, Collaborator, Room, access, busy, valid_id};
use crate::agent::service::not_found_chat;
use crate::agent::store::{ChatStore, MetaPatch};
use crate::error::HostResult;
use crate::locale::l;
use crate::store::write_json;
use rainy_protocol::{ProjectHistory, ProjectHistoryAction, SessionSummary, team_id};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Thread {
    pub members: Vec<Collaborator>,
    pub speakers: Vec<CollabSpeaker>,
    pub archived: bool,
    pinned: bool,
    title: Option<String>,
    read_at: Option<f64>,
}

impl Thread {
    pub fn new(members: Vec<Collaborator>) -> Self {
        Self { members, ..Self::default() }
    }
}

impl Board {
    /// Versions 5.1.1–5.1.2 kept only the current roster. Recover earlier speakers from their linked chats.
    pub(super) fn index_threads(&mut self, store: &ChatStore, workspace: &str) {
        for post in &self.posts {
            let thread = self.threads.entry(post.topic).or_insert_with(|| {
                if post.topic == self.topic { Thread::new(self.members.clone()) } else { Thread::default() }
            });
            let Some(id) = post.session_id.as_ref().filter(|_| !post.from.is_empty()) else { continue };
            if thread.speakers.iter().any(|s| s.session_id == *id) { continue; }
            let Some(chat) = store.get(id).filter(|c| c.workspace_id.as_deref() == Some(workspace)) else { continue };
            thread.speakers.push(CollabSpeaker { name: post.from.clone(), session_id: id.clone() });
            if !thread.members.iter().any(|m| m.name == post.from) && let Some(model) = chat.model {
                thread.members.push(Collaborator { name: post.from.clone(), role: String::new(), model });
            }
        }
    }
}

impl Room {
    pub(super) fn summary(&self, topic: u64) -> Option<SessionSummary> {
        let thread = self.board.threads.get(&topic)?;
        let mut posts = self.board.posts.iter().filter(|p| p.topic == topic);
        let first = posts.next()?;
        let last = posts.next_back().unwrap_or(first);
        let title = thread.title.clone().unwrap_or_else(|| {
            first.text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or_default().chars().take(60).collect()
        });
        Some(SessionSummary {
            id: team_id(&self.id, topic), workspace_id: Some(self.id.clone()),
            title: if title.is_empty() { l("项目协作", "Project team") } else { title },
            created_at: first.ts as f64, updated_at: last.ts as f64, read_at: thread.read_at,
            archived: thread.archived, pinned: thread.pinned,
            status: if self.runs.contains_key(&topic) { "running" } else { "idle" }.into(),
            collaboration: Some(thread.speakers.clone()), ..Default::default()
        })
    }
}

impl Agent {
    /// Archive as a project, preserving independent per-chat pins and archive states. Deleting records must
    /// never use the single-chat operation that can also remove a checkout.
    pub(super) async fn project_history(&self, request: ProjectHistory) -> HostResult<serde_json::Value> {
        use ProjectHistoryAction::{Archive, Delete, Restore};
        let _opening = self.opening.lock().await;
        let id = &request.workspace_id;
        let projects = &self.services.projects;
        let project = projects.get(id).ok_or_else(crate::projects::missing)?;
        if request.action == Restore { return Ok(projects.archive(id, false)?.view()); }
        let room = self.room(id.clone()).await?;
        let chats: Vec<_> = self.services.store.list().into_iter().filter(|c| c.workspace_id.as_ref() == Some(id)).collect();
        if !room.lock().unwrap().runs.is_empty()
            || chats.iter().any(|c| self.live(&c.id).is_some_and(|s| s.running()))
            || self.ide.as_ref().is_some_and(|ide| ide.execution.workspace_busy(id))
        {
            return Err(crate::error::HostError::new("busy", l("请先停止这个项目中运行的对话、程序和终端。", "Stop active chats, programs and terminals in this project first.")));
        }
        if let Some(ide) = &self.ide {
            if request.action == Delete && ide.state.get(id)?["data"]["buffers"].as_array().is_some_and(|b| !b.is_empty()) {
                return Err(crate::error::HostError::new("busy", l("请先保存这个项目中未保存的文件。", "Save the unsaved files in this project first.")));
            }
            if ide.state.selection().as_deref() == Some(id) { ide.state.set_selection(None)?; }
            ide.languages.close_workspace(id);
            ide.state.evict(id);
        }
        if request.action == Archive { return Ok(projects.archive(id, true)?.view()); }
        for chat in chats {
            self.delete_chat_record(&chat.id, false).await?;
        }
        let ids = access(&room, |r| {
            let ids = r.board.threads.keys().map(|&n| team_id(&r.id, n)).collect::<Vec<_>>();
            if r.path.exists() { std::fs::remove_file(&r.path)?; }
            r.board = Board::default();
            Ok(ids)
        }).await?;
        for session in ids { self.services.rpc.emit("sessions.removed", json!({"sessionId":session})); }
        projects.remove(id)?;
        Ok(project.view())
    }

    pub(in crate::agent::service) async fn team_summaries(&self, workspace: Option<&str>) -> Vec<SessionSummary> {
        let mut rows = Vec::new();
        for project in self.services.projects.list() {
            if workspace.is_some_and(|w| w != project.id) { continue; }
            let path = self.services.env.home.join("collaboration").join(format!("project-{}.v1.json", project.id));
            if !path.is_file() { continue; }
            let room = match self.room(project.id).await {
                Ok(room) => room,
                Err(err) => { log::warn!("Could not load collaboration history: {err}"); continue; }
            };
            let room = room.lock().unwrap();
            rows.extend(room.board.threads.keys().filter_map(|&topic| room.summary(topic)));
        }
        rows
    }

    pub(in crate::agent::service) async fn team_meta(&self, workspace: &str, topic: u64, patch: MetaPatch) -> HostResult<SessionSummary> {
        let room = self.room(workspace.to_owned()).await?;
        let summary = access(&room, move |r| {
            if patch.archived == Some(true) && r.runs.contains_key(&topic) { return Err(busy()); }
            let meta = r.board.threads.get_mut(&topic).ok_or_else(not_found_chat)?;
            if patch.read_at.is_some() && meta.read_at.is_some_and(|at| r.board.posts.iter().rev().find(|p| p.topic == topic).is_some_and(|p| at >= p.ts as f64)) {
                return r.summary(topic).ok_or_else(not_found_chat);
            }
            let saved = meta.clone();
            if let Some(title) = patch.title { meta.title = Some(title); }
            if let Some(pinned) = patch.pinned { meta.pinned = pinned; }
            if let Some(archived) = patch.archived { meta.archived = archived; }
            if let Some(read_at) = patch.read_at { meta.read_at = Some(read_at); }
            // A read receipt or a rename does not invalidate a concurrent draft.
            if let Err(e) = write_json(&r.path, &r.board) {
                r.board.threads.insert(topic, saved);
                return Err(e.into());
            }
            r.summary(topic).ok_or_else(not_found_chat)
        }).await?;
        if patch.archived.is_some() {
            self.services.rpc.emit("collab.changed", json!({ "workspaceId": workspace, "topic": topic }));
        }
        self.services.rpc.emit("sessions.changed", &summary);
        Ok(summary)
    }

    pub(in crate::agent::service) async fn delete_team(&self, workspace: &str, topic: u64) -> HostResult<()> {
        let room = self.room(workspace.to_owned()).await?;
        if room.lock().unwrap().board.threads.get(&topic).is_some_and(|t| t.speakers.iter().any(|s| self.live(&s.session_id).is_some_and(|c| c.running()))) {
            return Err(busy());
        }
        let members = access(&room, move |r| {
            if r.runs.contains_key(&topic) { return Err(busy()); }
            let thread = r.board.threads.remove(&topic).ok_or_else(not_found_chat)?;
            let old = std::mem::take(&mut r.board.posts);
            r.board.posts = old.iter().filter(|p| p.topic != topic).cloned().collect();
            let previous = r.board.topic;
            if previous == topic { r.board.topic = previous.saturating_add(1); }
            if let Err(e) = r.save() {
                r.board.posts = old;
                r.board.topic = previous;
                r.board.threads.insert(topic, thread);
                return Err(e);
            }
            Ok(thread.speakers)
        }).await?;
        self.services.rpc.emit("sessions.removed", json!({"sessionId":team_id(workspace, topic)}));
        for member in members {
            let id = &member.session_id;
            if valid_id(id) && self.services.store.get(id).is_some_and(|c| c.workspace_id.as_deref()==Some(workspace)) {
                self.delete_chat_record(id, false).await?;
            }
        }
        Ok(())
    }
}
