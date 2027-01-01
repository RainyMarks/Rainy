//! The project side of the window: file tree, editor area and folder choice.

pub mod ai_edit;
pub mod cursor_status;
pub mod debug_marks;
pub mod editor_commands;
pub mod editor_area;
pub mod experiments;
pub mod hunk_diff;
pub(crate) mod log_tail;
pub mod viewers;
pub mod word_count;
pub mod file_tree;
pub mod folder_dialog;
pub mod outline;
pub mod git;
pub mod quick_open;
pub mod relations;
pub mod run_dialog;
pub mod search;
pub mod terminal;
pub mod terminal_panel;

use gpui_kit::component::IconName;
use gpui_kit::*;
use rainy_carrier::ExecutionTarget;

use crate::store::Store;
use crate::store::ide::Ide;
use crate::ui::tr;

actions!(rainy, [SaveFile, CloseFile, OpenFolder, FindInFiles, ReplaceInFiles, ShowExplorer, ShowSourceControl, ToggleTerminal, QuickOpen, OpenSettings, NewChat, AiEditSelection, CommandPalette, OpenRuntimeSettings, ShowChat, RunFile, DebugFile, StopRun, StepOver, StepInto, StepOut, ToggleBreakpoint, RunProfiles, GoToLine, FormatDocument, CompareWithSaved, SendSelection, FindReferences, RenameSymbol, ExportPdf, ExportHtml, ShowOutline, MarkdownSource, MarkdownFocus, MarkdownTypewriter, MarkdownPreview, MarkdownSplit, AttachFolder, SaveAll, ToggleFiles, ToggleAgent, FocusEditor, ShowProblems, SearchHistory, FindInChat, ToggleChatOutline, GitRefresh, CheckUpdates]);

/// The key context of a Markdown tab's views and toolbar.
pub const MARKDOWN_TAB: &str = "MarkdownTab";
const CHAT_NAVIGATION: &str = "Workbench && !Terminal && !MarkdownTab && !(mode == editor)";

actions!(rainy, [ZoomIn, ZoomOut, ZoomReset]);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(key_bindings());
    terminal::bind_keys(cx);
}

