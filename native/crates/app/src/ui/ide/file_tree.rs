//! The project's file tree (`FileTree.tsx`): every mounted folder, its expanded directories, click to open.

use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rainy_carrier::text::percent_encode as encode;
use rainy_protocol::{FileEntry, FileUploadResult};

use crate::store::Store;
use crate::store::ide::{Ide, IdeEvent, file_key, file_name, parent_key, split_key};
use crate::ui::ide::{choose_folder, file_icon};
use crate::ui::prompt::prompt_text;
use crate::ui::{format_bytes, tr, trf};

/// One visible line of the tree.
#[derive(Clone)]
enum Row {
    /// `path` is the folder's own path on the Host, shown as the tooltip.
    Root { key: String, title: SharedString, path: SharedString },
    Single { key: String, path: SharedString },
    Entry { key: String, entry: FileEntry, depth: usize, open: bool },
    Message { text: SharedString, depth: usize },
}

pub struct FileTree {
    ide: Entity<Ide>,
    rows: Rc<Vec<Row>>,
    scroll: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl FileTree {
    pub fn new(ide: Entity<Ide>, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![cx.subscribe(&ide, |this, ide, event: &IdeEvent, cx| match event {
            IdeEvent::WorkspaceChanged | IdeEvent::FilesChanged => this.rebuild(cx),
            IdeEvent::ActiveChanged if ide.read(cx).workspace.is_none() => this.rebuild(cx),
            IdeEvent::ActiveChanged => cx.notify(),
            _ => {}
        })];
        let mut tree = Self { ide, rows: Rc::new(Vec::new()), scroll: UniformListScrollHandle::new(), _subscriptions: subscriptions };
        tree.rebuild(cx);
        tree
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let ide = self.ide.read(cx);
        let mut rows = Vec::new();
        if let Some(workspace) = &ide.workspace {
            let roots = workspace.roots();
            let several = roots.len() > 1;
            for root in &roots {
                let key = file_key("", Some(root));
                if several {
                    rows.push(Row::Root { key: key.clone(), title: root.title.clone().into(), path: root.path.clone().into() });
                }
                Self::push_children(ide, &key, usize::from(several), &mut rows);
            }
        } else {
            // A file-only window lists just the open tabs. There is no permission to enumerate a parent.
            rows.extend(ide.tabs.iter().filter_map(|key| {
                let single = ide.single_file(key)?;
                Some(Row::Single { key: key.clone(), path: single.absolute_path.clone().into() })
            }));
        }
        self.rows = Rc::new(rows);
        cx.notify();
    }

    fn push_children(ide: &Ide, directory: &str, depth: usize, rows: &mut Vec<Row>) {
        let Some(listing) = ide.listings.get(directory) else {
            rows.push(Row::Message { text: "…".into(), depth });
            return;
        };
        if let Some(error) = &listing.error {
            rows.push(Row::Message { text: error.clone(), depth });
            return;
        }
        let (root, _) = split_key(directory);
        for entry in &listing.entries {
            let key = crate::store::ide::root_key(root, &entry.path);
            let open = entry.is_directory() && ide.expanded.contains(&key);
            rows.push(Row::Entry { key: key.clone(), entry: entry.clone(), depth, open });
            if open {
                Self::push_children(ide, &key, depth + 1, rows);
            }
        }
    }
}

/// What a row's tooltip says (3.x `fileLabel`): the path in the main folder, or an added folder's title and the path in it.
fn file_label(ide: &Entity<Ide>, key: &str, cx: &App) -> String {
    let (root, path) = split_key(key);
    let Some(root) = root else { return path.to_owned() };
    let title = ide.read(cx).workspace.as_ref().and_then(|workspace| workspace.roots().into_iter().find(|known| known.root_id == root)).map(|known| known.title);
    format!("{}/{path}", title.as_deref().unwrap_or(root))
}

/// Ask for a name, then create a file or folder in `directory`.
fn ask_create(ide: Entity<Ide>, directory: String, folder: bool, window: &mut Window, cx: &mut App) {
    let title = tr(cx, if folder { "ide.ideNewFolder" } else { "ide.ideNewFile" });
    prompt_text(title, String::new(), tr(cx, "ide.ideConfirm"), move |name, window, cx| {
        let directory = directory.clone();
        ide.update(cx, |ide, cx| ide.create(directory, name, folder, window, cx));
    }, window, cx);
}

/// Ask for the new name of a file or folder.
fn ask_rename(ide: Entity<Ide>, key: String, window: &mut Window, cx: &mut App) {
    let current = file_name(&key).to_owned();
    prompt_text(tr(cx, "ide.ideRename"), current, tr(cx, "ide.ideRename"), move |name, window, cx| {
        let key = key.clone();
        ide.update(cx, |ide, cx| ide.rename(key, name, window, cx));
    }, window, cx);
}

/// Show what deleting removes, then delete with the preview's token.
fn ask_delete(ide: Entity<Ide>, key: String, window: &mut Window, cx: &mut App) {
    let preview = ide.read(cx).delete_preview(&key, cx);
    window
        .spawn(cx, async move |cx| {
            let result = preview.await;
            let _ = cx.update(|window, cx| match result {
                Ok(preview) => {
                    let token = preview["token"].as_str().unwrap_or_default().to_owned();
                    let entries = preview["entries"].as_u64().unwrap_or(1);
                    let bytes = preview["bytes"].as_u64().unwrap_or(0);
                    let (_, path) = split_key(&key);
                    let description = trf(cx, "ide.ideDeleteDescription", &[("path", &path), ("entries", &entries), ("bytes", &bytes)]);
                    let (ide, key) = (ide.clone(), key.clone());
                    window.open_alert_dialog(cx, move |alert, _, cx| {
                        let (ide, key, token) = (ide.clone(), key.clone(), token.clone());
                        alert
                            .title(tr(cx, "ide.ideDelete"))
                            .description(description.clone())
                            .ok_text(tr(cx, "ide.ideDelete"))
                            .cancel_text(tr(cx, "ide.ideCancel"))
                            .show_cancel(true)
                            .on_ok(move |_, window, cx| {
                                let (key, token) = (key.clone(), token.clone());
                                ide.update(cx, |ide, cx| ide.delete(key, token, window, cx));
                                true
                            })
                    });
                }
                Err(error) => window.push_notification(crate::ui::error_notification(cx, &error), cx),
            });
        })
        .detach();
}

/// Build `/rainy/ide/upload?w=...&p=...&overwrite=...` for streaming a local file into `directory_key`.
fn upload_route(workspace_id: &str, directory_key: &str, file_name: &str, overwrite: bool) -> String {
    let (root, dir_rel) = split_key(directory_key);
    let target_rel = if dir_rel.is_empty() {
        file_name.to_owned()
    } else {
        format!("{}/{file_name}", dir_rel.trim_end_matches('/'))
    };
    let mut route = format!(
        "/rainy/ide/upload?w={}&p={}&overwrite={}",
        encode(workspace_id),
        encode(&target_rel),
        if overwrite { "1" } else { "0" }
    );
    if let Some(root) = root {
        route.push_str(&format!("&r={}", encode(root)));
    }
    route
}

/// Build `/rainy/ide/raw?w=...&p=...` for streaming a remote file down to local disk.
fn download_route(workspace_id: &str, key: &str) -> String {
    let (root, rel) = split_key(key);
    let mut route = format!("/rainy/ide/raw?w={}&p={}", encode(workspace_id), encode(rel));
    if let Some(root) = root {
        route.push_str(&format!("&r={}", encode(root)));
    }
    route
}

/// Upload one local file to `directory_key`, asking for confirmation on HTTP 409 conflict.
fn upload_one(ide: Entity<Ide>, directory_key: String, local_path: PathBuf, overwrite: bool, window: &mut Window, cx: &mut App) {
    let Some(workspace_id) = ide.read(cx).workspace.as_ref().map(|w| w.workspace_id.clone()) else { return };
    let Some(rpc) = Store::global(cx).read(cx).rpc.clone() else { return };
    let name = local_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_owned());
    let route = upload_route(&workspace_id, &directory_key, &name, overwrite);
    let notice = trf(cx, "ssh.uploading", &[("name", &name)]);
    window.push_notification(Notification::info(notice), cx);
    let local_upload = local_path.clone();
    window
        .spawn(cx, async move |cx| {
            let result = cx
                .background_spawn(async move { rpc.post_file(&route, "application/octet-stream", &local_upload).await })
                .await;
            let _ = cx.update(|window, cx| match result {
                Ok((200..=299, body)) => {
                    let bytes = serde_json::from_slice::<FileUploadResult>(&body)
                        .map(|r| r.bytes)
                        .unwrap_or_else(|_| std::fs::metadata(&local_path).map(|m| m.len()).unwrap_or(0));
                    let size = format_bytes(bytes);
                    let text = trf(cx, "ssh.uploaded", &[("name", &name), ("size", &size)]);
                    window.push_notification(Notification::success(text), cx);
                    ide.update(cx, |ide, cx| ide.refresh(window, cx));
                }
                Ok((409, _)) if !overwrite => {
                    let (ide_c, dir_c, path_c, name_c) = (ide.clone(), directory_key.clone(), local_path.clone(), name.clone());
                    window.open_alert_dialog(cx, move |alert, _, cx| {
                        let (ide_ok, dir_ok, path_ok) = (ide_c.clone(), dir_c.clone(), path_c.clone());
                        alert
                            .title(tr(cx, "ssh.uploadExistsTitle"))
                            .description(trf(cx, "ssh.uploadExistsBody", &[("name", &name_c)]))
                            .ok_text(tr(cx, "ssh.uploadOverwrite"))
                            .cancel_text(tr(cx, "chat.cancel"))
                            .show_cancel(true)
                            .on_ok(move |_, window, cx| {
                                upload_one(ide_ok.clone(), dir_ok.clone(), path_ok.clone(), true, window, cx);
                                true
                            })
                    });
                }
                Ok((status, body)) => {
                    let detail = String::from_utf8_lossy(&body).trim().to_owned();
                    let err = if detail.is_empty() { format!("HTTP {status}") } else { format!("HTTP {status}: {detail}") };
                    let text = trf(cx, "ssh.uploadFailed", &[("name", &name), ("error", &err)]);
                    window.push_notification(Notification::error(text), cx);
                }
                Err(error) => {
                    let detail = format!("{error:#}");
                    let text = trf(cx, "ssh.uploadFailed", &[("name", &name), ("error", &detail)]);
                    window.push_notification(Notification::error(text), cx);
                }
            });
        })
        .detach();
}

