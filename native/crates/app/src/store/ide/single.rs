//! A loose tab has a file-scoped handle, independent of the project and chat shown.
use gpui_kit::component::{WindowExt as _, notification::Notification};
use gpui_kit::*;
use rainy_protocol::SingleFileHandle;
use serde_json::json;

use super::resume::SavedFile;
use super::{Ide, IdeEvent, Launched, holding_workspace, parent_directory, root_key};

fn same_file(a: &str, b: &str) -> bool {
    if a.as_bytes().get(1) == Some(&b':') || a.starts_with("\\\\") {
        a.replace('\\', "/").eq_ignore_ascii_case(&b.replace('\\', "/"))
    } else { a == b }
}

fn remember(recent: &mut Vec<String>, path: String) {
    recent.retain(|old| !same_file(old, &path));
    recent.insert(0, path);
    recent.truncate(20);
}

impl Ide {
    pub fn single_file(&self, key: &str) -> Option<&SingleFileHandle> {
        self.singles.get(key)
    }

    pub(super) fn single_key(&self, path: &str) -> Option<String> {
        self.singles.iter().find(|(_, h)| same_file(&h.absolute_path, path)).map(|(key, _)| key.clone())
    }

    pub fn recent_files(&self) -> Vec<String> {
        self.resume.recent.clone()
    }

    pub fn forget_recent(&mut self, path: &str, cx: &mut Context<Self>) {
        self.resume.recent.retain(|old| !same_file(old, path));
        self.schedule_resume(cx);
        cx.emit(IdeEvent::FilesChanged);
        cx.notify();
    }

    pub(super) fn release_handle(&self, id: String, cx: &mut Context<Self>) {
        let close = self.store.read(cx).call("ide", json!({"op":"files.closeSingle","workspaceId":id}));
        cx.spawn(async move |_, _| { let _ = close.await; }).detach();
    }

    pub(super) fn open_single(&mut self, path: String, saved: Option<SavedFile>, focus: bool, window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        if focus {
            self.resume.focus_epoch = self.resume.focus_epoch.wrapping_add(1);
            if let Some(key) = self.single_key(&path) {
                remember(&mut self.resume.recent, path);
                self.activate(key, cx);
                crate::ui::agent::reveal_editor(cx);
                return Task::ready(());
            }
        }
        let epoch = self.resume.focus_epoch;
        let host = self.store.read(cx).host_generation;
        let request = self.request::<SingleFileHandle>(json!({"op":"files.openSingle","path":path}),cx);
        cx.spawn_in(window, async move |ide, cx| {
            let result = request.await;
            let next = ide.update_in(cx, |this, window, cx| {
                if host != this.store.read(cx).host_generation { return None; }
                let handle = match result {
                    Ok(handle) => handle,
                    Err(error) => {
                        if let Some(old) = saved && old.buffer.as_ref().is_some_and(|b| b["content"].is_string()) { this.resume.unavailable.push(old); }
                        if focus || !this.resume.unavailable.is_empty() {
                            window.push_notification(crate::ui::error_notification(cx, &error), cx);
                        }
                        return None;
                    }
                };
                let foreground = focus && epoch == this.resume.focus_epoch;
                if focus { remember(&mut this.resume.recent, handle.absolute_path.clone()); }
                if let Some(key) = this.single_key(&handle.absolute_path) {
                    this.release_handle(handle.workspace_id, cx);
                    if foreground { this.activate(key, cx); crate::ui::agent::reveal_editor(cx); }
                    return None;
                }
                let pending = this.resume.unavailable.iter().position(|f| same_file(&f.path, &handle.absolute_path))
                    .map(|pos| this.resume.unavailable.remove(pos));
                let key = root_key(Some(&handle.workspace_id), &handle.path);
                if let Some(old) = saved.or(pending) {
                    if let Some(view) = old.view { this.views.insert(key.clone(), view); }
                    if let Some(buffer) = old.buffer { this.recovery.insert(key.clone(), buffer); }
                }
                this.singles.insert(key.clone(), handle);
                let read = this.open_task(key.clone(), foreground, window, cx);
                if foreground { crate::ui::agent::reveal_editor(cx); }
                cx.emit(IdeEvent::FilesChanged);
                Some((key,read))
            });
            if let Ok(Some((key,read))) = next {
                read.await;
                let _ = ide.update_in(cx, |this, window, cx| {
                    if this.tabs.contains(&key) || this.store.read(cx).host_generation != host { return; }
                    if let Some(handle) = this.singles.remove(&key) {
                        this.release_handle(handle.workspace_id, cx);
                        if let Some(buffer) = this.recovery.remove(&key) {
                            this.resume.unavailable.push(SavedFile { path: handle.absolute_path, view: this.views.remove(&key), buffer: Some(buffer) });
                        }
                        if focus && let Some(detail) = this.error.take() {
                            window.push_notification(Notification::error(detail), cx);
                        }
                        cx.emit(IdeEvent::FilesChanged);
                        this.schedule_resume(cx);
                    }
                });
            }
        })
    }

