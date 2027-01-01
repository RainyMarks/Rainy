//! The Agent sidebar separates project navigation from recent chats across projects. Chats that need an approval
//! move to the top until answered. The IDE tab and project dialog share a virtualized history list.
//! Ctrl-click and Shift-click select chats for bulk actions. The row order tracks the visible view, including search.
mod targets;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;

use gpui_kit::base::GlobalState;
use gpui_kit::base::motion::{MotionReveal, Presence};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, Size, WindowExt as _, h_flex, v_flex};
use serde_json::json;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rainy_protocol::{IdeWorkspace, SessionSummary};

use crate::store::ide::Ide;
use gpui_kit::component::notification::Notification;

use crate::store::{Store, StoreEvent};
use crate::store::pool::TargetOverview;
use crate::ui::actions::run;
use crate::ui::ide::{NewChat, SearchHistory};
pub use crate::ui::manage::open_archived;
use crate::ui::manage::{bulk, check_box, confirm_bulk_delete};
use crate::ui::navigation;
use crate::ui::prompt::prompt_text;
use crate::ui::{motion, tr, trf};

/// The short project list always includes the active project, even when outside the recent ones.
const PROJECT_LIMIT: usize = 5;
const GROUP_LIMIT: usize = 16;
const GROUP_STEP: usize = 100;

/// Chats a search lists by their title in the sidebar, and by their messages; past these it asks for a narrower search.
const SEARCH_LIMIT: usize = 200;

/// The height of a line of the IDE tab's list: a chat's row and the pixel between two rows. Every line has it, so the
/// list draws only the lines in view.
const SIDE_ROW: f32 = 31.;

/// A line of the IDE tab's list: a group's heading (its message key), or the chat at this place among the store's.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SideRow {
    Label(&'static str),
    Chat(usize),
    Other { host: usize, chat: usize },
}

/// The IDE tab's lines and what they were made from. They are made again only when one of those changes, so a redraw
/// (the pointer moving over the list) costs the rows in view and nothing per chat. Holding the chats they index keeps
/// the two in step: the store copies its list before changing it while this one is held.
#[derive(Default)]
struct SideList {
    summaries: Rc<Vec<SessionSummary>>,
    query: String,
    workspace: Option<String>,
    untitled: SharedString,
    rows: Rc<Vec<SideRow>>,
    others: Vec<Rc<TargetOverview>>,
}

/// Synced subtle pulse (24 fps) for chats awaiting user approval.
fn waiting_dot(id: impl Into<ElementId>, color: Hsla, reduced: bool) -> AnyElement {
    let dot = div().size(px(7.)).flex_shrink_0().rounded_full().bg(color);
    if reduced {
        return dot.into_any_element();
    }
    motion::pulse(id, dot)
}

struct SidebarRowSpec {
    folder: Option<SharedString>,
    snippet: Option<String>,
    depth: usize,
    workers_progress: Option<f32>,
    now_ms: f64,
}

pub(crate) fn now_millis() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as f64)
        .unwrap_or(0.0)
}

/// Lightweight signature of the project list and active selection shown in HistoryPanel.
#[derive(Clone, PartialEq, Eq, Debug)]
struct WorkspaceSignature {
    selected: Option<String>,
    items: Vec<(String, String, bool)>,
}

fn workspace_signature(selected: Option<&IdeWorkspace>, workspaces: &[IdeWorkspace]) -> WorkspaceSignature {
    WorkspaceSignature {
        selected: selected.map(|workspace| workspace.workspace_id.clone()),
        items: workspaces
            .iter()
            .map(|workspace| (workspace.workspace_id.clone(), workspace.title.clone(), workspace.pinned))
            .collect(),
    }
}

pub struct HistoryPanel {
    store: Entity<Store>,
    /// All editing actions and bulk choices are local to this ID even if another host has identical chat IDs.
    owner: String,
    search: Entity<InputState>,
    /// A project dialog shares the IDE history view, with selection and bulk actions scoped to its project.
    project_scope: Option<String>,
    all_projects: bool,
    /// Drawn as the sidebar of Agent mode.
    sidebar: bool,
    /// The sidebar shows its search field in place of the search entry: it was asked for, or it holds a query.
    searching: bool,
    /// Sidebar groups the user folded, and how many chats past [`GROUP_LIMIT`] a group shows, by group key.
    folded: HashSet<String>,
    /// Worker lists start collapsed, independently of their project.
    expanded_swarms: HashSet<String>,
    extra: HashMap<String, usize>,
    /// The sidebar row under the pointer and the one whose menu is open; both show their menu button.
    hovered: Option<String>,
    menu_open: Option<String>,
    /// Cached project metadata signature to avoid rebuilding on unrelated `Ide` notifications (dirty/tabs/diagnostics).
    workspace_sig: WorkspaceSignature,
    /// The query the Host last searched the messages for, and the chats it found with a line of each.
    content_query: String,
    content_hits: Vec<(String, String)>,
    _content_search: Option<Task<()>>,
    /// Chats chosen for a bulk action, and where a Shift-click range starts (the chat last clicked to choose).
    chosen: HashSet<String>,
    anchor: Option<String>,
    /// The chats in the order the list last drew them (the IDE tab: lists them, drawn or not), for Shift-click ranges.
    row_order: RefCell<Vec<String>>,
    /// The IDE tab's lines and where that list is scrolled.
    side: SideList,
    groups: SidebarCache,
    side_scroll: UniformListScrollHandle,
    /// Takes the keys (Esc, Delete, Ctrl+A) while chats are chosen.
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

/// What a bulk action on the chosen chats takes, in the order the list shows them.
struct Chosen {
    ids: Vec<String>,
    titles: Vec<SharedString>,
    /// Every one is pinned (the action unpins), every one is archived (it restores).
    pinned: bool,
    archived: bool,
}

impl HistoryPanel {
    pub fn new(store: Entity<Store>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(tr(cx, "chat.searchHistory")).clean_on_escape());
        let ide = Ide::global(cx);
        let initial_sig = {
            let ide = ide.read(cx);
            workspace_signature(ide.workspace.as_ref(), &ide.workspaces)
        };
        let subscriptions = vec![
            cx.subscribe_in(&store, window, |this, _, event: &StoreEvent, window, cx| match event {
                // The interface language may have changed.
                StoreEvent::PrefsChanged => {
                    let placeholder = tr(cx, "chat.searchHistory");
                    this.search.update(cx, |state, cx| state.set_placeholder(placeholder, window, cx));
                    cx.notify();
                }
                StoreEvent::SummariesChanged | StoreEvent::SelectionChanged => cx.notify(),
                StoreEvent::HostReconnected(_) => {
                    let next = this.store.read(cx).target_id();
                    if this.owner == next { return; }
                    this._content_search = None;
                    this.content_hits.clear();
                    this.content_query.clear();
                    this.chosen.clear();
                    this.anchor = None;
                    this.expanded_swarms.clear();
                    this.menu_open = None;
                    this.hovered = None;
                    this.extra.clear();
                    if this.project_scope.is_none() {
                        this.owner = next;
                        this.searching = false;
                        this.search.update(cx, |state,cx| state.set_value("",window,cx));
                    }
                    cx.notify();
                }
                _ => {}
            }),
            cx.subscribe(&search, |this, search, event: &InputEvent, cx| match event {
                InputEvent::Change => {
                    let query = search.read(cx).value().trim().to_owned();
                    this.search_messages(query, cx);
                    cx.notify();
                }
                // An empty field gives its place back to the search entry once the user leaves it.
                InputEvent::Blur if search.read(cx).value().trim().is_empty() => {
                    this.searching = false;
                    cx.notify();
                }
                _ => {}
            }),
            // Observe `Ide` for project list mutations (rename, pin, non-active remove, reconnect) while filtering out
            // unrelated editor notifications via a lightweight workspace metadata signature.
            cx.observe(&ide, |this, ide, cx| {
                let ide = ide.read(cx);
                let next = workspace_signature(ide.workspace.as_ref(), &ide.workspaces);
                if this.workspace_sig != next {
                    this.workspace_sig = next;
                    cx.notify();
                }
            }),
        ];
        Self {
            owner: store.read(cx).target_id(),
            store,
            search,
            project_scope: None,
            all_projects: false,
            sidebar: false,
            searching: false,
            folded: HashSet::new(),
            expanded_swarms: HashSet::new(),
            extra: HashMap::new(),
            hovered: None,
            menu_open: None,
            workspace_sig: initial_sig,
            content_query: String::new(),
            content_hits: Vec::new(),
            _content_search: None,
            chosen: HashSet::new(),
            anchor: None,
            row_order: RefCell::new(Vec::new()),
            side: SideList::default(),
            groups: SidebarCache::default(),
            side_scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }

    /// Whether chats are chosen; then a click on a chat chooses it instead of opening it.
    fn choosing(&self) -> bool {
        !self.chosen.is_empty()
    }

    /// Forget the chosen chats.
    fn clear_choice(&mut self, cx: &mut Context<Self>) {
        if !self.chosen.is_empty() || self.anchor.is_some() {
            self.chosen.clear();
            self.anchor = None;
            cx.notify();
        }
    }

    /// Choose these chats in place of the chosen ones.
    fn choose(&mut self, ids: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.chosen = ids.into_iter().collect();
        self.anchor = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// A click on a chat: with Ctrl, or while chats are chosen, choose it or leave it; with Shift, also choose every
    /// chat listed from the one last clicked (else the open one) to it. False for a plain click, which opens the chat.
    fn click_to_choose(&mut self, id: &str, modifiers: Modifiers, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if modifiers.shift {
            let order = self.row_order.borrow().clone();
            let anchor = self.anchor.clone().or_else(|| self.store.read(cx).selected.clone()).filter(|anchor| order.contains(anchor));
            self.chosen.extend(shift_range(&order, anchor.as_deref(), id));
            self.anchor = anchor.or_else(|| Some(id.to_owned()));
        } else if modifiers.control || modifiers.platform || self.choosing() {
            if !self.chosen.remove(id) {
                self.chosen.insert(id.to_owned());
            }
            self.anchor = Some(id.to_owned());
        } else {
            return false;
        }
        self.focus.focus(window, cx);
        cx.notify();
        true
    }

    /// The chosen chats as a bulk action takes them, none when none is chosen.
    fn chosen_now(&self, cx: &App) -> Option<Chosen> {
        if self.chosen.is_empty() || (!self.owner.is_empty() && self.owner != self.store.read(cx).target_id()) {
            return None;
        }
        let order = self.row_order.borrow();
        let place: HashMap<&str, usize> = order.iter().enumerate().map(|(index, id)| (id.as_str(), index)).collect();
        let store = self.store.read(cx);
        let mut chats: Vec<&SessionSummary> = store.summaries.iter().filter(|summary| self.chosen.contains(&summary.id)).collect();
        chats.sort_by_key(|summary| place.get(summary.id.as_str()).copied().unwrap_or(usize::MAX));
        (!chats.is_empty()).then(|| Chosen {
            ids: chats.iter().map(|summary| summary.id.clone()).collect(),
            titles: chats.iter().map(|summary| title_of(summary, cx)).collect(),
            pinned: chats.iter().all(|summary| summary.pinned),
            archived: chats.iter().all(|summary| summary.archived),
        })
    }

    /// Pin, unpin, archive, restore or delete every chosen chat (deleting asks first), then forget them.
    fn act_on_chosen(&mut self, action: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chosen) = self.chosen_now(cx) else { return };
        if action == "delete" {
            let panel = cx.entity().downgrade();
            let after = move |cx: &mut App| {
                let _ = panel.update(cx, |this, cx| this.clear_choice(cx));
            };
            confirm_bulk_delete(chosen.ids, chosen.titles, after, window, cx);
        } else {
            bulk(action, chosen.ids, window, cx);
            self.clear_choice(cx);
        }
    }

