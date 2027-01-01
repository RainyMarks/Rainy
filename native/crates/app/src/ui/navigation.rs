//! Explicit navigation takes priority over editor restoration. Only the scope picker moves an unsent draft.
mod environments;

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::*;
use rainy_carrier::ExecutionTarget;
use rainy_protocol::IdeWorkspace;

use crate::store::{Store, ide::Ide, navigation::{DraftKey, DraftRoute, Visit, saved_draft}};
use crate::store::pool::{self, Destination};
use crate::ui::{ide, tr, trf};

/// A connected machine can be brought forward without asking to connect again. Inspecting
/// an offline machine in the picker never starts an SSH process.
pub(super) fn visit(target: ExecutionTarget, destination: Destination, window: &mut Window, cx: &mut App) {
    let active = Store::global(cx).read(cx);
    if active.swapping_target.is_some() { return; }
    if matches!(target, ExecutionTarget::Ssh { .. })
        && !active.other_targets().iter().any(|other| other.target.id() == target.id() && other.online)
    {
        window.open_alert_dialog(cx, move |alert, _, cx| {
            let description = trf(cx, "ssh.swapConfirm", &[("target", &target.label())]);
            let (target, destination) = (target.clone(), destination.clone());
            alert.title(tr(cx, "native.switchTarget")).description(description)
                .ok_text(tr(cx, "agent.connectHost")).cancel_text(tr(cx, "chat.cancel")).show_cancel(true)
                .on_ok(move |_, window, cx| {
                    pool::navigate(target.clone(), destination.clone(), window, cx);
                    true
                })
        });
    } else {
        pool::navigate(target, destination, window, cx);
    }
}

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

fn restore_draft(route: DraftRoute, team: Option<bool>, window: &mut Window, cx: &mut App) {
    if let Some(id) = &route.workspace {
        let ide = Ide::global(cx);
        let Some(project) = ide.read(cx).workspaces.iter().find(|w| &w.workspace_id == id).cloned() else { return };
        ide.update(cx, |ide, cx| ide.select_for_new_chat(project, window, cx));
    }
    Store::global(cx).update(cx, |s, cx| {
        s.start_draft(route, false, cx);
        if team.is_some() { s.draft_team = team; }
    });
    window.dispatch_action(Box::new(ide::ShowChat), cx);
}

fn destination<'a>(store: &'a Store, ide: &Ide, forward: bool) -> Option<(usize, &'a Visit)> {
    if store.swapping_target.is_some() || !matches!(store.connection, rainy_carrier::ConnectionState::Open) { return None; }
    let target = store.target.as_ref()?.id();
    let known = |id: &String| ide.workspaces.iter().any(|w| &w.workspace_id == id);
    store.navigation.destination(target, forward, |visit| match visit {
        Visit::Session(id) => store.selected.as_ref() != Some(id)
            && store.summaries.iter().any(|s| &s.id == id && !s.archived && s.workspace_id.as_ref().is_none_or(known))
            && store.team_parent(id).is_none_or(|s| !s.archived),
        Visit::Draft(route) => (store.selected.is_some() || &store.draft != route)
            && route.workspace.as_ref().is_none_or(known)
            && (route.home() || saved_draft(&store.saved_drafts, target, route).is_some()),
    })
}

pub(super) fn can_travel(forward: bool, cx: &App) -> bool {
    destination(Store::global(cx).read(cx), Ide::global(cx).read(cx), forward).is_some()
}

pub fn travel(forward: bool, window: &mut Window, cx: &mut App) {
    let store = Store::global(cx);
    let ide = Ide::global(cx);
    let visit = store.update(cx, |s, cx| {
        let (index, visit) = destination(s, ide.read(cx), forward)?;
        let visit = visit.clone();
        s.navigation.seek(index);
        Some(visit)
    });
    match visit {
        Some(Visit::Session(id)) => resume(id, window, cx),
        Some(Visit::Draft(route)) => {
            let s = store.read(cx);
            let team = saved_draft(&s.saved_drafts, &s.target_id(), &route).map(|key| key.team);
            restore_draft(route, team, window, cx);
        }
        None => {}
    }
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
    h_flex().id(("navigation-choice", index)).w_full().min_w_0().flex_none().gap_3().px_3().py_2().rounded(theme.radius)
        .cursor_pointer().hover(|s| s.bg(theme.list_hover))
        .child(Icon::new(icon).small().flex_none().text_color(theme.muted_foreground))
        .child(v_flex().min_w_0().flex_1().child(text(label).text_sm()).child(text(detail).text_xs().text_color(theme.muted_foreground)))
        .on_click(move |_, window, cx| { window.close_dialog(cx); click(window, cx); })
}