/// The workbench's keys; the terminal adds its own.
fn key_bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("ctrl-=", ZoomIn, None),
        KeyBinding::new("ctrl-+", ZoomIn, None),
        KeyBinding::new("ctrl-shift-=", ZoomIn, None),
        KeyBinding::new("ctrl--", ZoomOut, None),
        KeyBinding::new("ctrl-0", ZoomReset, None),
        KeyBinding::new("ctrl-s", SaveFile, None),
        KeyBinding::new("ctrl-w", CloseFile, None),
        // The 3.x keys, plus the usual Ctrl+P and Ctrl+O.
        KeyBinding::new("ctrl-alt-o", OpenFolder, None),
        KeyBinding::new("ctrl-o", OpenFolder, None),
        KeyBinding::new("ctrl-shift-o", OpenFile, Some("Workbench && !Terminal")),
        KeyBinding::new("alt-left", NavigateBack, Some(CHAT_NAVIGATION)),
        KeyBinding::new("alt-right", NavigateForward, Some(CHAT_NAVIGATION)),
        KeyBinding::new("ctrl-shift-f", FindInFiles, None),
        KeyBinding::new("ctrl-shift-h", ReplaceInFiles, None),
        KeyBinding::new("ctrl-shift-e", ShowExplorer, None),
        KeyBinding::new("ctrl-shift-g", ShowSourceControl, None),
        KeyBinding::new("ctrl-`", ToggleTerminal, None),
        KeyBinding::new("ctrl-alt-p", QuickOpen, None),
        KeyBinding::new("ctrl-p", QuickOpen, None),
        KeyBinding::new("ctrl-,", OpenSettings, None),
        KeyBinding::new("ctrl-alt-n", NewChat, None),
        KeyBinding::new("ctrl-shift-p", CommandPalette, None),
        KeyBinding::new("f1", CommandPalette, None),
        // Run and debug as in VS Code; F5 continues while the debugger is paused.
        KeyBinding::new("ctrl-f5", RunFile, None),
        KeyBinding::new("f5", DebugFile, None),
        KeyBinding::new("shift-f5", StopRun, None),
        KeyBinding::new("f10", StepOver, None),
        KeyBinding::new("f11", StepInto, None),
        KeyBinding::new("shift-f11", StepOut, None),
        KeyBinding::new("f9", ToggleBreakpoint, Some("Input && mode == editor")),
        KeyBinding::new("ctrl-/", MarkdownSource, None),
        KeyBinding::new("f8", MarkdownFocus, None),
        KeyBinding::new("ctrl-alt-k", SearchHistory, None),
        KeyBinding::new("ctrl-g", GoToLine, Some("Input && mode == editor")),
        KeyBinding::new("shift-alt-f", FormatDocument, Some("Input && mode == editor")),
        KeyBinding::new("shift-f12", FindReferences, Some("Input && mode == editor")),
        KeyBinding::new("f2", RenameSymbol, Some("Input && mode == editor")),
        KeyBinding::new("ctrl-k", AiEditSelection, Some("Input && mode == editor")),
        KeyBinding::new("f12", gpui_kit::component::input::GoToDefinition, Some("Input && mode == editor")),
        KeyBinding::new("ctrl-space", gpui_kit::component::input::ShowCompletions, Some("Input && mode == editor")),
        // VS Code's Markdown keys, where the native window has the keyboard: the source and split views' editor. There
        // Ctrl+K only starts Ctrl+K V, as in 3.x; the AI edit is not offered for Markdown (the palette leaves it out
        // too). The `NoAction` comes after the AI edit's Ctrl+K at the same depth, so it wins and the chord waits for V.
        KeyBinding::new("ctrl-shift-v", MarkdownPreview, Some(MARKDOWN_TAB)),
        KeyBinding::new("ctrl-k v", MarkdownSplit, Some(MARKDOWN_TAB)),
        KeyBinding::new("ctrl-k", NoAction, Some("MarkdownTab > Input")),
        // The layouts (`ui::agent`), and the new chat and sidebar keys of chat apps and VS Code; a terminal keeps Ctrl+N
        // and Ctrl+B for the program in it (readline, tmux).
        KeyBinding::new("ctrl-shift-a", crate::ui::agent::ToggleMode, None),
        // Text fields bind it to select to the start of the line (gpui-base, Emacs style); bound after it at the same
        // depth, the layout switch wins there too, where the keyboard usually is.
        KeyBinding::new("ctrl-shift-a", crate::ui::agent::ToggleMode, Some("Input")),
        KeyBinding::new("ctrl-n", NewChat, Some("Workbench && !Terminal")),
        KeyBinding::new("ctrl-shift-n", NewProjectChat, Some("Workbench && !Terminal")),
        KeyBinding::new("ctrl-b", crate::ui::agent::ToggleSidebar, Some("Workbench && !Terminal")),
        // In-chat search (`Ctrl+F`) binds inside `ChatPane` (including its composer & search input) and on unfocused
        // workbench areas, leaving the code editor's `Input && mode == editor` and `Terminal` completely untouched.
        KeyBinding::new("ctrl-f", FindInChat, Some("ChatPane")),
        KeyBinding::new("ctrl-f", FindInChat, Some("ChatPane > Input")),
        KeyBinding::new("ctrl-f", FindInChat, Some("Workbench && !Terminal && !Input")),
    ]
}

actions!(rainy, [NewProjectChat, OpenFile, NavigateBack, NavigateForward]);

/// Choose a folder and open it as a project (3.x "open Windows folder"): Windows' own picker, its path mapped into WSL
/// with `wslpath` on a WSL host; on an SSH server, whose folders the Windows picker cannot reach, the in-app browser.
pub fn choose_folder(window: &mut Window, cx: &mut App) {
    pick_folder(false, false, window, cx);
}

pub fn pick_project_folder(carry: bool, window: &mut Window, cx: &mut App) {
    pick_folder(false, carry, window, cx);
}

pub fn browse_project_folder(carry: bool, window: &mut Window, cx: &mut App) {
    folder_dialog::open(false, carry, window, cx);
}

/// Choose a folder and add it to the shown project (3.x "add folder to workspace").
pub fn choose_folder_to_attach(window: &mut Window, cx: &mut App) {
    pick_folder(true, false, window, cx);
}

/// Browse the execution host's own folders in the app (3.x "browse folders on current host").
pub fn browse_folder(window: &mut Window, cx: &mut App) {
    folder_dialog::open(false, false, window, cx);
}

