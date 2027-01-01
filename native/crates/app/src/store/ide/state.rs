//! Workspace state persistence, layout sizes, and crash-safe unsaved-buffer recovery.

use std::collections::HashMap;
use std::time::Duration;

use gpui_kit::*;
use rainy_protocol::{IdeWorkspaceState, RpcError};
use serde_json::{Value, json};

use super::keys::split_key;
use super::{Ide, PaneLayout};

/// One in-flight save and the latest desired snapshot per execution target and project.
/// Keeping the desired data until acknowledgement also covers A → B → A before the first write completes.
#[derive(Default)]
pub(super) struct ProjectSaves {
    pending: HashMap<ProjectKey, PendingSave>,
    active: Option<(u64, String)>,
    pub(super) execution_changed: bool,
}

#[derive(Clone, Eq, Hash, PartialEq)]
struct ProjectKey {
    target: String,
    id: String,
}

struct PendingSave {
    base: IdeWorkspaceState,
    data: Value,
    generation: u64,
    execution_changed: bool,
    writing: Option<async_channel::Receiver<()>>,
    failure: Option<String>,
}

impl PendingSave {
    /// Missing and empty arrays are interchangeable in legacy records. A pending
    /// removal matters too: otherwise an undone edit could reappear on reconnect.
    fn buffers_changed(&self) -> bool {
        let before = self.base.data["buffers"].as_array().map(Vec::as_slice).unwrap_or_default();
        let after = self.data["buffers"].as_array().map(Vec::as_slice).unwrap_or_default();
        // The request on the wire can contain an intermediate edit even if the
        // desired data is back to its original value.
        before != after || self.writing.is_some()
    }

    fn snapshot(&self) -> IdeWorkspaceState {
        IdeWorkspaceState { version: self.base.version, revision: self.base.revision, data: self.data.clone() }
    }

    /// A successful save can still be behind what was typed or undone during the request.
    fn acknowledge(&mut self, saved: IdeWorkspaceState) -> bool {
        self.execution_changed &= saved.data["execution"] != self.data["execution"];
        self.base = saved;
        self.data == self.base.data
    }

    /// Retain other clients' unknown fields. Never overwrite a competing recovery buffer on retry.
    fn rebase(&mut self, current: IdeWorkspaceState) -> bool {
        if current.revision < self.base.revision
            || (current.data["buffers"] != self.base.data["buffers"] && current.data["buffers"] != self.data["buffers"])
        {
            return false;
        }
        let mut merged = current.data.clone();
        let (Some(remote), Some(local)) = (merged.as_object_mut(), self.data.as_object()) else { return false };
        for name in ["tabs", "buffers", "activePath", "activeRootId", "expandedPaths", "expandedRoots"] {
            if let Some(value) = local.get(name) {
                remote.insert(name.to_owned(), value.clone());
            } else {
                remote.remove(name);
            }
        }
        if self.execution_changed {
            remote.insert("execution".into(), self.data["execution"].clone());
        }
        if self.data["lastSessionId"] != self.base.data["lastSessionId"] {
            remote.insert("lastSessionId".into(), self.data["lastSessionId"].clone());
        }
        if let Some(layout) = self.data["layout"].as_object() {
            for (name, value) in layout {
                if self.base.data["layout"][name] != *value {
                    merged["layout"][name] = value.clone();
                }
            }
        }
        self.base = current;
        self.data = merged;
        true
    }
}

fn project_tabs<'a>(
    tabs: &'a [String],
    active: Option<&str>,
    recent: Option<&str>,
    saved: Option<&str>,
    single: impl Fn(&str) -> bool,
) -> (Vec<&'a String>, Option<String>) {
    let project: Vec<_> = tabs.iter().filter(|key| !single(key)).collect();
    let selected = [active, recent, saved].into_iter().flatten()
        .find(|key| project.iter().any(|tab| tab.as_str() == *key))
        .or_else(|| project.first().map(|k| k.as_str())).map(str::to_owned);
    (project, selected)
}

