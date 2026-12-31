//! A project room stays alive while the user opens a member chat to inspect tools, approve a request or review changes.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rainy_protocol::{
    CollabConfig, CollabSend, CollabView, Collaborator, MAX_COLLAB_MEMBERS, ModelSelection, team_id, team_key,
};
use serde_json::{Value, json};

use super::model_card::external_default_selection;
use super::{ChatPane, Ide, Store, StoreEvent};
use crate::ui::markdown::{markdown, typed_text};
use crate::store::ide::PaneLayout;
use crate::ui::{tr, trf};

impl ChatPane {
    pub(super) fn open_collab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !crate::ui::navigation::has_project(cx) {
            use gpui_kit::component::{WindowExt as _, notification::Notification};
            window.push_notification(Notification::error(tr(cx, "collab.noProject")), cx);
            return;
        }
        self.set_mode(true, window, cx);
    }

    fn set_mode(&mut self, enabled: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.store.update(cx, |store, _| store.draft_team = Some(enabled));
        Ide::global(cx).update(cx, |ide, cx| ide.set_layout(PaneLayout { collaboration: Some(enabled), ..Default::default() }, cx));
        if let Some(id) = self.store.read(cx).selected.clone() {
            self.store.update(cx, |store, cx| {
                let team = store.team_parent(&id).filter(|_| enabled).map(|s| s.id.clone());
                store.select(team, cx);
            });
        } else {
            self.restore_mode(window, cx);
        }
        self.focus_composer(window, cx);
    }

    /// Individual chat links always open their own chat. An empty selection uses the folder's preferred mode.
    pub(super) fn restore_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ide = Ide::global(cx).read(cx);
        let selected = self.store.read(cx).selected.clone();
        let key = selected.as_deref().and_then(team_key);
        self.collab_visible = match key {
            Some((id, _)) => ide.workspace.as_ref().is_some_and(|w| w.workspace_id == id),
            None => selected.is_none() && self.store.read(cx).draft_team.unwrap_or_else(|| ide.collaborating()) && crate::ui::navigation::has_project(cx),
        };
        if self.collab_visible && let Some(project) = ide.workspace.clone() {
            let topic = key.map_or(0, |(_, n)| n);
            if self.collaboration.as_ref().is_none_or(|room| room.read(cx).id != project.workspace_id || room.read(cx).topic != topic) {
                let owner = cx.weak_entity();
                let store = self.store.clone();
                self.collaboration = Some(cx.new(|cx| Collaboration::new(store, owner, project.workspace_id, project.title, topic, window, cx)));
            }
        }
        let draft = self.store.read(cx).draft_key(self.collab_visible);
        self.swap_draft(Some(draft), window, cx);
        self.update_placeholder(window, cx);
        cx.notify();
    }

    pub(super) fn update_placeholder(&self, window: &mut Window, cx: &mut Context<Self>) {
        let text = tr(cx, if self.collab_visible { "collab.placeholder" } else { "chat.placeholder" });
        self.composer.update(cx, |state, cx| state.set_placeholder(text, window, cx));
    }

    pub(super) fn project_mode(&self, cx: &mut Context<Self>) -> Div {
        let mut bar = h_flex().gap_0p5();
        if self.workspace_sig.is_none() || !crate::ui::navigation::has_project(cx) { return bar; }
        for (enabled, key) in [(false, "collab.solo"), (true, "collab.short")] {
            let selected = self.collab_visible == enabled;
            bar = bar.child(Button::new(key).ghost().xsmall().selected(selected)
                .when(selected, |button| button.custom(crate::theme::selected_button(cx)))
                .label(tr(cx, key)).on_click(cx.listener(move |this, _, window, cx| {
                    if !selected { this.set_mode(enabled, window, cx); }
                })));
        }
        bar
    }

    pub(super) fn member_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(room) = self.collaboration.clone() else { return div().into_any_element() };
        let view = room.read(cx).view.as_ref();
        let mut team = h_flex().gap_1p5();
        for member in view.iter().flat_map(|v| &v.members) {
            let (avatar, color) = speaker(&member.name, &member.model.model, 1.4, cx);
            team = team.child(avatar).child(div().text_xs().text_color(color).child(member.name.clone()));
        }
        let busy = view.is_none_or(|v| v.running);
        Button::new("collab-members").ghost().small().disabled(busy).child(team).dropdown_caret(true)
            .tooltip(tr(cx, "collab.members")).on_click(cx.listener(move |_, _, window, cx| {
                room.update(cx, |room, cx| room.edit(window, cx));
                cx.notify();
            })).into_any_element()
    }

    pub(super) fn team_navigation(&self, cx: &App) -> Option<AnyElement> {
        let store = self.store.read(cx);
        let selected = store.selected.as_deref()?;
        let parent = store.team_parent(selected).or_else(|| store.summaries.iter().find(|s| s.id == selected))?;
        let links = parent.collaboration.as_ref()?;
        let main = parent.id == selected;
        let tab = |id: &str| {
            let store = self.store.clone();
            let target = id.to_owned();
            Button::new(SharedString::from(format!("team-tab-{id}"))).ghost().small().selected(id == selected)
                .when(id == selected, |button| button.custom(crate::theme::selected_button(cx)))
                .on_click(move |_, _, cx| store.update(cx, |s, cx| s.select(Some(target.clone()), cx)))
        };
        let mut bar = h_flex().w_full().max_w(px(crate::ui::agent::COLUMN)).gap_1().px_3().py_1p5().flex_wrap()
            .child(tab(&parent.id).icon(Icon::new(gpui_kit::assets::IconName::Users))
                .label(tr(cx, if main { "collab.main" } else { "collab.back" })));
        let view = self.collaboration.as_ref().map(|r| r.read(cx))
            .filter(|r| team_key(&parent.id) == Some((&r.id, r.topic))).and_then(|r| r.view.as_ref());
        for link in links {
            let summary = store.summaries.iter().find(|s| s.id == link.session_id);
            let member = view.and_then(|v| v.members.iter().find(|m| m.name == link.name));
            let model = member.map(|m| m.model.model.as_str()).unwrap_or_default();
            let avatar = speaker(&link.name, model, 1.35, cx).0;
            let waiting = summary.is_some_and(|s| s.awaiting_approval == Some(true));
            let label = if waiting { trf(cx, "collab.approval", &[("name", &link.name)]) } else { link.name.clone().into() };
            bar = bar.child(tab(&link.session_id).child(h_flex().gap_1().child(avatar).child(label)));
        }
        Some(h_flex().w_full().flex_none().justify_center().border_b_1().border_color(cx.theme().border).child(bar).into_any_element())
    }

    pub(super) fn render_collaboration(&mut self, room: Entity<Collaboration>, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let data = room.read(cx);
        if data.settings || data.view.is_none() { return room.into_any_element(); }
        let locale = self.store.read(cx).locale();
        if self.wide && data.error.is_none() && data.topic == 0 {
            return self.render_greeting(locale, window, cx);
        }
        let mut page = v_flex().size_full().items_center().bg(cx.theme().background)
            .children(self.team_navigation(cx)).child(div().w_full().flex_1().min_h_0().child(room.clone()));
        if data.view.as_ref().is_some_and(|v| v.archived) {
            let id = team_id(&data.id, data.topic);
            page = page.child(Button::new("restore-team").small().label(tr(cx, "chat.unarchive"))
                .on_click(move |_, window, cx| {
                    crate::ui::actions::run("sessions.archive", json!({"sessionId":id, "archived":false}), window.window_handle(), cx);
                }));
            return page.into_any_element();
        }
        let mut below = v_flex().w_full().flex_none().max_w(px(crate::ui::agent::COLUMN)).px_1().pb_1();
        if self.trigger.is_some() && !self.suggestions.is_empty() { below = below.child(self.render_suggestions(cx)); }
        below = below.child(self.render_composer_wide(locale, window, cx));
        if !crate::ui::optics::enabled(cx) { below = below.child(self.render_composer_footer(locale, false, cx)); }
        page.child(below).into_any_element()
    }

    pub(super) fn send_collaboration(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        if !self.attachments.is_empty() {
            use gpui_kit::component::{WindowExt as _, notification::Notification};
            window.push_notification(Notification::error(tr(cx, "collab.files")), cx);
            return;
        }
        self.cancel_suggestions();
        if let Some(room) = &self.collaboration {
            room.update(cx, |room, cx| {
                let Some(view) = &room.view else { return };
                if text.is_empty() || room.loading || room.settings { return; }
                let params = CollabSend { workspace_id: room.id.clone(), revision: view.revision, text, topic: Some(room.topic), new_topic: room.topic == 0 };
                room.call("collab.send", json!(params), window, cx);
            });
        }
    }
}