    /// Every chat a "Select all" takes: those a search found, else every chat not archived.
    fn all_listed(&self, searching: bool, cx: &App) -> Vec<String> {
        if searching || self.project_scope.is_some() {
            return self.row_order.borrow().clone();
        }
        self.store.read(cx).history().iter().filter(|summary| !summary.archived).map(|summary| summary.id.clone()).collect()
    }

    /// Esc forgets the chosen chats, Delete deletes them, Ctrl+A chooses every chat listed.
    fn choice_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.choosing() || !self.focus.is_focused(window) {
            return;
        }
        let keystroke = &event.keystroke;
        match keystroke.key.as_str() {
            "escape" => self.clear_choice(cx),
            "delete" | "backspace" => self.act_on_chosen("delete", window, cx),
            "a" if keystroke.modifiers.control || keystroke.modifiers.platform => {
                let searching = !self.search.read(cx).value().trim().is_empty();
                let all = self.all_listed(searching, cx);
                self.choose(all, window, cx);
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    /// In place of the list's top while chats are chosen: how many, forget them, choose all, and pin, archive or
    /// delete them all. The sidebar has room for labels on a second line; the IDE tab has one line of icons.
    fn render_selection_bar(&self, chosen: &Chosen, all: Vec<String>, cx: &mut Context<Self>) -> AnyElement {
        let sidebar_border = cx.theme().sidebar_border;
        let count = chosen.ids.len();
        let cancel = Button::new("selection-cancel")
            .ghost()
            .xsmall()
            .icon(IconName::Close)
            .tooltip(tr(cx, "agent.clearSelection"))
            .on_click(cx.listener(|this, _, _, cx| this.clear_choice(cx)));
        let label = div().flex_1().min_w_0().text_sm().overflow_hidden().text_ellipsis().whitespace_nowrap().child(trf(cx, "agent.selectedCount", &[("count", &count)]));
        let everything = all.iter().all(|id| self.chosen.contains(id));
        let select_all = Button::new("selection-all")
            .ghost()
            .xsmall()
            .icon(Icon::new(gpui_kit::assets::IconName::ListChecks))
            .tooltip(tr(cx, "agent.selectAll"))
            .disabled(everything)
            .on_click(cx.listener(move |this, _, window, cx| this.choose(all.clone(), window, cx)));
        let (pin_action, pin_icon, pin_label) =
            if chosen.pinned { ("unpin", gpui_kit::assets::IconName::PinOff, "chat.unpin") } else { ("pin", gpui_kit::assets::IconName::Pin, "chat.pin") };
        let (archive_action, archive_icon, archive_label) = if chosen.archived {
            ("unarchive", gpui_kit::assets::IconName::ArchiveRestore, "chat.unarchive")
        } else {
            ("archive", gpui_kit::assets::IconName::Archive, "chat.archive")
        };
        let actions = [
            ("selection-pin", pin_action, pin_icon, pin_label),
            ("selection-archive", archive_action, archive_icon, archive_label),
            ("selection-delete", "delete", gpui_kit::assets::IconName::Trash, "chat.delete"),
        ];
        if self.sidebar {
            let buttons = actions.map(|(id, action, icon, text)| {
                div().flex_1().min_w_0().child(
                    Button::new(id)
                        .outline()
                        .xsmall()
                        .w_full()
                        .icon(Icon::new(icon))
                        .label(tr(cx, text))
                        .on_click(cx.listener(move |this, _, window, cx| this.act_on_chosen(action, window, cx))),
                )
            });
            v_flex()
                .flex_shrink_0()
                .px_2()
                .pt_2()
                .pb_1()
                .gap_0p5()
                .child(h_flex().w_full().h(px(30.)).gap_1().items_center().child(cancel).child(label).child(select_all))
                .child(h_flex().w_full().h(px(30.)).gap_1().items_center().children(buttons))
                .into_any_element()
        } else {
            let buttons = actions.map(|(id, action, icon, text)| {
                Button::new(id)
                    .ghost()
                    .small()
                    .icon(Icon::new(icon))
                    .tooltip(tr(cx, text))
                    .on_click(cx.listener(move |this, _, window, cx| this.act_on_chosen(action, window, cx)))
            });
            h_flex()
                .h(px(40.))
                .flex_shrink_0()
                .px_2()
                .gap_1()
                .items_center()
                .border_b_1()
                .border_color(sidebar_border)
                .child(cancel)
                .child(label)
                .child(select_all)
                .children(buttons)
                .into_any_element()
        }
    }

    /// A chat's right-click menu: while it is chosen, the bulk actions on every chosen chat; else "Select" and its own
    /// actions.
    fn row_menu(&self, summary: &SessionSummary, actions: ChatActions, cx: &mut Context<Self>) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
        let panel = cx.entity().downgrade();
        let generation = self.store.read(cx).host_generation;
        let is_chosen = self.chosen.contains(&summary.id);
        let id = summary.id.clone();
        // What the chosen chats are is read when the menu opens, not for every row drawn.
        move |menu, _, cx| match is_chosen.then(|| panel.upgrade().and_then(|panel| panel.read(cx).chosen_now(cx))).flatten().map(Rc::new) {
            Some(chosen) => chosen_menu(menu, chosen, panel.clone(), cx),
            None => {
                let (panel, id) = (panel.clone(), id.clone());
                let menu = menu
                    .item(PopupMenuItem::new(tr(cx, "agent.select")).on_click(move |_, window, cx| {
                        if Store::global(cx).read(cx).host_generation != generation { return; }
                        let id = id.clone();
                        let _ = panel.update(cx, |this, cx| {
                            this.chosen.insert(id.clone());
                            this.anchor = Some(id);
                            this.focus.focus(window, cx);
                            cx.notify();
                        });
                    }))
                    .separator();
                actions.menu(menu, cx)
            }
        }
    }

    /// Draw the list as the sidebar of Agent mode, or as the tab of the IDE's left pane.
    pub fn set_sidebar(&mut self, sidebar: bool, cx: &mut Context<Self>) {
        if self.sidebar != sidebar {
            self.sidebar = sidebar;
            self.hovered = None;
            cx.notify();
        }
    }

    /// Put the keyboard in the search field (Ctrl+Alt+K).
    pub fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.searching = true;
        self.search.update(cx, |state, cx| state.focus(window, cx));
        cx.notify();
    }

