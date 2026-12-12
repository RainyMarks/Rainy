//! Optional components in Settings → Tools (3.x `OptionalModules.tsx` and the `rainy:modules-*` handlers): which
//! modules this version offers, whether they are installed, and their download, cancellation and removal.

use std::sync::Arc;

use gpui_kit::*;
use rainy_carrier::ExecutionTarget;
use rainy_carrier::modules::{ModuleError, Modules, Phase, State, Status};
use rainy_carrier::ssh::InstallProgress;
use rainy_protocol::ToolsStatus;
use serde_json::json;

use super::Store;
use crate::{boot, i18n};

/// The modules Settings offers.
/// The editor's Python tools, its JavaScript and TypeScript tools, PHP, and autosci (the research pipeline).
pub const OFFERED: [&str; 4] = ["ide-python", "ide-web", "php", AUTOSCI];
/// The research pipeline (`autosci/` in the repository), run by the research panel.
pub const AUTOSCI: &str = "autosci";

/// A downloaded archive on Windows says nothing about availability on the selected Linux target.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum LinuxTools {
    #[default]
    Checking,
    Missing,
    Installing(Option<InstallProgress>),
    Ready,
    Failed(String),
}

fn tools_ready(status: &ToolsStatus) -> bool {
    status.platform == "linux" && ["ruff", "ty", "typescript", "debugpy", "js-debug"].iter().all(|name| {
        status.tools.iter().any(|tool| tool.name == *name && tool.ready)
    })
}

/// The modules as the settings page shows them.
pub struct OptionalModules {
    pub manager: Arc<Modules>,
    /// The installed resources were accepted, so the descriptor may be read.
    ready: bool,
    /// The offered modules once read, or why they cannot be.
    pub statuses: Option<Result<Vec<Status>, ModuleError>>,
    /// The latest operation.
    pub state: State,
    /// A download or removal started on the page has not finished.
    pub busy: bool,
    pub linux_tools: LinuxTools,
    linux_check: u64,
}

impl OptionalModules {
    pub fn new(manager: Arc<Modules>) -> Self {
        Self { manager, ready: false, statuses: None, state: State::default(), busy: false, linux_tools: LinuxTools::Checking, linux_check: 0 }
    }

    /// Whether a module is downloading or being unpacked.
    pub fn running(&self) -> bool {
        matches!(self.state.phase, Phase::Downloading | Phase::Installing)
    }
}

impl Store {
    pub fn linux_target(&self) -> Option<&ExecutionTarget> {
        self.target.as_ref().filter(|target| !matches!(target, ExecutionTarget::Windows { .. }))
    }

