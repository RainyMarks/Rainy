//! Explicit navigation takes priority over editor restoration. Only the scope picker moves an unsent draft.
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::*;
use rainy_protocol::IdeWorkspace;

use crate::store::{Store, ide::Ide, navigation::DraftKey};
use crate::ui::{ide, tr};

pub fn project_home(cx: &App) -> bool {
    let s = Store::global(cx).read(cx);
    s.selected.is_none() && s.draft.home()
}

pub fn draft_workspace(cx: &App) -> Option<IdeWorkspace> {
    let store = Store::global(cx);
    let id = store.read(cx).draft.workspace.as_deref()?;
    Ide::global(cx).read(cx).workspaces.iter().find(|w| w.workspace_id == id).cloned()
}

pub fn has_project(cx: &App) -> bool {
    let s = Store::global(cx).read(cx);
    let ide = Ide::global(cx).read(cx);
    s.draft.workspace.is_some() && s.draft.workspace.as_ref() == ide.workspace.as_ref().map(|w| &w.workspace_id)
}

pub fn location(cx: &App) -> SharedString {
    match Store::global(cx).read(cx).target.as_ref() {
        Some(rainy_carrier::ExecutionTarget::Windows { .. }) | None => tr(cx, "agent.thisPC"),
        Some(target) => target.label().to_owned().into(),
    }
}

pub fn open_project(workspace: IdeWorkspace, window: &mut Window, cx: &mut App) {
    Ide::global(cx).update(cx, |ide, cx| ide.select(workspace, window, cx));
    window.dispatch_action(Box::new(ide::ShowChat), cx);
}

fn start(project: Option<IdeWorkspace>, carry: bool, window: &mut Window, cx: &mut App) {
    let id = project.as_ref().map(|w| w.workspace_id.clone());
    if let Some(project) = project {
        Ide::global(cx).update(cx, |ide, cx| ide.select_for_new_chat(project, window, cx));
    }
    Store::global(cx).update(cx, |store, cx| store.fresh_draft(id, carry, cx));
    window.dispatch_action(Box::new(ide::ShowChat), cx);
}

pub fn new_in(workspace: IdeWorkspace, window: &mut Window, cx: &mut App) {
    start(Some(workspace), false, window, cx);
}

pub fn new_here(window: &mut Window, cx: &mut App) {
    start(Ide::global(cx).read(cx).workspace.clone(), false, window, cx);
}

pub fn resume(id: String, window: &mut Window, cx: &mut App) {
    let store = Store::global(cx);
    let workspace = store.read(cx).summaries.iter().find(|s| s.id == id).and_then(|s| s.workspace_id.clone());
    let ide = Ide::global(cx);
    let project = ide.read(cx).workspaces.iter().find(|w| Some(&w.workspace_id) == workspace.as_ref()).cloned();
    if let Some(project) = project {
        ide.update(cx, |ide, cx| ide.select_for_new_chat(project, window, cx));
    }
    store.update(cx, |store, cx| store.select(Some(id), cx));
    window.dispatch_action(Box::new(ide::ShowChat), cx);
}

pub fn open_picker(window: &mut Window, cx: &mut App) {
    picker(false, window, cx);
}

pub fn choose_scope(window: &mut Window, cx: &mut App) {
    picker(true, window, cx);
}

fn row<F: Fn(&mut Window, &mut App) + 'static>(
    index: usize, icon: IconName, label: SharedString, detail: SharedString, cx: &App,
    click: F,
) -> impl IntoElement + use<F> {
    let theme = cx.theme();
    let text = |s: SharedString| div().w_full().whitespace_nowrap().text_ellipsis().overflow_hidden().child(s);
    h_flex().id(("navigation-choice", index)).w_full().gap_3().px_3().py_2().rounded(theme.radius)
        .cursor_pointer().hover(|s| s.bg(theme.list_hover))
        .child(Icon::new(icon).small().flex_none().text_color(theme.muted_foreground))
        .child(v_flex().min_w_0().flex_1().child(text(label).text_sm()).child(text(detail).text_xs().text_color(theme.muted_foreground)))
        .on_click(move |_, window, cx| { window.close_dialog(cx); click(window, cx); })
}