    fn render_row(&self, summary: &SessionSummary, folder: Option<SharedString>, searching: bool, cx: &mut Context<Self>) -> AnyElement {
        let generation = self.store.read(cx).host_generation;
        let (radius, list_active, list_hover, muted_foreground, warning, primary) = {
            let theme = cx.theme();
            (theme.radius, theme.list_active, theme.list_hover, theme.muted_foreground, theme.warning, theme.primary)
        };
        let id = summary.id.clone();
        let active = self.store.read(cx).selected.as_ref().is_some_and(|id| id == &summary.id
            || summary.collaboration.as_ref().is_some_and(|team| team.iter().any(|m| &m.session_id == id)));
        let (choosing, chosen) = (self.choosing(), self.chosen.contains(&summary.id));
        let busy = matches!(summary.status.as_str(), "running" | "compacting");
        let waiting = summary.awaiting_approval == Some(true);
        let title = title_of(summary, cx);
        let actions = ChatActions::of(summary, title.clone(), generation);
        let menu = self.row_menu(summary, actions, cx);
        let spin_id = ElementId::Name(format!("chat-spin-{id}").into());
        let wait_id = ElementId::Name(format!("chat-wait-{id}").into());
        h_flex()
            .id(ElementId::Name(format!("chat-{id}").into()))
            .w_full()
            .h(px(30.))
            .px_2()
            .gap_2()
            .items_center()
            .rounded(radius)
            .text_sm()
            .cursor_pointer()
            .when(chosen, |this| this.bg(primary.opacity(0.14)))
            .when(active && !chosen, |this| this.bg(list_active))
            .when(!active && !chosen, |this| this.hover(move |style| style.bg(list_hover)))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                if this.store.read(cx).host_generation != generation { return; }
                if this.click_to_choose(&id, event.modifiers(), window, cx) {
                    return;
                }
                if this.project_scope.is_some() {
                    window.close_dialog(cx);
                }
                show_chat(id.clone(), window, cx);
            }))
            .when(choosing, |this| this.child(check_box(chosen, cx)))
            .when(summary.pinned, |this| {
                this.child(Icon::new(gpui_kit::assets::IconName::Pin).xsmall().flex_shrink_0().text_color(muted_foreground))
            })
            // Found by a search among the archived ones.
            .when(searching && summary.archived, |this| {
                this.child(Icon::new(gpui_kit::assets::IconName::Archive).xsmall().flex_shrink_0().text_color(muted_foreground))
            })
            .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(title))
            .when(summary.collaboration.is_some(), |this| this.child(Icon::new(gpui_kit::assets::IconName::Users).small().flex_none().text_color(muted_foreground)))
            .when_some(external_badge(summary, cx), |this, badge| this.child(badge))
            .when_some(folder, |this, folder| {
                this.child(
                    div().max_w(px(96.)).flex_shrink_0().overflow_hidden().text_ellipsis().whitespace_nowrap().text_xs().text_color(muted_foreground).child(folder),
                )
            })
            .when(busy, |this| this.child(crate::ui::motion::spinner_with_id(spin_id, Size::XSmall, Some(muted_foreground), cx)))
            .when(waiting, |this| this.child(waiting_dot(wait_id, warning, cx.reduce_motion())))
            .context_menu(menu)
            .into_any_element()
    }

    /// A chat in the sidebar: a dot for a reply not seen yet, its title, a branch icon when it works in its own
    /// worktree, then how long ago it was active (a spinner while it works, a dot while it waits for an approval), and
    /// its menu button under the pointer; a search adds the line of a message that matched. Choosing a chat of another
    /// known project shows that project, so its files, the new chats and file links all belong to the chat. `depth`
    /// indents it (1 in a project, one more for a swarm worker under its coordinator); `workers` is whether the
    /// coordinator's workers listed under it are folded (with chevron rotation progress 0..1), and adds the arrow that folds them.
    fn render_sidebar_row(&self, summary: &SessionSummary, spec: SidebarRowSpec, cx: &mut Context<Self>) -> AnyElement {
        let generation = self.store.read(cx).host_generation;
        let SidebarRowSpec { folder, snippet, depth, workers_progress, now_ms } = spec;
        let (radius, list_active, list_hover, muted_foreground, foreground, warning, primary) = {
            let theme = cx.theme();
            (theme.radius, theme.list_active, theme.list_hover, theme.muted_foreground, theme.foreground, theme.warning, theme.primary)
        };
        self.row_order.borrow_mut().push(summary.id.clone());
        let id = summary.id.clone();
        let active = self.store.read(cx).selected.as_ref().is_some_and(|id| id == &summary.id
            || summary.collaboration.as_ref().is_some_and(|team| team.iter().any(|m| &m.session_id == id)));
        let (choosing, chosen) = (self.choosing(), self.chosen.contains(&summary.id));
        let busy = matches!(summary.status.as_str(), "running" | "compacting");
        let waiting = summary.awaiting_approval == Some(true);
        let unread = !active && summary.unread();
        let title = title_of(summary, cx);
        let actions = ChatActions::of(summary, title.clone(), generation);
        let row_menu = self.row_menu(summary, actions.clone(), cx);
        // While chats are chosen the row's menu is the bulk one, so the button that opens a single chat's menu goes.
        let menu_shown = !choosing && (self.hovered.as_deref() == Some(id.as_str()) || self.menu_open.as_deref() == Some(id.as_str()));
        let (hover_id, open_id, menu_actions) = (id.clone(), id.clone(), actions.clone());
        let when = ago_from(now_ms, summary.updated_at, crate::ui::locale(cx) == crate::i18n::Locale::Zh);
        let right: AnyElement = if menu_shown {
            Button::new(ElementId::Name(format!("chat-menu-{open_id}").into()))
                .ghost()
                .xsmall()
                .icon(IconName::Ellipsis)
                .tooltip(tr(cx, "agent.chatActions"))
                .dropdown_menu(move |menu, _, cx| menu_actions.menu(menu, cx))
                .on_open_change(cx.listener(move |this, open: &bool, _, cx| {
                    this.menu_open = open.then(|| open_id.clone());
                    cx.notify();
                }))
                .into_any_element()
        } else if waiting {
            waiting_dot(ElementId::Name(format!("sidebar-wait-{id}").into()), warning, cx.reduce_motion())
        } else if busy {
            crate::ui::motion::spinner_with_id(ElementId::Name(format!("sidebar-spin-{id}").into()), Size::XSmall, Some(muted_foreground), cx)
        } else {
            div().flex_shrink_0().text_xs().text_color(muted_foreground).child(when).into_any_element()
        };
        let line = h_flex()
            .w_full()
            .h(px(30.))
            .gap_1p5()
            .items_center()
            // The unread dot keeps its place, so titles line up whether or not it shows; while chats are chosen the
            // box that shows whether this one is takes it.
            .child(if choosing {
                check_box(chosen, cx)
            } else {
                div().w(px(6.)).h(px(6.)).flex_shrink_0().rounded_full().when(unread, |dot| dot.bg(primary)).into_any_element()
            })
            .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().when(unread, |title| title.font_weight(FontWeight::MEDIUM)).child(title))
            .when(summary.collaboration.is_some(), |this| this.child(Icon::new(gpui_kit::assets::IconName::Users).small().flex_none().text_color(muted_foreground)))
            .when_some(external_badge(summary, cx), |this, badge| this.child(badge))
            .when_some(workers_progress, |this, progress| {
                let key = summary.id.clone();
                this.child(
                    div()
                        .id(ElementId::Name(format!("swarm-fold-{}", summary.id).into()))
                        .flex_shrink_0()
                        .rounded(radius)
                        .text_color(muted_foreground)
                        .hover(move |style| style.text_color(foreground))
                        .child(
                            Icon::new(IconName::ChevronRight)
                                .xsmall()
                                .rotate(radians(progress * std::f32::consts::FRAC_PI_2)),
                        )
                        // Stop Left MouseDown here so the parent chat row does not register a click, and suppress
                        // window text selection; never stop MouseUp/on_click so TextSelectionLayer resets cleanly.
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            GlobalState::suppress_text_selection(cx);
                            cx.stop_propagation();
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.expanded_swarms.remove(&key) {
                                this.expanded_swarms.insert(key.clone());
                            }
                            cx.notify();
                        })),
                )
            })
            .when(summary.worktree.is_some(), |this| {
                this.child(Icon::new(gpui_kit::assets::IconName::GitBranch).xsmall().flex_shrink_0().text_color(muted_foreground))
            })
            .when_some(folder, |this, folder| {
                this.child(
                    div().max_w(px(88.)).flex_shrink_0().overflow_hidden().text_ellipsis().whitespace_nowrap().text_xs().text_color(muted_foreground).child(folder),
                )
            })
            .when(summary.archived, |this| {
                this.child(Icon::new(gpui_kit::assets::IconName::Archive).xsmall().flex_shrink_0().text_color(muted_foreground))
            })
            .child(right);
        v_flex()
            .id(ElementId::Name(format!("chat-{id}").into()))
            .w_full()
            .flex_shrink_0()
            .pl(px(4. + 12. * depth as f32))
            .pr_1()
            .rounded(radius)
            .text_sm()
            .cursor_pointer()
            .when(chosen, |this| this.bg(primary.opacity(0.14)))
            .when(active && !chosen, |this| this.bg(list_active))
            .when(!active && !chosen, |this| this.hover(move |style| style.bg(list_hover)))
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                let now = hovered.then(|| hover_id.clone());
                if *hovered || this.hovered.as_deref() == Some(hover_id.as_str()) {
                    this.hovered = now;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                if this.store.read(cx).host_generation != generation { return; }
                if this.click_to_choose(&id, event.modifiers(), window, cx) {
                    return;
                }
                show_chat(id.clone(), window, cx);
            }))
            .child(line)
            .when_some(snippet.filter(|snippet| !snippet.is_empty()), |this, snippet| {
                this.child(div().pl(px(12.)).pb_1().text_xs().text_color(muted_foreground).overflow_hidden().text_ellipsis().whitespace_nowrap().child(snippet))
            })
            .context_menu(row_menu)
            .into_any_element()
    }

    /// The header of a sidebar group; a click folds or unfolds it.
    fn render_group_header(&self, key: &str, title: SharedString, chevron_progress: f32, cx: &mut Context<Self>) -> AnyElement {
        let (muted_foreground, foreground) = {
            let theme = cx.theme();
            (theme.muted_foreground, theme.foreground)
        };
        let key = key.to_owned();
        h_flex()
            .id(ElementId::Name(format!("group-{key}").into()))
            .w_full()
            .flex_shrink_0()
            .px_2()
            .pt_3()
            .pb_1()
            .gap_1()
            .items_center()
            .text_xs()
            .text_color(muted_foreground)
            .cursor_pointer()
            .hover(move |style| style.text_color(foreground))
            .child(div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(title))
            .child(
                Icon::new(IconName::ChevronRight)
                    .xsmall()
                    .flex_shrink_0()
                    .rotate(radians(chevron_progress * std::f32::consts::FRAC_PI_2)),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.folded.remove(&key) {
                    this.folded.insert(key.clone());
                }
                cx.notify();
            }))
            .into_any_element()
    }

    /// An entry at the top of the sidebar: an icon, its name and its key.
    fn nav_row(&self, id: &'static str, icon: impl Into<Icon>, label: SharedString, keys: &'static str, cx: &mut Context<Self>) -> Stateful<Div> {
        let (radius, list_hover, muted_foreground) = {
            let theme = cx.theme();
            (theme.radius, theme.list_hover, theme.muted_foreground)
        };
        h_flex()
            .id(id)
            .w_full()
            .h(px(30.))
            .flex_shrink_0()
            .px_2()
            .gap_2()
            .items_center()
            .rounded(radius)
            .text_sm()
            .cursor_pointer()
            .hover(move |style| style.bg(list_hover))
            .child(icon.into().small().text_color(muted_foreground))
            .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(label))
            .child(div().flex_shrink_0().text_xs().text_color(muted_foreground).child(keys))
    }

    /// The Agent sidebar above the list.
    fn render_sidebar_top(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let muted_foreground = cx.theme().muted_foreground;
        let new_chat = self.nav_row("sidebar-new", Icon::new(gpui_kit::assets::IconName::SquarePen), tr(cx, "agent.newChat"), "Ctrl+N", cx)
            .on_click(|_, window, cx| window.dispatch_action(Box::new(NewChat), cx));
        let open = self.nav_row("sidebar-open", Icon::new(IconName::FolderOpen), tr(cx, "agent.openPicker"), "Ctrl+O", cx)
            .on_click(|_, window, cx| navigation::open_picker(window, cx));
        let draft_count = navigation::draft_count(cx);
        let drafts = (draft_count > 0).then(|| {
            let label = trf(cx, "agent.draftsCount", &[("count", &draft_count)]);
            self.nav_row("sidebar-drafts", Icon::new(gpui_kit::assets::IconName::FilePen), label, "", cx)
                .on_click(|_, window, cx| navigation::show_drafts(window, cx))
        });
        let search: AnyElement = if self.searching {
            div()
                .w_full()
                .py_0p5()
                .child(Input::new(&self.search).small().cleanable(true).prefix(Icon::new(IconName::Search).small().text_color(muted_foreground)))
                .into_any_element()
        } else {
            self.nav_row("sidebar-search", Icon::new(IconName::Search), tr(cx, "agent.search"), "Ctrl+Alt+K", cx)
                .on_click(|_, window, cx| window.dispatch_action(Box::new(SearchHistory), cx))
                .into_any_element()
        };
        v_flex().flex_shrink_0().px_2().pt_2().pb_1().gap_0p5().child(new_chat).child(open).child(search).children(drafts)
    }

    /// Ask the Host for chats whose messages hold the query, a moment after the typing stops.
    fn search_messages(&mut self, query: String, cx: &mut Context<Self>) {
        if query == self.content_query {
            return;
        }
        self.content_query = query.clone();
        self.content_hits.clear();
        if query.chars().count() < 2 {
            self._content_search = None;
            return;
        }
        let generation = self.store.read(cx).host_generation;
        self._content_search = Some(cx.spawn(async move |this: WeakEntity<HistoryPanel>, cx: &mut AsyncApp| {
            cx.background_executor().timer(std::time::Duration::from_millis(300)).await;
            let Ok(Some(task)) = this.update(cx, |this, cx| {
                if this.store.read(cx).host_generation != generation { return None; }
                Some(this.store.update(cx, |store, cx| store.search_chats(&query, cx)))
            }) else { return };
            let hits = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.content_query == query && this.store.read(cx).host_generation == generation {
                    this.content_hits = hits;
                    cx.notify();
                }
            });
        }));
    }

    fn render_projects_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        h_flex()
            .w_full()
            .flex_shrink_0()
            .pl_2()
            .pr_1()
            .pt_3()
            .pb_0p5()
            .items_center()
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(div().flex_1().min_w_0().child(tr(cx, "agent.projects")))
            .when(self.groups.projects.len() > PROJECT_LIMIT || self.groups.others.iter().any(|h| h.projects.len() > 1), |this| {
                this.child(
                    Button::new("sidebar-all-projects")
                        .ghost()
                        .xsmall()
                        .label(tr(cx, if self.all_projects { "agent.showFewer" } else { "agent.allProjects" }))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.all_projects = !this.all_projects;
                            cx.notify();
                        })),
                )
            })
            .child(
                Button::new("sidebar-manage-projects")
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(gpui_kit::assets::IconName::FolderCog))
                    .tooltip(tr(cx, "agent.manageProjects"))
                    .on_click(|_, window, cx| crate::ui::manage::open_projects(window, cx)),
            )
            .into_any_element()
    }

    fn render_project_row(&self, workspace: &IdeWorkspace, cx: &mut Context<Self>) -> AnyElement {
        let generation = self.store.read(cx).host_generation;
        let theme = cx.theme();
        let (radius, list_hover, muted, link) = (theme.radius, theme.list_hover, theme.muted_foreground, theme.link);
        let id = &workspace.workspace_id;
        let current = self.store.read(cx).draft.workspace.as_ref() == Some(id);
        let (open, new_in, menu_project) = (workspace.clone(), workspace.clone(), workspace.clone());
        let store = self.store.clone();
        // The two action buttons are siblings of the navigation target. Clicking either can never open the home page.
        h_flex()
            .id(ElementId::Name(format!("project-{id}").into()))
            .w_full()
            .h(px(30.))
            .flex_shrink_0()
            .pl_2()
            .pr_1()
            .items_center()
            .rounded(radius)
            .text_sm()
            .hover(move |style| style.bg(list_hover))
            .child(
                h_flex()
                    .id(ElementId::Name(format!("project-open-{id}").into()))
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .gap_1p5()
                    .cursor_pointer()
                    .items_center()
                    .on_click(move |_, window, cx| {
                        if Store::global(cx).read(cx).host_generation == generation { navigation::open_project(open.clone(), window, cx); }
                    })
                    .child(Icon::new(if current { IconName::FolderOpen } else { IconName::Folder }).small().flex_shrink_0().text_color(if current { link } else { muted }))
                    .child(div().flex_1().min_w_0().truncate().when(current, |title| title.font_weight(FontWeight::MEDIUM)).child(workspace.title.clone()))
                    .when(!self.groups.others.is_empty(), |el| el.child(targets::place_label(navigation::location(cx), muted)))
                    .when(workspace.pinned, |this| this.child(Icon::new(gpui_kit::assets::IconName::Pin).xsmall().flex_shrink_0().text_color(muted))),
            )
            .child(
                Button::new(ElementId::Name(format!("project-new-{id}").into()))
                    .ghost()
                    .xsmall()
                    .icon(IconName::Plus)
                    .tooltip(tr(cx, "agent.newChatInProject"))
                    .on_click(move |_, window, cx| {
                        if Store::global(cx).read(cx).host_generation == generation { navigation::new_in(new_in.clone(), window, cx); }
                    }),
            )
            .child(
                Button::new(ElementId::Name(format!("project-menu-{id}").into()))
                    .ghost()
                    .xsmall()
                    .icon(IconName::Ellipsis)
                    .tooltip(tr(cx, "agent.projectActions"))
                    .dropdown_menu(move |menu, _, cx| {
                        if store.read(cx).host_generation != generation { return menu; }
                        let chats = store.read(cx).history().iter()
                            .filter(|chat| !chat.archived && chat.workspace_id.as_ref() == Some(&menu_project.workspace_id))
                            .map(|chat| chat.id.clone()).collect();
                        project_menu(menu, menu_project.clone(), chats, cx)
                    }),
            )
            .into_any_element()
    }

    /// A project match is a destination in its own right, even before its first chat.
    fn render_sidebar_list(&self, summaries: &[SessionSummary], words: &[String], now_ms: f64, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let workspaces = &self.groups.projects;
        let titles: HashMap<&str, &str> = workspaces.iter().map(|workspace| (workspace.workspace_id.as_str(), workspace.title.as_str())).collect();
        let untitled = tr(cx, "chat.newChat");
        let mut rows = Vec::new();
        if !words.is_empty() {
            let mut shown: HashSet<&str> = HashSet::new();
            let by_id: HashMap<&str, &SessionSummary> = summaries.iter().map(|summary| (summary.id.as_str(), summary)).collect();
            let here = targets::active_words(self.store.read(cx), words, cx);
            for workspace in workspaces.iter().filter(|workspace| project_matches(workspace, &here)).take(SEARCH_LIMIT) {
                if rows.is_empty() {
                    rows.push(self.render_label(tr(cx, "agent.projects"), cx));
                }
                rows.push(self.render_project_row(workspace, cx));
            }
            self.background_projects(&mut rows, words, cx);
            let matches = sorted(summaries.iter().filter(|summary| {
                let title = summary.workspace_id.as_deref().and_then(|id| titles.get(id).copied());
                found_in_project(summary, &untitled, &here, title)
            }));
            let away = targets::other_results(&self.groups.others,words,&untitled,cx);
            if (!matches.is_empty() || !away.is_empty()) && !rows.is_empty() {
                rows.push(self.render_label(tr(cx, "agent.chats"), cx));
            }
            for summary in &matches {
                shown.insert(summary.id.as_str());
            }
            let mut found: Vec<_> = matches.iter().map(|s| (None, *s)).collect();
            found.extend(away.iter().map(|&(host,chat)| (Some(host),&self.groups.others[host].chats[chat])));
            found.sort_by(|(_,a),(_,b)| b.pinned.cmp(&a.pinned).then(b.updated_at.total_cmp(&a.updated_at)));
            for &(host, summary) in found.iter().take(SEARCH_LIMIT) {
                if let Some(index) = host {
                    rows.push(self.background_chat(&self.groups.others[index], summary, now_ms, cx));
                } else {
                    rows.push(self.render_sidebar_row(
                        summary,
                        SidebarRowSpec { folder: Some(self.active_location(summary, &titles, cx)), snippet: None, depth: 0, workers_progress: None, now_ms },
                        cx,
                    ));
                }
            }
            if found.len() > SEARCH_LIMIT {
                rows.push(self.render_label(trf(cx, "agent.moreResults", &[("count", &(found.len() - SEARCH_LIMIT))]), cx));
            }
            let hits: Vec<(&SessionSummary, &str)> = self
                .content_hits
                .iter()
                .filter(|(id, _)| !shown.contains(id.as_str()))
                .filter_map(|(id, snippet)| by_id.get(id.as_str()).map(|summary| (*summary, snippet.as_str())))
                .take(SEARCH_LIMIT)
                .collect();
            if !hits.is_empty() {
                rows.push(self.render_label(tr(cx, "agent.foundInMessages"), cx));
                for (summary, snippet) in hits {
                    rows.push(self.render_sidebar_row(
                        summary,
                        SidebarRowSpec { folder: Some(self.active_location(summary, &titles, cx)), snippet: Some(snippet.to_owned()), depth: 0, workers_progress: None, now_ms },
                        cx,
                    ));
                }
            }
            return rows;
        }
        let tree = &self.groups;
        if !tree.pending.rows.is_empty() {
            rows.push(self.render_label(tr(cx, "agent.pendingApprovals"), cx));
            rows.extend(self.render_limited("pending", &tree.pending, &titles, now_ms, window, cx));
        }
        if !tree.running.rows.is_empty() {
            rows.push(self.render_label(tr(cx, "agent.runningChats"), cx));
            rows.extend(self.render_limited("running", &tree.running, &titles, now_ms, window, cx));
        }
        if !workspaces.is_empty() || tree.others.iter().any(|host| !host.projects.is_empty()) {
            rows.push(self.render_projects_header(cx));
            for workspace in short_projects(workspaces, self.store.read(cx).draft.workspace.as_deref(), self.all_projects) {
                rows.push(self.render_project_row(workspace, cx));
            }
            self.background_projects(&mut rows, words, cx);
        }
        for (key, label, group) in [("pinned", "agent.pinned", &tree.pinned), ("recent", "agent.recentChats", &tree.recent)] {
            if group.rows.is_empty() {
                continue;
            }
            let open = !self.folded.contains(key);
            let presence = Presence::new(SharedString::from(format!("history-group-{key}")), open)
                .transition(motion::transition_policy(motion::NORMAL))
                .sample(window, cx);
            rows.push(self.render_group_header(key, tr(cx, label), presence.progress, cx));
            if presence.should_render() {
                let items = self.render_limited(key, group, &titles, now_ms, window, cx);
                let body = v_flex().w_full().gap_px().opacity(presence.progress).children(items).into_any_element();
                rows.push(MotionReveal::new(ElementId::Name(format!("history-reveal-{key}").into()), presence.progress, body).into_any_element());
            }
        }
        rows
    }

    fn render_label(&self, text: SharedString, cx: &App) -> AnyElement {
        div().w_full().flex_shrink_0().px_2().pt_3().pb_1().text_xs().text_color(cx.theme().muted_foreground).child(text).into_any_element()
    }

    /// A group's chats up to [`GROUP_LIMIT`] and what it was asked to show past it, each swarm coordinator with its
    /// workers under it (they do not count towards the limit), then the entries that show more of them
    /// ([`GROUP_STEP`] at a time) or the few again.
    fn render_limited(&self, key: &str, group: &ChatGroup, titles: &HashMap<&str, &str>, now_ms: f64, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let total = group.total;
        let chats = &group.rows;
        let summaries = self.store.read(cx).history();
        let extra = self.extra.get(key).copied().unwrap_or(0);
        let shown = chats.len().min(GROUP_LIMIT + extra);
        let mut rows: Vec<AnyElement> = Vec::new();
        for (index, workers) in &chats[..shown] {
            let summary = match *index {
                ChatIndex::Here(index) => &summaries[index],
                ChatIndex::Other(host, chat) => {
                    let host = &self.groups.others[host];
                    rows.push(self.background_chat(host, &host.chats[chat], now_ms, cx));
                    continue;
                }
            };
            let folder = Some(self.active_location(summary, titles, cx));
            if workers.is_empty() {
                rows.push(self.render_sidebar_row(summary, SidebarRowSpec { folder, snippet: None, depth: 0, workers_progress: None, now_ms }, cx));
            } else {
                let open = self.expanded_swarms.contains(&summary.id);
                let presence = Presence::new(SharedString::from(format!("history-swarm-{}", summary.id)), open)
                    .transition(motion::transition_policy(motion::NORMAL))
                    .sample(window, cx);
                rows.push(self.render_sidebar_row(summary, SidebarRowSpec { folder, snippet: None, depth: 0, workers_progress: Some(presence.progress), now_ms }, cx));
                let mut worker_rows = Vec::new();
                for &index in workers {
                    let worker = &summaries[index];
                    if presence.should_render() || visible_when_folded(worker, self.store.read(cx).selected.as_deref(), &self.chosen) {
                        worker_rows.push(self.render_sidebar_row(worker, SidebarRowSpec { folder: None, snippet: None, depth: 1, workers_progress: None, now_ms }, cx));
                    }
                }
                if presence.should_render() {
                    let body = v_flex().w_full().gap_px().opacity(presence.progress).children(worker_rows).into_any_element();
                    rows.push(
                        MotionReveal::new(ElementId::Name(format!("history-swarm-reveal-{}", summary.id).into()), presence.progress, body).into_any_element(),
                    );
                } else {
                    rows.extend(worker_rows);
                }
            }
        }
        if chats.len() > GROUP_LIMIT {
            let rest = chats.len() - shown;
            let (muted_foreground, foreground) = {
                let theme = cx.theme();
                (theme.muted_foreground, theme.foreground)
            };
            let entry = move |id: String, label: SharedString| {
                div().id(ElementId::Name(id.into())).flex_shrink_0().cursor_pointer().hover(move |style| style.text_color(foreground)).child(label)
            };
            let more = (rest > 0).then(|| {
                let key = key.to_owned();
                let label = if rest <= GROUP_STEP {
                    trf(cx, "agent.showAll", &[("count", &total)])
                } else {
                    trf(cx, "agent.showMore", &[("count", &GROUP_STEP), ("total", &total)])
                };
                entry(format!("group-more-{key}"), label).on_click(cx.listener(move |this, _, _, cx| {
                    *this.extra.entry(key.clone()).or_default() += GROUP_STEP;
                    cx.notify();
                }))
            });
            let fewer = (extra > 0).then(|| {
                let key = key.to_owned();
                entry(format!("group-fewer-{key}"), tr(cx, "agent.showFewer")).on_click(cx.listener(move |this, _, _, cx| {
                    this.extra.remove(&key);
                    cx.notify();
                }))
            });
            rows.push(
                h_flex()
                    .w_full()
                    .pl(px(16.))
                    .py_1()
                    .gap_3()
                    .text_xs()
                    .text_color(muted_foreground)
                    .children(more)
                    .children(fewer)
                    .into_any_element(),
            );
        }
        rows
    }
}