impl Ide {
    /// The pane sizes of the shown project: those changed in this window, else those saved; a size neither knows is
    /// `None`. None without a project.
    pub fn layout(&self) -> Option<PaneLayout> {
        let id = self.workspace_id()?;
        let changed = self.layout.as_ref().filter(|(project, _)| *project == id).map(|(_, layout)| *layout).unwrap_or_default();
        let saved = self.state.as_ref().filter(|_| !self.loading).map(|state| &state.data["layout"]);
        let read = |key: &str| saved.and_then(|layout| layout[key].as_f64()).map(|value| value as f32);
        Some(PaneLayout {
            collaboration: changed.collaboration.or_else(|| saved.and_then(|layout| layout["collaboration"].as_bool())),
            sidebar_width: changed.sidebar_width.or_else(|| read("sidebarWidth")),
            agent_width: changed.agent_width.or_else(|| read("agentWidth")),
            bottom_height: changed.bottom_height.or_else(|| read("bottomHeight")),
        })
    }

    pub fn collaborating(&self) -> bool {
        self.layout().and_then(|layout| layout.collaboration).unwrap_or(false)
    }

    /// Change pane sizes of the shown project; they are saved with its state a moment later. Without a project nothing
    /// is kept.
    pub fn set_layout(&mut self, patch: PaneLayout, cx: &mut Context<Self>) {
        let Some(id) = self.workspace_id() else { return };
        let mut layout = self.layout.take().filter(|(project, _)| *project == id).map(|(_, layout)| layout).unwrap_or_default();
        layout.collaboration = patch.collaboration.or(layout.collaboration);
        layout.sidebar_width = patch.sidebar_width.or(layout.sidebar_width);
        layout.agent_width = patch.agent_width.or(layout.agent_width);
        layout.bottom_height = patch.bottom_height.or(layout.bottom_height);
        self.layout = Some((id, layout));
        self.schedule_state_save(cx);
        if patch.collaboration.is_some() { cx.notify(); }
    }

    /// Save tabs, the active file and expanded folders a moment after the last change.
    pub(super) fn schedule_state_save(&mut self, cx: &mut Context<Self>) {
        self.schedule_resume(cx);
        if let Some(key) = self.active.as_ref().filter(|key| self.single_file(key).is_none()) {
            self.project_saves.active = Some((self.workspace_generation, key.clone()));
        }
        self.save_task = Some(cx.spawn(async move |this: WeakEntity<Ide>, cx: &mut AsyncApp| {
            cx.background_executor().timer(Duration::from_millis(600)).await;
            let _ = this.update(cx, |this, cx| this.flush_state(cx));
        }));
    }

    pub(super) fn read_project_state(&mut self, id: String, cx: &mut Context<Self>) -> Task<Result<IdeWorkspaceState, RpcError>> {
        let key = ProjectKey { target: self.store.read(cx).target_id(), id };
        if let Some(slot) = self.project_saves.pending.get(&key) {
            if let Some(message) = &slot.failure { self.error = Some(message.clone().into()); }
            return Task::ready(Ok(slot.snapshot()));
        }
        let request = self.request::<IdeWorkspaceState>(json!({ "op": "state.read", "workspaceId": key.id }), cx);
        cx.spawn(async move |_, _| request.await)
    }

    /// Capture synchronously, independently of whether the old connection is still alive.
    fn queue_project(&mut self, cx: &App) -> Option<ProjectKey> {
        let (key, data) = self.project_snapshot(cx)?;
        let state = self.state.as_ref()?;
        let execution_changed = std::mem::take(&mut self.project_saves.execution_changed);
        if let Some(slot) = self.project_saves.pending.get_mut(&key) {
            slot.data = data;
            slot.generation = self.workspace_generation;
            slot.execution_changed |= execution_changed;
        } else {
            if !execution_changed && state.data == data { return None; }
            self.project_saves.pending.insert(key.clone(), PendingSave {
                base: state.clone(), data, generation: self.workspace_generation, execution_changed, writing: None, failure: None,
            });
        }
        Some(key)
    }