fn picker(carry: bool, window: &mut Window, cx: &mut App) {
    let store = Store::global(cx);
    let generation = store.read(cx).host_generation;
    let since = store.read(cx).selections;
    window.open_dialog(cx, move |dialog, window, cx| {
        let mut list = v_flex().id("project-picker").w_full().max_h(px((f32::from(window.viewport_size().height) * 0.64).min(495.))).overflow_y_scroll();
        let target = location(cx);
        if carry {
            list = list.child(row(0, IconName::Plus, tr(cx, "agent.standalone"), tr(cx, "agent.scratchHint"), cx,
                move |window, cx| start(None, true, window, cx)));
        }
        let wsl = matches!(store.read(cx).target, Some(rainy_carrier::ExecutionTarget::Wsl { .. }));
        let detail = if wsl { tr(cx, "agent.thisPC") } else { target.clone() };
        list = list.child(row(1, IconName::FolderOpen, tr(cx, "ide.ideOpenFolder"), detail, cx,
            move |window, cx| ide::pick_project_folder(carry, window, cx)));
        if wsl {
            list = list.child(row(2, IconName::Folder, tr(cx, "ide.ideWslFolder"), target, cx,
                move |window, cx| ide::browse_project_folder(carry, window, cx)));
        }
        if !carry {
            list = list.child(row(3, IconName::Settings, tr(cx, "agent.switchHost"), tr(cx, "agent.hostChoices"), cx,
                |window, cx| window.dispatch_action(Box::new(ide::OpenRuntimeSettings), cx)));
        }
        let mut projects = Ide::global(cx).read(cx).workspaces.iter().collect::<Vec<_>>();
        projects.sort_by_key(|w| !w.pinned);
        for (i, project) in projects.into_iter().enumerate() {
            let workspace = project.clone();
            list = list.child(row(i + 4, IconName::Folder, workspace.title.clone().into(), workspace.path.clone().into(), cx, move |window, cx| {
                let data = Store::global(cx).read(cx);
                if data.host_generation != generation || data.selections != since { return; }
                if carry { start(Some(workspace.clone()), true, window, cx); }
                else { open_project(workspace.clone(), window, cx); }
            }));
        }
        dialog.title(tr(cx, if carry { "agent.chooseProject" } else { "agent.openPicker" })).w(px(490.)).child(list)
    });
}

fn visible_draft(store: &Store, key: &DraftKey, ide: &Ide) -> bool {
    if !store.target.as_ref().is_some_and(|t| t.id() == key.target) { return false; }
    if let Some(id) = &key.session {
        return store.summaries.iter().any(|s| s.id == *id && !s.archived
            && !store.archived_projects.iter().any(|w| s.workspace_id.as_ref() == Some(&w.workspace_id)));
    }
    key.route.workspace.as_ref().is_none_or(|id| ide.workspaces.iter().any(|w| &w.workspace_id == id))
}

pub fn draft_count(cx: &App) -> usize {
    let s = Store::global(cx).read(cx);
    let ide = Ide::global(cx).read(cx);
    s.saved_drafts.iter().filter(|entry| visible_draft(s, &entry.key, ide)).count()
}

pub fn show_drafts(window: &mut Window, cx: &mut App) {
    window.open_dialog(cx, move |dialog, window, cx| {
        let store = Store::global(cx).read(cx);
        let ide = Ide::global(cx).read(cx);
        let mut list = v_flex().id("draft-menu").w_full().max_h(px((f32::from(window.viewport_size().height) * 0.64).min(460.))).overflow_y_scroll();
        for (index, entry) in store.saved_drafts.iter().filter(|d| visible_draft(store, &d.key, ide)).enumerate() {
            let key = entry.key.clone();
            let session = store.summaries.iter().find(|s| Some(&s.id) == key.session.as_ref());
            let project = ide.workspaces.iter().find(|w| Some(&w.workspace_id) == key.route.workspace.as_ref()).cloned();
            let detail = session.map(|s| s.title.clone()).or_else(|| project.as_ref().map(|w| w.title.clone()))
                .map(SharedString::from).unwrap_or_else(|| tr(cx, "agent.standalone"));
            let preview = if entry.preview.is_empty() { tr(cx, "chat.attachImage") } else { entry.preview.clone().into() };
            list = list.child(row(index, IconName::File, preview, detail, cx, move |window, cx| {
                if Store::global(cx).read(cx).target_id() != key.target { return; }
                if let Some(id) = key.session.clone() { resume(id, window, cx); return; }
                if let Some(workspace) = project.clone() {
                    Ide::global(cx).update(cx, |ide, cx| {
                        ide.select_for_new_chat(workspace, window, cx);
                    });
                } else if key.route.workspace.is_some() { return; }
                Store::global(cx).update(cx, |s, cx| {
                    s.start_draft(key.route.clone(), false, cx);
                    s.draft_team = Some(key.team);
                });
                window.dispatch_action(Box::new(ide::ShowChat), cx);
            }));
        }
        dialog.title(tr(cx, "agent.drafts")).w(px(490.)).child(list)
    });
}
