//! Commands available from the workbench title bar.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::json;

use crate::store::Store;
use crate::store::ide::Ide;
use crate::ui::agent::{AgentMode, IdeMode, Mode, ToggleSidebar};
use crate::ui::ide::{
    AttachFolder, CheckUpdates, CompareWithSaved, ExportHtml, ExportPdf, FindInChat, FindReferences, FocusEditor, FormatDocument, GitRefresh, GoToLine, MarkdownFocus,
    MarkdownSource, MarkdownTypewriter, RenameSymbol, SaveAll, SearchHistory, SendSelection, ShowOutline, ShowProblems, ToggleAgent, ToggleChatOutline, ToggleFiles,
};
use crate::ui::settings::Section;
use crate::ui::ide::{
    AiEditSelection, CloseFile, DebugFile, FindInFiles, NewChat, OpenFile, OpenFolder, OpenRuntimeSettings, OpenSettings, QuickOpen,
    ReplaceInFiles, StepOver, StepInto, StepOut, ZoomIn, ZoomOut, ZoomReset, RunFile, RunProfiles, SaveFile, ShowExplorer, ShowSourceControl, StopRun, ToggleBreakpoint, ToggleFullscreenFocus, ToggleTerminal,
};
use crate::ui::{tr, trf};
use rainy_carrier::{ExecutionTarget, ssh, targets};

type Run = Rc<dyn Fn(&mut Window, &mut App)>;

struct Command {
    category: SharedString,
    label: SharedString,
    keys: &'static str,
    enabled: bool,
    run: Run,
}

/// A command that dispatches an action to the focused part of the window.
fn action(action: impl Action + Clone) -> Run {
    Rc::new(move |window, cx| window.dispatch_action(action.boxed_clone(), cx))
}

/// A command that opens the settings at a section.
fn settings(section: Section) -> Run {
    Rc::new(move |window, cx| {
        if let Some(workbench) = cx.try_global::<crate::ui::workbench::WorkbenchHandle>().and_then(|handle| handle.0.upgrade()) {
            workbench.update(cx, |workbench, cx| workbench.open_settings(section, window, cx));
        }
    })
}

fn prefs(patch: serde_json::Value) -> Run {
    Rc::new(move |window, cx| crate::ui::settings::set_prefs(patch.clone(), window, cx))
}

#[derive(Clone, PartialEq, Eq)]
struct TargetSnapshot {
    local: Vec<ExecutionTarget>,
    ssh: Vec<(ExecutionTarget, String)>,
}

const TARGET_CACHE_TTL: Duration = Duration::from_secs(15);

static TARGET_CACHE: OnceLock<Mutex<Option<(Instant, TargetSnapshot)>>> = OnceLock::new();

fn cached_targets() -> (Option<TargetSnapshot>, bool) {
    let lock = TARGET_CACHE.get_or_init(|| Mutex::new(None));
    let guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    match guard.as_ref() {
        Some((at, snap)) => (Some(snap.clone()), at.elapsed() < TARGET_CACHE_TTL),
        None => (None, false),
    }
}

fn load_target_snapshot(desktop_settings: PathBuf) -> TargetSnapshot {
    let desktop_prefs = targets::read_preferences(&desktop_settings).unwrap_or_default();
    let mut local = vec![ExecutionTarget::windows()];
    local.extend(targets::wsl_distributions());
    let summaries = ssh::config_host_summaries();
    let ssh = ssh::hosts(&desktop_prefs)
        .into_iter()
        .map(|host| {
            let target = host.target;
            let alias = match &target {
                ExecutionTarget::Ssh { destination, .. } => destination.as_str(),
                _ => target.label(),
            };
            let detail = summaries
                .iter()
                .find(|s| s.alias == alias)
                .and_then(|s| s.host_name.as_deref())
                .map(|hn| format!("{} ({hn})", target.label()))
                .unwrap_or_else(|| target.label().to_owned());
            (target, detail)
        })
        .collect();
    TargetSnapshot { local, ssh }
}

