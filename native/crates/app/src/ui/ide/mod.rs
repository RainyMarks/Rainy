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

actions!(rainy, [ZoomIn, ZoomOut, ZoomReset, ToggleFullscreenFocus]);

/// GPUI installs editor and inspector commands during initialization. Keep the ordinary widget
/// and text-editing keys, then add the only application shortcut. Menu actions remain registered.
pub fn bind_keys(cx: &mut App) {
    let bindings = key_bindings(&cx.key_bindings().borrow());
    cx.clear_key_bindings();
    cx.bind_keys(bindings);
}

fn key_bindings(widgets: &Keymap) -> Vec<KeyBinding> {
    let mut keys: Vec<_> = widgets.bindings().filter(|binding| {
        let [stroke] = binding.keystrokes() else { return false };
        let stroke = stroke.as_keystroke();
        let m = stroke.modifiers;
        match stroke.key.as_str() {
            "left" | "right" | "up" | "down" | "home" | "end" | "pageup" | "pagedown" | "delete" | "backspace" => !m.alt && !m.platform,
            "a" | "c" | "x" | "v" | "z" | "y" => m.control && !m.alt && !m.platform && !m.shift,
            "enter" | "escape" | "space" | "tab" => !m.control && !m.alt && !m.platform,
            _ => false,
        }
    }).cloned().collect();
    keys.push(KeyBinding::new("f11", ToggleFullscreenFocus, None));
    keys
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

    fn resolve(map: &Keymap, keys: &str, contexts: &[&str]) -> (Vec<&'static str>, bool) {
        let input: Vec<_> = keys.split(' ').map(|key| Keystroke::parse(key).unwrap()).collect();
        let contexts: Vec<_> = contexts.iter().map(|context| KeyContext::parse(context).unwrap()).collect();
        let (bindings, pending) = map.bindings_for_input(&input, &contexts);
        (bindings.iter().map(|binding| binding.action().name()).collect(), pending)
    }

    #[test]
    fn only_f11_is_an_application_shortcut() {
        let keys = key_bindings(&Keymap::default());
        assert_eq!(keys.len(), 1);
        let map = Keymap::new(keys);
        for context in ["Input mode=textarea", "Input mode=editor", "Terminal", "Settings"] {
            let stack = ["Root", "Workbench", context];
            assert_eq!(resolve(&map, "f11", &stack), (vec!["rainy::ToggleFullscreenFocus"], false));
            for key in ["ctrl-f11", "shift-f11", "f1", "f5", "f8", "ctrl-k", "ctrl-s", "ctrl-f", "ctrl-shift-a", "alt-left"] {
                assert_eq!(resolve(&map, key, &stack), (vec![], false));
            }
        }
    }

    #[test]
    fn keep_editing_and_control_keys_without_inheriting_widget_commands() {
        use gpui_kit::component::input::{Copy, Enter, Paste, Search, Undo};
        let original = Keymap::new(vec![
            KeyBinding::new("enter", Enter { secondary: false, shift: false }, Some("Input")),
            KeyBinding::new("shift-enter", Enter { secondary: false, shift: true }, Some("Input")),
            KeyBinding::new("ctrl-c", Copy, Some("Input")),
            KeyBinding::new("ctrl-v", Paste, Some("Input")),
            KeyBinding::new("ctrl-z", Undo, Some("Input")),
            KeyBinding::new("ctrl-f", Search, Some("Input")),
            KeyBinding::new("ctrl-h", Search, Some("Input")),
            KeyBinding::new("ctrl-shift-i", Search, None),
            KeyBinding::new("ctrl-enter", Search, Some("Input")),
            KeyBinding::new("ctrl-k v", MarkdownSplit, Some("Input")),
        ]);
        let map = Keymap::new(key_bindings(&original));
        let input = ["Root", "Workbench", "Input"];
        for key in ["ctrl-c", "ctrl-v", "ctrl-z", "enter", "shift-enter"] {
            assert_eq!(resolve(&map, key, &input), resolve(&original, key, &input));
            assert_eq!(resolve(&map, key, &["Root", "Terminal"]), (vec![], false));
        }
        for key in ["ctrl-f", "ctrl-h", "ctrl-shift-i", "ctrl-enter", "ctrl-k"] {
            assert_eq!(resolve(&map, key, &input), (vec![], false));
        }
    }
}
