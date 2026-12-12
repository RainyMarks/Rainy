//! The overview, the board and the member list of the swarm pane.

use gpui_kit::component::input::Input;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::crew::{BoardFilter, Crew, Mate, Note, State, matches};
use super::{SwarmView, Tab, avatar};
use crate::ui::optics::pet::{self, Look, Mood};
use crate::ui::{tr, trf};

/// Lines of a post shown before it is opened.
const POST_LINES: usize = 4;
/// Members shown on the overview before "see all".
const OVERVIEW_MATES: usize = 6;
/// Kittens drawn in the overview's row before "and N more".
const OVERVIEW_KITTENS: usize = 10;

/// Whether a post is long enough to be folded to [`POST_LINES`].
fn long(text: &str) -> bool {
    text.lines().nth(POST_LINES).is_some() || text.chars().nth(260).is_some()
}

/// Appending results preserves the reader's position. A new query has a new row mapping,
/// even when both queries have the same number of results.
fn sync_board_list(scroll: &ListState, filter: &mut BoardFilter, notes: &[Note], query: String) {
    let reset = filter.sync(notes, query);
    let count = filter.rows.len();
    let before = scroll.item_count();
    if reset || count < before {
        scroll.reset(count);
        scroll.set_follow_mode(FollowMode::Tail);
    } else if count > before {
        scroll.splice(before..before, count - before);
    }
}

/// `@a @b` of a post's addressees, each with one `@`, the coordinator by her name.
fn addressees(crew: &Crew, to: &[String]) -> String {
    to.iter().map(|to| sender(crew, to)).collect::<Vec<_>>().join(" ")
}

/// A post sender's name as the pane shows it: the coordinator's, else `@handle`.
fn sender(crew: &Crew, from: &str) -> String {
    match crew.mate_named(from) {
        Some(mate) if mate.lead => mate.name.clone(),
        _ => format!("@{}", from.trim_start_matches('@')),
    }
}

fn section_title(theme: &gpui_kit::component::Theme, label: SharedString, action: Option<AnyElement>) -> Div {
    h_flex()
        .px_3()
        .pt_3()
        .pb_1()
        .gap_2()
        .items_center()
        .child(div().flex_1().text_xs().font_medium().text_color(theme.muted_foreground).child(label))
        .children(action)
}

fn search_box(state: &Entity<gpui_kit::component::input::InputState>, cx: &App) -> Div {
    let muted = cx.theme().muted_foreground;
    div().flex_none().px_3().pt_2p5().pb_1p5().child(Input::new(state).small().cleanable(true).prefix(Icon::new(IconName::Search).small().text_color(muted)))
}

impl SwarmView {
    fn query(state: &Entity<gpui_kit::component::input::InputState>, cx: &App) -> String {
        state.read(cx).value().trim().to_lowercase()
    }

    /// A link that opens another page.
    fn page_link(&self, id: &'static str, label: SharedString, tab: Tab, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        div()
            .id(id)
            .text_xs()
            .text_color(theme.link)
            .cursor_pointer()
            .hover(|style| style.underline())
            .child(label)
            .on_click(cx.listener(move |this, _, _, cx| this.set_tab(tab, cx)))
            .into_any_element()
    }