/// Subtle pill badge identifying chats driven by an external CLI agent (`Codex`, `AGY`, `ACP`).
fn external_badge(summary: &SessionSummary, cx: &App) -> Option<AnyElement> {
    let backend = summary.external_backend.as_ref()?;
    let label: SharedString = match backend.kind.as_str() {
        "codex" => tr(cx, "external.badgeCodex"),
        "antigravity" => tr(cx, "external.badgeAgy"),
        _ => backend
            .label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| SharedString::from(s.chars().take(10).collect::<String>()))
            .unwrap_or_else(|| tr(cx, "external.badgeAcp")),
    };
    let theme = cx.theme();
    Some(
        div()
            .flex_shrink_0()
            .px_1()
            .py(px(1.))
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
            .bg(theme.muted.opacity(0.65))
            .text_size(px(10.))
            .line_height(px(12.))
            .text_color(theme.muted_foreground)
            .child(label)
            .into_any_element(),
    )
}

/// Route every click through the same selection logic, including archived chats and search results.
pub fn show_chat(id: String, window: &mut Window, cx: &mut App) {
    navigation::resume(id, window, cx);
}

pub fn project_sessions(workspace_id: &str, window: &mut Window, cx: &mut App) {
    show_project_list(workspace_id, Vec::new(), window, cx);
}