fn append_target_commands(list: &mut Vec<Command>, snapshot: &TargetSnapshot, cx: &App) {
    let store = Store::global(cx);
    let current_id = store.read(cx).target.as_ref().map(|t| t.id().to_owned());
    let category = tr(cx, "app.catSettings");
    for target in &snapshot.local {
        let is_current = current_id.as_deref() == Some(target.id());
        let label = trf(cx, "ssh.paletteSwitchTarget", &[("target", &target.label())]);
        let store_c = store.clone();
        let target_c = target.clone();
        list.push(Command {
            category: category.clone(),
            label,
            keys: "",
            enabled: !is_current,
            run: Rc::new(move |window, cx| crate::ui::workbench::confirm_switch(store_c.clone(), target_c.clone(), window, cx)),
        });
    }
    for (target, detail) in &snapshot.ssh {
        let is_current = current_id.as_deref() == Some(target.id());
        let label = trf(cx, "ssh.paletteConnectSsh", &[("target", detail)]);
        let store_c = store.clone();
        let target_c = target.clone();
        list.push(Command {
            category: category.clone(),
            label,
            keys: "",
            enabled: !is_current,
            run: Rc::new(move |window, cx| crate::ui::workbench::confirm_switch(store_c.clone(), target_c.clone(), window, cx)),
        });
    }
}