    /// One post: who sent it to whom, when, and what it says, a long one folded until opened.
    fn render_note(&self, crew: &Crew, note: &Note, lines: Option<usize>, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let mate = crew.mate_named(&note.from);
        let state = mate.map(|mate| mate.state).unwrap_or(State::Idle);
        let key = note.key;
        let open = self.open_posts.contains(&key);
        let foldable = lines.is_none() && long(&note.text);
        let clamp = lines.or((foldable && !open).then_some(POST_LINES));
        let to = addressees(crew, &note.to);
        h_flex()
            .id(("swarm-note", key as usize))
            .px_3()
            .py_2()
            .gap_2p5()
            .items_start()
            .child(avatar(crew.look_of(&note.from), state, 28., cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .text_xs()
                            .child(div().flex_none().font_semibold().text_color(theme.foreground).child(sender(crew, &note.from)))
                            .when(!to.is_empty(), |this| this.child(div().min_w_0().flex_1().truncate().text_color(theme.muted_foreground).child(format!("→ {to}"))))
                            .when(to.is_empty(), |this| this.child(div().flex_1()))
                            .when(note.auto, |this| this.child(div().flex_none().px_1().rounded(theme.radius).bg(theme.muted).text_color(theme.muted_foreground).child(tr(cx, "agent.swarmAuto"))))
                            .child(div().flex_none().text_color(theme.muted_foreground.opacity(0.8)).child(if note.time.is_empty() { format!("#{key}") } else { format!("#{key} · {}", note.time) })),
                    )
                    .child(div().text_sm().whitespace_normal().text_color(theme.foreground.opacity(0.92)).when_some(clamp, |this, lines| this.line_clamp(lines).text_ellipsis()).child(note.text.clone()))
                    .when(foldable, |this| {
                        this.child(
                            div()
                                .id(("swarm-note-fold", key as usize))
                                .text_xs()
                                .text_color(theme.link)
                                .cursor_pointer()
                                .hover(|style| style.underline())
                                .child(tr(cx, if open { "agent.teamLess" } else { "agent.teamMore" }))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if !this.open_posts.remove(&key) {
                                        this.open_posts.insert(key);
                                    }
                                    if let Some(crew) = &this.crew
                                        && let Some(row) = this.board_filter.rows.iter().position(|&i| crew.notes.get(i).is_some_and(|note| note.key == key))
                                    {
                                        let top = this.scroll.logical_scroll_top();
                                        this.scroll.remeasure_items(row..row + 1);
                                        this.scroll.scroll_to(top);
                                    }
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .into_any_element()
    }

    /// The overview: her with her kittens, how the work goes, the latest posts and who does what.
    pub(super) fn render_overview(&self, crew: &Crew, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let lead_state = crew.mates.iter().find(|mate| mate.lead).map(|mate| mate.state).unwrap_or(State::Idle);
        let members: Vec<&Mate> = crew.members().collect();
        let (working, waiting, done) = crew.counts();
        let posts = crew.notes.len();
        let headline = if crew.live() && members.is_empty() && posts == 0 {
            "agent.swarmHeadStarting"
        } else if crew.live() {
            "agent.swarmHeadWorking"
        } else {
            "agent.swarmHeadStopped"
        };
        let counts: Vec<SharedString> = [("agent.swarmCountWorking", working), ("agent.swarmCountWaiting", waiting), ("agent.swarmCountDone", done), ("agent.swarmCountPosts", posts)]
            .into_iter()
            .filter(|(_, count)| *count > 0)
            .map(|(key, count)| trf(cx, key, &[("count", &count)]))
            .collect();
        let kittens = h_flex()
            .flex_wrap()
            .gap_1p5()
            .items_center()
            .children(members.iter().take(OVERVIEW_KITTENS).enumerate().map(|(index, mate)| {
                let key = mate.key.clone();
                let external = crew.external;
                div().id(("swarm-kitten", index)).cursor_pointer().child(avatar(mate.look, mate.state, 30., cx)).on_click(cx.listener(move |this, _, _, cx| this.open_mate(key.clone(), external, cx)))
            }))
            .when(members.len() > OVERVIEW_KITTENS, |this| {
                this.child(div().pl_1().text_xs().text_color(theme.muted_foreground).child(trf(cx, "agent.swarmMore", &[("count", &(members.len() - OVERVIEW_KITTENS))])))
            });
        let hero = v_flex()
            .mx_3()
            .mt_3()
            .p_3()
            .gap_3()
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.border)
            .bg(theme.secondary.opacity(0.4))
            .child(
                h_flex()
                    .gap_3()
                    .items_end()
                    .child(div().flex_none().child(pet::portrait(Look::Lead, lead_state.mood(), px(84.), true)))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .pb_1()
                            .gap_1()
                            .child(div().text_base().font_semibold().whitespace_normal().child(tr(cx, headline)))
                            .when(!counts.is_empty(), |this| this.child(div().text_xs().whitespace_normal().text_color(theme.muted_foreground).child(counts.join(" · "))))
                            .children(crew.goal.clone().map(|goal| div().text_xs().whitespace_normal().line_clamp(3).text_ellipsis().text_color(theme.muted_foreground).child(goal))),
                    ),
            )
            .when(!members.is_empty(), |this| this.child(kittens));
        let latest: AnyElement = if crew.notes.is_empty() {
            // Nothing posted yet: how a swarm works, in three lines.
            let row = |look: Look, state: State, title: &str, text: &str| {
                h_flex()
                    .px_3()
                    .py_1p5()
                    .gap_2p5()
                    .items_center()
                    .child(avatar(look, state, 30., cx))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().font_medium().child(tr(cx, title)))
                            .child(div().text_xs().whitespace_normal().text_color(theme.muted_foreground).child(tr(cx, text))),
                    )
            };
            v_flex()
                .child(section_title(&theme, tr(cx, "agent.swarmWaitingFirst"), None))
                .child(row(Look::Lead, State::Idle, "agent.swarmExplainGoal", "agent.swarmExplainGoalText"))
                .child(row(Look::Member(0), State::Working, "agent.swarmExplainWorkers", "agent.swarmExplainWorkersText"))
                .child(row(Look::Member(2), State::Idle, "agent.swarmExplainBoard", "agent.swarmExplainBoardText"))
                .into_any_element()
        } else {
            let see = self.page_link("swarm-see-board", tr(cx, "agent.swarmSeeAll"), Tab::Board, cx);
            let skip = crew.notes.len().saturating_sub(3);
            let notes: Vec<AnyElement> = crew.notes[skip..].iter().rev().map(|note| self.render_note(crew, note, Some(2), cx)).collect();
            v_flex().child(section_title(&theme, tr(cx, "agent.swarmLatest"), Some(see))).children(notes).into_any_element()
        };
        let team: Option<AnyElement> = (!members.is_empty()).then(|| {
            let see = self.page_link("swarm-see-members", tr(cx, "agent.swarmSeeAll"), Tab::Members, cx);
            let mut sorted = members.clone();
            sorted.sort_by_key(|mate| mate.state.section());
            let rows: Vec<AnyElement> = sorted.iter().take(OVERVIEW_MATES).enumerate().map(|(index, mate)| self.render_mate_row(crew, mate, ("swarm-overview-mate", index), true, cx)).collect();
            v_flex().pb_3().child(section_title(&theme, tr(cx, "agent.swarmTeam"), Some(see))).children(rows).into_any_element()
        });
        v_flex().id("swarm-overview").size_full().overflow_y_scroll().child(hero).child(latest).children(team).into_any_element()
    }