fn show_project_list(workspace_id: &str, chosen: Vec<String>, window: &mut Window, cx: &mut App) {
    let ide = Ide::global(cx);
    let Some(project) = ide.read(cx).workspaces.iter().find(|w| w.workspace_id == workspace_id) else { return };
    let title = format!("{} · {}", project.title, tr(cx, "agent.chats"));
    let store = Store::global(cx);
    let list = cx.new(|cx| {
        let mut panel = HistoryPanel::new(store, window, cx);
        panel.project_scope = Some(workspace_id.to_owned());
        panel.chosen = chosen.into_iter().collect();
        panel
    });
    let height = px((f32::from(window.viewport_size().height) * 0.58).min(470.));
    window.open_dialog(cx, move |dialog, _, _| dialog.title(title.clone()).w(px(640.)).child(div().h(height).child(list.clone())));
}

fn project_menu(menu: PopupMenu, workspace: IdeWorkspace, chats: Vec<String>, cx: &App) -> PopupMenu {
    let generation = Store::global(cx).read(cx).host_generation;
    let scope = workspace.workspace_id.clone();
    let select = PopupMenuItem::new(tr(cx, "agent.selectProjectChats")).disabled(chats.is_empty()).on_click(move |_, window, cx| {
        if Store::global(cx).read(cx).host_generation != generation { return; }
        show_project_list(&scope, chats.clone(), window, cx);
    });
    let (new_in, rename, pin, attach, remove) = (workspace.clone(), workspace.clone(), workspace.clone(), workspace.clone(), workspace.clone());
    menu.item(PopupMenuItem::new(tr(cx, "agent.newChatInProject")).on_click(move |_, window, cx| {
            if Store::global(cx).read(cx).host_generation == generation { navigation::new_in(new_in.clone(), window, cx); }
        }))
        .item(PopupMenuItem::new(tr(cx, "agent.renameProject")).on_click(move |_, window, cx| {
            let id = rename.workspace_id.clone();
            prompt_text(
                tr(cx, "agent.renameProject"),
                rename.title.clone(),
                tr(cx, "chat.save"),
                move |title, window, cx| {
                    if Store::global(cx).read(cx).host_generation != generation { return; }
                    let request = json!({ "op": "workspaces.rename", "workspaceId": id, "title": title });
                    Ide::global(cx).update(cx, |ide, cx| ide.change_workspace(request, window, cx));
                },
                window,
                cx,
            );
        }))
        .item(PopupMenuItem::new(tr(cx, if workspace.pinned { "agent.unpinProject" } else { "agent.pinProject" })).on_click(move |_, window, cx| {
            if Store::global(cx).read(cx).host_generation != generation { return; }
            let request = json!({ "op": "workspaces.pin", "workspaceId": pin.workspace_id, "pinned": !pin.pinned });
            Ide::global(cx).update(cx, |ide, cx| ide.change_workspace(request, window, cx));
        }))
        .item(PopupMenuItem::new(tr(cx, "agent.addFolder")).on_click(move |_, window, cx| {
            if Store::global(cx).read(cx).host_generation != generation { return; }
            // A folder is added to the project shown.
            let workspace = attach.clone();
            navigation::open_project(workspace, window, cx);
            crate::ui::ide::choose_folder_to_attach(window, cx);
        }))
        .item(select)
        .separator()
        .item(PopupMenuItem::new(tr(cx, "agent.archiveProject")).on_click(move |_, window, cx| {
            if Store::global(cx).read(cx).host_generation != generation { return; }
            crate::ui::manage::archive_project(&workspace, window, cx);
        }))
        .item(PopupMenuItem::new(tr(cx, "agent.deleteRecords")).on_click(move |_, window, cx| {
            if Store::global(cx).read(cx).host_generation != generation { return; }
            crate::ui::manage::confirm_delete_projects(vec![remove.clone()], |_| {}, window, cx);
        }))
}

/// How long ago, as briefly as the sidebar has room for: `刚刚`, `5分钟`, `3小时`, `2天`; `now`, `5m`, `3h`, `2d`.
pub(crate) fn ago_from(now_ms: f64, updated_ms: f64, zh: bool) -> String {
    let locale = if zh { crate::i18n::Locale::Zh } else { crate::i18n::Locale::En };
    let minutes = ((now_ms - updated_ms) / 60_000.0).max(0.0) as u64;
    let (hours, days) = (minutes / 60, minutes / (60 * 24));
    let (number, key) = match minutes {
        0 => return crate::i18n::text(locale, "native.timeJustNow").to_owned(),
        1..60 => (minutes, "native.timeMinutesAgo"),
        _ if hours < 24 => (hours, "native.timeHoursAgo"),
        _ if days < 7 => (days, "native.timeDaysAgo"),
        _ if days < 30 => (days / 7, "native.timeWeeksAgo"),
        _ if days < 365 => (days / 30, "native.timeMonthsAgo"),
        _ => (days / 365, "native.timeYearsAgo"),
    };
    crate::i18n::format(locale, key, &[("count", &number)])
}

/// Keep the active worker, pending decisions and bulk selections reachable even in a collapsed swarm.
fn visible_when_folded(worker: &SessionSummary, selected: Option<&str>, chosen: &HashSet<String>) -> bool {
    selected == Some(worker.id.as_str()) || worker.awaiting_approval == Some(true) || chosen.contains(&worker.id)
}

/// A group's chats in their order, each with the swarm workers it coordinates, oldest first, taken from their own
/// places. A worker whose coordinator is not in the group (pinned, archived, deleted or in another project) keeps its
/// place.
fn nest_workers<'a>(chats: &[&'a SessionSummary]) -> Vec<(&'a SessionSummary, Vec<&'a SessionSummary>)> {
    let leads: HashSet<&str> = chats.iter().filter(|chat| chat.swarm.as_ref().is_none_or(|link| link.coordinator == chat.id)).map(|chat| chat.id.as_str()).collect();
    let lead_of = |chat: &'a SessionSummary| chat.swarm.as_ref().map(|link| link.coordinator.as_str()).filter(|lead| *lead != chat.id && leads.contains(*lead));
    let mut entries: Vec<(&'a SessionSummary, Vec<&'a SessionSummary>)> = Vec::with_capacity(chats.len());
    let mut index_by_id: HashMap<&'a str, usize> = HashMap::with_capacity(chats.len());
    for &chat in chats {
        if lead_of(chat).is_none() {
            index_by_id.insert(chat.id.as_str(), entries.len());
            entries.push((chat, Vec::new()));
        }
    }
    for &chat in chats {
        if let Some(lead) = lead_of(chat)
            && let Some(&slot) = index_by_id.get(lead)
        {
            entries[slot].1.push(chat);
        }
    }
    for (_, workers) in &mut entries {
        workers.sort_by(|a, b| a.created_at.total_cmp(&b.created_at));
    }
    entries
}

struct SidebarTree<'a> {
    pending: Vec<&'a SessionSummary>,
    running: Vec<&'a SessionSummary>,
    pinned: Vec<&'a SessionSummary>,
    projects: Vec<IdeWorkspace>,
    recent: Vec<&'a SessionSummary>,
}

/// Indices refer only to the corresponding immutable snapshots in SidebarCache.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ChatIndex {
    Here(usize),
    Other(usize, usize),
}

#[derive(Default)]
struct ChatGroup {
    total: usize,
    rows: Vec<(ChatIndex, Vec<usize>)>,
}

/// Reuse the project and worker order for hover, animations and scrolling. A weak identity
/// invalidates on Rc::make_mut without forcing a deep copy of the store's list.
#[derive(Default)]
struct SidebarCache {
    source: std::rc::Weak<Vec<SessionSummary>>,
    workspaces: Vec<IdeWorkspace>,
    others: Vec<Rc<TargetOverview>>,
    pending: ChatGroup,
    running: ChatGroup,
    pinned: ChatGroup,
    projects: Vec<IdeWorkspace>,
    recent: ChatGroup,
    archived: usize,
}

impl SidebarCache {
    fn update(&mut self, summaries: &Rc<Vec<SessionSummary>>, workspaces: &[IdeWorkspace], others: Vec<Rc<TargetOverview>>) {
        if self.source.as_ptr() == Rc::as_ptr(summaries) && self.workspaces == workspaces && targets::same_targets(&self.others, &others) {
            return;
        }
        self.source = Rc::downgrade(summaries);
        self.workspaces = workspaces.to_vec();
        self.others = others;
        let visible = newest_first(summaries.iter().filter(|s| !s.archived));
        self.archived = summaries.len() - visible.len();
        let tree = sidebar_tree(&visible, workspaces);
        let indices: HashMap<&str, usize> = summaries.iter().enumerate().map(|(i, s)| (s.id.as_str(), i)).collect();
        let index = |s: &SessionSummary| indices[s.id.as_str()];
        let group = |chats: &[&SessionSummary]| ChatGroup {
            total: chats.len(),
            rows: nest_workers(chats).into_iter().map(|(lead, workers)| (ChatIndex::Here(index(lead)), workers.into_iter().map(index).collect())).collect(),
        };
        self.pending = group(&tree.pending);
        self.running = group(&tree.running);
        self.pinned = group(&tree.pinned);
        self.recent = group(&tree.recent);
        self.projects = tree.projects;
        self.merge_background(summaries);
    }
}