fn commands(cx: &App, targets: Option<&TargetSnapshot>) -> Vec<Command> {
    let ide = Ide::global(cx);
    let ide = ide.read(cx);
    let workspace = ide.workspace.is_some();
    let editing = ide.active.as_ref().and_then(|key| ide.files.get(key)).is_some_and(|file| file.editor.is_some());
    let has_file = ide.active.is_some();
    let single = ide.active.as_deref().is_some_and(|key| ide.single_file(key).is_some());
    let markdown = ide.active.as_ref().and_then(|key| ide.files.get(key)).is_some_and(|file| {
        file.editor.is_some() && crate::ui::ide::viewers::preview_kind(&file.document.path) == Some("markdown")
    });
    let code = editing && !markdown;
    let selection = crate::ui::ide::editor_commands::active_editor(cx).is_some_and(|(_, editor)| !editor.read(cx).selected_range().is_empty());
    let any_dirty = ide.files.values().any(|file| file.dirty);
    let php = !single && ide.run_target(ide.active.as_deref()).is_some_and(|(configuration, _)| configuration["language"] == "php");
    let prefs_now = Store::global(cx).read(cx).prefs.clone();
    let has_chat = Store::global(cx).read(cx).selected.as_ref().is_some_and(|id| rainy_protocol::team_key(id).is_none());
    let locale = if crate::ui::locale(cx) == crate::i18n::Locale::Zh { "en" } else { "zh" };
    let mode = cx.try_global::<crate::ui::workbench::WorkbenchHandle>().and_then(|handle| handle.0.upgrade()).map(|workbench| workbench.read(cx).mode());
    let agent = mode == Some(Mode::Agent);
    let entry = |category: &str, label: SharedString, keys: &'static str, enabled: bool, run: Run| Command {
        category: tr(cx, &format!("app.{category}")),
        label,
        keys,
        enabled,
        run,
    };
    let mut list = vec![
        entry("catFile", tr(cx, "agent.openPicker"), "", true, action(OpenFolder)),
        entry("catFile", tr(cx, "ide.ideOpenFile"), "", true, action(OpenFile)),
        entry("catFile", tr(cx, "ide.ideAddFolder"), "", workspace, action(AttachFolder)),
        entry("catFile", tr(cx, "ide.ideQuickOpen"), "", workspace, action(QuickOpen)),
        entry("catFile", tr(cx, "ide.ideSave"), "", editing, action(SaveFile)),
        entry("catFile", tr(cx, "ide.ideSaveAll"), "", any_dirty, action(SaveAll)),
        entry("catFile", tr(cx, "app.cmdCloseEditor"), "", has_file, action(CloseFile)),
        entry("catFile", tr(cx, "viewers.exportPdf"), "", markdown, action(ExportPdf)),
        entry("catFile", tr(cx, "viewers.exportHtml"), "", markdown, action(ExportHtml)),
        entry("catView", tr(cx, "ide.ideOutline"), "", true, action(ShowOutline)),
        entry("catView", tr(cx, "app.cmdFullscreenFocus"), "F11", true, action(ToggleFullscreenFocus)),
        entry("catView", tr(cx, "app.zoomIn"), "", true, action(ZoomIn)),
        entry("catView", tr(cx, "app.zoomOut"), "", true, action(ZoomOut)),
        entry("catView", tr(cx, "app.zoomReset"), "", true, action(ZoomReset)),
        entry("catView", tr(cx, "viewers.toggleSourceMode"), "", markdown, action(MarkdownSource)),
        entry("catView", tr(cx, "viewers.focusMode"), "", markdown, action(MarkdownFocus)),
        entry("catView", tr(cx, "viewers.typewriterMode"), "", markdown, action(MarkdownTypewriter)),
        entry("catEdit", tr(cx, "ide.ideFind"), "", code, action(gpui_kit::component::input::Search)),
        entry("catEdit", tr(cx, "ide.ideReplace"), "", code, action(gpui_kit::component::input::Replace)),
        entry("catEdit", tr(cx, "ide.ideGoLine"), "", editing, action(GoToLine)),
        entry("catEdit", tr(cx, "ide.ideFormat"), "", code && !single, action(FormatDocument)),
        entry("catEdit", tr(cx, "ide.ideCompare"), "", editing, action(CompareWithSaved)),
        entry("catEdit", tr(cx, "ide.ideGotoDefinition"), "", code && !single, action(gpui_kit::component::input::GoToDefinition)),
        entry("catEdit", tr(cx, "app.showCompletions"), "", code, action(gpui_kit::component::input::ShowCompletions)),
        entry("catEdit", tr(cx, "ide.ideFindReferences"), "", code && !single, action(FindReferences)),
        entry("catEdit", tr(cx, "ide.ideRenameSymbol"), "", code && !single, action(RenameSymbol)),
        entry("catEdit", tr(cx, "app.cmdSearch"), "", workspace, action(FindInFiles)),
        entry("catEdit", tr(cx, "app.cmdReplace"), "", workspace, action(ReplaceInFiles)),
        entry("catView", tr(cx, "agent.switchToAgent"), "", mode == Some(Mode::Ide), action(AgentMode)),
        entry("catView", tr(cx, "agent.switchToIde"), "", agent, action(IdeMode)),
        entry("catView", tr(cx, "agent.toggleSidebar"), "", agent, action(ToggleSidebar)),
        entry("catView", tr(cx, "app.cmdExplorer"), "", true, action(ShowExplorer)),
        entry("catView", tr(cx, "app.cmdSourceControl"), "", workspace, action(ShowSourceControl)),
        entry("catView", tr(cx, "ide.ideToggleFiles"), "", true, action(ToggleFiles)),
        entry("catView", tr(cx, "ide.ideToggleBottom"), "", workspace, action(ToggleTerminal)),
        entry("catView", tr(cx, "ide.ideToggleAgent"), "", true, action(ToggleAgent)),
        entry("catView", tr(cx, "ide.ideFocusEditor"), "", editing, action(FocusEditor)),
        entry("catView", tr(cx, "app.cmdProblems"), "", workspace, action(ShowProblems)),
        entry("catRun", tr(cx, "app.cmdRunFile"), "", editing && !single, action(RunFile)),
        entry("catRun", tr(cx, "app.cmdDebugFile"), "", editing && !php && !single, action(DebugFile)),
        entry("catRun", tr(cx, "ide.ideStop"), "", workspace, action(StopRun)),
        entry("catRun", tr(cx, "ide.ideStepOver"), "", workspace, action(StepOver)),
        entry("catRun", tr(cx, "ide.ideStepInto"), "", workspace, action(StepInto)),
        entry("catRun", tr(cx, "ide.ideStepOut"), "", workspace, action(StepOut)),
        entry("catRun", tr(cx, "ide.ideToggleBreakpoint"), "", editing && !single, action(ToggleBreakpoint)),
        entry("catRun", tr(cx, "ide.ideRunProfiles"), "", workspace, action(RunProfiles)),
        entry("catAi", tr(cx, "app.cmdNewChat"), "", true, action(NewChat)),
        entry("catAi", tr(cx, "agent.newChatInProject"), "", true, action(crate::ui::ide::NewProjectChat)),
        entry("catAi", tr(cx, "app.cmdHistory"), "", true, action(SearchHistory)),
        entry("catAi", tr(cx, "app.cmdFindInChat"), "", has_chat, action(FindInChat)),
        entry("catAi", tr(cx, "app.cmdChatOutline"), "", has_chat, action(ToggleChatOutline)),
        entry("catAi", tr(cx, "app.cmdAiEdit"), "", code && !single, action(AiEditSelection)),
        entry("catAi", tr(cx, "ide.ideSendSelection"), "", selection && !single, action(SendSelection)),
        entry("catAi", tr(cx, "app.cmdToggleSuggest"), "", true, prefs(json!({ "inlineCompletion": !prefs_now.inline_completion }))),
        entry("catGit", tr(cx, "app.cmdGitCommit"), "", workspace, action(ShowSourceControl)),
        entry("catGit", tr(cx, "app.cmdGitRefresh"), "", workspace, action(GitRefresh)),
        entry("catSettings", tr(cx, "app.settings"), "", true, action(OpenSettings)),
        entry("catSettings", tr(cx, "app.cmdSsh"), "", true, settings(Section::Ssh)),
        entry("catSettings", tr(cx, "settings.navRuntime"), "", true, action(OpenRuntimeSettings)),
        entry("catSettings", tr(cx, "settings.skillsTitle"), "", true, settings(Section::Skills)),
        entry("catSettings", tr(cx, "settings.navAppearance"), "", true, settings(Section::Appearance)),
        entry("catSettings", tr(cx, "settings.navModels"), "", true, settings(Section::Models)),
        entry("catSettings", tr(cx, "settings.navPrompts"), "", true, settings(Section::Prompts)),
        entry("catSettings", tr(cx, "settings.mcpTitle"), "", true, settings(Section::Extensions)),
        entry("catSettings", tr(cx, "settings.navMemory"), "", true, settings(Section::Memory)),
        entry("catSettings", tr(cx, "settings.navSecurity"), "", true, settings(Section::Security)),
        entry("catSettings", tr(cx, "app.cmdThemeLight"), "", true, prefs(json!({ "theme": "light" }))),
        entry("catSettings", tr(cx, "app.cmdThemeDark"), "", true, prefs(json!({ "theme": "dark" }))),
        entry("catSettings", tr(cx, "app.cmdThemeSystem"), "", true, prefs(json!({ "theme": "system" }))),
        entry("catSettings", tr(cx, "app.cmdLanguage"), "", true, prefs(json!({ "locale": locale }))),
        entry("catHelp", tr(cx, "native.checkUpdates"), "", true, action(CheckUpdates)),
    ];
    if let Some(snapshot) = targets {
        append_target_commands(&mut list, snapshot, cx);
    } else {
        // Always include local Windows immediately without blocking the UI thread on disk/registry IO.
        let snapshot = TargetSnapshot { local: vec![ExecutionTarget::windows()], ssh: Vec::new() };
        append_target_commands(&mut list, &snapshot, cx);
    }
    list
}