    /// The board: every post, newest at the bottom, with a search.
    pub(super) fn render_board(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let Some(crew) = self.crew.as_ref() else { return div().into_any_element() };
        if crew.notes.is_empty() {
            return v_flex()
                .size_full()
                .p_6()
                .gap_3()
                .items_center()
                .justify_center()
                .child(pet::portrait(Look::Lead, Mood::Waiting, px(64.), true))
                .child(div().text_sm().text_color(muted).child(tr(cx, "agent.swarmWaitingFirst")))
                .into_any_element();
        }
        let query = Self::query(&self.board_search, cx);
        sync_board_list(&self.scroll, &mut self.board_filter, &crew.notes, query);
        let body = if self.board_filter.rows.is_empty() {
            div().p_4().text_sm().text_color(muted).child(tr(cx, "agent.swarmNoMatch")).into_any_element()
        } else {
            let draw = cx.processor(|this, index: usize, _, cx| {
                let Some(crew) = &this.crew else { return div().into_any_element() };
                let Some(note) = this.board_filter.rows.get(index).and_then(|&i| crew.notes.get(i)) else { return div().into_any_element() };
                this.render_note(crew, note, None, cx)
            });
            div()
                .id("swarm-board")
                .relative()
                .size_full()
                .overflow_hidden()
                .child(list(self.scroll.clone(), draw).size_full().pb_2())
                .vertical_scrollbar(&self.scroll)
                .into_any_element()
        };
        v_flex().size_full().child(search_box(&self.board_search, cx)).child(div().flex_1().min_h_0().child(body)).into_any_element()
    }

    /// A member on one row: its portrait, name, kind and what it does, its state; `brief` leaves out the model
    /// and the steps. A Rainy member opens its chat, an external one its latest steps.
    fn render_mate_row(&self, crew: &Crew, mate: &Mate, id: (&'static str, usize), brief: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let key = mate.key.clone();
        let external = crew.external;
        let open = external && self.open_member.as_deref() == Some(mate.key.as_str());
        let detail = if brief { mate.now.clone().or_else(|| mate.task.clone()) } else { mate.now.clone() };
        let task = (!brief).then(|| mate.task.clone()).flatten().filter(|task| Some(task) != mate.now.as_ref());
        let indent = if brief { 0. } else { mate.depth.saturating_sub(1).min(4) as f32 * 14. };
        let row = h_flex()
            .id(id)
            .pl(px(12. + indent))
            .pr_3()
            .py_1p5()
            .gap_2p5()
            .items_center()
            .cursor_pointer()
            .hover(|style| style.bg(theme.list_hover))
            .when(open, |this| this.bg(theme.list_hover))
            .child(avatar(mate.look, mate.state, if brief { 28. } else { 34. }, cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(div().flex_none().max_w(px(220.)).truncate().text_sm().font_medium().child(mate.name.clone()))
                            .children(mate.kind.map(|kind| div().flex_none().px_1().rounded(theme.radius).bg(theme.muted).text_xs().text_color(theme.muted_foreground).child(tr(cx, kind))))
                            .when(mate.worktree, |this| this.child(Icon::new(gpui_kit::assets::IconName::GitBranch).xsmall().text_color(theme.muted_foreground)))
                            .when(!brief, |this| this.children(mate.model.clone().map(|model| div().min_w_0().truncate().text_xs().text_color(theme.muted_foreground).child(model)))),
                    )
                    .children(detail.map(|detail| div().truncate().text_xs().text_color(theme.muted_foreground).child(detail)))
                    .children(task.map(|task| div().text_xs().whitespace_normal().line_clamp(2).text_ellipsis().text_color(theme.muted_foreground.opacity(0.8)).child(trf(cx, "agent.teamTask", &[("task", &task)])))),
            )
            .child(
                v_flex()
                    .flex_none()
                    .items_end()
                    .child(div().text_xs().text_color(mate.state.color(&theme)).child(tr(cx, mate.state.label(external))))
                    .when(!brief, |this| this.children(mate.steps.map(|(done, total)| div().text_xs().text_color(theme.muted_foreground).child(trf(cx, "agent.teamSteps", &[("done", &done), ("total", &total)]))))),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.open_mate(key.clone(), external, cx)));
        if open { v_flex().child(row).child(self.render_steps(cx)).into_any_element() } else { row.into_any_element() }
    }