struct MemberEditor {
    name: Entity<InputState>,
    role: Entity<InputState>,
    model: ModelSelection,
}

impl MemberEditor {
    fn new(member: Collaborator, window: &mut Window, cx: &mut Context<Collaboration>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).default_value(member.name).placeholder(tr(cx, "collab.name")));
        let role = cx.new(|cx| InputState::new(window, cx).default_value(member.role).placeholder(tr(cx, "collab.role")));
        Self { name, role, model: member.model }
    }

    fn value(&self, cx: &App) -> Collaborator {
        Collaborator {
            name: self.name.read(cx).value().trim().to_owned(), role: self.role.read(cx).value().trim().to_owned(), model: self.model.clone(),
        }
    }
}

#[derive(Clone)]
struct Choice {
    model: ModelSelection,
    label: String,
    levels: Vec<String>,
}

fn choices(store: &Store) -> Vec<Choice> {
    let mut choices = Vec::new();
    for agent in store.external_agents.iter().filter(|a| a.enabled && a.installed && !a.needs_authorization()) {
        if agent.models.is_empty() {
            let model = external_default_selection(agent, None);
            choices.push(Choice { label: format!("{} · {}", agent.label, model.model), model, levels: vec![] });
        }
        for info in &agent.models {
            let model = external_default_selection(agent, Some(&info.id));
            let label = format!("{} · {}", agent.label, info.display_name.as_deref().unwrap_or(&info.id));
            choices.push(Choice { model, label, levels: info.reasoning_efforts.clone() });
        }
    }
    if let Some(status) = &store.models {
        for setup in &status.models {
            let model = ModelSelection { provider: setup.provider.clone(), model: setup.model.clone(), thinking: setup.thinking.clone() };
            let levels = setup.reasoning().levels().map(|level| level.as_str().to_owned()).collect();
            choices.push(Choice { label: format!("{} · {}", setup.provider, setup.model), model, levels });
        }
    }
    choices
}