fn picker(carry: bool, window: &mut Window, cx: &mut App) {
    let store = Store::global(cx);
    let generation = store.read(cx).host_generation;
    let since = store.read(cx).selections;
    let all_files = Rc::new(Cell::new(false));
    // The scope picker can move a draft inside its current target only. No draft or image
    // is ever transferred to a different server by selecting a connection.
    let targets = (!carry).then(|| environments::Picker::new(store.read(cx)));
    window.open_dialog(cx, move |dialog, window, cx| {
        let height = (f32::from(window.viewport_size().height) * 0.64).clamp(220., 495.);
        let room = (f32::from(window.viewport_size().width) - 72.).clamp(300., 780.);
        let mut list = v_flex().id("project-picker").w_full().min_w_0().max_h(px(height)).overflow_y_scroll();
        let target = location(cx);
        if carry {
            list = list.child(row(0, IconName::Plus, tr(cx, "agent.standalone"), tr(cx, "agent.scratchHint"), cx,
                move |window, cx| start(None, true, window, cx)));
        } else {
            list = list.child(row(0, IconName::File, tr(cx, "ide.ideOpenFile"), format!("{target} · Ctrl+Shift+O").into(), cx,
                crate::launch::choose_files));
        }
        let wsl = matches!(store.read(cx).target, Some(rainy_carrier::ExecutionTarget::Wsl { .. }));
        let detail = if wsl { tr(cx, "agent.thisPC") } else { target.clone() };
        list = list.child(row(1, IconName::FolderOpen, tr(cx, "ide.ideOpenFolder"), detail, cx,
            move |window, cx| ide::pick_project_folder(carry, window, cx)));
        if wsl {
            list = list.child(row(2, IconName::Folder, tr(cx, "ide.ideWslFolder"), target, cx,
                move |window, cx| ide::browse_project_folder(carry, window, cx)));
        }
        let mut projects = Ide::global(cx).read(cx).workspaces.iter().collect::<Vec<_>>();
        projects.sort_by_key(|w| !w.pinned);
        if !carry {
            let recent = crate::launch::recent_files(cx);
            if !recent.is_empty() {
                const PREVIEW: usize = 3;
                let total = recent.len();
                let limit = if all_files.get() { total } else { PREVIEW };
                let toggle = all_files.clone();
                let mut header = h_flex().w_full().flex_none().items_center().justify_between().pr_2()
                    .child(section(tr(cx, "ide.ideRecentFiles"), cx));
                if total > PREVIEW {
                    let label = if toggle.get() { tr(cx, "agent.showFewer") } else { crate::ui::trf(cx, "agent.showAll", &[("count", &total)]) };
                    header = header.child(Button::new("expand-recent").ghost().xsmall().label(label)
                        .on_click(move |_, window, _| { toggle.set(!toggle.get()); window.refresh(); }));
                }
                list = list.child(header);
                for (i, path) in recent.into_iter().take(limit).enumerate() {
                    let name = path.rsplit(['/', '\\']).next().unwrap_or(&path).to_owned();
                    let icon = ide::file_icon(&name);
                    let open = path.clone();
                    let recent = row(i + projects.len() + 4, icon, name.into(), path.clone().into(), cx, move |window, cx| {
                        if Store::global(cx).read(cx).host_generation == generation {
                            crate::launch::open_recent(open.clone(), window, cx);
                        }
                    });
                    list = list.child(
                        h_flex().w_full().flex_none().items_center()
                            .child(div().min_w_0().flex_1().child(recent))
                            .child(Button::new(("forget-recent", i)).ghost().small().icon(IconName::Close)
                                .tooltip(tr(cx, "ide.ideForgetRecent"))
                                .on_click(move |_, _, cx| {
                                    if Store::global(cx).read(cx).host_generation == generation {
                                        crate::launch::forget_recent(&path, cx);
                                    }
                                })),
                    );
                }
            }
        }
        if !projects.is_empty() {
            list = list.child(section(tr(cx, "agent.projects"), cx));
        }
        for (i, project) in projects.into_iter().enumerate() {
            let workspace = project.clone();
            list = list.child(row(i + 4, IconName::Folder, workspace.title.clone().into(), workspace.path.clone().into(), cx, move |window, cx| {
                let data = Store::global(cx).read(cx);
                if data.host_generation != generation || data.selections != since { return; }
                if carry { start(Some(workspace.clone()), true, window, cx); }
                else { open_project(workspace.clone(), window, cx); }
            }));
        }
        if let Some(targets) = &targets {
            let body = targets.render(list.into_any_element(), store.read(cx), height, room, cx);
            dialog.title(tr(cx, "agent.openPicker")).w(px(room)).child(body)
        } else {
            dialog.title(tr(cx, "agent.chooseProject")).w(px(room.min(490.))).child(list)
        }
    });
}

fn section(title: SharedString, cx: &App) -> Div {
    div().flex_none().px_3().pt_3().pb_1().text_xs().font_semibold().text_color(cx.theme().muted_foreground).child(title)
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
                restore_draft(key.route.clone(), Some(key.team), window, cx);
            }));
        }
        dialog.title(tr(cx, "agent.drafts")).w(px(490.)).child(list)
    });
}