    pub(super) fn flush_state(&mut self, cx: &mut Context<Self>) {
        if let Some(key) = self.queue_project(cx) { self.write_project(key, cx); }
    }

    pub(super) fn project_online(&self, cx: &App) -> bool {
        let store = self.store.read(cx);
        store.connection == rainy_carrier::ConnectionState::Open && store.rpc.is_some()
            && store.host.as_ref().is_some_and(|host| !host.has_exited())
    }

    /// Offline project text belongs to its own Host. Keep it in the pending queue
    /// instead of pretending that the desktop's single-file recovery contains it.
    pub(super) fn offline_edits_pending(&mut self, cx: &App) -> bool {
        self.queue_project(cx);
        let target = self.store.read(cx).target_id();
        self.project_saves.pending.iter().any(|(key, slot)| key.target == target && slot.buffers_changed())
            || ((self.loading || self.state.is_none()) && self.files.iter().any(|(key, file)| file.dirty && self.single_file(key).is_none()))
    }

    /// Wait for pending writes from earlier projects as well as this one. Standalone tabs have their own journal.
    pub fn flush_now(&mut self, cx: &mut Context<Self>) -> Task<Result<(), String>> {
        self.save_task = None;
        if !self.project_online(cx) { return self.flush_resume(cx); }
        let resume = self.flush_resume(cx);
        self.flush_state(cx);
        let target = self.store.read(cx).target_id();
        let keys: Vec<_> = self.project_saves.pending.keys().filter(|key| key.target == target).cloned().collect();
        for key in &keys { self.write_project(key.clone(), cx); }
        let waits: Vec<_> = keys.iter().filter_map(|key| self.project_saves.pending.get(key)?.writing.clone()).collect();
        let closed = crate::i18n::text(self.locale(cx), "ide.ideClosed").to_owned();
        cx.spawn(async move |this: WeakEntity<Ide>, cx: &mut AsyncApp| {
            let resumed = resume.await;
            for done in waits {
                let _ = done.recv().await;
            }
            let failure = this.read_with(cx, |this, cx| {
                keys.iter().find_map(|key| {
                    let slot = this.project_saves.pending.get(key)?;
                    slot.failure.clone().or_else(|| slot.buffers_changed().then(|| crate::i18n::text(this.locale(cx), "ide.ideSwitchSaveFailed").to_owned()))
                })
            }).map_err(|_| closed)?;
            resumed.and(failure.map_or(Ok(()), Err))
        })
    }

    fn write_project(&mut self, key: ProjectKey, cx: &mut Context<Self>) {
        if key.target != self.store.read(cx).target_id() || !self.project_online(cx) { return; }
        let Some(slot) = self.project_saves.pending.get_mut(&key) else { return };
        if slot.writing.is_some() { return; }
        // Closing the sender wakes every flush waiter, including concurrent shutdown/update requests.
        let (sender, done) = async_channel::bounded(1);
        slot.writing = Some(done);
        slot.failure = None;
        let host = self.store.read(cx).host_generation;
        let mut request = self.save_request(&key, cx);
        cx.spawn(async move |this: WeakEntity<Ide>, cx: &mut AsyncApp| {
            let mut retry = true;
            loop {
                let result = request.await;
                let next = this.update(cx, |this, cx| {
                    let locale = this.locale(cx);
                    let slot = this.project_saves.pending.get_mut(&key)?;
                    let current = slot.generation == this.workspace_generation;
                    let failure = if this.store.read(cx).host_generation != host {
                        crate::i18n::text(locale, "app.connectionLost").to_owned()
                    } else {
                        match result {
                            Ok(saved) => {
                                if !slot.acknowledge(saved) {
                                    retry = true;
                                    return Some(this.save_request(&key, cx));
                                }
                                if current {
                                    let mut saved = slot.snapshot();
                                    if this.project_saves.execution_changed && let Some(state) = this.state.as_ref() {
                                        saved.data["execution"] = state.data["execution"].clone();
                                    }
                                    this.state = Some(saved);
                                }
                                this.project_saves.pending.remove(&key);
                                return None;
                            }
                            Err(error) => {
                                if retry && error.code == "revision-conflict"
                                    && let Some(actual) = error.data.as_ref().and_then(|v| v.get("currentState"))
                                        .and_then(|v| serde_json::from_value(v.clone()).ok())
                                    && slot.rebase(actual)
                                {
                                    retry = false;
                                    return Some(this.save_request(&key, cx));
                                }
                                if error.code == "revision-conflict" {
                                    crate::i18n::text(locale, "ide.ideRecoveryConflict").to_owned()
                                } else {
                                    crate::i18n::error_text(locale, &error)
                                }
                            }
                        }
                    };
                    slot.writing = None;
                    slot.failure = Some(failure.clone());
                    if current {
                        this.error = Some(failure.into());
                        cx.notify();
                    }
                    None
                }).ok().flatten();
                let Some(next) = next else { break };
                request = next;
            }
            drop(sender);
        }).detach();
    }