    /// The members: the coordinator, then everyone by what they do now, with a search.
    pub(super) fn render_members(&self, crew: &Crew, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let query = Self::query(&self.member_search, cx);
        let found = |mate: &Mate| matches(&mate.name, &query) || mate.now.as_deref().is_some_and(|now| matches(now, &query)) || mate.task.as_deref().is_some_and(|task| matches(task, &query));
        let mut list = v_flex().id("swarm-member-list").size_full().overflow_y_scroll().pb_3();
        let mut any = false;
        if let Some((index, lead)) = crew.mates.iter().enumerate().find(|(_, mate)| mate.lead)
            && found(lead)
        {
            any = true;
            list = list.child(div().pt_1().child(self.render_mate_row(crew, lead, ("swarm-mate", index), false, cx)));
        }
        let sections = ["agent.swarmSectionActive", "agent.swarmSectionWaiting", "agent.swarmSectionDone", "agent.swarmSectionStopped"];
        for (section, title) in sections.into_iter().enumerate() {
            let rows: Vec<AnyElement> = crew
                .mates
                .iter()
                .enumerate()
                .filter(|(_, mate)| !mate.lead && mate.state.section() == section && found(mate))
                .map(|(index, mate)| self.render_mate_row(crew, mate, ("swarm-mate", index), false, cx))
                .collect();
            if rows.is_empty() {
                continue;
            }
            any = true;
            let count = rows.len();
            list = list.child(section_title(&theme, format!("{} · {count}", tr(cx, title)).into(), None)).children(rows);
        }
        if !any {
            list = list.child(div().p_4().text_sm().text_color(theme.muted_foreground).child(tr(cx, "agent.swarmNoMatch")));
        }
        if crew.external {
            list = list.child(div().px_3().pt_3().text_xs().whitespace_normal().text_color(theme.muted_foreground.opacity(0.8)).child(tr(cx, "agent.teamReadOnly")));
        }
        v_flex().size_full().child(search_box(&self.member_search, cx)).child(div().flex_1().min_h_0().child(list)).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn board_list_preserves_reader_on_append_and_replaces_equal_length_searches() {
        let scroll = ListState::new(0, ListAlignment::Top, px(160.));
        scroll.set_follow_mode(FollowMode::Tail);
        let mut filter = BoardFilter::default();
        let notes: Vec<_> = (0..500).map(|i| Note {
            key: i, from: "lead".into(), to: Vec::new(), text: format!("row-{i}").into(), time: String::new(), auto: false,
        }).collect();
        sync_board_list(&scroll, &mut filter, &notes[..300], String::new());
        assert!(scroll.is_following_tail());
        assert_eq!(scroll.item_count(), 300);
        let top = ListOffset { item_ix: 37, offset_in_item: px(12.) };
        scroll.scroll_to(top);
        sync_board_list(&scroll, &mut filter, &notes, String::new());
        let current = scroll.logical_scroll_top();
        assert_eq!((current.item_ix, current.offset_in_item), (top.item_ix, top.offset_in_item));
        assert!(!scroll.is_following_tail());
        let removed = filter.remove_prefix(20);
        scroll.splice(0..removed, 0);
        let current = scroll.logical_scroll_top();
        assert_eq!((current.item_ix, current.offset_in_item), (17, px(12.)));
        sync_board_list(&scroll, &mut filter, &notes[20..], "row-101".into());
        assert_eq!(filter.rows, [81]);
        scroll.scroll_to(ListOffset { item_ix: 0, offset_in_item: px(0.) });
        sync_board_list(&scroll, &mut filter, &notes[20..], "row-404".into());
        assert_eq!(filter.rows, [384]);
        assert!(scroll.is_following_tail());
        sync_board_list(&scroll, &mut filter, &notes, "no matches".into());
        assert_eq!(scroll.item_count(), 0);
    }
}
