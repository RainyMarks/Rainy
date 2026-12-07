//! Settings → Models: Rainy as an MCP server for other agents ([`crate::agent_server`]), added to Claude Code, Codex or
//! Antigravity with one click or a copied command.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, IconName, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::models_extra::card;
use crate::agent_server::{self, Added, Client, Launch};
use crate::store::Store;
use crate::ui::{tr, trf};

pub struct AgentServerCard {
    launch: Launch,
    /// Clients whose program is on PATH, looked up once when the page opens and again after each add.
    installed: Vec<Client>,
    busy: Option<Client>,
    added: Vec<Client>,
}

fn installed() -> Vec<Client> {
    Client::ALL.into_iter().filter(|client| agent_server::find_program(client.program()).is_some()).collect()
}

impl AgentServerCard {
    pub fn new(store: Entity<Store>, cx: &mut Context<Self>) -> Self {
        let launch = agent_server::launch(&store.read(cx).paths.user_data);
        Self { launch, installed: installed(), busy: None, added: Vec::new() }
    }

    fn add(&mut self, client: Client, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.busy = Some(client);
        cx.notify();
        let launch = self.launch.clone();
        let task = cx.background_spawn(async move { agent_server::add_to(client, &launch) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = None;
                let name = client.label();
                match result {
                    Ok(Added::Added) => {
                        this.added.push(client);
                        window.push_notification(Notification::success(trf(cx, "settings.agentServerAdded", &[("name", &name)]).to_string()), cx);
                    }
                    Ok(Added::Present) => {
                        this.added.push(client);
                        window.push_notification(trf(cx, "settings.agentServerPresent", &[("name", &name)]).to_string(), cx);
                    }
                    Err(error) => {
                        log::warn!("Adding Rainy to {name} failed: {error:#}");
                        window.push_notification(Notification::error(trf(cx, "settings.agentServerFailed", &[("name", &name), ("error", &format!("{error:#}"))]).to_string()), cx);
                    }
                }
                this.installed = installed();
                cx.notify();
            });
        })
        .detach();
    }

    fn render_client(&self, client: Client, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let command = agent_server::display_command(client, &self.launch);
        let copy_text = command.clone();
        let present = self.installed.contains(&client);
        let done = self.added.contains(&client);
        let busy = self.busy == Some(client);
        let action: AnyElement = if present {
            Button::new(SharedString::from(format!("agent-server-add-{}", client.id())))
                .outline()
                .xsmall()
                .when(done, |button| button.icon(IconName::Check))
                .label(tr(cx, if done { "settings.agentServerDone" } else { "settings.agentServerAdd" }))
                .loading(busy)
                .disabled(self.busy.is_some())
                .on_click(cx.listener(move |this, _, window, cx| this.add(client, window, cx)))
                .into_any_element()
        } else {
            div().w(px(64.)).flex_shrink_0().text_xs().text_color(theme.muted_foreground).child(tr(cx, "settings.agentServerMissing")).into_any_element()
        };
        h_flex()
            .gap_2()
            .items_center()
            .child(div().w(px(88.)).flex_shrink_0().text_sm().child(client.label()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .px_2()
                    .py_1()
                    .rounded(theme.radius)
                    .bg(theme.muted)
                    .font_family(theme.mono_font_family.clone())
                    .text_xs()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(command),
            )
            .child(
                Button::new(SharedString::from(format!("agent-server-copy-{}", client.id())))
                    .ghost()
                    .xsmall()
                    .icon(IconName::Copy)
                    .label(tr(cx, "external.copy"))
                    .on_click(move |_, window, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
                        window.push_notification(Notification::success(tr(cx, "external.copied")), cx);
                    }),
            )
            .child(action)
            .into_any_element()
    }
}

impl Render for AgentServerCard {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let mut body: Vec<AnyElement> = Client::ALL.into_iter().map(|client| self.render_client(client, cx)).collect();
        body.push(v_flex().pt_1().child(div().text_xs().text_color(theme.muted_foreground).child(tr(cx, "settings.agentServerNote"))).into_any_element());
        card(cx, "settings.agentServerTitle", Some("settings.agentServerLead"), body)
    }
}
