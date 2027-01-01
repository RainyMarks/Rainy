//! Background rows are navigation-only. They never enter the foreground Host's selection
//! or action menus; project and session IDs are local to a target.

use super::*;
use crate::store::pool::Destination;
use rainy_carrier::ExecutionTarget;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Section {
    Approvals,
    Running,
    Pins,
    Recent,
}

pub(super) fn group_for(chat: &SessionSummary, online: bool) -> Section {
    if online && chat.awaiting_approval == Some(true) {
        Section::Approvals
    } else if online && matches!(chat.status.as_str(), "running" | "compacting") {
        Section::Running
    } else if chat.pinned {
        Section::Pins
    } else {
        Section::Recent
    }
}

pub(super) fn same_targets(a: &[Rc<TargetOverview>], b: &[Rc<TargetOverview>]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| Rc::ptr_eq(a, b))
}

impl SidebarCache {
    pub(super) fn merge_background(&mut self, local: &[SessionSummary]) {
        if self.others.is_empty() {
            return;
        }
        for (host, other) in self.others.iter().enumerate() {
            for (chat, summary) in other.chats.iter().enumerate().filter(|(_, s)| !s.archived) {
                let section = group_for(summary, other.online);
                if summary.swarm.as_ref().is_some_and(|link| link.coordinator != summary.id) && matches!(section, Section::Recent) {
                    continue;
                }
                let group = match section {
                    Section::Approvals => &mut self.pending,
                    Section::Running => &mut self.running,
                    Section::Pins => &mut self.pinned,
                    Section::Recent => &mut self.recent,
                };
                group.rows.push((ChatIndex::Other(host, chat), Vec::new()));
                group.total += 1;
            }
        }
        let updated = |entry: ChatIndex| match entry {
            ChatIndex::Here(i) => local[i].updated_at,
            ChatIndex::Other(h, i) => self.others[h].chats[i].updated_at,
        };
        for group in [&mut self.pending, &mut self.running, &mut self.pinned, &mut self.recent] {
            group.rows.sort_by(|(a, _), (b, _)| updated(*b).total_cmp(&updated(*a)));
        }
    }
}

fn name(target: &ExecutionTarget, cx: &App) -> SharedString {
    match target {
        ExecutionTarget::Windows { .. } => tr(cx, "agent.thisPC"),
        _ => target.label().to_owned().into(),
    }
}

/// A host name can be combined with a project path or a title, even if the host is offline.
fn remaining(words: &[String], label: &str, alias: &str) -> Vec<String> {
    let label = label.to_lowercase();
    let alias = alias.to_lowercase();
    words.iter().filter(|word| !label.contains(word.as_str()) && !alias.contains(word.as_str())).cloned().collect()
}

pub(super) fn active_words(store: &Store, words: &[String], cx: &App) -> Vec<String> {
    store.target.as_ref().map(|t| remaining(words, t.label(), &name(t, cx))).unwrap_or_else(|| words.to_vec())
}

pub(super) fn other_results(others: &[Rc<TargetOverview>], words: &[String], untitled: &str, cx: &App) -> Vec<(usize, usize)> {
    let mut rows = Vec::new();
    for (index, host) in others.iter().enumerate() {
        let terms = remaining(words, host.target.label(), &name(&host.target, cx));
        let titles: HashMap<_, _> = host.projects.iter().map(|p| (p.workspace_id.as_str(), p.title.as_str())).collect();
        rows.extend(host.chats.iter().enumerate().filter_map(|(i, c)| {
            let title = c.workspace_id.as_deref().and_then(|id| titles.get(id).copied());
            (!c.archived && found_in_project(c, untitled, &terms, title)).then_some((index, i))
        }));
    }
    rows.sort_by(|&(a, i), &(b, j)| others[b].chats[j].updated_at.total_cmp(&others[a].chats[i].updated_at));
    rows
}

pub(super) fn place_label(text: SharedString, color: Hsla) -> Div {
    div().max_w(px(78.)).flex_none().text_xs().truncate().text_color(color).child(text)
}

fn identity(host: &TargetOverview, id: &str) -> String {
    let machine = host.target.id();
    format!("{}:{machine}:{id}", machine.len())
}

