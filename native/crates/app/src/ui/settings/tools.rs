//! Tools: the third-party tools Rainy can add. None comes with Rainy; each is downloaded when the user asks and can be
//! removed again: the optional components (the editor's Python and JavaScript/TypeScript tools, PHP).

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, Size, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rainy_carrier::modules::{ModuleError, Phase, State, Status};
use rainy_carrier::ssh::InstallProgress;

use super::heading;
use super::models_extra::{card, notice};
use super::runtime::file_size_text;
use crate::store::modules::{LinuxTools, OFFERED};
use crate::store::{Store, StoreEvent};
use crate::ui::{motion, tr, trf};

/// Lightweight fingerprint of `Store::modules` so unrelated store notifications do not repaint the Tools page.
#[derive(Clone, PartialEq, Eq)]
struct ModulesFingerprint {
    busy: bool,
    linux_tools: LinuxTools,
    target: Option<String>,
    state: State,
    statuses: Option<Result<Vec<Status>, ModuleError>>,
}

impl ModulesFingerprint {
    fn capture(store: &Store) -> Self {
        Self {
            busy: store.modules.busy,
            linux_tools: store.modules.linux_tools.clone(),
            target: store.linux_target().map(|target| target.id().to_owned()),
            state: store.modules.state.clone(),
            statuses: store.modules.statuses.clone(),
        }
    }

    fn matches(&self, store: &Store) -> bool {
        self.busy == store.modules.busy && self.state == store.modules.state && self.statuses == store.modules.statuses
            && self.linux_tools == store.modules.linux_tools && self.target.as_deref() == store.linux_target().map(|target| target.id())
    }
}

pub struct ToolsPage {
    store: Entity<Store>,
    fingerprint: ModulesFingerprint,
    _subscriptions: Vec<Subscription>,
}

impl ToolsPage {
    pub fn new(store: Entity<Store>, cx: &mut Context<Self>) -> Self {
        let fingerprint = ModulesFingerprint::capture(store.read(cx));
        let subscriptions = vec![
            cx.observe(&store, |this, store, cx| {
                let state = store.read(cx);
                if !this.fingerprint.matches(state) {
                    this.fingerprint = ModulesFingerprint::capture(state);
                    cx.notify();
                }
            }),
            cx.subscribe(&store, |_, store, event: &StoreEvent, cx| {
                if matches!(event, StoreEvent::PrefsChanged) {
                    cx.notify();
                }
                if matches!(event, StoreEvent::HostReconnected(_)) {
                    store.update(cx, |store, cx| store.check_linux_tools(false, cx));
                }
            }),
        ];
        store.update(cx, |store, cx| {
            store.refresh_modules(cx);
            store.check_linux_tools(false, cx);
        });
        Self { store, fingerprint, _subscriptions: subscriptions }
    }

    fn linux_tools(&self, cx: &App) -> Option<AnyElement> {
        let state = self.store.read(cx);
        let target = state.linux_target()?;
        let modules = &state.modules;
        let mut line = h_flex().gap_2().items_center().child(div().flex_1().text_sm().child(target.label().to_owned()));
        let mut body = Vec::new();
        match &modules.linux_tools {
            LinuxTools::Checking => line = line.child(motion::spinner(Size::Small, cx)),
            LinuxTools::Ready => line = line.child(div().text_sm().text_color(cx.theme().success).child(tr(cx, "settings.linuxToolsReady"))),
            LinuxTools::Missing | LinuxTools::Failed(_) => {
                let store = self.store.clone();
                line = line.child(
                    Button::new("install-linux-tools")
                        .primary()
                        .small()
                        .disabled(modules.busy || modules.running() || state.rpc.is_none())
                        .label(tr(cx, "settings.linuxToolsInstall"))
                        .on_click(move |_, _, cx| store.update(cx, |store, cx| store.install_linux_tools(cx))),
                );
            }
            LinuxTools::Installing(progress) => {
                let progress = match progress {
                    Some(InstallProgress::Downloading { done, total } | InstallProgress::Uploading { done, total }) if done < total => {
                        let percentage = done.saturating_mul(100) / total;
                        let key = if matches!(progress, Some(InstallProgress::Uploading { .. })) { "settings.linuxToolsUploading" } else { "settings.modulesProgress" };
                        trf(cx, key, &[("progress", &percentage)])
                    }
                    _ => tr(cx, "settings.linuxToolsInstalling"),
                };
                line = line.child(motion::spinner(Size::Small, cx)).child(div().text_xs().child(progress));
            }
        }
        body.push(line.into_any_element());
        if let LinuxTools::Failed(error) = &modules.linux_tools {
            body.push(notice(cx, error.clone().into(), true));
        }
        Some(card(cx, "settings.linuxToolsTitle", Some("settings.linuxToolsHint"), body))
    }

