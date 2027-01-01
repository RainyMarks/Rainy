//! The Open dialog previews each environment without connecting to it. Only clicking
//! an explicit destination brings a different Host to the foreground.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, IconName, Sizable as _, StyledExt as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rainy_carrier::{ConnectionState, ExecutionTarget, ssh, targets};

use super::{row, section, visit};
use crate::store::{
    Store,
    pool::{self, Destination, TargetOverview},
};
use crate::ui::{history, ide, tr};

pub(super) struct Picker {
    configured: Vec<ExecutionTarget>,
    selected: Rc<RefCell<String>>,
    expanded: Rc<Cell<bool>>,
}

fn unique_targets(choices: impl IntoIterator<Item = ExecutionTarget>) -> Vec<ExecutionTarget> {
    let mut ids = HashSet::new();
    choices.into_iter().filter(|t| ids.insert(t.id().to_owned())).collect()
}

impl Picker {
    pub(super) fn new(store: &Store) -> Self {
        // Read local configuration once per dialog, never from the render loop.
        let prefs = targets::read_preferences(&store.paths.desktop_settings()).unwrap_or_default();
        let configured = std::iter::once(ExecutionTarget::windows())
            .chain(targets::wsl_distributions())
            .chain(ssh::hosts(&prefs).into_iter().map(|h| h.target))
            .collect();
        Self { configured, selected: Rc::new(RefCell::new(store.target_id())), expanded: Rc::new(Cell::new(false)) }
    }