impl HistoryPanel {
    pub(super) fn active_location(&self, chat: &SessionSummary, titles: &HashMap<&str, &str>, cx: &App) -> SharedString {
        let folder = chat_location(chat, titles, cx);
        if !self.groups.others.is_empty()
            && let Some(here) = &self.store.read(cx).target
        {
            return format!("{} · {folder}", name(here, cx)).into();
        }
        folder
    }

    pub(super) fn background_projects(&self, rows: &mut Vec<AnyElement>, words: &[String], cx: &App) {
        let theme = cx.theme();
        let (hover, muted, radius) = (theme.list_hover, theme.muted_foreground, theme.radius);
        for host in &self.groups.others {
            let label = name(&host.target, cx);
            let terms = remaining(words, host.target.label(), &label);
            let limit = if !words.is_empty() {
                SEARCH_LIMIT
            } else if self.all_projects {
                usize::MAX
            } else {
                1
            };
            for project in host.projects.iter().filter(|p| !p.archived && project_matches(p, &terms)).take(limit) {
                if rows.is_empty() {
                    rows.push(self.render_label(tr(cx, "agent.projects"), cx));
                }
                let key = identity(host, &project.workspace_id);
                let (open, new) = (host.target.clone(), host.target.clone());
                let (project_id, new_id) = (project.workspace_id.clone(), project.workspace_id.clone());
                let status = tr(cx, if host.online { "agent.onlineHost" } else { "agent.cacheHost" });
                let tip = format!("{} · {status}\n{}", host.target.label(), project.path);
                rows.push(
                    h_flex()
                        .id(ElementId::Name(format!("other-project-{key}").into()))
                        .w_full()
                        .h(px(30.))
                        .flex_none()
                        .pl_2()
                        .pr_1()
                        .items_center()
                        .rounded(radius)
                        .hover(move |s| s.bg(hover))
                        .child(
                            h_flex()
                                .id(ElementId::Name(format!("open-project-{key}").into()))
                                .flex_1()
                                .min_w_0()
                                .h_full()
                                .gap_1p5()
                                .items_center()
                                .cursor_pointer()
                                .child(Icon::new(IconName::Folder).small().flex_none().text_color(muted))
                                .child(div().flex_1().min_w_0().text_sm().truncate().child(project.title.clone()))
                                .when(!host.online, |el| {
                                    el.child(Icon::new(gpui_kit::assets::IconName::Clock).xsmall().flex_none().text_color(muted))
                                })
                                .child(place_label(label.clone(), muted))
                                .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
                                .on_click(move |_, window, cx| navigation::visit(open.clone(), Destination::Project(project_id.clone()), window, cx)),
                        )
                        .child(
                            Button::new(ElementId::Name(format!("new-on-{key}").into()))
                                .ghost()
                                .xsmall()
                                .icon(IconName::Plus)
                                .tooltip(tr(cx, "agent.newChatInProject"))
                                .on_click(move |_, window, cx| navigation::visit(new.clone(), Destination::NewChat(new_id.clone()), window, cx)),
                        )
                        .into_any_element(),
                );
            }
        }
    }

