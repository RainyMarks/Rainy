//! Research mode of the chat pane (`/research`): autosci, the research pipeline (`crate::research`). It picks a task
//! folder, starts, pauses and continues its runs (processes of their own that keep going when Rainy quits) and shows
//! what a run writes into its folder: the stage, the ideas and their scores, the cost and the latest log lines. Until
//! the optional module is downloaded it offers the download.

use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, Size, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rainy_carrier::modules::{ModuleError, Phase};

use crate::research::{self, Launcher, ResearchError, Saved, Snapshot, Standing};
use crate::store::Store;
use crate::store::modules::AUTOSCI;
use crate::ui::format_bytes_short as file_size_text;
use crate::ui::{motion, tr, trf};

/// How often the shown view reads the run folder.
const POLL: Duration = Duration::from_secs(2);

/// A command the panel waits for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Busy {
    Starting,
    Checking,
    Creating,
}

/// What `init` or `doctor` printed.
struct Output {
    title: &'static str,
    ok: bool,
    text: String,
}

pub struct ResearchView {
    store: Entity<Store>,
    user_data: PathBuf,
    saved: Saved,
    visible: bool,
    /// The Python found for autosci, once looked for.
    launcher: Option<Result<Launcher, ResearchError>>,
    runs: Vec<String>,
    is_task: bool,
    has_models: bool,
    snapshot: Option<Snapshot>,
    /// The run started from this panel and its process, which counts as running before it writes `state.json`.
    launched: Option<(PathBuf, u32)>,
    launched_alive: bool,
    /// An outdated copy of the module was found and this version's was asked for.
    auto_updated: bool,
    busy: Option<Busy>,
    output: Option<Output>,
    error: Option<SharedString>,
    ticker: Option<Task<()>>,
    scroll: ScrollHandle,
}

impl ResearchView {
    pub fn new(store: Entity<Store>, cx: &mut Context<Self>) -> Self {
        let user_data = store.read(cx).paths.user_data.clone();
        let saved = Saved::load(&user_data);
        Self {
            store,
            user_data,
            saved,
            visible: false,
            launcher: None,
            runs: Vec::new(),
            is_task: false,
            has_models: false,
            snapshot: None,
            launched: None,
            launched_alive: false,
            auto_updated: false,
            busy: None,
            output: None,
            error: None,
            ticker: None,
            scroll: ScrollHandle::new(),
        }
    }