/// One location per chat keeps approvals and bulk-selection ranges unambiguous. Promoting a worker for an
/// approval detaches its row from the swarm until that decision is made.
fn sidebar_tree<'a>(chats: &[&'a SessionSummary], workspaces: &[IdeWorkspace]) -> SidebarTree<'a> {
    let mut projects = workspaces.to_vec();
    let (mut pending, mut running, mut pinned, mut recent) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut latest: HashMap<&str, f64> = HashMap::new();
    let leads: HashMap<_,_> = chats.iter().filter(|s| s.swarm.as_ref().is_some_and(|link| link.coordinator == s.id))
        .map(|chat| (chat.id.as_str(), targets::group_for(chat,true))).collect();
    for &chat in chats {
        if let Some(id) = chat.workspace_id.as_deref() {
            let newest = latest.entry(id).or_insert(chat.updated_at);
            *newest = newest.max(chat.updated_at);
        }
        let own = targets::group_for(chat, true);
        let section = if own == targets::Section::Approvals { own } else {
            chat.swarm.as_ref().and_then(|link| leads.get(link.coordinator.as_str())).copied().unwrap_or(own)
        };
        match section {
            targets::Section::Approvals => pending.push(chat),
            targets::Section::Running => running.push(chat),
            targets::Section::Pins => pinned.push(chat),
            targets::Section::Recent => recent.push(chat),
        }
    }
    projects.sort_by(|a, b| {
        let newest = |project: &IdeWorkspace| latest.get(project.workspace_id.as_str()).copied().unwrap_or(0.0);
        b.pinned.cmp(&a.pinned).then(newest(b).total_cmp(&newest(a)))
    });
    SidebarTree { pending, running, pinned, projects, recent }
}

fn short_projects<'a>(projects: &'a [IdeWorkspace], current: Option<&str>, all: bool) -> Vec<&'a IdeWorkspace> {
    let mut shown: Vec<_> = projects.iter().take(if all { projects.len() } else { PROJECT_LIMIT }).collect();
    if !all && let Some(active) = projects.iter().skip(PROJECT_LIMIT).find(|w| Some(w.workspace_id.as_str()) == current) {
        shown.pop();
        shown.push(active);
    }
    shown
}

fn project_matches(project: &IdeWorkspace, words: &[String]) -> bool {
    let (name, path) = (project.title.to_lowercase(), project.path.to_lowercase());
    words.iter().all(|word| name.contains(word) || path.contains(word))
}

fn chat_location(chat: &SessionSummary, titles: &HashMap<&str, &str>, cx: &App) -> SharedString {
    if chat.workspace_id.is_none() {
        tr(cx, "chat.noProject")
    } else {
        folder_name(chat, titles)
    }
}

/// A chat's title, or what an untitled one is called.
pub(crate) fn title_of(summary: &SessionSummary, cx: &App) -> SharedString {
    if summary.title.is_empty() { tr(cx, "chat.newChat") } else { summary.title.clone().into() }
}

/// What a chat's menu acts on.
#[derive(Clone)]
pub struct ChatActions {
    generation: u64,
    id: String,
    title: SharedString,
    pinned: bool,
    archived: bool,
    worktree: bool,
}

impl ChatActions {
    pub fn of(summary: &SessionSummary, title: SharedString, generation: u64) -> Self {
        Self { generation, id: summary.id.clone(), title, pinned: summary.pinned, archived: summary.archived, worktree: summary.worktree.is_some() }
    }

    /// Rename, pin or unpin, archive or restore, and delete the chat; a chat in its own worktree can also make a branch
    /// of it or move its work into the project.
    pub fn menu(&self, menu: PopupMenu, cx: &App) -> PopupMenu {
        let generation = self.generation;
        if Store::global(cx).read(cx).host_generation != generation { return menu; }
        let menu = if self.worktree {
            let (branch, handed) = (self.id.clone(), self.id.clone());
            menu.item(PopupMenuItem::new(tr(cx, "agent.worktreeBranch")).on_click(move |_, window, cx| {
                if Store::global(cx).read(cx).host_generation == generation { create_branch(branch.clone(), window, cx); }
            }))
                .item(PopupMenuItem::new(tr(cx, "agent.handOff")).on_click(move |_, window, cx| {
                    if Store::global(cx).read(cx).host_generation == generation { hand_off(handed.clone(), window, cx); }
                }))
                .separator()
        } else {
            menu
        };
        let (pinned, archived) = (self.pinned, self.archived);
        let rename = (self.id.clone(), self.title.clone());
        let delete = (self.id.clone(), self.title.clone());
        let (pin, archive) = (self.id.clone(), self.id.clone());
        menu.item(PopupMenuItem::new(tr(cx, "chat.rename")).on_click(move |_, window, cx| {
            if Store::global(cx).read(cx).host_generation != generation { return; }
            open_rename(rename.0.clone(), rename.1.clone(), window, cx);
        }))
        .item(PopupMenuItem::new(tr(cx, if pinned { "chat.unpin" } else { "chat.pin" })).on_click(move |_, window, cx| {
            if Store::global(cx).read(cx).host_generation != generation { return; }
            run("sessions.pin", json!({ "sessionId": pin, "pinned": !pinned }), window.window_handle(), cx);
        }))
        .item(PopupMenuItem::new(tr(cx, if archived { "chat.unarchive" } else { "chat.archive" })).on_click(move |_, window, cx| {
            if Store::global(cx).read(cx).host_generation != generation { return; }
            run("sessions.archive", json!({ "sessionId": archive, "archived": !archived }), window.window_handle(), cx);
        }))
        .separator()
        .item(PopupMenuItem::new(tr(cx, "chat.delete")).on_click(move |_, window, cx| {
            if Store::global(cx).read(cx).host_generation != generation { return; }
            confirm_delete(delete.0.clone(), delete.1.clone(), window, cx);
        }))
    }
}

/// The chats a Shift-click on `id` chooses: every one listed from `anchor` to it, either way round, or only it when
/// there is no anchor in the list.
fn shift_range(order: &[String], anchor: Option<&str>, id: &str) -> Vec<String> {
    let from = anchor.and_then(|anchor| order.iter().position(|row| row == anchor));
    match (from, order.iter().position(|row| row == id)) {
        (Some(from), Some(to)) => order[from.min(to)..=from.max(to)].to_vec(),
        _ => vec![id.to_owned()],
    }
}

/// The right-click menu of a chosen chat: pin or unpin, archive or restore, or delete every chosen chat, or forget
/// them.
fn chosen_menu(menu: PopupMenu, chosen: Rc<Chosen>, panel: WeakEntity<HistoryPanel>, cx: &App) -> PopupMenu {
    let count = chosen.ids.len();
    let item = |label: SharedString, action: &'static str| {
        let panel = panel.clone();
        PopupMenuItem::new(label).on_click(move |_, window, cx| {
            let _ = panel.update(cx, |this, cx| this.act_on_chosen(action, window, cx));
        })
    };
    let pin = if chosen.pinned { item(tr(cx, "chat.unpin"), "unpin") } else { item(tr(cx, "chat.pin"), "pin") };
    let archive = if chosen.archived { item(tr(cx, "chat.unarchive"), "unarchive") } else { item(tr(cx, "chat.archive"), "archive") };
    let forget = panel.clone();
    menu.label(trf(cx, "agent.selectedCount", &[("count", &count)]))
        .item(pin)
        .item(archive)
        .separator()
        .item(item(tr(cx, "chat.delete"), "delete"))
        .separator()
        .item(PopupMenuItem::new(tr(cx, "agent.clearSelection")).on_click(move |_, _, cx| {
            let _ = forget.update(cx, |this, cx| this.clear_choice(cx));
        }))
}

/// Chats newest first, pinned ones before the others.
fn sorted<'a>(chats: impl Iterator<Item = &'a SessionSummary>) -> Vec<&'a SessionSummary> {
    let mut list = newest_first(chats);
    list.sort_by_key(|chat| std::cmp::Reverse(chat.pinned));
    list
}

pub(crate) fn newest_first<'a>(chats: impl Iterator<Item = &'a SessionSummary>) -> Vec<&'a SessionSummary> {
    let mut list: Vec<&SessionSummary> = chats.collect();
    list.sort_by(|a, b| b.updated_at.total_cmp(&a.updated_at));
    list
}

/// Which group of the IDE list a chat is in (3.x `groupChats`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Group {
    Pinned,
    Current,
    Other,
    NoProject,
}

const GROUPS: [(Group, &str); 4] =
    [(Group::Pinned, "chat.pinned"), (Group::Current, "chat.currentProject"), (Group::Other, "chat.otherProjects"), (Group::NoProject, "chat.noProject")];

fn group_of(chat: &SessionSummary, workspace_id: Option<&str>) -> Group {
    match chat.workspace_id.as_deref() {
        _ if chat.pinned => Group::Pinned,
        None => Group::NoProject,
        Some(id) if Some(id) == workspace_id => Group::Current,
        Some(_) => Group::Other,
    }
}

/// The name of a chat's project, else of the folder it ran in.
pub(crate) fn folder_name(chat: &SessionSummary, titles: &HashMap<&str, &str>) -> SharedString {
    if let Some(title) = chat.workspace_id.as_deref().and_then(|id| titles.get(id)) {
        return (*title).to_owned().into();
    }
    chat.cwd.split(['/', '\\']).rfind(|part| !part.is_empty()).unwrap_or(&chat.cwd).to_owned().into()
}

/// The folder a chat of another project ran in, named beside its title.
fn folder_of(chat: &SessionSummary, workspace_id: Option<&str>) -> Option<SharedString> {
    let other = chat.workspace_id.is_some() && chat.workspace_id.as_deref() != workspace_id;
    other.then(|| chat.cwd.split(['/', '\\']).rfind(|part| !part.is_empty()).unwrap_or(&chat.cwd).to_owned().into())
}

/// Whether a search finds a chat: every word of the query in its title or its folder, ignoring case.
pub(crate) fn found(chat: &SessionSummary, untitled: &str, words: &[String]) -> bool {
    found_in_project(chat, untitled, words, None)
}

fn found_in_project(chat: &SessionSummary, untitled: &str, words: &[String], project: Option<&str>) -> bool {
    if words.is_empty() {
        return true;
    }
    let project = project.unwrap_or_default().to_lowercase();
    let title = if chat.title.is_empty() { untitled.to_lowercase() } else { chat.title.to_lowercase() };
    let folder = chat.cwd.to_lowercase();
    words.iter().all(|word| title.contains(word.as_str()) || folder.contains(word.as_str()) || project.contains(word.as_str()))
}