fn adopt(path: String, attach: bool, carry: bool, window: &mut Window, cx: &mut App) {
    Ide::global(cx).update(cx, |ide, cx| {
        if attach { ide.attach_root(path, window, cx); }
        else if carry { ide.bind_folder(path, window, cx); }
        else { ide.open_folder(path, window, cx); }
    });
}

fn pick_folder(attach: bool, carry: bool, window: &mut Window, cx: &mut App) {
    // Debug builds under test take the folder from the environment instead of a picker over the tester's windows.
    if cfg!(debug_assertions)
        && let Some(path) = std::env::var_os("RAINY_QA_PICK_FOLDER")
    {
        adopt(path.to_string_lossy().into_owned(), attach, carry, window, cx);
        return;
    }
    let target = Store::global(cx).read(cx).target.clone();
    let distro = match &target {
        Some(ExecutionTarget::Ssh { .. }) => {
            folder_dialog::open(attach, carry, window, cx);
            return;
        }
        Some(ExecutionTarget::Wsl { distro, .. }) => Some(distro.clone()),
        _ => None,
    };
    let since = Store::global(cx).read(cx).selections;
    let generation = Store::global(cx).read(cx).host_generation;
    let chosen = cx.prompt_for_paths(PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: Some(tr(cx, if attach { "ide.ideAddFolder" } else { "ide.ideOpenFolder" })),
    });
    window
        .spawn(cx, async move |cx| {
            let Ok(Ok(Some(paths))) = chosen.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let path = match distro {
                Some(distro) => {
                    let mapped = cx.background_spawn(async move { rainy_carrier::wsl::linux_paths(&distro, &[path.as_path()]) }).await;
                    match mapped.and_then(|paths| paths.into_iter().next().ok_or_else(|| anyhow::anyhow!("WSL returned no path"))) {
                        Ok(path) => path,
                        Err(error) => {
                            let _ = cx.update(|window, cx| {
                                use gpui_kit::component::WindowExt as _;
                                window.push_notification(gpui_kit::component::notification::Notification::error(error.to_string()).title(tr(cx, "ide.ideWslPathFailed")), cx);
                            });
                            return;
                        }
                    }
                }
                None => path.to_string_lossy().into_owned(),
            };
            let _ = cx.update(|window, cx| {
                let s = Store::global(cx).read(cx);
                if s.selections == since && s.host_generation == generation {
                    adopt(path, attach, carry, window, cx);
                }
            });
        })
        .detach();
}

/// The icon of a file name.
pub fn file_icon(name: &str) -> IconName {
    match name.rsplit('.').next().unwrap_or_default().to_ascii_lowercase().as_str() {
        "md" | "markdown" | "txt" | "rst" | "doc" | "docx" | "pdf" | "odt" | "rtf" => IconName::FileText,
        _ => IconName::File,
    }
}

#[cfg(test)]
mod tests {
    use ::core::prelude::v1::test;

    use super::*;

    /// The actions `keys` runs with the keyboard in `contexts` (outermost first), and whether more keys could follow.
    fn resolve(keys: &str, contexts: &[&str]) -> (Vec<&'static str>, bool) {
        // The text fields' own bindings come first, as `gpui_kit::init` binds them before `bind_keys`.
        let mut bindings = vec![
            KeyBinding::new("ctrl-shift-a", gpui_kit::component::input::SelectToStartOfLine, Some("Input")),
            KeyBinding::new("ctrl-f", gpui_kit::component::input::Search, Some("Input")),
        ];
        bindings.extend(key_bindings());
        let keymap = Keymap::new(bindings);
        let input: Vec<Keystroke> = keys.split(' ').map(|key| Keystroke::parse(key).expect("a keystroke")).collect();
        let contexts: Vec<KeyContext> = contexts.iter().map(|context| KeyContext::parse(context).expect("a context")).collect();
        let (bindings, pending) = keymap.bindings_for_input(&input, &contexts);
        (bindings.iter().map(|binding| binding.action().name()).collect(), pending)
    }

    #[test]
    fn zoom_works_in_the_composer() {
        let chat = ["Root", "Workbench", "Input mode=textarea"];
        for (key, action) in [("ctrl-=", "rainy::ZoomIn"), ("ctrl-+", "rainy::ZoomIn"), ("ctrl--", "rainy::ZoomOut"), ("ctrl-0", "rainy::ZoomReset")] {
            assert_eq!(resolve(key, &chat).0.first(), Some(&action));
        }
    }