    /// Only inspect development tools when the settings page is requested, and after an explicit install.
    pub fn check_linux_tools(&mut self, just_installed: bool, cx: &mut Context<Self>) {
        if self.linux_target().is_none() || (self.modules.busy && matches!(self.modules.linux_tools, LinuxTools::Installing(_))) {
            return;
        }
        self.modules.linux_tools = LinuxTools::Checking;
        self.modules.linux_check = self.modules.linux_check.wrapping_add(1);
        let (generation, check) = (self.host_generation, self.modules.linux_check);
        let call = self.call("ide", json!({ "op": "tools.status" }));
        let locale = self.locale();
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Store>, cx: &mut AsyncApp| {
            let status = call.await.map_err(|error| i18n::error_text(locale, &error))
                .and_then(|value| serde_json::from_value::<ToolsStatus>(value).map_err(|error| error.to_string()));
            let _ = this.update(cx, |store, cx| {
                if store.host_generation != generation || store.modules.linux_check != check {
                    return;
                }
                store.modules.linux_tools = match status {
                    Ok(status) if tools_ready(&status) => {
                        if just_installed {
                            cx.defer(|cx| super::language::LanguageServers::global(cx).update(cx, |servers, cx| servers.retry_missing_tools(cx)));
                        }
                        LinuxTools::Ready
                    }
                    Ok(_) if just_installed => LinuxTools::Failed(i18n::text(locale, "settings.linuxToolsIncomplete").to_owned()),
                    Ok(_) => LinuxTools::Missing,
                    Err(error) => LinuxTools::Failed(error),
                };
                cx.notify();
            });
        })
        .detach();
    }

    pub fn install_linux_tools(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.linux_target().cloned() else { return };
        if !self.modules.ready || self.modules.busy || self.modules.running() || self.rpc.is_none() {
            return;
        }
        let generation = self.host_generation;
        let askpass = if matches!(target, ExecutionTarget::Ssh { .. }) { self.ensure_askpass() } else { None };
        let (paths, manager) = (self.paths.clone(), self.modules.manager.clone());
        self.modules.busy = true;
        self.modules.linux_check = self.modules.linux_check.wrapping_add(1);
        self.modules.linux_tools = LinuxTools::Installing(None);
        cx.notify();
        let (tx, rx) = async_channel::bounded(1);
        cx.spawn(async move |this: WeakEntity<Store>, cx: &mut AsyncApp| {
            while let Ok(progress) = rx.recv().await {
                let _ = this.update(cx, |store, cx| {
                    if store.host_generation == generation && matches!(store.modules.linux_tools, LinuxTools::Installing(_)) {
                        store.modules.linux_tools = LinuxTools::Installing(Some(progress));
                        cx.notify();
                    }
                });
            }
        })
        .detach();
        cx.spawn(async move |this: WeakEntity<Store>, cx: &mut AsyncApp| {
            let result = cx.background_spawn(async move {
                boot::install_linux_tools(&paths, &target, askpass.as_ref(), &manager, &|progress| { let _ = tx.try_send(progress); })
            }).await;
            let _ = this.update(cx, |store, cx| {
                store.modules.busy = false;
                if generation != store.host_generation {
                    store.check_linux_tools(false, cx);
                } else if let Err(error) = result {
                    store.modules.linux_tools = LinuxTools::Failed(format!("{error:#}"));
                } else {
                    store.check_linux_tools(true, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The installed resources were accepted: the modules can be listed.
    pub(super) fn modules_ready(&mut self, cx: &mut Context<Self>) {
        self.modules.ready = true;
        self.refresh_modules(cx);
    }

    /// A module operation published its state.
    pub(super) fn module_state(&mut self, state: State, cx: &mut Context<Self>) {
        let complete = state.phase == Phase::Complete;
        let tools = state.module.as_deref().is_some_and(|id| id.starts_with("ide-"));
        self.modules.state = state;
        if complete {
            self.refresh_modules(cx);
            // The editor's tools are looked up when needed: files waiting for them get their language service now. After
            // this update of the store: opening a document reads it.
            if tools {
                cx.defer(|cx| super::language::LanguageServers::global(cx).update(cx, |servers, cx| servers.retry_missing_tools(cx)));
            }
        }
        cx.notify();
    }

    /// Read which offered modules are installed.
    pub fn refresh_modules(&mut self, cx: &mut Context<Self>) {
        if !self.modules.ready {
            return;
        }
        let manager = self.modules.manager.clone();
        cx.spawn(async move |this: WeakEntity<Store>, cx: &mut AsyncApp| {
            let statuses = cx
                .background_spawn(async move { manager.status().map(|list| list.into_iter().filter(|status| OFFERED.contains(&status.id.as_str())).collect()) })
                .await;
            let _ = this.update(cx, |store, cx| {
                store.modules.statuses = Some(statuses);
                cx.notify();
            });
        })
        .detach();
    }

    /// Download, verify and unpack a module; its progress arrives as published states.
    pub fn install_module(&mut self, id: &'static str, cx: &mut Context<Self>) {
        let manager = self.modules.manager.clone();
        self.run_module(id, cx, move || manager.install(id, &|_, _| {}));
    }

    /// Delete an installed module.
    pub fn remove_module(&mut self, id: &'static str, cx: &mut Context<Self>) {
        let manager = self.modules.manager.clone();
        self.run_module(id, cx, move || manager.remove(id));
    }

    /// Stop the running download; what was downloaded is kept for the next attempt.
    pub fn cancel_module(&mut self) {
        self.modules.manager.cancel();
    }

    fn run_module(&mut self, id: &'static str, cx: &mut Context<Self>, operation: impl FnOnce() -> Result<(), ModuleError> + Send + 'static) {
        if !self.modules.ready || self.modules.busy {
            return;
        }
        self.modules.busy = true;
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Store>, cx: &mut AsyncApp| {
            let result = cx.background_spawn(async move { operation() }).await;
            let _ = this.update(cx, |store, cx| {
                store.modules.busy = false;
                // Also failures the operation does not publish: a removal, or another download running.
                if let Err(error) = result
                    && !error.cancelled()
                {
                    log::warn!("The component {id} was not changed: {error}");
                    store.modules.state = State { phase: Phase::Error, module: Some(id.to_owned()), error: Some(error), ..State::default() };
                }
                store.refresh_modules(cx);
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::{ToolsStatus, tools_ready};

    #[test]
    fn linux_development_tools_require_the_complete_target_kit() {
        let mut status: ToolsStatus = serde_json::from_value(serde_json::json!({
            "platform": "linux",
            "tools": [
                {"name":"ruff", "ready":true}, {"name":"ty", "ready":true}, {"name":"typescript", "ready":true},
                {"name":"js-debug", "ready":true}, {"name":"debugpy", "ready":true}, {"name":"gcc", "ready":false}
            ]
        })).unwrap();
        assert!(tools_ready(&status));
        status.tools[1].ready = false;
        assert!(!tools_ready(&status));
        status.tools.remove(1);
        assert!(!tools_ready(&status));
    }
}