    fn save_request(&self, key: &ProjectKey, cx: &App) -> impl Future<Output = Result<IdeWorkspaceState, RpcError>> + use<> {
        let slot = &self.project_saves.pending[key];
        self.request(json!({ "op": "state.save", "workspaceId": key.id, "baseRevision": slot.base.revision, "data": slot.data }), cx)
    }

    fn project_snapshot(&self, cx: &App) -> Option<(ProjectKey, Value)> {
        if self.loading { return None; }
        let (Some(id), Some(state)) = (self.workspace_id(), self.state.as_ref()) else { return None };
        let mut data = if state.data.is_object() { state.data.clone() } else { json!({}) };
        let previous: HashMap<String, Value> = data["tabs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|tab| Some((self.key_of_stored(tab["path"].as_str()?, tab["rootId"].as_str()), tab.clone())))
            .collect();
        // A temporarily unreadable file can still own unsaved text. Retry it next time without
        // leaking a single-file grant or an absolute path into a project's relative-key state.
        let recent = self.project_saves.active.as_ref().filter(|(generation, _)| *generation == self.workspace_generation)
            .map(|(_, key)| key.as_str());
        let saved = data["activePath"].as_str().map(|path| self.key_of_stored(path, data["activeRootId"].as_str()));
        let (mut tabs, active) = project_tabs(&self.tabs, self.active.as_deref(), recent, saved.as_deref(), |key| self.single_file(key).is_some());
        for key in self.recovery.keys() {
            if self.single_file(key).is_none() && !tabs.contains(&key) && previous.contains_key(key) {
                tabs.push(key);
            }
        }
        data["tabs"] = Value::Array(
            tabs.into_iter()
                .map(|key| {
                    let kind = if self.diff_tabs.contains(key) { "diff" } else { "file" };
                    let mut tab = previous.get(key).cloned().unwrap_or_else(|| json!({}));
                    if !tab.is_object() {
                        tab = json!({});
                    }
                    let place = Self::stored(key);
                    tab["path"] = place["path"].clone();
                    match place.get("rootId") {
                        Some(root) => tab["rootId"] = root.clone(),
                        None => drop(tab.as_object_mut().and_then(|tab| tab.remove("rootId"))),
                    }
                    tab["kind"] = json!(kind);
                    // Earlier clients own cursor and scroll. Their values and units remain untouched.
                    if let Some(viewport) = self.editor_viewport(key, cx) {
                        tab["nativeViewport"] = viewport;
                    }
                    match self.views.get(key) {
                        Some(view) => tab["view"] = json!(view),
                        None => drop(tab.as_object_mut().and_then(|tab| tab.remove("view"))),
                    }
                    tab
                })
                .collect(),
        );
        let object = data.as_object_mut()?;
        match &active {
            Some(key) => {
                let place = Self::stored(key);
                object.insert("activePath".into(), place["path"].clone());
                match place.get("rootId") {
                    Some(root) => drop(object.insert("activeRootId".into(), root.clone())),
                    None => drop(object.remove("activeRootId")),
                }
            }
            None => {
                object.insert("activePath".into(), Value::Null);
                object.remove("activeRootId");
            }
        }
        let mut buffers: Vec<Value> = self
            .files
            .iter()
            .filter(|(key, file)| file.dirty && self.single_file(key).is_none())
            .filter_map(|(key, file)| {
                let content = file.editor.as_ref()?.read(cx).text().to_string();
                let mut buffer = Self::stored(key);
                buffer["content"] = json!(content);
                buffer["baseVersion"] = json!(file.document.version);
                buffer["bom"] = json!(file.document.bom);
                buffer["eol"] = json!(file.document.eol);
                Some(buffer)
            })
            .collect();
        buffers.extend(self.recovery.iter().filter(|(key, _)| self.single_file(key).is_none()
            && self.files.get(*key).is_none_or(|file| !file.dirty)).map(|(_, buffer)| buffer.clone()));
        buffers.sort_by(|a, b| (a["rootId"].as_str(), a["path"].as_str()).cmp(&(b["rootId"].as_str(), b["path"].as_str())));
        object.insert("buffers".into(), Value::Array(buffers));
        let (primary, attached): (Vec<&String>, Vec<&String>) = self.expanded.iter().filter(|key| self.single_file(key).is_none())
            .partition(|key| split_key(key).0.is_none());
        object.insert("expandedPaths".into(), json!(primary));
        if attached.is_empty() {
            object.remove("expandedRoots");
        } else {
            object.insert("expandedRoots".into(), Value::Array(attached.iter().map(|key| Self::stored(key)).collect()));
        }
        let store = self.store.read(cx);
        let in_project = |chat: &&String| store.summaries.iter().any(|s| s.id == **chat && s.workspace_id.as_deref() == Some(id.as_str()));
        if let Some(selected) = store.selected.as_ref().filter(in_project) {
            data["lastSessionId"] = json!(store.team_parent(selected).map_or(selected, |team| &team.id));
        } else if store.selected.is_none() && self.collaborating() {
            data["lastSessionId"] = Value::Null;
        }
        if let Some((_, layout)) = self.layout.as_ref().filter(|(project, _)| *project == id) {
            if !data["layout"].is_object() {
                data["layout"] = json!({});
            }
            if let Some(enabled) = layout.collaboration { data["layout"]["collaboration"] = json!(enabled); }
            for (key, value) in [("sidebarWidth", layout.sidebar_width), ("agentWidth", layout.agent_width), ("bottomHeight", layout.bottom_height)] {
                if let Some(value) = value {
                    data["layout"][key] = json!(value.round() as i64);
                }
            }
        }
        Some((ProjectKey { target: store.target_id(), id }, data))
    }
}

#[cfg(test)]
mod tests {
    use ::core::prelude::v1::test;
    use super::*;