    pub(super) fn background_chat(&self, host: &TargetOverview, chat: &SessionSummary, now: f64, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let (hover, muted, radius) = (theme.list_hover, theme.muted_foreground, theme.radius);
        let title = title_of(chat, cx);
        let key = identity(host, &chat.id);
        let target = host.target.clone();
        let (id, label) = (chat.id.clone(), name(&target, cx));
        let project = host
            .projects
            .iter()
            .find(|p| Some(&p.workspace_id) == chat.workspace_id.as_ref())
            .map(|p| p.title.clone().into())
            .unwrap_or_else(|| tr(cx, "agent.standalone"));
        let section = group_for(chat, host.online);
        let status = match section {
            Section::Approvals => tr(cx, "chat.approvalWaiting"),
            Section::Running => tr(cx, "agent.runningChats"),
            _ if !host.online => tr(cx, "agent.cacheHost"),
            _ => ago_from(now, chat.updated_at, crate::ui::locale(cx) == crate::i18n::Locale::Zh).into(),
        };
        let detail = format!("{} · {} · {status}\n{title}", target.label(), project);
        let right = match section {
            Section::Approvals => waiting_dot(ElementId::Name(format!("other-wait-{key}").into()), theme.warning, cx.reduce_motion()),
            Section::Running => motion::spinner_with_id(ElementId::Name(format!("other-run-{key}").into()), Size::XSmall, Some(muted), cx),
            _ if !host.online => Icon::new(gpui_kit::assets::IconName::Clock).xsmall().flex_none().text_color(muted).into_any_element(),
            _ => div().flex_none().text_xs().text_color(muted).child(status).into_any_element(),
        };
        h_flex()
            .id(ElementId::Name(format!("other-chat-{key}").into()))
            .w_full()
            .h(px(30.))
            .flex_none()
            .min_w_0()
            .px_1()
            .gap_1p5()
            .items_center()
            .rounded(radius)
            .child(div().size(px(6.)).flex_none().rounded_full().when(chat.unread(), |dot| dot.bg(theme.primary)))
            .child(div().min_w_0().flex_1().truncate().text_sm().child(title))
            .child(place_label(format!("{label} · {project}").into(), muted))
            .child(right)
            .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(detail.clone()).build(window, cx))
            .when(!self.choosing(), |el| {
                el.cursor_pointer().hover(move |s| s.bg(hover)).on_click(move |event, window, cx| {
                    let modifiers = event.modifiers();
                    if !(modifiers.control || modifiers.shift || modifiers.platform) {
                        navigation::visit(target.clone(), Destination::Chat(id.clone()), window, cx);
                    }
                })
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn cached_chats_never_advertise_running_or_waiting_as_live() {
        let mut chat = SessionSummary { status: "running".into(), pinned: true, ..Default::default() };
        assert_eq!(group_for(&chat, true), Section::Running);
        assert_eq!(group_for(&chat, false), Section::Pins);
        chat.awaiting_approval = Some(true);
        assert_eq!(group_for(&chat, true), Section::Approvals);
        chat.pinned = false;
        assert_eq!(group_for(&chat, false), Section::Recent);
    }

    #[test]
    fn one_query_can_combine_target_and_project_and_title() {
        let words = ["ubuntu", "paper", "intro"].map(str::to_owned);
        let terms = remaining(&words, "WSL · Ubuntu", "Ubuntu");
        let chat = SessionSummary { title: "Introduction".into(), ..Default::default() };
        assert!(found_in_project(&chat, "", &terms, Some("Paper")));
        assert!(!found_in_project(&chat, "", &remaining(&words, "Windows", "本机"), Some("Paper")));
    }

    #[test]
    fn matching_ids_on_several_targets_are_distinct_even_in_one_group() {
        let chat = |ts| SessionSummary { id: "same".into(), workspace_id: Some("work".into()), updated_at: ts, ..Default::default() };
        let local = Rc::new(vec![chat(2.)]);
        let peer = |id, ts| {
            Rc::new(TargetOverview {
                target: ExecutionTarget::wsl(Some(id), "Ubuntu"),
                connected: true,
                online: true,
                projects: vec![],
                chats: vec![chat(ts)],
            })
        };
        let first = peer("first", 3.);
        let second = peer("second", 1.);
        assert_ne!(identity(&first, "same"), identity(&second, "same"));
        let mut cache = SidebarCache::default();
        cache.update(&local, &[], vec![first.clone(), second.clone()]);
        use ChatIndex::{Here, Other};
        let locations = |cache: &SidebarCache| cache.recent.rows.iter().map(|(i, _)| *i).collect::<Vec<_>>();
        assert_eq!(locations(&cache), [Other(0, 0), Here(0), Other(1, 0)]);
        let mut changed = first;
        Rc::make_mut(&mut changed).chats[0].awaiting_approval = Some(true);
        cache.update(&local, &[], vec![changed, second]);
        assert_eq!(cache.pending.rows, [(Other(0, 0), vec![])]);
        assert_eq!(locations(&cache), [Here(0), Other(1, 0)]);
        cache.update(&local, &[], vec![]);
        assert!(cache.pending.rows.is_empty());
        assert_eq!(locations(&cache), [Here(0)]);
    }
}