    /// The optional components: each offered module with its size and state, and download, cancel or remove.
    fn render_modules(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let locale = crate::ui::locale(cx);
        let modules = &self.store.read(cx).modules;
        let (state, running, busy, statuses) = (modules.state.clone(), modules.running(), modules.busy, modules.statuses.clone());
        let mut body: Vec<AnyElement> = Vec::new();
        match statuses {
            None => body.push(h_flex().child(motion::spinner(Size::Small, cx)).into_any_element()),
            // Development resources ship no descriptor.
            Some(Err(ModuleError::Unavailable)) => {
                body.push(div().text_xs().text_color(theme.muted_foreground).child(tr(cx, "native.modulesUnavailable")).into_any_element());
            }
            Some(Err(error)) => body.push(notice(cx, crate::boot::module_message(locale, &error).into(), true)),
            Some(Ok(statuses)) => {
                for status in statuses {
                    body.push(self.render_module(&status, &state, running, busy, cx));
                }
            }
        }
        let shown = |module: &Option<String>| module.as_deref().is_none_or(|id| OFFERED.contains(&id));
        if state.phase == Phase::Cancelled && shown(&state.module) {
            body.push(div().text_xs().text_color(theme.muted_foreground).child(tr(cx, "settings.modulesCancelled")).into_any_element());
        }
        if let (Phase::Error, Some(error)) = (state.phase, &state.error)
            && shown(&state.module)
        {
            body.push(notice(cx, crate::boot::module_message(locale, error).into(), true));
        }
        let title = if self.store.read(cx).linux_target().is_some() { "settings.localToolsTitle" } else { "settings.modulesTitle" };
        card(cx, title, Some("settings.modulesNote"), body)
    }

    fn render_module(&self, status: &Status, state: &State, running: bool, busy: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let Some(id) = OFFERED.into_iter().find(|offered| *offered == status.id) else { return div().into_any_element() };
        let (name, hint) = match id {
            "ide-python" => ("settings.moduleIdePython", "settings.moduleIdePythonHint"),
            "ide-web" => ("settings.moduleIdeWeb", "settings.moduleIdeWebHint"),
            "autosci" => ("settings.moduleAutosci", "settings.moduleAutosciHint"),
            _ => ("settings.modulePhp", "settings.modulePhpHint"),
        };
        let active = running && state.module.as_deref() == Some(status.id.as_str());
        let percentage = state.completed_bytes.saturating_mul(100).checked_div(state.total_bytes).unwrap_or(0);
        let line = if active && state.phase == Phase::Installing {
            tr(cx, "settings.modulesInstalling")
        } else if active {
            trf(cx, "settings.modulesProgress", &[("progress", &percentage)])
        } else if status.installed {
            trf(cx, "settings.modulesInstalled", &[("size", &file_size_text(status.unpacked_bytes))])
        } else {
            tr(cx, "settings.modulesNotInstalled")
        };
        let store = self.store.clone();
        let action = if active {
            Button::new(SharedString::from(format!("module-cancel-{id}"))).outline().small().label(tr(cx, "settings.modulesCancel")).on_click(move |_, _, cx| {
                store.update(cx, |store, _| store.cancel_module());
            })
        } else if status.installed {
            Button::new(SharedString::from(format!("module-remove-{id}")))
                .outline()
                .small()
                .label(tr(cx, "settings.modulesRemove"))
                .disabled(busy || running)
                .on_click(move |_, _, cx| store.update(cx, |store, cx| store.remove_module(id, cx)))
        } else {
            Button::new(SharedString::from(format!("module-download-{id}")))
                .primary()
                .small()
                .label(trf(cx, "settings.modulesDownload", &[("size", &file_size_text(status.download_bytes))]))
                .disabled(busy || running)
                .on_click(move |_, _, cx| store.update(cx, |store, cx| store.install_module(id, cx)))
        };
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                h_flex()
                                    .gap_1()
                                    .text_sm()
                                    .child(div().font_semibold().child(tr(cx, name)))
                                    .child(div().text_color(theme.muted_foreground).child(format!("· {}", tr(cx, hint)))),
                            )
                            .child(div().text_xs().text_color(theme.muted_foreground).child(line)),
                    )
                    .child(action),
            )
            .when(active && state.phase == Phase::Downloading, |this| {
                this.child(Progress::new(SharedString::from(format!("module-progress-{id}"))).xsmall().value(percentage as f32))
            })
            .into_any_element()
    }
}

impl Render for ToolsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex().gap_4().child(heading(cx, "settings.navTools", "settings.toolsLead")).children(self.linux_tools(cx)).child(self.render_modules(cx))
    }
}