    fn snapshot(revision: u64, text: &str) -> IdeWorkspaceState {
        let data = json!({
            "tabs": [{"path": "notes.md", "kind": "file", "view": "source"}],
            "activePath": "notes.md", "expandedPaths": [],
            "buffers": [{"path": "notes.md", "content": text, "baseVersion": "before", "bom": false, "eol": "lf"}],
            "layout": {"agentWidth": 300}, "lastSessionId": "old",
        });
        IdeWorkspaceState { version: 1, revision, data }
    }

    fn pending(text: &str) -> PendingSave {
        PendingSave {
            base: snapshot(3, "original"), data: snapshot(3, text).data, generation: 1,
            execution_changed: false, writing: None, failure: None,
        }
    }

    #[test]
    fn returning_before_the_save_reply_keeps_the_latest_edit_or_undo() {
        let mut save = pending("first edit");
        let mut sent = save.snapshot();
        sent.revision = 4;
        save.data["buffers"][0]["content"] = json!("original");
        assert!(!save.acknowledge(sent));
        assert_eq!(save.snapshot().revision, 4);
        assert_eq!(save.snapshot().data["buffers"][0]["content"], "original");
        assert!(save.acknowledge(snapshot(5, "original")));
    }

    #[test]
    fn offline_switch_does_not_drop_unsaved_project_text_or_undo() {
        let mut save = pending("edited");
        assert!(save.buffers_changed());
        save.data["buffers"] = json!([]);
        assert!(save.buffers_changed());
        save.base.data["buffers"] = Value::Null;
        assert!(!save.buffers_changed());
        save.data["tabs"] = json!([]);
        assert!(!save.buffers_changed());
        save.base = snapshot(4, "in flight");
        save.data = save.base.data.clone();
        assert!(!save.buffers_changed());
        let (_tx, rx) = async_channel::bounded(1);
        save.writing = Some(rx);
        assert!(save.buffers_changed());
        save.base.data["buffers"] = json!([]);
        save.data["buffers"] = json!([]);
        assert!(save.buffers_changed());
    }