pub struct Palette {
    query: Entity<InputState>,
    commands: Vec<Command>,
    base_count: usize,
    snapshot: Option<TargetSnapshot>,
    /// Indexes of the commands that match the query, in order.
    shown: Vec<usize>,
    selected: usize,
    /// Follows the highlighted row as the arrow keys move it.
    scroll: ScrollHandle,
    /// What had the focus when the palette opened.
    back: Option<FocusHandle>,
    _subscriptions: Vec<Subscription>,
}

impl Palette {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder(tr(cx, "app.palettePlaceholder")));
        let subscriptions = vec![cx.subscribe_in(&query, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Change) {
                this.filter(cx);
            }
        })];
        let back = window.focused(cx);
        let (cached, fresh) = cached_targets();
        let mut initial = commands(cx, cached.as_ref());
        let base_count = if let Some(ref snap) = cached {
            initial.len().saturating_sub(snap.local.len() + snap.ssh.len())
        } else {
            initial.len().saturating_sub(1)
        };
        if cached.is_none() {
            // Keep base_count exact for replacement when background fetch arrives.
            debug_assert!(initial.len() >= base_count);
        }
        let mut palette = Self {
            query,
            commands: std::mem::take(&mut initial),
            base_count,
            snapshot: cached,
            shown: Vec::new(),
            selected: 0,
            scroll: ScrollHandle::new(),
            back,
            _subscriptions: subscriptions,
        };
        palette.filter(cx);
        if !fresh {
            let desktop_settings = Store::global(cx).read(cx).paths.desktop_settings();
            let fetch = cx.background_executor().spawn(async move { load_target_snapshot(desktop_settings) });
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let fresh_snapshot = fetch.await;
                if let Some(lock) = TARGET_CACHE.get() {
                    let mut guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    *guard = Some((Instant::now(), fresh_snapshot.clone()));
                }
                let _ = this.update(cx, |this, cx| {
                    if this.snapshot.as_ref() != Some(&fresh_snapshot) {
                        this.commands.truncate(this.base_count);
                        append_target_commands(&mut this.commands, &fresh_snapshot, cx);
                        this.snapshot = Some(fresh_snapshot);
                        this.filter(cx);
                    }
                });
            })
            .detach();
        }
        palette
    }

    /// Commands whose category and name hold every word of the query.
    fn filter(&mut self, cx: &mut Context<Self>) {
        let query = self.query.read(cx).value().to_lowercase();
        let words: Vec<&str> = query.split_whitespace().collect();
        self.shown = self
            .commands
            .iter()
            .enumerate()
            .filter(|(_, command)| {
                if words.is_empty() {
                    return command.enabled;
                }
                let text = format!("{} {}", command.category, command.label).to_lowercase();
                words.iter().all(|word| text.contains(word))
            })
            .map(|(index, _)| index)
            .collect();
        // Commands that can run now come first.
        self.shown.sort_by_key(|index| !self.commands[*index].enabled);
        self.selected = 0;
        self.scroll.scroll_to_item(0);
        cx.notify();
    }

    fn chosen(&self) -> Option<(Run, Option<FocusHandle>)> {
        let command = &self.commands[*self.shown.get(self.selected)?];
        command.enabled.then(|| (command.run.clone(), self.back.clone()))
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let count = self.shown.len();
        if count == 0 {
            return;
        }
        match event.keystroke.key.as_str() {
            "down" => self.selected = (self.selected + 1) % count,
            "up" => self.selected = (self.selected + count - 1) % count,
            _ => return,
        }
        self.scroll.scroll_to_item(self.selected);
        cx.stop_propagation();
        cx.notify();
    }
}

