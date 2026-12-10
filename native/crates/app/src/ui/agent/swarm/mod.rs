//! The swarm pane: the swarm of the selected chat, coordinator or worker, on four pages. The overview shows the pet
//! (the coordinator) and her kittens (the members) with what they do; the board the posts they exchange, newest at
//! the bottom; the members each with its state, a member opening its chat; the graph the parts of the work as a hive
//! around her.
//!
//! For an external agent's chat it shows the team that agent runs instead (an Antigravity swarm or teamwork, Codex
//! sub-agents; `external.team`): the same pages, a member opening its latest steps (`external.teamMember`). That team
//! is the external agent's own, so the pane only shows it.

mod crew;
mod hive;
mod pages;

use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rainy_protocol::{SessionSummary, TeamActivity};
use serde_json::{Value, json};

use self::crew::{Crew, Post};
use crate::store::{Store, StoreEvent};
use crate::ui::optics::pet::{self, Look, Mood};
use crate::ui::tr;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tab {
    Overview,
    Board,
    Members,
    Graph,
}

pub struct SwarmView {
    store: Entity<Store>,
    /// The coordinator whose board is shown.
    coordinator: Option<String>,
    posts: Vec<Post>,
    /// The external agent's chat whose team is shown instead.
    team: Option<String>,
    /// The team member whose latest steps are open, and those steps once read.
    open_member: Option<String>,
    steps: Option<Vec<TeamActivity>>,
    /// Monotonic guard so out-of-order `external.teamMember` responses cannot bleed across chats/members.
    steps_seq: u64,
    /// Last signature of the open member's activity so 1.5s team polls do not refetch unchanged steps.
    steps_signature: Option<(String, Option<String>, Option<String>, usize)>,
    /// Long posts the user opened.
    open_posts: HashSet<u64>,
    /// Frames left that scroll the board to its newest post: a pane that just opened lays out more than once.
    settle: u8,
    tab: Tab,
    scroll: ScrollHandle,
    board_search: Entity<InputState>,
    member_search: Entity<InputState>,
    /// The graph page's size at its last layout, which places its cells.
    hive_size: Rc<Cell<(f32, f32)>>,
    _subscriptions: Vec<Subscription>,
}

/// The coordinator of the chat's swarm.
pub fn coordinator_of(summary: &SessionSummary) -> Option<String> {
    summary.swarm.as_ref().map(|link| link.coordinator.clone())
}