    /// The view was shown or hidden: a shown view reads the run folder every two seconds.
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        if visible {
            self.store.update(cx, |store, cx| store.refresh_modules(cx));
            self.refresh(cx);
            self.tick(cx);
        } else {
            self.ticker = None;
        }
    }

    fn tick(&mut self, cx: &mut Context<Self>) {
        self.ticker = Some(cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            cx.background_executor().timer(POLL).await;
            let _ = this.update(cx, |this, cx| {
                if this.visible {
                    this.refresh(cx);
                    this.tick(cx);
                }
            });
        }));
    }

    /// The project folder research mode was opened on: a task folder (it has `task.toml`) becomes the task.
    pub fn adopt(&mut self, folder: &Path, cx: &mut Context<Self>) {
        if self.saved.task.as_deref().map(Path::new) != Some(folder) && research::is_task(folder) {
            self.choose_task(folder.display().to_string(), cx);
        }
    }

    fn task(&self) -> Option<PathBuf> {
        self.saved.task.as_deref().map(PathBuf::from)
    }

    /// The run shown: the one chosen (a new one has no folder yet), else the latest, else `main` for a task that never
    /// ran.
    fn run_name(&self) -> String {
        self.saved.run.clone().or_else(|| self.runs.first().cloned()).unwrap_or_else(|| "main".into())
    }

    fn run_folder(&self) -> Option<PathBuf> {
        Some(self.task()?.join(research::RUNS).join(self.run_name()))
    }

    /// Read the task's runs and the shown run in the background.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(task) = self.task() else {
            if self.snapshot.is_some() || !self.runs.is_empty() {
                self.snapshot = None;
                self.runs.clear();
                cx.notify();
            }
            return;
        };
        let chosen = self.saved.run.clone();
        let launched = self.launched.clone();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let read = cx
                .background_spawn(async move {
                    let runs = research::runs(&task);
                    let run = chosen.or_else(|| runs.first().cloned()).unwrap_or_else(|| "main".into());
                    let folder = task.join(research::RUNS).join(&run);
                    let alive = launched.as_ref().is_some_and(|(started, pid)| *started == folder && research::python_runs(*pid));
                    (runs, research::is_task(&task), research::task_has_models(&task), research::read_run(&folder), alive)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let (runs, is_task, has_models, snapshot, alive) = read;
                if (&this.runs, this.is_task, this.has_models, &this.snapshot, this.launched_alive) != (&runs, is_task, has_models, &snapshot, alive) {
                    (this.runs, this.is_task, this.has_models, this.snapshot, this.launched_alive) = (runs, is_task, has_models, snapshot, alive);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn save(&self) {
        self.saved.save(&self.user_data);
    }

    fn choose_task(&mut self, task: String, cx: &mut Context<Self>) {
        self.saved.choose_task(&task);
        self.save();
        self.snapshot = None;
        self.output = None;
        self.error = None;
        self.refresh(cx);
        cx.notify();
    }

    fn choose_run(&mut self, run: String, cx: &mut Context<Self>) {
        self.saved.run = Some(run);
        self.save();
        self.snapshot = None;
        self.refresh(cx);
        cx.notify();
    }

    fn choose_model(&mut self, model: Option<String>, cx: &mut Context<Self>) {
        self.saved.model = model;
        self.save();
        cx.notify();
    }

    /// Ask for a task folder; `create` writes a task template into it.
    fn pick_folder(&mut self, create: bool, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(tr(cx, if create { "research.newTask" } else { "research.openTask" })),
        });
        cx.spawn_in(window, async move |this: WeakEntity<Self>, cx| {
            let Ok(Ok(Some(paths))) = chosen.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let _ = this.update(cx, |this, cx| {
                this.choose_task(path.display().to_string(), cx);
                if create {
                    this.create_task(cx);
                }
            });
        })
        .detach();
    }

    /// Run a command in the background, holding the panel busy; the Python for autosci is looked for once (again
    /// after a failure).
    fn work<T: Send + 'static>(
        &mut self,
        busy: Busy,
        cx: &mut Context<Self>,
        job: impl FnOnce(Launcher) -> Result<T, ResearchError> + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        if self.busy.is_some() {
            return;
        }
        self.busy = Some(busy);
        self.error = None;
        cx.notify();
        let user_data = self.user_data.clone();
        let known = self.launcher.clone().and_then(Result::ok);
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let (found, result) = cx
                .background_spawn(async move {
                    let found = match known {
                        Some(launcher) => Ok(launcher),
                        None => Launcher::find(&user_data),
                    };
                    let result = found.clone().and_then(job);
                    (found, result)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                this.launcher = Some(found);
                match result {
                    Ok(value) => done(this, value, cx),
                    Err(error) => this.error = Some(error_text(cx, &error)),
                }
                this.refresh(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn create_task(&mut self, cx: &mut Context<Self>) {
        let Some(task) = self.task() else { return };
        self.work(
            Busy::Creating,
            cx,
            move |launcher| launcher.capture(&["init", &task.display().to_string()], &task),
            |this, (ok, text), _| this.output = Some(Output { title: "research.initOutput", ok, text }),
        );
    }

    fn check(&mut self, cx: &mut Context<Self>) {
        let Some(task) = self.task() else { return };
        let model = self.saved.model.clone();
        self.work(
            Busy::Checking,
            cx,
            move |launcher| {
                let task_arg = task.display().to_string();
                let mut args = vec!["doctor", "--backend", "rainy", "--task", task_arg.as_str()];
                if let Some(model) = model.as_deref() {
                    args.extend(["--model", model]);
                }
                launcher.capture(&args, &task)
            },
            |this, (ok, text), _| this.output = Some(Output { title: "research.checkOutput", ok, text }),
        );
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        let Some(task) = self.task() else { return };
        let run = self.run_name();
        let model = self.saved.model.clone();
        let folder = task.join(research::RUNS).join(&run);
        self.saved.run = Some(run.clone());
        self.save();
        self.work(
            Busy::Starting,
            cx,
            move |launcher| launcher.start(&task, &run, model.as_deref()),
            move |this, pid, _| {
                this.launched = Some((folder, pid));
                this.launched_alive = true;
                this.output = None;
            },
        );
    }

    fn pause(&mut self, cx: &mut Context<Self>) {
        let Some(folder) = self.run_folder() else { return };
        if let Err(error) = research::request_pause(&folder) {
            self.error = Some(error_text(cx, &error));
        }
        self.refresh(cx);
        cx.notify();
    }

    fn standing(&self) -> Option<Standing> {
        match &self.snapshot {
            Some(snapshot) => Some(snapshot.standing(self.launched_alive)),
            None if self.launched_alive => Some(Standing::Starting),
            None => None,
        }
    }

    /// The download of the module, until it is installed; `None` once it is.
    fn render_download(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = cx.theme().clone();
        let modules = &self.store.read(cx).modules;
        let statuses = modules.statuses.clone();
        let (state, running, busy) = (modules.state.clone(), modules.running(), modules.busy);
        let status = match &statuses {
            Some(Ok(list)) => list.iter().find(|status| status.id == AUTOSCI).cloned(),
            _ => None,
        };
        if status.as_ref().is_some_and(|status| status.installed) {
            return None;
        }
        if installed(&self.user_data) {
            // The copy an earlier version downloaded keeps working; this version's (a few dozen KB, its version is
            // Rainy's) replaces it in the background, once per start. A build that offers no download uses what is
            // there.
            if status.is_some() && !self.auto_updated && !busy && !running {
                self.auto_updated = true;
                self.store.update(cx, |store, cx| store.install_module(AUTOSCI, cx));
            }
            return None;
        }
        let lead = div().text_sm().text_color(theme.muted_foreground).child(tr(cx, "research.lead"));
        let body: AnyElement = match (&statuses, status) {
            (None, _) => h_flex().child(motion::spinner(Size::Small, cx)).into_any_element(),
            (Some(Err(ModuleError::Unavailable)), _) => div().text_xs().text_color(theme.muted_foreground).child(tr(cx, "native.modulesUnavailable")).into_any_element(),
            (Some(Err(error)), _) => div().text_xs().text_color(theme.danger).child(crate::boot::module_message(crate::ui::locale(cx), error)).into_any_element(),
            (Some(Ok(_)), None) => div().text_xs().text_color(theme.muted_foreground).child(tr(cx, "research.notOffered")).into_any_element(),
            (Some(Ok(_)), Some(status)) => {
                let active = running && state.module.as_deref() == Some(AUTOSCI);
                let percentage = state.completed_bytes.saturating_mul(100).checked_div(state.total_bytes).unwrap_or(0);
                let store = self.store.clone();
                let button = if active {
                    Button::new("research-download-cancel").outline().small().label(tr(cx, "settings.modulesCancel")).on_click(move |_, _, cx| store.update(cx, |store, _| store.cancel_module()))
                } else {
                    Button::new("research-download")
                        .primary()
                        .small()
                        .label(trf(cx, "settings.modulesDownload", &[("size", &file_size_text(status.download_bytes))]))
                        .disabled(busy || running)
                        .on_click(move |_, _, cx| store.update(cx, |store, cx| store.install_module(AUTOSCI, cx)))
                };
                let failed = (state.phase == Phase::Error && state.module.as_deref() == Some(AUTOSCI)).then(|| state.error.clone()).flatten();
                v_flex()
                    .gap_2()
                    .child(h_flex().child(button))
                    .when(active, |this| this.child(Progress::new("research-download-progress").xsmall().value(percentage as f32)))
                    .when_some(failed, |this, error| {
                        this.child(div().text_xs().text_color(theme.danger).child(crate::boot::module_message(crate::ui::locale(cx), &error)))
                    })
                    .into_any_element()
            }
        };
        Some(v_flex().gap_3().child(div().text_base().font_semibold().child(tr(cx, "research.title"))).child(lead).child(body).into_any_element())
    }

    fn render_task(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let view = cx.entity().downgrade();
        let name: SharedString = match self.task() {
            Some(task) => task.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_else(|| task.display().to_string()).into(),
            None => tr(cx, "research.noTask"),
        };
        let recent = self.saved.tasks.clone();
        let current = self.saved.task.clone();
        let busy = self.busy.is_some();
        let picker = Button::new("research-task").outline().small().label(name).dropdown_caret(true).disabled(busy).dropdown_menu(move |mut menu, _, cx| {
            for task in &recent {
                let (view, task) = (view.clone(), task.clone());
                menu = menu.item(PopupMenuItem::new(task.clone()).checked(current.as_deref() == Some(task.as_str())).on_click(move |_, _, cx| {
                    let _ = view.update(cx, |this, cx| this.choose_task(task.clone(), cx));
                }));
            }
            if !recent.is_empty() {
                menu = menu.separator();
            }
            let open = view.clone();
            let create = view.clone();
            menu.item(PopupMenuItem::new(tr(cx, "research.openTask")).on_click(move |_, window, cx| {
                let _ = open.update(cx, |this, cx| this.pick_folder(false, window, cx));
            }))
            .item(PopupMenuItem::new(tr(cx, "research.newTask")).on_click(move |_, window, cx| {
                let _ = create.update(cx, |this, cx| this.pick_folder(true, window, cx));
            }))
        });
        let task = self.task();
        let folder_actions = task.clone().map(|task| {
            let toml = task.join("task.toml");
            let reveal = task.clone();
            h_flex()
                .gap_1()
                .child(Button::new("research-reveal-task").ghost().xsmall().label(tr(cx, "research.openFolder")).on_click(move |_, _, cx| cx.open_with_system(&reveal)))
                .when(self.is_task, |this| {
                    this.child(Button::new("research-edit-task").ghost().xsmall().label(tr(cx, "research.editTask")).on_click(move |_, _, cx| cx.open_with_system(&toml)))
                })
        });
        let missing = task.is_some() && !self.is_task;
        v_flex()
            .gap_2()
            .child(h_flex().gap_2().items_center().child(div().w(px(44.)).flex_shrink_0().text_xs().text_color(theme.muted_foreground).child(tr(cx, "research.task"))).child(picker))
            .when_some(task.clone(), |this, task| this.child(div().text_xs().text_color(theme.muted_foreground).truncate().child(task.display().to_string())))
            .children(folder_actions)
            .when(missing, |this| {
                this.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(div().flex_1().min_w_0().text_xs().text_color(theme.warning).child(tr(cx, "research.notATask")))
                        .child(
                            Button::new("research-init")
                                .outline()
                                .xsmall()
                                .label(tr(cx, "research.createHere"))
                                .loading(self.busy == Some(Busy::Creating))
                                .disabled(busy)
                                .on_click(cx.listener(|this, _, _, cx| this.create_task(cx))),
                        ),
                )
            })
            .into_any_element()
    }

    fn render_controls(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let view = cx.entity().downgrade();
        let standing = self.standing();
        let running = matches!(standing, Some(Standing::Running | Standing::Pausing | Standing::Starting));
        let run = self.run_name();
        let mut runs = self.runs.clone();
        if !runs.contains(&run) {
            runs.insert(0, run.clone());
        }
        let busy = self.busy.is_some();
        let run_picker = {
            let view = view.clone();
            let current = run.clone();
            Button::new("research-run").outline().small().label(run.clone()).dropdown_caret(true).disabled(busy).dropdown_menu(move |mut menu, _, cx| {
                for name in &runs {
                    let (view, name) = (view.clone(), name.clone());
                    menu = menu.item(PopupMenuItem::new(name.clone()).checked(name == current).on_click(move |_, _, cx| {
                        let _ = view.update(cx, |this, cx| this.choose_run(name.clone(), cx));
                    }));
                }
                if !runs.is_empty() {
                    menu = menu.separator();
                }
                let view = view.clone();
                menu.item(PopupMenuItem::new(tr(cx, "research.newRun")).on_click(move |_, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        let Some(task) = this.task() else { return };
                        let name = research::new_run_name(&task);
                        this.choose_run(name, cx);
                    });
                }))
            })
        };
        let models: Vec<String> = self.store.read(cx).models.as_ref().map(|status| status.models.iter().map(|model| format!("{}/{}", model.provider, model.model)).collect()).unwrap_or_default();
        let chosen = self.saved.model.clone();
        let task_models = if self.has_models { tr(cx, "research.modelFromTask") } else { tr(cx, "research.modelDefault") };
        let model_label: SharedString = chosen.clone().map(SharedString::from).unwrap_or_else(|| task_models.clone());
        let model_picker = Button::new("research-model").outline().small().label(model_label).dropdown_caret(true).disabled(busy || running).dropdown_menu(move |mut menu, _, _| {
            let none = view.clone();
            menu = menu.item(PopupMenuItem::new(task_models.clone()).checked(chosen.is_none()).on_click(move |_, _, cx| {
                let _ = none.update(cx, |this, cx| this.choose_model(None, cx));
            }));
            menu = menu.separator();
            for model in &models {
                let (view, model) = (view.clone(), model.clone());
                menu = menu.item(PopupMenuItem::new(model.clone()).checked(chosen.as_deref() == Some(model.as_str())).on_click(move |_, _, cx| {
                    let _ = view.update(cx, |this, cx| this.choose_model(Some(model.clone()), cx));
                }));
            }
            menu
        });
        let continuing = self.snapshot.is_some();
        let primary = if running {
            Button::new("research-pause")
                .outline()
                .small()
                .label(tr(cx, if standing == Some(Standing::Pausing) { "research.pausing" } else { "research.pause" }))
                .disabled(standing != Some(Standing::Running))
                .on_click(cx.listener(|this, _, _, cx| this.pause(cx)))
        } else {
            Button::new("research-start")
                .primary()
                .small()
                .label(tr(cx, if continuing { "research.continue" } else { "research.start" }))
                .loading(self.busy == Some(Busy::Starting))
                .disabled(busy || !self.is_task || standing == Some(Standing::Done))
                .on_click(cx.listener(|this, _, _, cx| this.start(cx)))
        };
        let check = Button::new("research-check")
            .ghost()
            .small()
            .label(tr(cx, "research.check"))
            .tooltip(tr(cx, "research.checkHint"))
            .loading(self.busy == Some(Busy::Checking))
            .disabled(busy || !self.is_task)
            .on_click(cx.listener(|this, _, _, cx| this.check(cx)));
        let label = |key: &str| div().w(px(44.)).flex_shrink_0().text_xs().text_color(theme.muted_foreground).child(tr(cx, key));
        v_flex()
            .gap_2()
            .child(h_flex().gap_2().items_center().child(label("research.run")).child(run_picker))
            .child(h_flex().gap_2().items_center().child(label("research.model")).child(div().min_w_0().child(model_picker)))
            .child(h_flex().gap_2().items_center().child(primary).child(check))
            .into_any_element()
    }

    fn render_status(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = cx.theme().clone();
        let standing = self.standing()?;
        let snapshot = self.snapshot.as_ref();
        let (key, color) = match standing {
            Standing::Starting => ("research.standingStarting", theme.muted_foreground),
            Standing::Running => ("research.standingRunning", theme.success),
            Standing::Pausing => ("research.standingPausing", theme.warning),
            Standing::Done => ("research.standingDone", theme.success),
            Standing::Paused => (
                match snapshot.and_then(|snapshot| snapshot.outcome.as_ref()).map(|outcome| outcome.status.as_str()) {
                    Some("paused_budget") => "research.standingBudget",
                    Some("paused_error") => "research.standingError",
                    Some("stopped") => "research.standingStopped",
                    _ => "research.standingPaused",
                },
                theme.warning,
            ),
            Standing::Interrupted => ("research.standingInterrupted", theme.danger),
        };
        let mut rows: Vec<AnyElement> = vec![
            h_flex()
                .gap_2()
                .items_center()
                .child(div().size(px(7.)).rounded_full().bg(color).flex_shrink_0())
                .child(div().text_sm().font_semibold().child(tr(cx, key)))
                .when_some(snapshot.map(|snapshot| snapshot.stage.clone()).filter(|stage| !stage.is_empty() && stage != "start"), |this, stage| {
                    this.child(div().min_w_0().truncate().text_sm().text_color(theme.muted_foreground).child(format!("· {stage}")))
                })
                .into_any_element(),
        ];
        let Some(snapshot) = snapshot else { return Some(v_flex().gap_1().children(rows).into_any_element()) };
        if let Some(reason) = snapshot.outcome.as_ref().map(|outcome| outcome.reason.clone()).filter(|reason| !reason.is_empty() && standing == Standing::Paused) {
            rows.push(div().text_xs().text_color(theme.muted_foreground).child(reason).into_any_element());
        }
        let tokens = format!("{:.2}M", snapshot.tokens / 1e6);
        let cost = format!("${:.2}", snapshot.cost_usd);
        let mut spent = trf(cx, "research.spent", &[("cost", &cost), ("tokens", &tokens), ("count", &snapshot.calls)]).to_string();
        if snapshot.unpriced {
            spent.push_str(&tr(cx, "research.unpriced"));
        }
        rows.push(div().text_xs().text_color(theme.muted_foreground).child(spent).into_any_element());
        if let Some(metric) = &snapshot.metric {
            let best = snapshot.best.as_ref().and_then(|best| snapshot.ideas.iter().find(|idea| idea.id == *best));
            let baseline = snapshot.baseline.map_or_else(|| "—".to_owned(), score);
            let best_text = best.and_then(|idea| idea.score.map(|value| format!("{} {}", idea.id, score(value)))).unwrap_or_else(|| "—".into());
            rows.push(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(trf(cx, "research.metric", &[("metric", metric), ("baseline", &baseline), ("best", &best_text)]))
                    .into_any_element(),
            );
        }
        let actions = h_flex()
            .gap_1()
            .when_some(self.run_folder(), |this, folder| {
                this.child(Button::new("research-reveal-run").ghost().xsmall().label(tr(cx, "research.openRun")).on_click(move |_, _, cx| cx.open_with_system(&folder)))
            })
            .when_some(snapshot.summary.clone(), |this, summary| {
                this.child(Button::new("research-summary").ghost().xsmall().label(tr(cx, "research.openSummary")).on_click(move |_, _, cx| cx.open_with_system(&summary)))
            });
        rows.push(actions.into_any_element());
        if standing == Standing::Interrupted && !snapshot.console.is_empty() {
            rows.push(section_title(cx, "research.console"));
            rows.push(log_block(&snapshot.console, cx));
        }
        Some(v_flex().gap_1().children(rows).into_any_element())
    }

    fn render_ideas(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let snapshot = self.snapshot.as_ref().filter(|snapshot| !snapshot.ideas.is_empty())?;
        let theme = cx.theme().clone();
        let rows = snapshot.ideas.iter().map(|idea| {
            let (key, color) = match idea.status.as_str() {
                "good" => ("research.ideaGood", theme.success),
                "bad" => ("research.ideaBad", theme.muted_foreground),
                "violation" => ("research.ideaViolation", theme.danger),
                "duplicate" => ("research.ideaDuplicate", theme.muted_foreground),
                _ => ("research.ideaPending", theme.muted_foreground),
            };
            let value = idea.score.map(|value| if idea.full { score(value) } else { format!("{}*", score(value)) }).unwrap_or_default();
            let best = snapshot.best.as_deref() == Some(idea.id.as_str());
            h_flex()
                .gap_2()
                .items_center()
                .text_xs()
                .child(div().w(px(52.)).flex_shrink_0().truncate().when(best, |this| this.font_semibold()).child(idea.id.clone()))
                .child(div().w(px(40.)).flex_shrink_0().text_color(color).child(tr(cx, key)))
                .child(div().flex_1().min_w_0().truncate().child(idea.title.clone()))
                .child(div().flex_shrink_0().text_color(theme.muted_foreground).child(value))
        });
        Some(
            v_flex()
                .gap_1()
                .child(section_title(cx, "research.ideas"))
                .children(rows)
                .when(snapshot.ideas.iter().any(|idea| idea.score.is_some() && !idea.full), |this| {
                    this.child(div().text_xs().text_color(theme.muted_foreground).child(tr(cx, "research.subsetNote")))
                })
                .into_any_element(),
        )
    }

    fn render_output(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let output = self.output.as_ref()?;
        let theme = cx.theme().clone();
        let lines: Vec<String> = output.text.lines().map(str::to_owned).collect();
        Some(
            v_flex()
                .gap_1()
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(div().flex_1().text_xs().font_semibold().text_color(if output.ok { theme.foreground } else { theme.danger }).child(tr(cx, output.title)))
                        .child(Button::new("research-output-close").ghost().xsmall().label(tr(cx, "research.hide")).on_click(cx.listener(|this, _, _, cx| {
                            this.output = None;
                            cx.notify();
                        }))),
                )
                .child(log_block(&lines, cx))
                .into_any_element(),
        )
    }

    fn render_hint(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let python = match &self.launcher {
            Some(Ok(launcher)) => trf(cx, "research.python", &[("version", &launcher.version), ("path", &launcher.python.display())]),
            _ => tr(cx, "research.pythonUnknown"),
        };
        v_flex()
            .gap_1()
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(python)
            .child(tr(cx, "research.experimentPython"))
            .child(tr(cx, "research.safety"))
            .into_any_element()
    }
}

