//! Local recovery is independent of project snapshots. A late startup read must never
//! replace a location, editor or conversation the user has already chosen.
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::*;
use rainy_carrier::window_state;
use rainy_protocol::{IdeWorkspace, WorkspaceSelection};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Ide, IdeEvent, SKIP_LAST_CHAT, ide_error};
use crate::store::navigation::DraftRoute;
use crate::ui::chat::drafts::{self, SavedDraft};

#[derive(Default)]
pub(super) struct Recovery {
    pub(super) host: u64,
    pub(super) target: String,
    pub(super) focus_epoch: u64,
    pub(super) recent: Vec<String>,
    pub(super) unavailable: Vec<SavedFile>,
    pub(super) show_files: bool,
    pending: Option<(u64, Route)>,
    held: Option<Snapshot>,
    delayed: Option<Task<()>>,
    writes: Arc<Mutex<u64>>,
    serial: u64,
    changes: u64,
    prepared: Option<SwitchStamp>,
    blocked: bool,
    notified: bool,
}

/// Unlike a Host generation (fixed while switching), this also sees text edited
/// while a remote state.save or local disk write was in flight.
#[derive(Clone, Copy, PartialEq, Eq)]
struct SwitchStamp {
    changes: u64,
    workspace: u64,
    focus: u64,
    folder: u64,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Route {
    session: Option<String>,
    draft: DraftRoute,
    team: Option<bool>,
}

#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct SavedFile {
    pub path: String,
    pub view: Option<String>,
    pub buffer: Option<Value>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    version: u32,
    target: String,
    editor: Option<String>,
    route: Route,
    drafts: Vec<SavedDraft>,
    files: Vec<SavedFile>,
    active_file: Option<String>,
    show_files: bool,
    recent: Vec<String>,
}

fn read(path: &std::path::Path, target: &str) -> anyhow::Result<Option<Snapshot>> {
    let Some(bytes) = window_state::load_recovery(path)? else { return Ok(None) };
    let saved: Snapshot = serde_json::from_slice(&bytes)?;
    anyhow::ensure!(saved.version == 1 && saved.target == target, "Incompatible recovery record");
    anyhow::ensure!(saved.files.len() <= MAX_RESTORED_FILES && saved.recent.len() <= 20 && saved.route.draft.serial <= i64::MAX as u64,
        "Invalid recovery record");
    Ok(Some(saved))
}

const MAX_RESTORED_FILES: usize = 128;

fn bound_files(files: &mut Vec<SavedFile>, active: Option<&str>) -> bool {
    if files.len() <= MAX_RESTORED_FILES { return true; }
    let needed = |f:&SavedFile| f.buffer.as_ref().is_some_and(|b| b["content"].is_string()) || Some(f.path.as_str()) == active;
    let count = files.iter().filter(|f| needed(f)).count();
    if count > MAX_RESTORED_FILES { return false; }
    let mut other = files.len() - MAX_RESTORED_FILES;
    files.retain(|f| {
        if other == 0 || needed(f) { return true; }
        other -= 1;
        false
    });
    true
}

impl Ide {
    fn recovery_path(&self, cx: &App) -> PathBuf {
        window_state::recovery_path(&self.store.read(cx).paths.user_data, &self.resume.target)
    }

    fn snapshot(&self, cx: &App) -> Snapshot {
        let s = self.store.read(cx);
        let mut files = self.resume.unavailable.clone();
        for key in &self.tabs {
            let Some(handle) = self.single_file(key) else { continue };
            let mut buffer = self.files.get(key).filter(|f| f.dirty).and_then(|file| {
                let text = file.editor.as_ref()?.read(cx).text().to_string();
                Some(json!({ "baseVersion": file.document.version, "content": text }))
            }).or_else(|| self.recovery.get(key).cloned());
            if let Some(viewport) = self.editor_viewport(key, cx) {
                buffer.get_or_insert_with(|| json!({}))["nativeViewport"] = viewport;
            }
            files.push(SavedFile { path: handle.absolute_path.clone(), view: self.views.get(key).cloned(), buffer });
        }
        let active_file = self.active.as_ref().and_then(|key| self.single_file(key)).map(|f| f.absolute_path.clone());
        Snapshot {
            version: 1,
            target: self.resume.target.clone(),
            editor: self.workspace_id(),
            route: Route { session: s.selected.clone(), draft: s.draft.clone(), team: s.draft_team },
            drafts: drafts::capture(&self.resume.target, cx),
            files, active_file, show_files: self.resume.show_files, recent: self.resume.recent.clone(),
        }
    }

    pub(super) fn keep_recovery(&mut self, cx: &App) {
        if self.restored { self.resume.held = Some(self.snapshot(cx)); }
    }