    pub(super) fn render(&self, local: AnyElement, store: &Store, height: f32, width: f32, cx: &App) -> AnyElement {
        let active = store.target_id();
        let others = store.other_targets();
        let choices =
            unique_targets(store.target.iter().cloned().chain(others.iter().map(|h| h.target.clone())).chain(self.configured.iter().cloned()));
        let selected = self.selected.borrow();
        let theme = cx.theme();
        let (muted, hover) = (theme.muted_foreground, theme.list_hover);
        let mut list = v_flex().id("environment-list").min_h_0().flex_1().overflow_y_scroll();
        let mut content = None;
        for (i, target) in choices.into_iter().enumerate() {
            let here = target.id() == active;
            let chosen = target.id() == *selected;
            let other = others.iter().find(|o| o.target.id() == target.id()).map(Rc::as_ref);
            let online = if here { store.connection == ConnectionState::Open } else { other.is_some_and(|o| o.online) };
            let status = if here && online {
                "agent.currentHost"
            } else if online {
                "agent.onlineHost"
            } else if other.is_some_and(|o| !o.projects.is_empty() || !o.chats.is_empty()) {
                "agent.cacheHost"
            } else {
                "agent.offlineHost"
            };
            let color = if online {
                theme.success
            } else if other.is_some_and(|o| o.connected) || here {
                theme.warning
            } else {
                muted
            };
            let (selection, expanded, id) = (self.selected.clone(), self.expanded.clone(), target.id().to_owned());
            let label = target.label().to_owned();
            list = list.child(
                h_flex()
                    .w_full()
                    .flex_none()
                    .id(("environment-option", i))
                    .rounded(theme.radius)
                    .px_2()
                    .py_1p5()
                    .gap_2()
                    .cursor_pointer()
                    .items_center()
                    .when(chosen, |el| el.bg(theme.list_active))
                    .when(!chosen, |el| el.hover(move |s| s.bg(hover)))
                    .child(div().size(px(7.)).rounded_full().flex_none().bg(color))
                    .child(
                        v_flex()
                            .min_w_0()
                            .flex_1()
                            .child(div().text_sm().truncate().when(chosen, |el| el.font_medium()).child(label.clone()))
                            .child(div().text_xs().text_color(muted).child(tr(cx, status))),
                    )
                    .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(label.clone()).build(window, cx))
                    .on_click(move |_, window, _| {
                        *selection.borrow_mut() = id.clone();
                        expanded.set(false);
                        window.refresh();
                    }),
            );
            if chosen && !here {
                content = Some(self.render_other(target, other, height, cx));
            }
        }
        let left = v_flex()
            .h_full()
            .w(px((width * 0.32).clamp(130., 234.)))
            .flex_none()
            .pr_2()
            .border_r_1()
            .border_color(theme.border)
            .child(section(tr(cx, "agent.environments"), cx))
            .child(list)
            .child(
                Button::new("environment-settings")
                    .ghost()
                    .small()
                    .w_full()
                    .justify_start()
                    .icon(IconName::Settings)
                    .label(tr(cx, "agent.manageHosts"))
                    .on_click(|_, window, cx| {
                        window.close_dialog(cx);
                        window.dispatch_action(Box::new(ide::OpenRuntimeSettings), cx);
                    }),
            );
        h_flex()
            .w_full()
            .h(px(height))
            .gap_2()
            .child(left)
            .child(div().flex_1().min_w_0().h_full().child(content.unwrap_or(local)))
            .into_any_element()
    }

    fn render_other(&self, target: ExecutionTarget, overview: Option<&TargetOverview>, height: f32, cx: &App) -> AnyElement {
        let online = overview.is_some_and(|o| o.online);
        let mut controls = h_flex().w_full().flex_none().flex_wrap().items_center().gap_2().p_2();
        let home = target.clone();
        controls = controls.child(
            Button::new("connect-environment").primary().small().label(tr(cx, if online { "native.switch" } else { "agent.connectHost" })).on_click(
                move |_, window, cx| {
                    window.close_dialog(cx);
                    visit(home.clone(), Destination::Home, window, cx);
                },
            ),
        );
        if overview.is_some_and(|o| o.connected) {
            let id = target.id().to_owned();
            controls = controls.child(Button::new("disconnect-environment").outline().small().label(tr(cx, "agent.disconnectHost")).on_click(
                move |_, window, cx| {
                    window.close_dialog(cx);
                    pool::disconnect(&id, window, cx);
                },
            ));
        }
        let mut list = v_flex()
            .id(ElementId::Name(format!("picker-items-{}", target.id()).into()))
            .w_full()
            .max_h(px(height))
            .overflow_y_scroll()
            .child(div().px_2().pt_2().text_sm().font_semibold().child(target.label().to_owned()))
            .child(controls);
        let Some(host) = overview else { return list.into_any_element() };
        if !host.projects.is_empty() {
            list = list.child(section(tr(cx, "agent.projects"), cx));
            for (i, project) in host.projects.iter().enumerate().filter(|(_, p)| !p.archived) {
                let (target, id) = (target.clone(), project.workspace_id.clone());
                list = list.child(row(i, IconName::Folder, project.title.clone().into(), project.path.clone().into(), cx, move |window, cx| {
                    visit(target.clone(), Destination::Project(id.clone()), window, cx)
                }));
            }
        }
        if !host.chats.is_empty() {
            list = list.child(section(tr(cx, "agent.recentChats"), cx));
            let limit = if self.expanded.get() { usize::MAX } else { 12 };
            for (i, chat) in host.chats.iter().filter(|c| !c.archived).take(limit).enumerate() {
                let (target, id) = (target.clone(), chat.id.clone());
                let detail = if online && chat.awaiting_approval == Some(true) {
                    tr(cx, "chat.approvalWaiting")
                } else if online && matches!(chat.status.as_str(), "running" | "compacting") {
                    tr(cx, "agent.runningChats")
                } else {
                    host.projects
                        .iter()
                        .find(|p| Some(&p.workspace_id) == chat.workspace_id.as_ref())
                        .map(|p| p.title.clone().into())
                        .unwrap_or_else(|| tr(cx, "agent.standalone"))
                };
                list =
                    list.child(row(i + host.projects.len(), IconName::SquareTerminal, history::title_of(chat, cx), detail, cx, move |window, cx| {
                        visit(target.clone(), Destination::Chat(id.clone()), window, cx)
                    }));
            }
            if host.chats.len() > limit {
                let expanded = self.expanded.clone();
                list = list.child(Button::new("expand-target-chats").ghost().small().label(tr(cx, "agent.showTargetChats")).on_click(
                    move |_, window, _| {
                        expanded.set(true);
                        window.refresh();
                    },
                ));
            }
        }
        list.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn a_live_and_configured_target_share_one_row_and_identical_labels_do_not_merge() {
        let local = ExecutionTarget::windows();
        let wsl = ExecutionTarget::wsl(Some("A"), "Ubuntu");
        let second = ExecutionTarget::wsl(Some("B"), "Ubuntu");
        let list = unique_targets([wsl.clone(), local.clone(), second.clone(), local.clone(), wsl.clone()]);
        assert_eq!(list, vec![wsl, local, second]);
    }
}