impl Render for HistoryPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.owner != self.store.read(cx).target_id() && self.project_scope.is_some() {
            return div().into_any_element();
        }
        let query = self.search.read(cx).value().trim().to_lowercase();
        let words: Vec<String> = query.split_whitespace().map(str::to_owned).collect();
        let summaries = self.store.read(cx).history();
        let archived_count = self.store.read(cx).archived_projects.len() + if self.sidebar {
            self.groups.update(&summaries, &Ide::global(cx).read(cx).workspaces, self.store.read(cx).other_targets());
            self.groups.archived
        } else {
            summaries.iter().filter(|summary| summary.archived).count()
        };
        let searching = !words.is_empty();
        if searching {
            self.searching = true;
        }
        // A chosen chat that is gone (deleted, or by another window) is no longer chosen.
        if self.choosing() || self.anchor.is_some() {
            let known: HashSet<&str> = summaries.iter().map(|summary| summary.id.as_str()).collect();
            self.chosen.retain(|id| known.contains(id.as_str()));
            if self.anchor.as_deref().is_some_and(|anchor| !known.contains(anchor)) {
                self.anchor = None;
            }
        }
        let now_ms = now_millis();
        let (rows, empty) = if self.sidebar {
            self.row_order.borrow_mut().clear();
            let rows = self.render_sidebar_list(&summaries, &words, now_ms, window, cx);
            let empty = rows.is_empty();
            (rows, empty)
        } else {
            self.update_side_list(&summaries, query, &words, cx);
            let empty = self.side.rows.is_empty();
            (if empty { Vec::new() } else { vec![self.render_side_list(searching, cx)] }, empty)
        };
        let footer = (self.project_scope.is_none() && !searching && archived_count > 0).then(|| {
            Button::new("history-archived")
                .ghost()
                .small()
                .w_full()
                .when(self.sidebar, |this| this.justify_start())
                .icon(Icon::new(gpui_kit::assets::IconName::Archive))
                .label(trf(cx, "agent.archivedCount", &[("count", &archived_count)]))
                .on_click(cx.listener(|this, _, window, cx| open_archived(this.store.clone(), window, cx)))
        });
        let (sidebar_bg, muted_foreground, sidebar_border) = {
            let theme = cx.theme();
            (theme.sidebar, theme.muted_foreground, theme.sidebar_border)
        };
        let top = match self.chosen_now(cx) {
            Some(chosen) => {
                let all = self.all_listed(searching, cx);
                self.render_selection_bar(&chosen, all, cx)
            }
            None if self.sidebar => self.render_sidebar_top(cx).into_any_element(),
            None => self.render_side_header(cx).into_any_element(),
        };
        v_flex()
            .size_full()
            .bg(sidebar_bg)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::choice_key))
            .child(top)
            .child(
                v_flex()
                    .id("history-list")
                    .flex_1()
                    .min_h_0()
                    .p_1()
                    // The sidebar scrolls its rows; the IDE tab's list scrolls itself and draws the rows in view.
                    .when(self.sidebar, |this| this.px_2().gap_px().overflow_y_scroll())
                    .children(rows)
                    .when(empty, |this| {
                        this.child(div().p_3().text_sm().text_color(muted_foreground).child(tr(cx, if searching { "chat.noResults" } else { "chat.noChats" })))
                    }),
            )
            .when_some(footer, |this, footer| {
                this.child(div().flex_shrink_0().p_1().when(self.sidebar, |this| this.px_2()).border_t_1().border_color(sidebar_border).child(footer))
            })
            .into_any_element()
    }
}

impl HistoryPanel {
    /// The IDE tab's header: the search field and the new chat button.
    fn render_side_header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        h_flex()
            .h(px(40.))
            .flex_shrink_0()
            .px_2()
            .gap_1()
            .items_center()
            .border_b_1()
            .border_color(theme.sidebar_border)
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.search)
                        .small()
                        .cleanable(true)
                        .prefix(Icon::new(IconName::Search).small().text_color(theme.muted_foreground)),
                ),
            )
            .when(self.project_scope.is_none(), |this| {
                this.child(
                    Button::new("history-new")
                        .ghost()
                        .small()
                        .icon(Icon::new(gpui_kit::assets::IconName::SquarePen))
                        .tooltip(tr(cx, if self.workspace_sig.selected.is_some() { "agent.newChatInProject" } else { "chat.newChat" }))
                        .on_click(|_, window, cx| navigation::new_here(window, cx)),
                )
            })
    }

    /// Make the IDE tab's lines again when the chats, the search, the project or the language changed.
    fn update_side_list(&mut self, summaries: &Rc<Vec<SessionSummary>>, query: String, words: &[String], cx: &mut Context<Self>) {
        let workspace = Ide::global(cx).read(cx).workspace.as_ref().map(|workspace| workspace.workspace_id.clone());
        let untitled = tr(cx, "chat.newChat");
        let side = &self.side;
        let others = if self.project_scope.is_none() { self.store.read(cx).other_targets() } else { Vec::new() };
        if Rc::ptr_eq(&side.summaries, summaries) && side.query == query && side.workspace == workspace && side.untitled == untitled
            && targets::same_targets(&side.others, &others) {
            return;
        }
        let mut rows = match self.project_scope.as_deref() {
            Some(scope) => project_rows(summaries, words, scope, &untitled),
            None => {
                let here = targets::active_words(self.store.read(cx), words, cx);
                side_rows(summaries, &here, workspace.as_deref(), &untitled)
            }
        };
        let outside = targets::other_results(&others, words, &untitled,cx);
        if !outside.is_empty() {
            rows.push(SideRow::Label("agent.environments"));
            rows.extend(outside.into_iter().map(|(host,chat)| SideRow::Other { host, chat }));
        }
        *self.row_order.borrow_mut() = rows
            .iter()
            .filter_map(|row| match row {
                SideRow::Chat(index) => Some(summaries[*index].id.clone()),
                SideRow::Label(_) | SideRow::Other { .. } => None,
            })
            .collect();
        // Another search starts at its first result.
        if side.query != query {
            self.side_scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        self.side = SideList { summaries: summaries.clone(), query, workspace, untitled, rows: Rc::new(rows), others };
    }

    /// The IDE tab's list: search results, or the chats grouped as pinned, this project, other projects and none. Only
    /// the lines in view become elements, so the list costs the same with thirty chats as with thousands.
    fn render_side_list(&self, searching: bool, cx: &mut Context<Self>) -> AnyElement {
        let (rows, summaries, workspace) = (self.side.rows.clone(), self.side.summaries.clone(), self.side.workspace.clone());
        let others = self.side.others.clone();
        let muted_foreground = cx.theme().muted_foreground;
        let draw = cx.processor(move |this: &mut Self, range: Range<usize>, _: &mut Window, cx| {
            let mut lines: Vec<AnyElement> = Vec::with_capacity(range.len());
            for row in rows.get(range).unwrap_or(&[]) {
                let line = div().w_full().h(px(SIDE_ROW));
                lines.push(match *row {
                    SideRow::Label(title) => line.flex().items_end().px_2().pb_1().text_xs().text_color(muted_foreground).child(tr(cx, title)).into_any_element(),
                    SideRow::Chat(index) => match summaries.get(index) {
                        Some(summary) => line.child(this.render_row(summary, folder_of(summary, workspace.as_deref()), searching, cx)).into_any_element(),
                        None => line.into_any_element(),
                    },
                    SideRow::Other { host, chat } => {
                        let background = &others[host];
                        line.child(this.background_chat(background, &background.chats[chat], now_millis(), cx)).into_any_element()
                    }
                });
            }
            lines
        });
        uniform_list("history-side-rows", self.side.rows.len(), draw).track_scroll(&self.side_scroll).w_full().flex_1().into_any_element()
    }
}

/// The project dialog includes pinned chats, hides archived ones, and never includes rows from another project.
fn project_rows(summaries: &[SessionSummary], words: &[String], scope: &str, untitled: &str) -> Vec<SideRow> {
    let mut rows: Vec<_> = summaries.iter().enumerate()
        .filter(|(_, s)| !s.archived && s.workspace_id.as_deref() == Some(scope) && found(s, untitled, words))
        .collect();
    rows.sort_by(|(_, a), (_, b)| b.pinned.cmp(&a.pinned).then(b.updated_at.total_cmp(&a.updated_at)));
    rows.into_iter().map(|(index, _)| SideRow::Chat(index)).collect()
}

/// The IDE tab's lines: the chats a search found, or every chat not archived under the heading of its group (pinned,
/// this project, other projects, no project); newest first, and among those a search found the pinned ones first.
fn side_rows(summaries: &[SessionSummary], words: &[String], workspace_id: Option<&str>, untitled: &str) -> Vec<SideRow> {
    let searching = !words.is_empty();
    let mut listed: Vec<usize> = (0..summaries.len())
        .filter(|&index| if searching { found(&summaries[index], untitled, words) } else { !summaries[index].archived })
        .collect();
    listed.sort_by(|&a, &b| summaries[b].updated_at.total_cmp(&summaries[a].updated_at));
    if searching {
        listed.sort_by_key(|&index| std::cmp::Reverse(summaries[index].pinned));
        return listed.into_iter().map(SideRow::Chat).collect();
    }
    let mut rows = Vec::with_capacity(listed.len() + GROUPS.len());
    for (group, title) in GROUPS {
        let mut chats = listed.iter().copied().filter(|&index| group_of(&summaries[index], workspace_id) == group).peekable();
        if chats.peek().is_some() {
            rows.push(SideRow::Label(title));
            rows.extend(chats.map(SideRow::Chat));
        }
    }
    rows
}

/// Ask for a branch name and turn the chat's worktree into that branch.
pub fn create_branch(id: String, window: &mut Window, cx: &mut App) {
    let generation = Store::global(cx).read(cx).host_generation;
    prompt_text(
        tr(cx, "agent.branchName"),
        "rainy/".to_owned(),
        tr(cx, "agent.createBranch"),
        move |name, window, cx| {
            if Store::global(cx).read(cx).host_generation != generation { return; }
            let request = Store::global(cx).read(cx).call("sessions.branch", json!({ "sessionId": id, "name": name }));
            window
                .spawn(cx, async move |cx| {
                    let result = request.await;
                    let _ = cx.update(|window, cx| match result {
                        Ok(_) => window.push_notification(Notification::success(trf(cx, "agent.branchCreated", &[("name", &name)]).to_string()), cx),
                        Err(error) => window.push_notification(crate::ui::error_notification(cx, &error), cx),
                    });
                })
                .detach();
        },
        window,
        cx,
    );
}

/// Move the work of the chat's worktree into the project's checkout; the chat continues there.
pub fn hand_off(id: String, window: &mut Window, cx: &mut App) {
    let request = Store::global(cx).read(cx).call("sessions.handOff", json!({ "sessionId": id }));
    window
        .spawn(cx, async move |cx| {
            let result = request.await;
            let _ = cx.update(|window, cx| match result {
                Ok(answer) => {
                    let files = answer["files"].as_u64().unwrap_or(0);
                    let text = if files == 0 { tr(cx, "agent.handedOffNothing") } else { trf(cx, "agent.handedOff", &[("files", &files)]) };
                    window.push_notification(Notification::success(text.to_string()), cx);
                }
                Err(error) => window.push_notification(crate::ui::error_notification(cx, &error), cx),
            });
        })
        .detach();
}

/// Ask for a new title and rename the chat.
pub fn open_rename(id: String, title: SharedString, window: &mut Window, cx: &mut App) {
    let generation = Store::global(cx).read(cx).host_generation;
    prompt_text(tr(cx, "chat.rename"), title.to_string(), tr(cx, "chat.save"), move |title, window, cx| {
        if Store::global(cx).read(cx).host_generation != generation { return; }
        run("sessions.rename", json!({ "sessionId": id, "title": title }), window.window_handle(), cx);
    }, window, cx);
}

/// Confirm, then delete the chat.
pub fn confirm_delete(id: String, title: SharedString, window: &mut Window, cx: &mut App) {
    let generation = Store::global(cx).read(cx).host_generation;
    window.open_alert_dialog(cx, move |alert, _, cx| {
        let id = id.clone();
        alert
            .title(tr(cx, "chat.delete"))
            .description(trf(cx, "chat.deleteConfirm", &[("title", &title)]))
            .ok_text(tr(cx, "chat.delete"))
            .cancel_text(tr(cx, "chat.cancel"))
            .show_cancel(true)
            .on_ok(move |_, window, cx| {
                if Store::global(cx).read(cx).host_generation != generation { return true; }
                run("sessions.delete", json!({ "sessionId": id }), window.window_handle(), cx);
                true
            })
    });
}

#[cfg(test)]
mod tests {
    use ::core::prelude::v1::test;

    use super::*;

    fn chat(id: &str, workspace: Option<&str>, cwd: &str, updated: f64, pinned: bool) -> SessionSummary {
        serde_json::from_value(json!({
            "id": id, "workspaceId": workspace, "cwd": cwd, "title": id, "createdAt": 1, "updatedAt": updated,
            "archived": false, "pinned": pinned, "status": "idle"
        }))
        .unwrap()
    }