fn same_model(a: &ModelSelection, b: &ModelSelection) -> bool {
    a.provider == b.provider && a.model == b.model
}

fn handle(model: &ModelSelection) -> String {
    match model.model.as_str() {
        id if id.ends_with("-neon") => "Neon".to_owned(),
        id if id.ends_with("-astra") => "Astra".to_owned(),
        _ => {
            let source = if model.model == "default" { model.provider.trim_start_matches("external:") } else { &model.model };
            source.chars().map(|c| if c.is_alphanumeric() || c == '_' { c } else { '-' }).take(30).collect()
        }
    }
}

/// Use the model id, not the CLI name: Antigravity can also host non-Gemini models.
fn speaker(name: &str, model: &str, size: f32, cx: &App) -> (Div, Hsla) {
    let model = model.to_ascii_lowercase();
    let (accent, mark) = if name.is_empty() {
        ("", Icon::new(gpui_kit::assets::IconName::UserRound).into_any_element())
    } else if model.contains("gpt") || model.contains("codex") {
        ("teal", svg().path("brand/openai.svg").text_color(crate::theme::speaker_color("teal", cx)).size(rems(size * 0.69)).into_any_element())
    } else if model.contains("gemini") {
        ("blue", img("brand/gemini-color.svg").size(rems(size * 0.72)).into_any_element())
    } else {
        let initial = name.chars().next().unwrap_or('?');
        let colors = ["orange", "violet", "pink", "green"];
        (colors[initial as usize % colors.len()], div().font_semibold().child(initial.to_uppercase().to_string()).into_any_element())
    };
    let color = crate::theme::speaker_color(accent, cx);
    let avatar = h_flex().flex_none().size(rems(size)).justify_center().rounded_full()
        .bg(color.opacity(0.13)).text_color(color).child(mark);
    (avatar, color)
}

pub(super) struct Collaboration {
    owner: WeakEntity<ChatPane>,
    store: Entity<Store>,
    id: String,
    title: String,
    view: Option<CollabView>,
    query: Entity<InputState>,
    settings: bool,
    topic: u64,
    editors: Vec<MemberEditor>,
    edit_revision: u64,
    scroll: ListState,
    error: Option<String>,
    loading: bool,
    dirty: bool,
    _subscriptions: Vec<Subscription>,
}