impl Render for ResearchView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let mut body: Vec<AnyElement> = Vec::new();
        match self.render_download(cx) {
            Some(download) => body.push(download),
            None => {
                body.push(self.render_task(cx));
                if self.task().is_some() {
                    body.push(self.render_controls(cx));
                }
                if let Some(error) = &self.error {
                    body.push(div().text_xs().text_color(theme.danger).child(error.clone()).into_any_element());
                }
                body.extend(self.render_output(cx));
                body.extend(self.render_status(cx));
                body.extend(self.render_ideas(cx));
                if let Some(snapshot) = self.snapshot.as_ref().filter(|snapshot| !snapshot.log.is_empty()) {
                    body.push(v_flex().gap_1().child(section_title(cx, "research.log")).child(log_block(&snapshot.log, cx)).into_any_element());
                }
                body.push(self.render_hint(cx));
            }
        }
        v_flex().id("research-panel").size_full().overflow_y_scroll().track_scroll(&self.scroll).p_3().gap_4().children(body)
    }
}

fn section_title(cx: &App, key: &str) -> AnyElement {
    div().pt_1().text_xs().font_semibold().text_color(cx.theme().muted_foreground).child(tr(cx, key)).into_any_element()
}

/// Log lines in the code font, wrapped.
fn log_block(lines: &[String], cx: &App) -> AnyElement {
    let theme = cx.theme();
    v_flex()
        .p_2()
        .rounded(theme.radius)
        .bg(theme.muted)
        .font_family(theme.mono_font_family.clone())
        .text_xs()
        .children(lines.iter().map(|line| div().whitespace_normal().child(line.clone())))
        .into_any_element()
}

/// A metric with up to four significant decimals.
fn score(value: f64) -> String {
    let text = format!("{value:.4}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

fn error_text(cx: &App, error: &ResearchError) -> SharedString {
    match error {
        ResearchError::NoPython => tr(cx, "research.noPython"),
        ResearchError::OldPython(version) => trf(cx, "research.oldPython", &[("version", version)]),
        ResearchError::NoTask => tr(cx, "research.notATask"),
        ResearchError::Io(detail) => trf(cx, "research.failed", &[("error", detail)]),
    }
}

/// Whether the module's files are there, for a build that cannot list its modules.
fn installed(user_data: &Path) -> bool {
    research::module_folder(user_data).join("autosci").join("__main__.py").is_file()
}

#[cfg(test)]
mod tests {
    use ::core::prelude::v1::test;

    use super::score;

    #[test]
    fn scores_read_short() {
        assert_eq!(score(0.9), "0.9");
        assert_eq!(score(0.93456), "0.9346");
        assert_eq!(score(12.0), "12");
    }
}