/// Run a command once the dialog has closed, with the focus back where it was when the palette opened (or on the
/// workbench), so the command acts on that part of the window.
fn run_later(run: Run, back: Option<FocusHandle>, window: &mut Window, cx: &mut App) {
    window.defer(cx, move |window, cx| {
        let focus = back.or_else(|| cx.try_global::<crate::ui::workbench::WorkbenchFocus>().map(|global| global.0.clone()));
        if let Some(focus) = focus {
            focus.focus(window, cx);
        }
        window.defer(cx, move |window, cx| run(window, cx));
    });
}

impl Render for Palette {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (radius, list_hover, list_active, muted_foreground) = {
            let theme = cx.theme();
            (theme.radius, theme.list_hover, theme.list_active, theme.muted_foreground)
        };
        let selected = self.selected;
        let rows: Vec<AnyElement> = self
            .shown
            .iter()
            .enumerate()
            .map(|(row, index)| {
                let command = &self.commands[*index];
                let run = command.run.clone();
                let back = self.back.clone();
                let enabled = command.enabled;
                h_flex()
                    .id(("palette", row))
                    .h(px(30.))
                    .px_2()
                    .gap_2()
                    .items_center()
                    .flex_shrink_0()
                    .rounded(radius)
                    .text_sm()
                    .when(enabled, |this| this.cursor_pointer().hover(move |style| style.bg(list_hover)))
                    .when(!enabled, |this| this.opacity(0.45))
                    .when(row == selected, |this| this.bg(list_active))
                    .child(div().flex_shrink_0().text_color(muted_foreground).child(format!("{}:", command.category)))
                    .child(div().flex_1().min_w_0().truncate().child(command.label.clone()))
                    .child(div().flex_shrink_0().text_xs().text_color(muted_foreground).child(command.keys))
                    .when(enabled, |this| {
                        this.on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            run_later(run.clone(), back.clone(), window, cx);
                        })
                    })
                    .into_any_element()
            })
            .collect();
        let empty = rows.is_empty();
        v_flex()
            .gap_2()
            .capture_key_down(cx.listener(Self::key_down))
            .child(Input::new(&self.query))
            .child(
                div()
                    .relative()
                    .child(
                        v_flex()
                            .id("palette-results")
                            .max_h(px(420.))
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .children(rows)
                            .when(empty, |this| this.child(div().p_2().text_sm().text_color(muted_foreground).child(tr(cx, "app.paletteEmpty")))),
                    )
                    .vertical_scrollbar(&self.scroll),
            )
    }
}

/// Show the palette with the cursor in its field.
pub fn open(window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| Palette::new(window, cx));
    let query = view.read(cx).query.clone();
    // Enter is the dialog's Confirm: it runs the highlighted command (disabled items keep the palette open).
    window.open_dialog(cx, move |dialog, _, cx| {
        let chosen = view.clone();
        dialog.title(tr(cx, "app.paletteTitle")).w(px(620.)).child(view.clone()).on_ok(move |_, window, cx| {
            if let Some((run, back)) = chosen.read(cx).chosen() {
                run_later(run, back, window, cx);
                true
            } else {
                false
            }
        })
    });
    window.defer(cx, move |window, cx| {
        window.defer(cx, move |window, cx| query.update(cx, |state, cx| state.focus(window, cx)));
    });
}