impl SwarmView {
    pub fn new(store: Entity<Store>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let board_search = cx.new(|cx| InputState::new(window, cx).placeholder(tr(cx, "agent.swarmSearchBoard")).clean_on_escape());
        let member_search = cx.new(|cx| InputState::new(window, cx).placeholder(tr(cx, "agent.swarmSearchMembers")).clean_on_escape());
        let subscriptions = vec![
            cx.subscribe(&store, |this, _, event: &StoreEvent, cx| match event {
                StoreEvent::SelectionChanged | StoreEvent::SummariesChanged => this.follow(cx),
                StoreEvent::HostReconnected(_) => this.reload(cx),
                StoreEvent::TeamChanged(id) => {
                    if this.team.as_deref() == Some(id.as_str()) {
                        this.team_changed(cx);
                    } else {
                        this.follow(cx);
                    }
                }
                StoreEvent::Host { name, data } if name == "swarm.post" => this.received(data, cx),
                _ => {}
            }),
            cx.subscribe(&board_search, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.subscribe(&member_search, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];
        let mut view = Self {
            store,
            coordinator: None,
            posts: Vec::new(),
            team: None,
            open_member: None,
            steps: None,
            steps_seq: 0,
            steps_signature: None,
            open_posts: HashSet::new(),
            settle: 0,
            tab: Tab::Overview,
            scroll: ScrollHandle::new(),
            board_search,
            member_search,
            hive_size: Rc::new(Cell::new((0.0, 0.0))),
            _subscriptions: subscriptions,
        };
        view.follow(cx);
        view
    }

    fn selected_coordinator(&self, cx: &App) -> Option<String> {
        let store = self.store.read(cx);
        let id = store.selected.as_ref()?;
        store.summaries.iter().find(|summary| summary.id == *id).and_then(coordinator_of)
    }

    /// The selected chat when an external agent runs a team for it.
    fn selected_team(&self, cx: &App) -> Option<String> {
        let store = self.store.read(cx);
        let id = store.selected.as_ref()?;
        (store.has_team(id) && store.summaries.iter().any(|summary| summary.id == *id && summary.swarm.is_none())).then(|| id.clone())
    }

    /// Show the swarm of the selected chat, reading its board when it changed.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let team = self.selected_team(cx);
        if team != self.team {
            self.team = team.clone();
            self.open_member = None;
            self.steps = None;
            self.steps_seq = self.steps_seq.wrapping_add(1);
            self.steps_signature = None;
            self.open_posts.clear();
            // Another team opens on its overview.
            self.tab = Tab::Overview;
            self.scroll.scroll_to_bottom();
            self.settle = 3;
        }
        if team.is_some() {
            self.coordinator = None;
            self.posts.clear();
            cx.notify();
            return;
        }
        let coordinator = self.selected_coordinator(cx);
        if coordinator == self.coordinator {
            cx.notify();
            return;
        }
        if coordinator.is_some() {
            self.tab = Tab::Overview;
            self.open_posts.clear();
        }
        self.coordinator = coordinator.clone();
        self.posts.clear();
        cx.notify();
        if let Some(coordinator) = coordinator {
            self.load_board(coordinator, cx);
        }
    }

    /// Re-sync after a Host reconnect so posts sent while disconnected are backfilled even if the selected coordinator did not change.
    fn reload(&mut self, cx: &mut Context<Self>) {
        if let Some(member) = self.open_member.clone()
            && self.team.is_some()
        {
            self.steps_signature = None;
            self.read_steps(member, cx);
            cx.notify();
            return;
        }
        let coordinator = self.selected_coordinator(cx);
        self.coordinator = coordinator.clone();
        if let Some(coordinator) = coordinator {
            self.load_board(coordinator, cx);
        } else {
            self.posts.clear();
            cx.notify();
        }
    }

    fn load_board(&mut self, coordinator: String, cx: &mut Context<Self>) {
        let call = self.store.read(cx).call("swarm.get", json!({ "sessionId": coordinator }));
        cx.spawn(async move |this, cx| {
            let Ok(value) = call.await else { return };
            let posts: Vec<Post> = serde_json::from_value(value["posts"].clone()).unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                if this.coordinator.as_deref() == Some(coordinator.as_str()) {
                    let follow = this.posts.is_empty() || this.board_at_bottom();
                    this.posts = posts;
                    if follow {
                        this.scroll.scroll_to_bottom();
                        this.settle = 2;
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn received(&mut self, data: &Value, cx: &mut Context<Self>) {
        if data["coordinatorId"].as_str() != self.coordinator.as_deref() {
            return;
        }
        let Ok(post) = serde_json::from_value::<Post>(data["post"].clone()) else { return };
        if self.posts.iter().any(|known| known.id == post.id) {
            return;
        }
        let follow = self.tab == Tab::Board && self.board_at_bottom();
        self.posts.push(post);
        if follow {
            self.scroll.scroll_to_bottom();
            self.settle = 2;
        }
        cx.notify();
    }

    /// The shown team changed: new posts scroll into view unless the user scrolled up to read, an open member's
    /// steps are read again when its activity signature changed.
    fn team_changed(&mut self, cx: &mut Context<Self>) {
        if self.tab == Tab::Board && self.board_at_bottom() {
            self.scroll.scroll_to_bottom();
            self.settle = 2;
        }
        if self.tab == Tab::Members
            && let Some(member) = self.open_member.clone()
            && let Some(session) = self.team.as_deref()
        {
            let sig = self
                .store
                .read(cx)
                .teams
                .get(session)
                .and_then(|team| team.members.iter().find(|m| m.id == member))
                .map(|m| (m.status.clone(), m.focus.clone(), m.activity.clone(), m.steps.len()));
            if sig != self.steps_signature {
                self.steps_signature = sig;
                self.read_steps(member, cx);
            }
        }
        cx.notify();
    }

    /// Whether the board shows its newest post.
    fn board_at_bottom(&self) -> bool {
        let max = self.scroll.max_offset().y;
        max <= px(1.) || self.scroll.offset().y <= -max + px(32.)
    }

    fn read_steps(&mut self, member: String, cx: &mut Context<Self>) {
        let Some(session) = self.team.clone() else { return };
        self.steps_seq = self.steps_seq.wrapping_add(1);
        let seq = self.steps_seq;
        let call = self.store.read(cx).call("external.teamMember", json!({ "sessionId": session, "memberId": member }));
        cx.spawn(async move |this, cx| {
            let steps: Vec<TeamActivity> = call.await.ok().and_then(|value| serde_json::from_value(value).ok()).unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                if this.steps_seq == seq && this.team.as_deref() == Some(session.as_str()) && this.open_member.as_deref() == Some(member.as_str()) {
                    this.steps = Some(steps);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn toggle_member(&mut self, member: String, cx: &mut Context<Self>) {
        if self.open_member.as_deref() == Some(member.as_str()) {
            self.open_member = None;
            self.steps = None;
            self.steps_seq = self.steps_seq.wrapping_add(1);
            self.steps_signature = None;
        } else {
            self.open_member = Some(member.clone());
            self.steps = None;
            self.steps_signature = self.team.as_deref().and_then(|session| {
                self.store
                    .read(cx)
                    .teams
                    .get(session)
                    .and_then(|team| team.members.iter().find(|m| m.id == member))
                    .map(|m| (m.status.clone(), m.focus.clone(), m.activity.clone(), m.steps.len()))
            });
            self.read_steps(member, cx);
        }
        cx.notify();
    }

    /// A member was clicked: Rainy's opens its chat, an external one its latest steps.
    fn open_mate(&mut self, key: String, external: bool, cx: &mut Context<Self>) {
        if external {
            self.tab = Tab::Members;
            self.toggle_member(key, cx);
        } else {
            self.store.update(cx, |store, cx| store.select(Some(key), cx));
        }
    }

    fn set_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.tab = tab;
        if tab == Tab::Board {
            self.scroll.scroll_to_bottom();
            self.settle = 2;
        }
        cx.notify();
    }

    /// The swarm shown now, as the pages draw it.
    fn crew(&self, cx: &App) -> Option<Crew> {
        let store = self.store.read(cx);
        if let Some(session) = &self.team {
            let team = store.teams.get(session)?;
            let running = store.summaries.iter().any(|summary| summary.id == *session && (summary.status == "running" || summary.status == "compacting"));
            let fallback = tr(cx, if team.source == "codex" { "agent.teamTitleCodex" } else { "agent.teamTitleAntigravity" });
            return Some(crew::of_team(team, running, &tr(cx, "agent.teamLead"), &fallback, &tr(cx, "agent.swarmOthers")));
        }
        let coordinator = self.coordinator.as_ref()?;
        Some(crew::of_swarm(coordinator, &store.summaries, &self.posts, &tr(cx, "agent.swarmCoordinator"), &tr(cx, "chat.newChat")))
    }

    fn render_steps(&self, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let Some(steps) = &self.steps else {
            return div().pl(px(52.)).pr_3().py_1().text_xs().text_color(theme.muted_foreground).child(tr(cx, "agent.teamLoading")).into_any_element();
        };
        if steps.is_empty() {
            return div().pl(px(52.)).pr_3().py_1().text_xs().text_color(theme.muted_foreground).child(tr(cx, "agent.teamNoActivity")).into_any_element();
        }
        let skip = steps.len().saturating_sub(40);
        let rows: Vec<AnyElement> = steps[skip..]
            .iter()
            .map(|step| {
                let color = match step.kind.as_str() {
                    "reply" => theme.foreground,
                    "message" => theme.link,
                    "error" => theme.danger,
                    _ => theme.muted_foreground,
                };
                let time = chrono::DateTime::from_timestamp_millis(step.ts as i64).map(|time| time.with_timezone(&chrono::Local).format("%H:%M").to_string()).unwrap_or_default();
                let detail = step.detail.as_deref().filter(|detail| *detail != step.title).map(|detail| detail.chars().take(400).collect::<String>());
                v_flex()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_start()
                            .text_xs()
                            .child(div().flex_none().w(px(34.)).text_color(theme.muted_foreground).child(time))
                            .child(div().flex_1().min_w_0().whitespace_normal().text_color(color).child(step.title.clone())),
                    )
                    .children(detail.map(|detail| div().pl(px(40.)).text_xs().whitespace_normal().text_color(theme.muted_foreground.opacity(0.8)).child(detail)))
                    .into_any_element()
            })
            .collect();
        v_flex().ml(px(30.)).pl_4().pr_3().py_1().gap_1().border_l_2().border_color(theme.border).children(rows).into_any_element()
    }

    /// The title, whether it runs, Stop, and the page tabs.
    fn render_header(&self, crew: &Crew, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let live = crew.live();
        let status = h_flex()
            .flex_none()
            .gap_1p5()
            .items_center()
            .text_xs()
            .text_color(if live { theme.success } else { theme.muted_foreground })
            .child(div().size(px(7.)).rounded_full().bg(if live { theme.success } else { theme.muted_foreground.opacity(0.5) }))
            .child(tr(cx, if live { "agent.swarmLive" } else { "agent.swarmStopped" }));
        let stop = crew.stop.clone().filter(|_| live).map(|coordinator| {
            Button::new("swarm-stop").ghost().xsmall().icon(gpui_kit::assets::IconName::CircleStop).label(tr(cx, "agent.swarmStop")).on_click(cx.listener(move |this, _, _, cx| {
                let call = this.store.read(cx).call("swarm.stop", json!({ "sessionId": coordinator }));
                cx.background_spawn(async move { drop(call.await) }).detach();
            }))
        });
        let members = crew.members().count();
        let tab = |id: &'static str, value: Tab, label: SharedString, count: Option<usize>, cx: &mut Context<Self>| {
            let selected = self.tab == value;
            h_flex()
                .id(id)
                .flex_none()
                .gap_1()
                .items_center()
                .pt_1()
                .pb_1p5()
                .border_b_2()
                .border_color(if selected { theme.foreground } else { gpui_kit::transparent_black() })
                .text_sm()
                .text_color(if selected { theme.foreground } else { theme.muted_foreground })
                .when(selected, |this| this.font_medium())
                .cursor_pointer()
                .hover(|style| style.text_color(theme.foreground))
                .child(label)
                .children(count.map(|count| div().text_xs().text_color(theme.muted_foreground).child(count.to_string())))
                .on_click(cx.listener(move |this, _, _, cx| this.set_tab(value, cx)))
        };
        let tabs = h_flex()
            .px_3()
            .gap_4()
            .overflow_x_hidden()
            .child(tab("swarm-tab-overview", Tab::Overview, tr(cx, "agent.swarmOverview"), None, cx))
            .child(tab("swarm-tab-board", Tab::Board, tr(cx, "agent.swarmBoard"), Some(crew.notes.len() + crew.older), cx))
            .child(tab("swarm-tab-members", Tab::Members, tr(cx, "agent.swarmMembersLabel"), Some(members), cx))
            .child(tab("swarm-tab-graph", Tab::Graph, tr(cx, "agent.swarmGraph"), None, cx));
        v_flex()
            .flex_none()
            .border_b_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .px_3()
                    .pt_2p5()
                    .pb_1()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().min_w_0().truncate().text_sm().font_semibold().child(crew.title.clone()))
                    .child(status)
                    .children(stop),
            )
            .child(tabs)
            .into_any_element()
    }
}

/// A portrait on its tile, `size` square, with a dot for a member at work, waiting for approval or in trouble.
fn avatar(look: Look, state: crew::State, size: f32, cx: &App) -> Div {
    let theme = cx.theme();
    let tint = pet::look_tint(look);
    let tile = if look == Look::Lead { theme.muted } else { tint.opacity(if theme.mode.is_dark() { 0.22 } else { 0.28 }) };
    let dot = state.dot(theme).map(|color| {
        let dot = (size * 0.26).clamp(7., 11.);
        div().absolute().right(px(-1.)).bottom(px(-1.)).size(px(dot)).rounded_full().bg(color).border_2().border_color(theme.background)
    });
    div()
        .relative()
        .flex_none()
        .size(px(size))
        .child(
            div()
                .size_full()
                .rounded(px((size * 0.26).round()))
                .bg(tile)
                .flex()
                .items_end()
                .justify_center()
                .overflow_hidden()
                .child(pet::portrait(look, state.mood(), px(size * 0.84), false)),
        )
        .children(dot)
}

/// What the pane shows when the selected chat runs no swarm.
fn render_none(cx: &App) -> AnyElement {
    let theme = cx.theme();
    v_flex()
        .size_full()
        .p_6()
        .gap_3()
        .items_center()
        .justify_center()
        .child(pet::portrait(Look::Lead, Mood::Idle, px(88.), true))
        .child(div().max_w(px(320.)).text_sm().text_center().whitespace_normal().text_color(theme.muted_foreground).child(tr(cx, "agent.swarmNone")))
        .into_any_element()
}

impl Render for SwarmView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(crew) = self.crew(cx) else {
            return render_none(cx);
        };
        let header = self.render_header(&crew, cx);
        let body = match self.tab {
            Tab::Overview => self.render_overview(&crew, cx),
            Tab::Board => self.render_board(&crew, window, cx),
            Tab::Members => self.render_members(&crew, cx),
            Tab::Graph => self.render_hive(&crew, cx),
        };
        v_flex().size_full().child(header).child(div().flex_1().min_h_0().child(body)).into_any_element()
    }
}