    pub fn set_files_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.resume.show_files != visible {
            self.resume.show_files = visible;
            self.schedule_resume(cx);
        }
    }

    pub(crate) fn schedule_resume(&mut self, cx: &mut Context<Self>) {
        self.resume.changes = self.resume.changes.wrapping_add(1);
        if !self.restored || self.resume.blocked { return; }
        self.resume.delayed = Some(cx.spawn(async move |ide, cx| {
            cx.background_executor().timer(Duration::from_millis(500)).await;
            if let Ok(save) = ide.update(cx, |ide, cx| ide.write_resume(cx)) {
                let result = save.await;
                let _ = ide.update(cx, |ide, cx| {
                    let failed = result.is_err();
                    if failed && !ide.resume.notified && let Some(window) = ide.window {
                        cx.defer(move |cx| {
                            let _ = window.update(cx, |_,window,cx| {
                                use gpui_kit::component::{WindowExt as _,notification::Notification};
                                window.push_notification(Notification::error(crate::ui::tr(cx, "ide.ideRecoveryFailed")),cx);
                            });
                        });
                    }
                    ide.resume.notified = failed;
                });
            }
        }));
    }

    pub(crate) fn flush_resume(&mut self, cx: &mut Context<Self>) -> Task<Result<(), String>> {
        self.resume.delayed = None;
        let unsaved = drafts::has_input(cx) || self.store.read(cx).saved_drafts.iter().any(|d| d.key.target == self.resume.target)
            || self.files.iter().any(|(key,file)| file.dirty && self.single_file(key).is_some());
        if self.resume.blocked && unsaved {
            return Task::ready(Err(crate::i18n::text(self.locale(cx), "ide.ideRecoveryUnreadable").into()));
        }
        let offline_edits = !self.project_online(cx) && self.offline_edits_pending(cx);
        let cannot_save = unsaved && (!self.restored || self.resume.pending.is_some() || self.store.read(cx).has_landing()
            || self.resume.target != self.store.read(cx).target_id());
        let local = self.write_resume(cx);
        if !offline_edits && !cannot_save { return local; }
        let message = crate::i18n::text(self.locale(cx), "ide.ideSwitchSaveFailed").to_owned();
        cx.spawn(async move |_, _| { local.await?; Err(message) })
    }

    fn switch_stamp(&self) -> SwitchStamp {
        SwitchStamp {
            changes: self.resume.changes,
            workspace: self.workspace_generation,
            focus: self.resume.focus_epoch,
            folder: self.opening_folder,
        }
    }

    pub(crate) fn prepare_switch(&mut self, cx: &mut Context<Self>) -> Task<Result<(), String>> {
        self.resume.prepared = None;
        let stamp = self.switch_stamp();
        let save = self.flush_now(cx);
        let failed = crate::i18n::text(self.locale(cx), "ide.ideSwitchSaveFailed").to_owned();
        cx.spawn(async move |this, cx| {
            save.await?;
            let valid = this.update(cx, |ide, _| {
                if stamp != ide.switch_stamp() { return false; }
                ide.resume.prepared = Some(stamp);
                true
            }).unwrap_or(false);
            if valid { Ok(()) } else { Err(failed) }
        })
    }

    /// Called while the Store is already being updated. Do not re-enter the Store here.
    pub(crate) fn switch_ready(&self, _cx: &App) -> bool {
        self.resume.prepared == Some(self.switch_stamp())
    }

    fn write_resume(&mut self, cx: &mut Context<Self>) -> Task<Result<(), String>> {
        if self.resume.blocked || !self.restored || self.resume.target.is_empty()
            || self.resume.target != self.store.read(cx).target_id() || self.resume.pending.is_some() || self.store.read(cx).has_landing()
        {
            return Task::ready(Ok(()));
        }
        let mut snapshot = self.snapshot(cx);
        let path = self.recovery_path(cx);
        let writes = self.resume.writes.clone();
        self.resume.serial = self.resume.serial.saturating_add(1);
        let serial = self.resume.serial;
        let message = crate::i18n::text(self.locale(cx), "ide.ideRecoveryFailed");
        if !bound_files(&mut snapshot.files, snapshot.active_file.as_deref()) {
            return Task::ready(Err(message.into()));
        }
        cx.background_spawn(async move {
            let mut last = writes.lock().unwrap_or_else(|poison| poison.into_inner());
            if serial <= *last { return Ok(()); }
            let result = serde_json::to_vec(&snapshot).map_err(anyhow::Error::from)
                .and_then(|bytes| window_state::save_recovery(&path, &bytes));
            match result {
                Ok(()) => { *last = serial; Ok(()) }
                Err(error) => Err(format!("{message} {error}")),
            }
        })
    }

    pub(super) fn begin_resume(&mut self, window: &mut Window, same: bool, cx: &mut Context<Self>) {
        let s = self.store.read(cx);
        let since = s.selections;
        let host = s.host_generation;
        let target = s.target_id();
        let default_dir = s.current_ssh_profile().and_then(|p| p.default_workspace).filter(|p| !p.trim().is_empty());
        self.resume.target = target.clone();
        self.resume.host = host;
        self.resume.prepared = None;
        self.resume.delayed = None;
        self.resume.pending = None;
        self.resume.unavailable.clear();
        self.resume.recent.clear();
        self.resume.blocked = false;
        self.resume.notified = false;
        let focus = self.resume.focus_epoch;
        let held = self.resume.held.take().filter(|_| same);
        let path = self.recovery_path(cx);
        let local = cx.background_spawn(async move {
            if held.is_some() { Ok(held) } else { read(&path, &target) }
        });
        let projects = self.request::<Vec<IdeWorkspace>>(json!({"op":"workspaces.list","includeArchived":true}),cx);
        let selection = self.request::<WorkspaceSelection>(json!({"op":"state.selection.read"}),cx);
        cx.spawn_in(window, async move |ide, cx| {
            let (projects, selection, local) = (projects.await, selection.await, local.await);
            let Ok(Some((project, default_dir, files, active, show))) = ide.update_in(cx, |this, window, cx| {
                if this.store.read(cx).host_generation != host { return None; }
                match projects {
                    Ok(list) => this.set_projects(list, cx),
                    Err(error) => this.error = Some(ide_error(this.locale(cx), &error)),
                }
                let explicit = crate::launch::pending(cx);
                let untouched = this.store.read(cx).selections == since && this.resume.focus_epoch == focus
                    && (same || !drafts::has_input(cx));
                let safe_start = SKIP_LAST_CHAT.swap(false, std::sync::atomic::Ordering::Relaxed);
                let saved = local.unwrap_or_else(|error| {
                    use gpui_kit::component::{WindowExt as _, notification::Notification};
                    log::warn!("Recovery ignored: {error}");
                    this.resume.blocked = true;
                    window.push_notification(Notification::warning(crate::ui::tr(cx, "ide.ideRecoveryUnreadable")), cx);
                    None
                });
                let legacy = saved.is_none();
                let mut files = Vec::new();
                let mut active = None;
                let mut show = false;
                let mut editor = selection.ok().and_then(|s| s.workspace_id);
                if let Some(record) = saved {
                    editor = record.editor;
                    this.resume.recent = record.recent;
                    let automatic = untouched && !explicit && !safe_start && !this.store.read(cx).has_landing();
                    drafts::revive(record.drafts, &this.resume.target, automatic, cx);
                    if !safe_start {
                        files = record.files;
                        if explicit {
                            // Explorer's requested destination wins. Retain every unsaved loose
                            // editor, but don't delay that launch by loading old previews.
                            files.retain(|f| f.buffer.as_ref().is_some_and(|b| b["content"].is_string()));
                        }
                        if automatic {
                            active = record.active_file;
                            show = record.show_files;
                            this.resume.pending = Some((since, record.route));
                        }
                    } else {
                        this.resume.unavailable = record.files.into_iter().filter(|f| f.buffer.as_ref().is_some_and(|b| b["content"].is_string())).collect();
                    }
                }
                let landing = this.store.read(cx).has_landing();
                if landing {
                    this.resume.pending = None;
                    show = false;
                    active = None;
                }
                let automatic = untouched && !explicit && !landing;
                let chosen = editor.as_ref().filter(|_| automatic).and_then(|id| this.workspaces.iter().find(|p| &p.workspace_id == id).cloned());
                let shown = chosen.map(|workspace| this.select_task(workspace, legacy && !safe_start, window, cx));
                let fallback = (automatic && legacy && this.workspaces.is_empty() && editor.is_none()).then_some(default_dir).flatten();
                if this.resume.pending.is_some() {
                    this.restore_navigation(cx);
                } else if untouched && shown.is_none() && !landing {
                    this.store.update(cx, |store, cx| store.fresh_draft(None, false, cx));
                }
                this.resume.show_files = show;
                cx.notify();
                Some((shown, fallback, files, active, show))
            }) else { return };
            if let Some(task) = project { task.await; }
            else if let Some(path) = default_dir
                && let Ok(task) = ide.update_in(cx, |ide, window, cx| ide.open_folder_task(path, window, cx))
            { task.await; }
            for file in files {
                let Ok(task) = ide.update_in(cx, |ide, window, cx| {
                    if ide.store.read(cx).host_generation != host { return None; }
                    Some(ide.open_single(file.path.clone(), Some(file), false, window, cx))
                }) else { return };
                let Some(task) = task else { return };
                task.await;
            }
            let _ = ide.update(cx, |ide, cx| {
                if ide.store.read(cx).host_generation != host { return; }
                if focus == ide.resume.focus_epoch && !crate::launch::pending(cx) {
                    if let Some(path) = active && let Some(key) = ide.single_key(&path) {
                        ide.active = Some(key);
                        cx.emit(IdeEvent::ActiveChanged);
                    }
                    if show && ide.active.is_some() { crate::ui::agent::reveal_editor(cx); }
                }
                // Deliver restored-tab events before user-opened files can reveal the panel.
                let handle = cx.weak_entity();
                cx.defer(move |cx| {
                    let _ = handle.update(cx, |ide,cx| {
                        if ide.store.read(cx).host_generation != host { return; }
                        ide.restored = true;
                        if ide.resume.pending.is_none() { ide.schedule_resume(cx); }
                        cx.emit(IdeEvent::Restored);
                        let store = ide.store.clone();
                        cx.defer(move |cx| store.update(cx, |store,cx| store.finish_landing(cx)));
                        cx.notify();
                    });
                });
            });
        }).detach();
    }

    pub(super) fn restore_navigation(&mut self, cx: &mut Context<Self>) {
        let Some((since, route)) = self.resume.pending.as_ref() else { return };
        let s = self.store.read(cx);
        if s.selections != *since {
            self.resume.pending = None;
            return;
        }
        if route.session.is_some() && s.pending_summary_edits.is_some() { return; }
        let Some((_, route)) = self.resume.pending.take() else { return };
        let available = |id: &String| self.workspaces.iter().any(|w| w.workspace_id == *id);
        let session = route.session.as_ref().and_then(|id| s.summaries.iter().find(|c| &c.id == id && !c.archived))
            .filter(|c| c.workspace_id.as_ref().is_none_or(available))
            .map(|c| s.team_parent(&c.id).unwrap_or(c).id.clone());
        let fallback = self.workspace_id().map(DraftRoute::project).unwrap_or_default();
        let draft = if route.draft.workspace.as_ref().is_none_or(available) { route.draft } else { fallback };
        self.store.update(cx, |s, cx| {
            if let Some(id) = session { s.select(Some(id), cx); }
            else {
                s.start_draft(draft, false, cx);
                s.draft_team = route.team;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use ::core::prelude::v1::test;
    use super::*;

    #[test]
    fn trimming_clean_files_keeps_active_and_dirty_tabs() {
        let mut files: Vec<_> = (0..160).map(|n| SavedFile { path: n.to_string(), ..Default::default() }).collect();
        files[1].buffer = Some(json!({"content":"unsaved"}));
        files[2].buffer = Some(json!({"nativeViewport":{"utf8":15}}));
        assert!(bound_files(&mut files, Some("0")));
        assert_eq!(files.len(), MAX_RESTORED_FILES);
        assert!(files.iter().any(|f| f.path=="0"));
        assert!(files.iter().any(|f| f.path=="1"));
        assert!(!files.iter().any(|f| f.path=="2"));
        let mut dirty = vec![files[1].clone(); MAX_RESTORED_FILES+1];
        assert!(!bound_files(&mut dirty, None));
        assert_eq!(dirty.len(), MAX_RESTORED_FILES+1);
    }

    #[cfg(windows)]
    #[test]
    fn recovery_is_protected_and_bound_to_the_target() {
        let dir = tempfile::tempdir().unwrap();
        let path = window_state::recovery_path(dir.path(), "windows");
        assert_ne!(path,window_state::recovery_path(dir.path(), "ssh:/other"));
        assert!(read(&path, "windows").unwrap().is_none());
        let saved = Snapshot {
            version: 1, target: "windows".into(), editor: Some("p".into()),
            route: Route { session: Some("c".into()), ..Default::default() },
            files: vec![SavedFile { path: "C:/test.txt".into(), buffer: Some(json!({"content":"unsent-contents"})), view: None }],
            recent: Vec::new(), drafts: Vec::new(), active_file: Some("C:/test.txt".into()), show_files: true,
        };
        window_state::save_recovery(&path, &serde_json::to_vec(&saved).unwrap()).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("unsent-contents"));
        let restored = read(&path,"windows").unwrap().unwrap();
        assert_eq!(restored.route.session.as_deref(), Some("c"));
        assert_eq!(restored.files[0].buffer.as_ref().unwrap()["content"], "unsent-contents");
        assert!(read(&path,"ssh:/other").is_err());
        std::fs::write(&path, &bytes[..bytes.len()/2]).unwrap();
        assert!(read(&path,"windows").is_err());
    }
}