    fn project(id: &str, pinned: bool) -> IdeWorkspace {
        IdeWorkspace { workspace_id: id.into(), path: format!("C:\\p\\{id}"), title: id.to_uppercase(), roots: None, pinned, archived: false }
    }

    #[test]
    fn the_ide_list_has_a_heading_over_each_group_and_a_search_has_none() {
        use SideRow::{Chat, Label};
        let mut list = vec![
            chat("a", Some("w1"), "C:/p/one", 9., false),
            chat("b", Some("w2"), "/home/me/two", 8., false),
            chat("c", None, "C:/home", 7., false),
            chat("d", Some("w2"), "/home/me/two", 6., true),
            chat("e", Some("w1"), "C:/p/one", 5., false),
        ];
        list[4].archived = true;
        assert_eq!(
            side_rows(&list, &[], Some("w1"), "New chat"),
            [Label("chat.pinned"), Chat(3), Label("chat.currentProject"), Chat(0), Label("chat.otherProjects"), Chat(1), Label("chat.noProject"), Chat(2)]
        );
        // With no project open, every project's chat is another project's.
        assert_eq!(side_rows(&list, &[], None, "New chat")[2..], [Label("chat.otherProjects"), Chat(0), Chat(1), Label("chat.noProject"), Chat(2)]);
        // A search lists what it found, archived chats too, the pinned ones first, under no heading.
        assert_eq!(side_rows(&list, &["p/one".to_owned()], Some("w1"), "New chat"), [Chat(0), Chat(4)]);
        assert_eq!(side_rows(&list, &["two".to_owned()], Some("w1"), "New chat"), [Chat(3), Chat(1)]);
        assert!(side_rows(&list, &["nothing".to_owned()], None, "New chat").is_empty());
    }

    #[test]
    fn the_sidebar_lists_every_project_pinned_first_then_by_latest_chat() {
        let list = [
            chat("a", Some("w1"), "C:\\p\\one", 9., false),
            chat("b", Some("w2"), "/home/me/two", 8., false),
            chat("c", None, "C:\\home", 7., false),
            chat("d", Some("w3"), "C:\\p\\three", 6., true),
            chat("e", Some("w2"), "/home/me/two", 5., false),
            chat("f", Some("gone"), "/srv/old-project/", 4., false),
        ];
        let chats = newest_first(list.iter());
        // w4 has no chat yet; w3 is pinned and has only a pinned chat.
        let workspaces = [project("w4", false), project("w2", false), project("w3", true), project("w1", false)];
        let tree = sidebar_tree(&chats, &workspaces);
        let ids = |chats: &[&SessionSummary]| chats.iter().map(|chat| chat.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&tree.pinned), ["d"]);
        let order: Vec<&str> = tree.projects.iter().map(|project| project.workspace_id.as_str()).collect();
        assert_eq!(order, ["w3", "w1", "w2", "w4"]);
        assert_eq!(ids(&tree.recent), ["a", "b", "c", "e", "f"]);
        assert!(tree.pending.is_empty());
        assert_eq!(sidebar_tree(&chats, &workspaces).projects.iter().map(|p| p.workspace_id.clone()).collect::<Vec<_>>(), order);
    }

    #[test]
    fn approvals_move_out_of_pinned_and_recent_until_resolved() {
        let mut list = [chat("pin", Some("a"), "/a", 3., true), chat("other", None, "/home", 1., false)];
        list[0].awaiting_approval = Some(true);
        let tree = sidebar_tree(&newest_first(list.iter()), &[]);
        assert_eq!(tree.pending[0].id, "pin");
        assert!(tree.pinned.is_empty());
        assert_eq!(tree.recent.len(), 1);
        list[0].awaiting_approval = None;
        let tree = sidebar_tree(&newest_first(list.iter()), &[]);
        assert!(tree.pending.is_empty());
        assert_eq!(tree.pinned[0].id, "pin");
    }

    #[test]
    fn active_project_remains_in_the_short_list_and_all_projects_are_reachable() {
        let projects: Vec<_> = (0..PROJECT_LIMIT + 2).map(|i| project(&i.to_string(), i == 0)).collect();
        let selected = projects.last().unwrap().workspace_id.as_str();
        let short = short_projects(&projects, Some(selected), false);
        assert_eq!(short.len(), PROJECT_LIMIT);
        assert!(short[0].pinned);
        assert_eq!(short.last().unwrap().workspace_id, selected);
        assert_eq!(short_projects(&projects, Some(selected), true).len(), projects.len());
    }

    #[test]
    fn project_history_and_its_select_all_exclude_other_projects_and_archived_chats() {
        let mut list = [
            chat("one", Some("w1"), "/one", 4., false),
            chat("two", Some("w2"), "/two", 3., false),
            chat("archive", Some("w1"), "/one", 2., false),
            chat("pin", Some("w1"), "/one", 1., true),
        ];
        list[2].archived = true;
        assert_eq!(project_rows(&list, &[], "w1", ""), [SideRow::Chat(3), SideRow::Chat(0)]);
        assert_eq!(project_rows(&list, &["pin".to_owned()], "w1", ""), [SideRow::Chat(3)]);
        let mut p = project("w1", false);
        p.title = "实验 Alpha".to_owned();
        assert!(project_matches(&p, &["实验".into(), "alpha".into()]));
        assert!(found_in_project(&list[0], "", &["alpha".into(), "one".into()], Some(&p.title)));
    }

    #[test]
    fn shift_click_takes_every_chat_listed_between_the_anchor_and_it() {
        let order: Vec<String> = ["a", "b", "c", "d", "e"].into_iter().map(str::to_owned).collect();
        assert_eq!(shift_range(&order, Some("b"), "d"), ["b", "c", "d"]);
        assert_eq!(shift_range(&order, Some("d"), "a"), ["a", "b", "c", "d"]);
        assert_eq!(shift_range(&order, Some("c"), "c"), ["c"]);
        assert_eq!(shift_range(&order, None, "e"), ["e"]);
        assert_eq!(shift_range(&order, Some("gone"), "b"), ["b"]);
    }

    #[test]
    fn says_how_long_ago_in_a_few_characters() {
        let minute = 60_000.0;
        assert_eq!(ago_from(10.0 * minute, 10.0 * minute, true), "刚刚");
        assert_eq!(ago_from(15.0 * minute, 10.0 * minute, true), "5分钟");
        assert_eq!(ago_from(200.0 * minute, 20.0 * minute, false), "3h");
        assert_eq!(ago_from(3.0 * 1440.0 * minute, 0.0, true), "3天");
        assert_eq!(ago_from(15.0 * 1440.0 * minute, 0.0, false), "2w");
        assert_eq!(ago_from(70.0 * 1440.0 * minute, 0.0, true), "2个月");
        assert_eq!(ago_from(800.0 * 1440.0 * minute, 0.0, false), "2y");
        // A clock that went back reads as now.
        assert_eq!(ago_from(0.0, minute, false), "now");
    }

    #[test]
    fn a_reply_after_the_chat_was_seen_is_unread_once_it_stops() {
        let mut seen = chat("a", None, "C:\\", 5000., false);
        assert!(!seen.unread(), "a chat of 4.8 has no read mark and is never unread");
        seen.read_at = Some(1000.);
        assert!(seen.unread());
        seen.status = "running".into();
        assert!(!seen.unread());
        seen.status = "idle".into();
        seen.read_at = Some(4500.);
        assert!(!seen.unread(), "within a second of the mark");
    }

    #[test]
    fn finds_chats_by_title_and_folder() {
        let one = chat("修复登录", Some("w1"), "C:\\work\\Rainy", 1., false);
        let words = |query: &str| query.split_whitespace().map(str::to_lowercase).collect::<Vec<_>>();
        assert!(found(&one, "新对话", &words("登录")));
        assert!(found(&one, "新对话", &words("rainy 修复")));
        assert!(!found(&one, "新对话", &words("rainy 注册")));
    }

    #[test]
    fn collapsed_swarm_keeps_only_selected_workers_and_approvals_visible() {
        let mut worker = chat("w", None, "C:\\home", 1., false);
        let mut chosen = HashSet::new();
        assert!(!visible_when_folded(&worker, Some("lead"), &chosen));
        assert!(visible_when_folded(&worker, Some("w"), &chosen));
        worker.awaiting_approval = Some(true);
        assert!(visible_when_folded(&worker, Some("lead"), &chosen));
        worker.awaiting_approval = None;
        chosen.insert(worker.id.clone());
        assert!(visible_when_folded(&worker, None, &chosen));
    }

    #[test]
    fn swarm_workers_follow_their_coordinator() {
        let member = |id: &str, updated: f64, created: f64, lead: &str| {
            let mut summary = chat(id, None, "C:\\home", updated, false);
            summary.created_at = created;
            summary.swarm = Some(rainy_protocol::SwarmLink { coordinator: lead.into(), name: if id == lead { lead.into() } else { id.into() } });
            summary
        };
        // Newest first: worker w2 works, the coordinator waits, w1 is quiet; o's coordinator is not in the list.
        let list = [member("w2", 9., 3., "lead"), chat("x", None, "C:\\home", 8., false), member("lead", 7., 1., "lead"), member("w1", 6., 2., "lead"), member("o", 5., 4., "gone")];
        let chats: Vec<&SessionSummary> = list.iter().collect();
        let nested = nest_workers(&chats);
        let shape: Vec<(&str, Vec<&str>)> = nested.iter().map(|(chat, workers)| (chat.id.as_str(), workers.iter().map(|worker| worker.id.as_str()).collect())).collect();
        assert_eq!(shape, [("x", vec![]), ("lead", vec!["w1", "w2"]), ("o", vec![])]);
    }

    #[test]
    fn sidebar_cache_invalidates_on_summary_and_workspace_changes() {
        let mut summaries = Rc::new(vec![chat("a", Some("w"), "/a", 9., false)]);
        let mut cache = SidebarCache::default();
        let workspace = project("w", false);
        cache.update(&summaries, std::slice::from_ref(&workspace),vec![]);
        assert_eq!(cache.recent.rows, [(ChatIndex::Here(0), vec![])]);
        assert_eq!(Rc::strong_count(&summaries), 1);
        Rc::make_mut(&mut summaries)[0].archived = true;
        cache.update(&summaries, &[workspace],vec![]);
        assert_eq!(cache.archived, 1);
        assert!(cache.recent.rows.is_empty());
        cache.update(&summaries, &[],vec![]);
        assert!(cache.projects.is_empty());
    }

    #[test]
    fn workspace_signature_tracks_rename_pin_remove_and_selection() {
        let mut a = project("a", false);
        let b = project("b", false);
        let base = workspace_signature(Some(&a), &[a.clone(), b.clone()]);
        assert_eq!(base, workspace_signature(Some(&a), &[a.clone(), b.clone()]));
        // Renaming a project changes the signature.
        a.title = "Alpha Renamed".into();
        let renamed = workspace_signature(Some(&a), &[a.clone(), b.clone()]);
        assert_ne!(base, renamed);
        // Pinning a project changes the signature.
        let mut b_pinned = b.clone();
        b_pinned.pinned = true;
        assert_ne!(renamed, workspace_signature(Some(&a), &[a.clone(), b_pinned]));
        // Removing a non-active project changes the signature.
        assert_ne!(renamed, workspace_signature(Some(&a), std::slice::from_ref(&a)));
        // Changing the active project changes the signature.
        let both = [a, b];
        assert_ne!(renamed, workspace_signature(Some(&both[1]), &both));
    }
}