impl Collaboration {
    fn new(store: Entity<Store>, owner: WeakEntity<ChatPane>, id: String, title: String, topic: u64, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder(tr(cx, "collab.filter")).clean_on_escape());
        let scroll = ListState::new(0, ListAlignment::Top, px(400.));
        scroll.set_follow_mode(FollowMode::Tail);
        let subscriptions = vec![
            cx.subscribe(&query, |_, _, _: &InputEvent, cx| cx.notify()),
            cx.subscribe_in(&store, window, |this, _, event: &StoreEvent, window, cx| match event {
                StoreEvent::Host { name, data } if name == "collab.changed" && data["workspaceId"] == this.id
                    && (data["topic"] == this.topic || data["topic"] == 0) => this.refresh(window, cx),
                StoreEvent::Host { name, data } if name == "collab.error" && data["workspaceId"] == this.id => {
                    this.error = data["message"].as_str().map(str::to_owned);
                    cx.notify();
                }
                StoreEvent::Host { name, .. } if name == "models.changed" || name == "external.changed" => cx.notify(),
                StoreEvent::HostReconnected(_) => this.refresh(window, cx),
                StoreEvent::SummariesChanged if this.view.as_ref().is_some_and(|v| v.running) => cx.notify(),
                _ => {}
            }),
        ];
        let mut room = Self {
            owner, store, id, title, view: None, query, settings: false, topic, editors: vec![],
            scroll, error: None, loading: false, dirty: false, edit_revision: 0, _subscriptions: subscriptions,
        };
        room.refresh(window, cx);
        room
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.loading {
            self.dirty = true;
            return;
        }
        self.call("collab.get", json!({ "workspaceId": self.id }), window, cx);
    }

    /// Serialize RPCs, coalescing invalidations during a call. Never let a late snapshot replace a newer page.
    fn call(&mut self, method: &'static str, mut params: Value, window: &mut Window, cx: &mut Context<Self>) {
        if self.loading { return; }
        if matches!(method, "collab.get" | "collab.stop") { params["topic"] = json!(self.topic); }
        let selection = self.store.read(cx).selections;
        let older = params["before"].is_number();
        let sent = params["text"].as_str().map(str::to_owned);
        let request = self.store.read(cx).call(method, params);
        self.loading = true;
        if method != "collab.get" { self.error = None; }
        cx.notify();
        cx.spawn_in(window, async move |this: WeakEntity<Self>, cx: &mut AsyncWindowContext| {
            let result = request.await.map_err(|e| e.message).and_then(|v| serde_json::from_value::<CollabView>(v).map_err(|e| e.to_string()));
            let _ = this.update_in(cx, |this, window, cx| {
                this.loading = false;
                match result {
                    Ok(view) => {
                        let initial = this.view.is_none();
                        let current = this.store.read(cx).selections == selection;
                        if method == "collab.configure" {
                            this.settings = false;
                            this.dirty = true;
                            if current && this.topic != 0 && this.view.as_ref().is_some_and(|v| v.members != view.members) {
                                let _ = this.owner.update(cx, |pane, cx| pane.set_mode(true, window, cx));
                            }
                        } else {
                            let topic = view.topic;
                            this.merge(view, older);
                            if let Some(sent) = sent {
                                let _ = this.owner.update(cx, |pane, cx| {
                                    if !current || !pane.collab_visible { return; }
                                    if pane.composer.read(cx).value().trim() == sent {
                                        pane.composer.update(cx, |state, cx| state.set_value("", window, cx));
                                    }
                                    if this.topic == 0 {
                                        this.store.update(cx, |store, cx| store.select(Some(team_id(&this.id, topic)), cx));
                                    }
                                });
                                this.scroll.set_follow_mode(FollowMode::Tail);
                                this.scroll.scroll_to_end();
                            }
                        }
                        if initial && this.view.as_ref().is_some_and(|v| v.members.is_empty()) {
                            this.edit(window, cx);
                        }
                        let _ = this.owner.update(cx, |_, cx| cx.notify());
                    }
                    Err(error) => this.error = Some(error),
                }
                if std::mem::take(&mut this.dirty) { this.refresh(window, cx); }
                cx.notify();
            });
        }).detach();
    }

    fn merge(&mut self, mut next: CollabView, older: bool) {
        if let Some(old) = &mut self.view {
            let end = old.offset + old.posts.len();
            if older && next.offset + next.posts.len() == old.offset {
                self.scroll.splice(0..0, next.posts.len());
                next.posts.append(&mut old.posts);
            } else if !older && next.offset >= old.offset && next.offset <= end && next.offset + next.posts.len() >= end {
                let n = next.offset + next.posts.len() - end;
                if n > 0 { self.scroll.splice(old.posts.len()..old.posts.len(), n); }
                old.posts.extend(next.posts.drain(end - next.offset..));
                next.posts = std::mem::take(&mut old.posts);
                next.offset = old.offset;
            } else {
                self.scroll.reset(next.posts.len());
                self.scroll.set_follow_mode(FollowMode::Tail);
            }
        } else {
            self.scroll.reset(next.posts.len());
            self.scroll.set_follow_mode(FollowMode::Tail);
        }
        self.view = Some(next);
    }

    fn edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = &self.view else { return };
        self.editors = view.members.iter().cloned().map(|m| MemberEditor::new(m, window, cx)).collect();
        self.edit_revision = view.revision;
        self.settings = true;
        self.error = None;
        self.query.update(cx, |state, cx| state.set_value("", window, cx));
        cx.notify();
    }

    fn toggle(&mut self, model: ModelSelection, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.editors.iter().position(|e| same_model(&e.model, &model)) {
            self.editors.remove(index);
        } else if self.editors.len() < MAX_COLLAB_MEMBERS {
            let base = handle(&model);
            let mut name = base.clone();
            let mut n = 1;
            while self.editors.iter().any(|e| e.name.read(cx).value().eq_ignore_ascii_case(&name)) {
                n += 1;
                name = format!("{base}-{n}");
            }
            self.editors.push(MemberEditor::new(Collaborator { name, model, role: String::new() }, window, cx));
        }
        cx.notify();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let members = self.editors.iter().map(|m| m.value(cx)).collect();
        let params = CollabConfig { workspace_id: self.id.clone(), revision: self.edit_revision, members };
        self.call("collab.configure", json!(params), window, cx);
    }

    fn header(&self, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        h_flex().flex_none().px_3().py_2().gap_2().border_b_1().border_color(theme.border)
            .child(Icon::new(gpui_kit::assets::IconName::Users).small().text_color(theme.link))
            .child(div().text_sm().font_semibold().child(tr(cx, "collab.members")))
            .child(div().flex_1().min_w_0().truncate().text_xs().text_color(theme.muted_foreground).child(self.title.clone()))
            .child(Button::new("collab-cancel").ghost().small().icon(IconName::Close).tooltip(tr(cx, "collab.cancel"))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.error = None;
                    let empty = this.view.as_ref().is_none_or(|v| v.members.is_empty());
                    this.settings = empty;
                    let _ = this.owner.update(cx, |pane, cx| {
                        if empty { pane.set_mode(false, window, cx); } else { cx.notify(); }
                    });
                    cx.notify();
                })))
    }

    fn editor(&self, index: usize, editor: &MemberEditor, choices: &[Choice], cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let choice = choices.iter().find(|c| same_model(&c.model, &editor.model));
        let label = choice.map_or_else(|| format!("{} · {}", editor.model.provider, editor.model.model), |c| c.label.clone());
        let mut card = v_flex().flex_none().gap_1p5().p_2p5().rounded(theme.radius_lg).border_1().border_color(theme.border)
            .child(h_flex().gap_2()
                .child(speaker(&handle(&editor.model), &editor.model.model, 1.65, cx).0)
                .child(div().flex_1().min_w_0().truncate().font_medium().text_sm().child(label))
                .when(choice.is_none(), |row| row.child(div().text_xs().text_color(theme.danger).child(tr(cx, "collab.missing"))))
                .child(Button::new(("collab-remove", index)).ghost().xsmall().icon(IconName::Close).tooltip(tr(cx, "collab.remove"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if index < this.editors.len() { this.editors.remove(index); }
                        cx.notify();
                    }))))
            .child(h_flex().gap_2()
                .child(div().w(px(115.)).child(Input::new(&editor.name).small().prefix("@")))
                .child(div().flex_1().min_w_0().child(Input::new(&editor.role).small())));
        if let Some(choice) = choice.filter(|choice| choice.levels.len() > 1) {
            let mut row = h_flex().gap_1().flex_wrap().child(div().text_xs().text_color(theme.muted_foreground).child(tr(cx, "collab.effort")));
            for (position, level) in choice.levels.iter().enumerate() {
                let level = level.clone();
                row = row.child(Button::new(SharedString::from(format!("collab-effort-{index}-{position}"))).ghost().xsmall()
                    .label(level.clone()).selected(editor.model.thinking.as_ref() == Some(&level))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(e) = this.editors.get_mut(index) { e.model.thinking = Some(level.clone()); }
                        cx.notify();
                    })));
            }
            card = card.child(row);
        }
        card
    }

    fn settings_page(&self, view: &CollabView, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let models = choices(self.store.read(cx));
        let query = self.query.read(cx).value().trim().to_lowercase();
        let count = self.editors.len();
        let stale = view.revision != self.edit_revision;
        let mut form = v_flex().id("collab-settings").flex_1().min_h_0().gap_2().px_3().py_3().overflow_y_scroll()
            .child(div().text_sm().font_semibold().child(trf(cx, "collab.chosen", &[("count", &count)])))
            .child(div().text_xs().text_color(theme.muted_foreground).child(tr(cx, "collab.privacy")));
        for (index, editor) in self.editors.iter().enumerate() {
            form = form.child(self.editor(index, editor, &models, cx));
        }
        form = form.child(div().flex_none().pt_1().child(Input::new(&self.query).small().cleanable(true)
            .prefix(Icon::new(IconName::Search).small().text_color(theme.muted_foreground))));
        let mut any = false;
        for (index, choice) in models.iter().enumerate() {
            let model = choice.model.clone();
            if !query.is_empty() && !choice.label.to_lowercase().contains(&query) && !model.model.to_lowercase().contains(&query) { continue; }
            any = true;
            let avatar = speaker(&handle(&model), &model.model, 1.7, cx).0;
            let selected = self.editors.iter().any(|editor| same_model(&editor.model, &model));
            let enabled = count < MAX_COLLAB_MEMBERS || selected;
            form = form.child(h_flex().id(("collab-choice", index)).flex_none().gap_2().px_2().py_1p5().rounded(theme.radius)
                .when(selected, |row| row.bg(theme.secondary))
                .when(enabled, |row| row.cursor_pointer().hover(|style| style.bg(theme.list_hover))
                    .on_click(cx.listener(move |this, _, window, cx| this.toggle(model.clone(), window, cx))))
                .when(!enabled, |row| row.opacity(0.55))
                .child(avatar)
                .child(div().min_w_0().flex_1().truncate().text_sm().child(choice.label.clone()))
                .child(Icon::new(if selected { IconName::Check } else { IconName::Plus }).small().text_color(if selected { theme.link } else { theme.muted_foreground })));
        }
        if !any {
            form = form.child(div().p_2().text_sm().text_color(theme.muted_foreground).child(tr(cx, if models.is_empty() { "collab.unconfigured" } else { "collab.noMatch" })));
        }
        let save = Button::new("collab-save").primary().small().label(tr(cx, if stale { "collab.reload" } else { "collab.save" }))
            .disabled(self.loading || view.running || (!stale && count < 2))
            .on_click(cx.listener(move |this, _, window, cx| {
                if stale { this.edit(window, cx); } else { this.save(window, cx); }
            }));
        v_flex().min_h_0().flex_1().child(form)
            .child(h_flex().flex_none().gap_2().p_3().border_t_1().border_color(theme.border)
                .child(div().flex_1().min_w_0().text_xs().text_color(theme.muted_foreground).child(tr(cx, if stale { "collab.stale" } else { "collab.limit" })))
                .child(save))
    }

    fn chat_link(&self, key: ElementId, session: &str, label: SharedString, cx: &mut Context<Self>) -> Button {
        let id = session.to_owned();
        Button::new(key).ghost().xsmall().label(label).tooltip(tr(cx, "collab.inspect"))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.store.update(cx, |store, cx| store.select(Some(id.clone()), cx));
            }))
    }

    fn post(&self, view: &CollabView, row: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(post) = view.posts.get(row) else { return div().into_any_element() };
        let index = view.offset + row;
        let theme = cx.theme().clone();
        let mut item = v_flex().w_full();
        if row > 0 && view.posts[row - 1].topic != post.topic {
            item = item.child(div().mx_4().my_2().h_px().bg(theme.border));
        }
        let author = if post.from.is_empty() { tr(cx, if post.notice { "collab.notice" } else { "collab.you" }) }
            else { post.from.clone().into() };
        let model = post.model.as_deref().or_else(|| view.members.iter().find(|m| m.name == post.from).map(|m| m.model.model.as_str()));
        let (avatar, color) = speaker(&post.from, model.unwrap_or_default(), 2.6, cx);
        let mut byline = h_flex().gap_2().text_xs().text_color(theme.muted_foreground)
            .child(div().min_w_0().truncate().text_sm().font_semibold().text_color(if post.notice { theme.danger } else { color }).child(author));
        let mut text = post.text.as_str();
        if let Some(target) = post.to.first() {
            if let Some((prefix, rest)) = text.trim_start().split_once(|c: char| c.is_whitespace() || ",，:：、".contains(c))
                && prefix.strip_prefix('@').is_some_and(|n| n.eq_ignore_ascii_case(target)) && !rest.trim().is_empty()
            {
                text = rest.trim_start();
            }
            byline = byline.child(div().min_w_0().truncate().child(format!("→  @{target}")));
        }
        byline = byline.child(crate::ui::clock(post.ts as f64)).child(div().flex_1());
        if let Some(session) = &post.session_id {
            byline = byline.child(self.chat_link(("collab-chat", index).into(), session, tr(cx, "collab.chat"), cx));
        }
        let body = if post.notice || post.from.is_empty() { typed_text(("collab-text", index), text) }
            else { markdown(("collab-reply", index), &SharedString::from(text.to_owned())) };
        item.child(h_flex().w_full().items_start().gap_3().px_4().py_2p5()
            .child(avatar).child(v_flex().flex_1().min_w_0().gap_1().child(byline).child(div().text_sm().child(body))))
            .into_any_element()
    }

    fn board(&self, view: &CollabView, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let mut page = v_flex().flex_1().min_h_0();
        let offset = view.offset;
        if offset > 0 {
            page = page.child(Button::new("collab-older").ghost().xsmall().label(tr(cx, "collab.older")).disabled(self.loading)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.call("collab.get", json!({ "workspaceId": this.id, "before": offset }), window, cx);
                })));
        }
        let draw = cx.processor(|this, index: usize, _, cx| {
            let Some(view) = &this.view else { return div().into_any_element() };
            this.post(view, index, cx)
        });
        page = page.child(div().id("collab-board").relative().w_full().flex_1().min_h_0().overflow_hidden()
            .child(list(self.scroll.clone(), draw).size_full().py_2()).vertical_scrollbar(&self.scroll));
        if view.running {
            let mut active = h_flex().gap_1().px_3().py_1().flex_wrap().text_xs().text_color(theme.muted_foreground);
            for (index, speaker) in view.active.iter().enumerate() {
                let waiting = self.store.read(cx).summaries.iter().any(|s| s.id == speaker.session_id && s.awaiting_approval == Some(true));
                let key = if waiting { "collab.approval" } else { "collab.speaking" };
                let label = trf(cx, key, &[("name", &speaker.name)]);
                active = active.child(self.chat_link(("collab-active", index).into(), &speaker.session_id, label, cx));
            }
            page = page.child(active.child(div().flex_1())
                .child(Button::new("collab-stop").small().icon(IconName::Square).label(tr(cx, "chat.stop")).disabled(self.loading)
                    .on_click(cx.listener(|this, _, window, cx| this.call("collab.stop", json!({ "workspaceId": this.id }), window, cx)))));
        }
        page
    }
}

impl Render for Collaboration {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let mut column = v_flex().size_full().min_w_0().max_w(px(crate::ui::agent::COLUMN))
            .when(self.settings || self.view.is_none(), |column| column.child(self.header(cx)));
        if let Some(error) = &self.error {
            column = column.child(h_flex().px_3().py_1().gap_2()
                .child(div().min_w_0().flex_1().text_sm().line_clamp(3).text_color(theme.danger).child(error.clone()))
                .child(Button::new("collab-reload").ghost().small().label(tr(cx, "collab.reload")).disabled(self.loading)
                    .on_click(cx.listener(|this, _, window, cx| { this.error = None; this.refresh(window, cx); }))));
        }
        if let Some(view) = &self.view {
            column = column.child(if self.settings { self.settings_page(view, cx) } else { self.board(view, cx) });
        }
        h_flex().size_full().justify_center().bg(theme.background).child(column)
    }
}