    #[test]
    fn markdown_tabs_take_the_vs_code_preview_keys() {
        let markdown = ["Root", "MarkdownTab", "Input mode=editor"];
        assert_eq!(resolve("ctrl-shift-v", &markdown), (vec!["rainy::MarkdownPreview"], false));
        // Ctrl+K waits for the V, with nothing to run in the meantime.
        assert_eq!(resolve("ctrl-k", &markdown), (vec![], true));
        assert_eq!(resolve("ctrl-k v", &markdown), (vec!["rainy::MarkdownSplit"], false));
        // The tab's toolbar has the keys too.
        assert_eq!(resolve("ctrl-k v", &["Root", "MarkdownTab"]), (vec!["rainy::MarkdownSplit"], false));
    }

    #[test]
    fn conversation_navigation_leaves_editors_and_terminals_alone() {
        for (key, action) in [("alt-left", "rainy::NavigateBack"), ("alt-right", "rainy::NavigateForward")] {
            assert_eq!(resolve(key, &["Root", "Workbench", "ChatPane", "Input mode=textarea"]), (vec![action], false));
            for child in ["Terminal", "Input mode=editor", "MarkdownTab"] {
                assert_eq!(resolve(key, &["Root", "Workbench", child]), (vec![], false));
            }
        }
    }

    #[test]
    fn chat_keys_leave_the_terminal_its_own() {
        let composer = ["Root", "Workbench", "Input mode=textarea"];
        let terminal = ["Root", "Workbench", "Terminal"];
        assert_eq!(resolve("ctrl-n", &composer), (vec!["rainy::NewChat"], false));
        assert_eq!(resolve("ctrl-shift-n", &composer), (vec!["rainy::NewProjectChat"], false));
        assert_eq!(resolve("ctrl-shift-o", &composer), (vec!["rainy::OpenFile"], false));
        assert_eq!(resolve("ctrl-b", &["Root", "Workbench", "Input mode=editor"]), (vec!["rainy::ToggleSidebar"], false));
        assert_eq!(resolve("ctrl-n", &terminal), (vec![], false));
        assert_eq!(resolve("ctrl-shift-n", &terminal), (vec![], false));
        assert_eq!(resolve("ctrl-shift-o", &terminal), (vec![], false));
        assert_eq!(resolve("ctrl-b", &terminal), (vec![], false));
        assert_eq!(resolve("ctrl-shift-a", &terminal), (vec!["rainy::ToggleMode"], false));
        assert_eq!(resolve("ctrl-shift-a", &composer).0.first(), Some(&"rainy::ToggleMode"));
        assert_eq!(resolve("ctrl-shift-a", &["Root", "Workbench", "Input mode=editor"]).0.first(), Some(&"rainy::ToggleMode"));
        assert_eq!(resolve("ctrl-alt-n", &terminal), (vec!["rainy::NewChat"], false));
    }

    #[test]
    fn other_editors_keep_ctrl_k_for_the_ai_edit() {
        let code = ["Root", "Input mode=editor"];
        assert_eq!(resolve("ctrl-k", &code), (vec!["rainy::AiEditSelection"], false));
        assert_eq!(resolve("ctrl-shift-v", &code), (vec![], false));
        assert_eq!(resolve("ctrl-shift-v", &["Root", "Input mode=textarea"]), (vec![], false));
    }

    #[test]
    fn ctrl_f_opens_in_chat_search_without_stealing_editor_or_terminal() {
        let editor = ["Root", "Workbench", "Input mode=editor"];
        let composer = ["Root", "Workbench", "ChatPane", "Input mode=textarea"];
        let chat_search = ["Root", "Workbench", "ChatPane", "Input"];
        let chat_body = ["Root", "Workbench", "ChatPane"];
        let terminal = ["Root", "Workbench", "Terminal"];
        assert_eq!(resolve("ctrl-f", &editor).0.first(), Some(&"input::Search"));
        assert_eq!(resolve("ctrl-f", &composer).0.first(), Some(&"rainy::FindInChat"));
        assert_eq!(resolve("ctrl-f", &chat_search).0.first(), Some(&"rainy::FindInChat"));
        assert_eq!(resolve("ctrl-f", &chat_body).0.first(), Some(&"rainy::FindInChat"));
        assert_eq!(resolve("ctrl-f", &terminal), (vec![], false));
    }
}