/// Prompt for one or more local files and stream them into the remote `directory_key`.
fn ask_upload(ide: Entity<Ide>, directory_key: String, window: &mut Window, cx: &mut App) {
    let chosen = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: true,
        prompt: Some(tr(cx, "ssh.uploadFiles")),
    });
    window
        .spawn(cx, async move |cx| {
            let Ok(Ok(Some(paths))) = chosen.await else { return };
            let _ = cx.update(|window, cx| {
                for path in paths {
                    upload_one(ide.clone(), directory_key.clone(), path, false, window, cx);
                }
            });
        })
        .detach();
}

/// Default local destination directory for remote file downloads.
fn dirs_downloads() -> PathBuf {
    if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        let base = PathBuf::from(home);
        let downloads = base.join("Downloads");
        if downloads.is_dir() {
            return downloads;
        }
        if base.is_dir() {
            return base;
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// Prompt for a local save destination and stream the remote file down via `/rainy/ide/raw`.
fn ask_download(ide: Entity<Ide>, key: String, window: &mut Window, cx: &mut App) {
    let Some(workspace_id) = ide.read(cx).workspace.as_ref().map(|w| w.workspace_id.clone()) else { return };
    let Some(rpc) = Store::global(cx).read(cx).rpc.clone() else { return };
    let name = file_name(&key).to_owned();
    let ext = name
        .rsplit_once('.')
        .map(|(_, ext)| ext)
        .filter(|ext| !ext.is_empty() && !ext.contains(['/', '\\', ' ']))
        .unwrap_or("")
        .to_owned();
    let filter_label = tr(cx, "ssh.saveAllFiles").to_string();
    let title = tr(cx, "ssh.downloadFile").to_string();
    let folder = dirs_downloads();
    let route = download_route(&workspace_id, &key);
    let picked = crate::ui::save_dialog::save(
        window,
        crate::ui::save_dialog::SaveDialog {
            title,
            folder,
            name: name.clone(),
            type_name: filter_label,
            extension: ext,
        },
    );
    window
        .spawn(cx, async move |cx| {
            let Ok(Ok(Some(dest))) = picked.recv().await else { return };
            let _ = cx.update(|window, cx| {
                let text = trf(cx, "ssh.downloading", &[("name", &name)]);
                window.push_notification(Notification::info(text), cx);
            });
            let dest_write = dest.clone();
            let result = cx
                .background_spawn(async move { rpc.get_to_file(&route, &dest_write).await })
                .await;
            let _ = cx.update(|window, cx| match result {
                Ok(200..=299) => {
                    let path_str = dest.display().to_string();
                    let text = trf(cx, "ssh.downloaded", &[("name", &name), ("path", &path_str)]);
                    window.push_notification(Notification::success(text), cx);
                }
                Ok(status) => {
                    let _ = std::fs::remove_file(&dest);
                    let err = format!("HTTP {status}");
                    let text = trf(cx, "ssh.downloadFailed", &[("name", &name), ("error", &err)]);
                    window.push_notification(Notification::error(text), cx);
                }
                Err(error) => {
                    let _ = std::fs::remove_file(&dest);
                    let detail = format!("{error:#}");
                    let text = trf(cx, "ssh.downloadFailed", &[("name", &name), ("error", &detail)]);
                    window.push_notification(Notification::error(text), cx);
                }
            });
        })
        .detach();
}

/// The menu of a tree row: create inside a folder (or beside a file), remote upload/download, rename, delete, refresh.
fn row_menu(mut menu: PopupMenu, ide: Entity<Ide>, key: String, directory: bool, cx: &App) -> PopupMenu {
    let target = if directory { key.clone() } else { parent_key(&key) };
    let is_remote = Store::global(cx).read(cx).is_remote();
    let (new_file, new_folder, rename, delete, refresh) = (ide.clone(), ide.clone(), ide.clone(), ide.clone(), ide.clone());
    let (file_dir, folder_dir, renamed, deleted) = (target.clone(), target.clone(), key.clone(), key.clone());
    menu = menu
        .item(PopupMenuItem::new(tr(cx, "ide.ideNewFile")).on_click(move |_, window, cx| ask_create(new_file.clone(), file_dir.clone(), false, window, cx)))
        .item(PopupMenuItem::new(tr(cx, "ide.ideNewFolder")).on_click(move |_, window, cx| ask_create(new_folder.clone(), folder_dir.clone(), true, window, cx)));
    if is_remote {
        let (upload_ide, upload_dir) = (ide.clone(), target);
        menu = menu.separator().item(
            PopupMenuItem::new(tr(cx, "ssh.uploadFiles"))
                .on_click(move |_, window, cx| ask_upload(upload_ide.clone(), upload_dir.clone(), window, cx)),
        );
        if !directory {
            let (dl_ide, dl_key) = (ide.clone(), key);
            menu = menu.item(
                PopupMenuItem::new(tr(cx, "ssh.downloadFile"))
                    .on_click(move |_, window, cx| ask_download(dl_ide.clone(), dl_key.clone(), window, cx)),
            );
        }
    }
    menu.separator()
        .item(PopupMenuItem::new(tr(cx, "ide.ideRename")).on_click(move |_, window, cx| ask_rename(rename.clone(), renamed.clone(), window, cx)))
        .item(PopupMenuItem::new(tr(cx, "ide.ideDelete")).on_click(move |_, window, cx| ask_delete(delete.clone(), deleted.clone(), window, cx)))
        .separator()
        .item(PopupMenuItem::new(tr(cx, "ide.ideRefresh")).on_click(move |_, window, cx| refresh.update(cx, |ide, cx| ide.refresh(window, cx))))
}

impl Render for FileTree {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ide = self.ide.read(cx);
        let active = ide.active.clone();
        let title = ide.workspace.as_ref().map(|workspace| SharedString::from(workspace.title.clone()));
        let rows = Rc::clone(&self.rows);
        let theme = cx.theme();
        let ide_handle = self.ide.clone();
        let list = uniform_list("file-tree", rows.len(), move |range, _window, cx| {
            let theme = cx.theme().clone();
            range
                .map(|index| {
                    let ide = ide_handle.clone();
                    match &rows[index] {
                        Row::Single { key, path } => {
                            let selected = active.as_ref() == Some(key);
                            let key = key.clone();
                            let path = path.clone();
                            h_flex().id(index).w_full().h(px(28.)).px_3().gap_2().items_center().text_sm().cursor_pointer()
                                .when(selected, |this| this.bg(theme.list_active))
                                .when(!selected, |this| this.hover(|style| style.bg(theme.list_hover)))
                                .child(Icon::new(file_icon(file_name(&key))).small().flex_none())
                                .child(div().flex_1().min_w_0().truncate().child(file_name(&key).to_owned()))
                                .tooltip(move |window, cx| Tooltip::new(path.clone()).build(window, cx))
                                .on_click(move |_, _, cx| ide.update(cx, |ide, cx| ide.activate(key.clone(), cx)))
                                .into_any_element()
                        }
                        Row::Root { key, title, path } => {
                            let root_id = split_key(key).0.map(str::to_owned);
                            let key = key.clone();
                            let title = title.clone();
                            let path = path.clone();
                            let menu_ide = ide.clone();
                            h_flex()
                                .id(index)
                                .w_full()
                                .h(px(26.))
                                .px_2()
                                .gap_1()
                                .items_center()
                                .text_xs()
                                .font_semibold()
                                .text_color(theme.muted_foreground)
                                .child(Icon::new(IconName::FolderOpen).xsmall().flex_shrink_0())
                                .child(div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(title))
                                .tooltip(move |window, cx| Tooltip::new(path.clone()).build(window, cx))
                                .on_click(move |_, window, cx| {
                                    let key = key.clone();
                                    ide.update(cx, |ide, cx| ide.list(key, window, cx));
                                })
                                // Folders added to the project can be taken out of it; the main folder stays.
                                .map(|this| match root_id {
                                    None => this.into_any_element(),
                                    Some(root_id) => this
                                        .context_menu(move |menu, _, cx| {
                                            let (ide, root_id) = (menu_ide.clone(), root_id.clone());
                                            menu.item(PopupMenuItem::new(tr(cx, "ide.ideRemoveRoot")).on_click(move |_, window, cx| {
                                                let removed = ide.update(cx, |ide, cx| ide.remove_root(root_id.clone(), window, cx));
                                                if !removed {
                                                    use gpui_kit::component::WindowExt as _;
                                                    window.push_notification(
                                                        gpui_kit::component::notification::Notification::warning(tr(cx, "native.unsavedRoot")),
                                                        cx,
                                                    );
                                                }
                                            }))
                                        })
                                        .into_any_element(),
                                })
                        }
                        Row::Message { text, depth } => div()
                            .id(index)
                            .w_full()
                            .h(px(26.))
                            .pl(px(12. + 14. * *depth as f32))
                            .pr_2()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(text.clone())
                            .into_any_element(),
                        Row::Entry { key, entry, depth, open } => {
                            let directory = entry.is_directory();
                            let open = *open;
                            let depth = *depth;
                            let selected = active.as_deref() == Some(key.as_str());
                            let icon = if directory {
                                if open { IconName::FolderOpen } else { IconName::Folder }
                            } else {
                                file_icon(&entry.name)
                            };
                            let (click_key, menu_ide, menu_key) = (key.clone(), ide.clone(), key.clone());
                            let (tip_ide, tip_key) = (ide.clone(), key.clone());
                            h_flex()
                                .id(index)
                                .w_full()
                                .h(px(26.))
                                .pl(px(8. + 14. * depth as f32))
                                .pr_2()
                                .gap_1p5()
                                .items_center()
                                .text_sm()
                                .cursor_pointer()
                                .when(selected, |this| this.bg(theme.list_active))
                                .when(!selected, |this| this.hover(|style| style.bg(theme.list_hover)))
                                .child(
                                    div().w(px(12.)).flex_shrink_0().when(directory, |this| {
                                        this.child(Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight }).xsmall().text_color(theme.muted_foreground))
                                    }),
                                )
                                .child(Icon::new(icon).small().flex_shrink_0().text_color(if directory { theme.muted_foreground } else { theme.foreground }))
                                .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(entry.name.clone()))
                                // Built only when the pointer rests on the row.
                                .tooltip(move |window, cx| Tooltip::new(file_label(&tip_ide, &tip_key, cx)).build(window, cx))
                                .on_click(move |_, window, cx| {
                                    let key = click_key.clone();
                                    ide.update(cx, |ide, cx| {
                                        if directory {
                                            ide.toggle_directory(key, window, cx);
                                        } else {
                                            ide.open(key, true, window, cx);
                                        }
                                    });
                                })
                                .context_menu(move |menu, _, cx| row_menu(menu, menu_ide.clone(), menu_key.clone(), directory, cx))
                                .into_any_element()
                        }
                    }
                })
                .collect::<Vec<_>>()
        })
        .track_scroll(&self.scroll)
        .flex_1();
        let has_workspace = title.is_some();
        let is_remote = Store::global(cx).read(cx).is_remote();
        let (new_file, new_folder, upload_root_ide, refresh) = (self.ide.clone(), self.ide.clone(), self.ide.clone(), self.ide.clone());
        // New entries go to the top of the primary folder; the row menus create elsewhere.
        let root = String::new();
        let (file_root, folder_root, upload_root) = (root.clone(), root.clone(), root);
        v_flex()
            .size_full()
            .bg(theme.sidebar)
            .child(
                h_flex()
                    .h(px(40.))
                    .flex_shrink_0()
                    .pl_3()
                    .pr_1()
                    .gap_0p5()
                    .items_center()
                    .text_sm()
                    .font_semibold()
                    .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(title.unwrap_or_else(|| tr(cx, "ide.ideExplorer"))))
                    .when(has_workspace, |this| {
                        this.child(Button::new("tree-new-file").ghost().xsmall().icon(Icon::new(gpui_kit::assets::IconName::FilePlus)).tooltip(tr(cx, "ide.ideNewFile")).on_click(
                            move |_, window, cx| ask_create(new_file.clone(), file_root.clone(), false, window, cx),
                        ))
                        .child(Button::new("tree-new-folder").ghost().xsmall().icon(Icon::new(gpui_kit::assets::IconName::FolderPlus)).tooltip(tr(cx, "ide.ideNewFolder")).on_click(
                            move |_, window, cx| ask_create(new_folder.clone(), folder_root.clone(), true, window, cx),
                        ))
                        .when(is_remote, |this| {
                            this.child(
                                Button::new("tree-upload")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::ArrowUp)
                                    .tooltip(tr(cx, "ssh.uploadFiles"))
                                    .on_click(move |_, window, cx| ask_upload(upload_root_ide.clone(), upload_root.clone(), window, cx)),
                            )
                        })
                        .child(Button::new("tree-refresh").ghost().xsmall().icon(IconName::RefreshCw).tooltip(tr(cx, "ide.ideRefresh")).on_click(
                            move |_, window, cx| refresh.update(cx, |ide, cx| ide.refresh(window, cx)),
                        ))
                    })
                    .when(!has_workspace, |this| {
                        this.child(Button::new("tree-open-file").ghost().xsmall().icon(IconName::File).tooltip(tr(cx, "ide.ideOpenFile")).on_click(
                            |_, window, cx| crate::launch::choose_files(window, cx),
                        ))
                        .child(Button::new("tree-open").ghost().xsmall().icon(IconName::FolderOpen).tooltip(tr(cx, "ide.ideOpenFolder")).on_click(
                            |_, window, cx| choose_folder(window, cx),
                        ))
                    }),
            )
            .child(list)
    }
}