    /// A launch never grants access to a sibling or registers the file's parent. Reuse an
    /// already-open project tab to avoid two editable copies of the very same document.
    pub fn open_launched(&mut self, launched: Vec<Launched>, window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        let host = self.store.read(cx).host_generation;
        cx.spawn_in(window, async move |ide, cx| {
            for entry in launched {
                let next = ide.update_in(cx, |this, window, cx| {
                    if host != this.store.read(cx).host_generation { return None; }
                    if entry.directory {
                        let open = this.open_folder_task(entry.path, window, cx);
                        return Some(cx.spawn(async move |_, _| { open.await; }));
                    }
                    if let Some(key) = this.key_from_absolute(&entry.path).filter(|key| this.tabs.contains(key)) {
                        this.activate(key, cx);
                        crate::ui::agent::reveal_editor(cx);
                        return Some(Task::ready(()));
                    }
                    Some(this.open_single(entry.path, None, true, window, cx))
                });
                let Ok(Some(open)) = next else { return };
                open.await;
            }
        })
    }

    /// The only promotion path. Reuse a project containing this file, preferring its deepest root.
    pub fn promote_single(&mut self, key: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.single_file(&key).cloned() else { return };
        if self.is_dirty(&key) || self.recovery.get(&key).is_some_and(|b| b["content"].is_string()) {
            window.push_notification(Notification::warning(crate::ui::tr(cx, "ide.ideSaveBeforePromote")), cx);
            return;
        }
        let host = self.store.read(cx).host_generation;
        let path = file.absolute_path;
        let task = if let Some((project, _)) = holding_workspace(&self.workspaces, &path) {
            let id = project.workspace_id.clone();
            let task = self.select_task(project, false, window, cx);
            self.open_page(id, false, cx);
            cx.spawn(async move |_, _| { task.await; true })
        } else {
            self.open_folder_task(parent_directory(&path), window, cx)
        };
        cx.spawn_in(window, async move |ide,cx| {
            if !task.await { return; }
            let Ok(Some((project_key, read))) = ide.update_in(cx, |ide, window, cx| {
                if ide.store.read(cx).host_generation != host || ide.is_dirty(&key) || !ide.singles.contains_key(&key) { return None; }
                let project_key = ide.key_from_absolute(&path)?;
                Some((project_key.clone(),ide.open_task(project_key, true, window, cx)))
            }) else { return };
            read.await;
            let _ = ide.update(cx, |ide,cx| {
                if ide.key_from_absolute(&path).as_ref() == Some(&project_key) && ide.files.contains_key(&project_key)
                    && !ide.is_dirty(&key) && ide.singles.contains_key(&key) {
                    ide.close(&key,cx);
                }
            });
        }).detach();
    }
}

#[cfg(test)]
mod tests {
    use ::core::prelude::v1::test;
    use super::*;
    #[test]
    fn recents_are_bounded_and_only_windows_folds_case() {
        let mut history = (0..25).map(|i|format!("/test/{i}")).collect();
        remember(&mut history, "D:/Work/README.md".into());
        remember(&mut history, r"d:\work\Readme.md".into());
        assert_eq!(history.len(), 20);
        assert_eq!(history[1], "/test/0");
        assert!(!same_file("/work/README.md","/work/Readme.md"));
    }
}