    #[test]
    fn identical_tab_names_and_project_ids_stay_separate_on_other_hosts() {
        let mut saves = ProjectSaves::default();
        let key = |target: &str, id: &str| ProjectKey { target: target.to_owned(), id: id.to_owned() };
        let a = key("windows-local", "project-a");
        let b = key("windows-local", "project-b");
        let c = key("wsl:ubuntu", "project-a");
        for (identity, text) in [(a.clone(), "A"), (b.clone(), "B"), (c.clone(), "WSL")] {
            saves.pending.insert(identity, pending(text));
        }
        assert_eq!(saves.pending[&a].snapshot().data["buffers"][0]["content"], "A");
        assert_eq!(saves.pending[&b].snapshot().data["buffers"][0]["content"], "B");
        assert_eq!(saves.pending[&c].snapshot().data["buffers"][0]["content"], "WSL");
    }

    #[test]
    fn rebasing_keeps_durable_foreign_fields_and_local_disk_versions() {
        let mut save = pending("local text");
        save.data["layout"]["agentWidth"] = json!(400);
        let mut other = snapshot(4, "original");
        other.data["execution"] = json!({"activeProfile":"profile-b"});
        other.data["layout"]["sidebarWidth"] = json!(240);
        other.data["lastSessionId"] = json!("another-chat");
        other.data["extra"] = json!({"unknown":true});
        assert!(save.rebase(other));
        let merged = save.snapshot();
        assert_eq!(merged.revision, 4);
        assert_eq!(merged.data["execution"]["activeProfile"], "profile-b");
        assert_eq!(merged.data["layout"], json!({"agentWidth":400, "sidebarWidth":240}));
        assert_eq!(merged.data["lastSessionId"], "another-chat");
        assert_eq!(merged.data["extra"]["unknown"], true);
        assert_eq!(merged.data["buffers"][0]["content"], "local text");
        assert_eq!(merged.data["buffers"][0]["baseVersion"], "before");
        assert_eq!(merged.data["tabs"][0]["view"], "source");
    }

    #[test]
    fn competing_unsaved_text_cannot_be_replaced_by_an_automatic_retry() {
        let mut save = pending("local edit");
        assert!(!save.rebase(snapshot(4, "other edit")));
        assert_eq!(save.snapshot().data["buffers"][0]["content"], "local edit");
        assert_eq!(save.base.revision, 3);
    }

    #[test]
    fn standalone_tabs_never_become_a_projects_active_path() {
        let tabs: Vec<String> = ["a.md", "\0file:uuid/c.md", "b.md"].into_iter().map(str::to_owned).collect();
        let loose = |key: &str| key.starts_with("\0file:");
        let (project, active) = project_tabs(&tabs, Some(&tabs[1]), Some("b.md"), Some("a.md"), loose);
        assert_eq!(project, [&tabs[0], &tabs[2]]);
        assert_eq!(active.as_deref(), Some("b.md"));
        assert_eq!(project_tabs(&tabs, Some(&tabs[1]), None, Some("a.md"), loose).1.as_deref(), Some("a.md"));
        assert_eq!(project_tabs(&tabs[1..2], Some(&tabs[1]), None, Some("a.md"), loose).1, None);
    }
}
