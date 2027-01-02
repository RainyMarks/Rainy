//! Prompts: what each kind of prompt is for, Rainy's built-in prompt of each model group, the global prompt, and the
//! instruction files (`AGENTS.md` and its kin) of the Host and of the current project.

use std::collections::HashMap;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, Size, StyledExt as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rainy_protocol::ModelsStatus;
use serde::Deserialize;
use serde_json::{Value, json};

use super::models_extra::notice;
use super::widgets::{AsyncPageGuard, bind_textarea_change};
use super::{heading, segmented};
use crate::store::ide::{Ide, IdeEvent};
use crate::store::{Store, StoreEvent};
use crate::ui::{format_bytes_kb as size_text, motion, tr, trf};

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Group {
    id: String,
    /// The user's text; empty while Rainy's is used.
    custom: String,
    default_text: String,
}

impl Group {
    fn effective(&self) -> &str {
        if self.custom.is_empty() { &self.default_text } else { &self.custom }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Builtin {
    max_chars: usize,
    groups: Vec<Group>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct InstructionFile {
    path: String,
    label: String,
    global: bool,
    exists: bool,
    #[serde(default)]
    bytes: Option<u64>,
    /// Left out when the file is over the budget.
    #[serde(default)]
    text: Option<String>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Instructions {
    budget_bytes: u64,
    files: Vec<InstructionFile>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
struct Status {
    builtin: Builtin,
    instructions: Instructions,
}

/// The model groups, as the Host names them, and their labels.
const GROUPS: [(&str, &str); 3] = [("claude", "settings.promptsGroupClaude"), ("gpt", "settings.promptsGroupGpt"), ("gemini", "settings.promptsGroupGemini")];

/// Only unsaved text lives here, for the lifetime of one settings window.
#[derive(Default)]
struct Drafts {
    groups: HashMap<&'static str, String>,
    files: HashMap<String, FileDraft>,
    global: Option<String>,
}

struct FileDraft {
    text: String,
    // The Host's optimistic write check must compare against the file the edit started from.
    expected: Option<String>,
}

impl Drafts {
    fn group_saved(&mut self, group: &'static str, submitted: &str) {
        if self.groups.get(group).is_some_and(|draft| draft == submitted) {
            self.groups.remove(group);
        }
    }

    fn file_reloaded(&mut self, path: &str, submitted: &str) {
        if self.files.get(path).is_some_and(|draft| draft.text == submitted) {
            self.files.remove(path);
        }
    }

    fn remember_group(&mut self, group: &'static str, text: String, saved: &str, writing: bool) {
        if !writing && text == saved {
            self.groups.remove(group);
        } else {
            self.groups.insert(group, text);
        }
    }

    fn remember_file(&mut self, path: &str, text: String, saved: Option<&str>, writing: bool) {
        if !writing && text == saved.unwrap_or_default() {
            self.files.remove(path);
        } else if let Some(draft) = self.files.get_mut(path) {
            draft.text = text;
        } else {
            self.files.insert(path.to_owned(), FileDraft { text, expected: saved.map(str::to_owned) });
        }
    }
}

pub struct PromptsPage {
    store: Entity<Store>,
    target: String,
    workspace: Option<String>,
    drafts: Drafts,
    inactive: HashMap<(String, Option<String>), Drafts>,
    status: Option<Status>,
    error: Option<SharedString>,
    guard: AsyncPageGuard,
    saving_group: Option<&'static str>,
    saving_file: Option<String>,
    /// The model group whose built-in prompt is shown.
    group: &'static str,
    builtin: Entity<TextareaState>,
    global: Entity<TextareaState>,
    /// The global prompt field shows the saved prompt.
    global_saved: Option<String>,
    /// The instruction file shown (its path) and its field.
    file: Option<String>,
    file_field: Entity<TextareaState>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<super::CloseSettings> for PromptsPage {}

impl PromptsPage {
    pub fn new(store: Entity<Store>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let global_placeholder = tr(cx, "settings.settingsGlobalPromptPlaceholder");
        let file_placeholder = tr(cx, "settings.promptsFilePlaceholder");
        let builtin = cx.new(|cx| TextareaState::new(window, cx).auto_grow(8, 22));
        let global = cx.new(|cx| TextareaState::new(window, cx).auto_grow(3, 10).placeholder(global_placeholder));
        let file_field = cx.new(|cx| TextareaState::new(window, cx).auto_grow(6, 20).placeholder(file_placeholder));
        let ide = Ide::global(cx);
        let subscriptions = vec![
            bind_textarea_change(&builtin, window, cx),
            bind_textarea_change(&global, window, cx),
            bind_textarea_change(&file_field, window, cx),
            cx.subscribe_in(&ide, window, |this, _, event: &IdeEvent, window, cx| {
                if *event == IdeEvent::WorkspaceChanged {
                    this.reload(window, cx);
                }
            }),
            cx.subscribe_in(&store, window, |this, _, event: &StoreEvent, window, cx| match event {
                StoreEvent::PrefsChanged => {
                    let global_placeholder = tr(cx, "settings.settingsGlobalPromptPlaceholder");
                    let file_placeholder = tr(cx, "settings.promptsFilePlaceholder");
                    this.global.update(cx, |state, cx| state.set_placeholder(global_placeholder, window, cx));
                    this.file_field.update(cx, |state, cx| state.set_placeholder(file_placeholder, window, cx));
                    this.load_global(window, cx);
                    cx.notify();
                }
                StoreEvent::HostReconnected(_) => {
                    this.reload(window, cx);
                }
                StoreEvent::Host { name, .. } if name == "models.changed" => {
                    this.load_global(window, cx);
                    cx.notify();
                }
                _ => {}
            }),
            cx.observe_in(&store, window, |this, store, window, cx| {
                if this.global_saved.is_none() && store.read(cx).models.is_some() {
                    this.load_global(window, cx);
                }
            }),
        ];
        let mut page = Self {
            target: store.read(cx).target_id(),
            store,
            workspace: ide.read(cx).workspace.as_ref().map(|workspace| workspace.workspace_id.clone()),
            drafts: Drafts::default(),
            inactive: HashMap::new(),
            status: None,
            error: None,
            guard: AsyncPageGuard::default(),
            saving_group: None,
            saving_file: None,
            group: "claude",
            builtin,
            global,
            global_saved: None,
            file: None,
            file_field,
            _subscriptions: subscriptions,
        };
        page.load_global(window, cx);
        page.reload(window, cx);
        page
    }

    /// The first time the models are known, the global prompt field shows the saved prompt.
    fn load_global(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.global_saved.is_some() {
            return;
        }
        let Some(text) = self.store.read(cx).models.as_ref().and_then(|models| models.global_prompt.as_ref()).map(|prompt| prompt.text.clone()) else { return };
        let current = self.global.read(cx).value().to_string();
        self.global_saved = Some(text.clone());
        if current.is_empty() {
            let text = self.drafts.global.take().unwrap_or(text);
            self.global.update(cx, |state, cx| state.set_value(text, window, cx));
        }
    }

    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.store.read(cx).target_id();
        let workspace = Ide::global(cx).read(cx).workspace.as_ref().map(|workspace| workspace.workspace_id.clone());
        if self.target != target || self.workspace != workspace {
            self.remember_group(cx);
            self.remember_file(cx);
            let global = self.global.read(cx).value().to_string();
            self.drafts.global = (global != self.global_saved.as_deref().unwrap_or_default()).then_some(global);
            let key = (self.target.clone(), self.workspace.clone());
            self.inactive.insert(key, std::mem::take(&mut self.drafts));
            self.drafts = self.inactive.remove(&(target.clone(), workspace.clone())).unwrap_or_default();
            self.target = target;
            self.workspace = workspace;
            self.status = None;
            self.file = None;
            self.global_saved = None;
            self.global.update(cx, |state, cx| state.set_value(String::new(), window, cx));
            self.load_global(window, cx);
        }
        self.fetch(None, window, cx);
    }

    /// A requested reload may replace the visible text only if the user has not edited it since.
    fn fetch(&mut self, reload: Option<(String, String)>, window: &mut Window, cx: &mut Context<Self>) {
        let call = self.store.read(cx).call("prompts.status", json!({ "workspaceId": self.workspace }));
        let workspace = self.workspace.clone();
        self.guard.invalidate();
        let generation = self.guard.begin_read();
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = call.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let current = this.guard.end_read(generation);
                if !current || this.workspace != workspace {
                    cx.notify();
                    return;
                }
                match result.map(serde_json::from_value::<Status>) {
                    Ok(Ok(status)) => {
                        this.remember_group(cx);
                        this.remember_file(cx);
                        if let Some((path, previous)) = reload {
                            this.drafts.file_reloaded(&path, &previous);
                        }
                        this.status = Some(status);
                        this.error = None;
                        this.restore_group(window, cx);
                        this.show_file(this.file.clone(), window, cx);
                    }
                    Ok(Err(error)) => this.error = Some(error.to_string().into()),
                    Err(error) => this.error = Some(crate::ui::error_text(cx, &error)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn group_status(&self, group: &str) -> Option<&Group> {
        self.status.as_ref()?.builtin.groups.iter().find(|item| item.id == group)
    }

    fn remember_group(&mut self, cx: &App) {
        if let Some(saved) = self.status.as_ref().and_then(|status| status.builtin.groups.iter().find(|item| item.id == self.group)) {
            self.drafts.remember_group(self.group, self.builtin.read(cx).value().to_string(), saved.effective(), self.saving_group == Some(self.group));
        }
    }

    fn show_group(&mut self, group: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        self.remember_group(cx);
        self.group = group;
        self.restore_group(window, cx);
        cx.notify();
    }

    fn restore_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.drafts.groups.get(self.group).map(String::as_str).or_else(|| self.group_status(self.group).map(Group::effective)).unwrap_or_default();
        if self.builtin.read(cx).value().as_ref() != text {
            self.builtin.update(cx, |state, cx| state.set_value(text.to_owned(), window, cx));
        }
    }

    fn remember_file(&mut self, cx: &App) {
        let Some(file) = self.current_file().cloned() else { return };
        if !file.exists || file.text.is_some() {
            self.drafts.remember_file(&file.path, self.file_field.read(cx).value().to_string(), file.text.as_deref(), self.saving_file.as_ref() == Some(&file.path));
        }
    }

    /// Show an instruction file, by path; without one (or one no longer listed), the project's `AGENTS.md`, else the
    /// Host's.
    fn show_file(&mut self, path: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(status) = &self.status else { return };
        let files = &status.instructions.files;
        let chosen = path
            .and_then(|path| files.iter().find(|file| file.path == path))
            .or_else(|| files.iter().find(|file| !file.global && file.exists))
            .or_else(|| files.iter().find(|file| !file.global && file.label.ends_with("AGENTS.md")))
            .or_else(|| files.first())
            .cloned();
        self.file = chosen.as_ref().map(|file| file.path.clone());
        let text = chosen.and_then(|file| self.drafts.files.get(&file.path).map(|draft| draft.text.clone()).or(file.text)).unwrap_or_default();
        if self.file_field.read(cx).value().as_ref() != text.as_str() {
            self.file_field.update(cx, |state, cx| state.set_value(text, window, cx));
        }
        cx.notify();
    }

    fn current_file(&self) -> Option<&InstructionFile> {
        let path = self.file.as_deref()?;
        self.status.as_ref()?.instructions.files.iter().find(|file| file.path == path)
    }

    /// Run a save; `done` takes its answer, and `success` says it worked.
    fn save(
        &mut self, method: &str, params: Value, success: &'static str, done: impl FnOnce(&mut Self, Value, &mut Window, &mut Context<Self>) + 'static, window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let call = self.store.read(cx).call(method, params);
        let generation = self.guard.begin_write();
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = call.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let current = this.guard.end_write(generation);
                this.saving_group = None;
                this.saving_file = None;
                if !current {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(value) => {
                        done(this, value, window, cx);
                        window.push_notification(tr(cx, success).to_string(), cx);
                    }
                    Err(error) => window.push_notification(crate::ui::error_notification(cx, &error), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_builtin(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let group = self.group;
        self.saving_group = Some(group);
        let before = self.builtin.read(cx).value().to_string();
        let success = if text.trim().is_empty() { "settings.promptsRestored" } else { "settings.settingsSaved" };
        self.save("prompts.builtin", json!({ "group": group, "text": text }), success, move |this, value, window, cx| {
            this.remember_group(cx);
            if let (Ok(builtin), Some(status)) = (serde_json::from_value::<Builtin>(value), this.status.as_mut()) {
                status.builtin = builtin;
                this.drafts.group_saved(group, &before);
                if this.group == group && this.builtin.read(cx).value().as_ref() == before.as_str() {
                    this.restore_group(window, cx);
                }
            }
        }, window, cx);
    }

    fn save_file(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.current_file().filter(|f| f.path == path).cloned() else { return };
        let text = self.file_field.read(cx).value().to_string();
        let expected = self.drafts.files.get(path).map_or(file.text, |draft| draft.expected.clone());
        let params = json!({ "workspaceId": self.workspace, "path": path, "text": text, "expected": expected });
        let path = path.to_owned();
        self.saving_file = Some(path.clone());
        self.save("prompts.saveInstructions", params, "settings.settingsSaved", move |this, value, window, cx| {
            if value["saved"] == true {
                // Keep a subsequent edit tied to the exact version this write created, including the Host's final LF.
                let mut written = text.clone();
                if !written.is_empty() && !written.ends_with('\n') {
                    written.push('\n');
                }
                if let Some(file) = this.status.as_mut().and_then(|s| s.instructions.files.iter_mut().find(|f| f.path == path)) {
                    file.exists = true;
                    file.bytes = Some(written.len() as u64);
                    file.text = Some(written.clone());
                }
                if let Some(draft) = this.drafts.files.get_mut(&path) {
                    draft.expected = Some(written);
                }
            }
            this.fetch(Some((path, text)), window, cx);
        }, window, cx);
    }

    /// What the kinds of prompt are for, side by side.
    fn render_kinds(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let kind = |title: &str, body: &str, cx: &App| {
            v_flex()
                .gap_1()
                .px_4()
                .py_3()
                .child(div().text_sm().font_semibold().child(tr(cx, title)))
                .child(div().text_xs().text_color(theme.muted_foreground).child(tr(cx, body)))
        };
        let rows = [
            ("settings.promptsKindBuiltin", "settings.promptsKindBuiltinNote"),
            ("settings.promptsKindGlobal", "settings.promptsKindGlobalNote"),
            ("settings.promptsKindFiles", "settings.promptsKindFilesNote"),
            ("settings.promptsKindMemory", "settings.promptsKindMemoryNote"),
        ];
        v_flex()
            .gap_2()
            .child(div().text_sm().font_semibold().child(tr(cx, "settings.promptsKinds")))
            .child(
                v_flex()
                    .rounded(theme.radius_lg)
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.group_box)
                    .children(rows.iter().enumerate().map(|(index, (title, body))| {
                        div().when(index > 0, |this| this.border_t_1().border_color(theme.border)).child(kind(title, body, cx))
                    })),
            )
            .child(div().text_xs().text_color(theme.muted_foreground).child(tr(cx, "settings.promptsExternal")))
            .into_any_element()
    }

    fn render_builtin(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let Some(status) = &self.status else {
            return h_flex().child(motion::spinner_with_id("prompts-builtin-spin", Size::Small, None, cx)).into_any_element();
        };
        let max = status.builtin.max_chars;
        let custom = self.group_status(self.group).is_some_and(|group| !group.custom.is_empty());
        let count = self.builtin.read(cx).value().chars().count();
        let items: Vec<(&'static str, SharedString)> = GROUPS.iter().map(|(id, key)| {
            let dirty = if *id == self.group {
                self.group_status(id).is_some_and(|saved| self.builtin.read(cx).value().as_ref() != saved.effective())
            } else {
                self.drafts.groups.contains_key(id)
            };
            let label = tr(cx, key);
            (*id, if dirty { format!("{label} *").into() } else { label })
        }).collect();
        let change = cx.entity().downgrade();
        v_flex()
            .gap_2()
            .p_4()
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.border)
            .bg(theme.group_box)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().text_sm().font_semibold().child(tr(cx, "settings.promptsBuiltin")))
                    .child(if custom { Tag::primary().small().child(tr(cx, "settings.promptsCustom")) } else { Tag::secondary().small().child(tr(cx, "settings.promptsDefault")) }),
            )
            .child(div().text_xs().text_color(theme.muted_foreground).child(tr(cx, "settings.promptsBuiltinNote")))
            .child(segmented("prompts-group", items, self.group, window, cx, move |group, window, cx| {
                let _ = change.update(cx, |this, cx| this.show_group(group, window, cx));
            }))
            .child(div().text_xs().text_color(theme.muted_foreground).child(tr(cx, match self.group {
                "gpt" => "settings.promptsGroupGptNote",
                "gemini" => "settings.promptsGroupGeminiNote",
                _ => "settings.promptsGroupClaudeNote",
            })))
            .child(Textarea::new(&self.builtin))
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().text_xs().text_color(if count > max { theme.danger } else { theme.muted_foreground }).child(trf(cx, "settings.settingsGlobalPromptCount", &[("count", &count), ("max", &max)])))
                    .child(Button::new("prompts-builtin-default").small().ghost().label(tr(cx, "settings.promptsRestore")).disabled(self.guard.busy() || !custom).on_click(cx.listener(|this, _, window, cx| {
                        this.save_builtin(String::new(), window, cx);
                    })))
                    .child(Button::new("prompts-builtin-save").small().outline().label(tr(cx, "chat.save")).disabled(self.guard.busy() || count > max || count == 0).on_click(cx.listener(|this, _, window, cx| {
                        let text = this.builtin.read(cx).value().to_string();
                        this.save_builtin(text, window, cx);
                    }))),
            )
            .child(div().text_xs().text_color(theme.muted_foreground).child(tr(cx, "settings.promptsBuiltinAfter")))
            .into_any_element()
    }

    fn render_global(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let max = self.store.read(cx).models.as_ref().and_then(|models| models.global_prompt.as_ref().map(|prompt| prompt.max_chars)).unwrap_or(4000);
        let text = self.global.read(cx).value();
        let count = text.chars().count();
        let dirty = text.as_ref() != self.global_saved.as_deref().unwrap_or_default();
        v_flex()
            .gap_2()
            .p_4()
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.border)
            .bg(theme.group_box)
            .child(
                h_flex()
                    .gap_2()
                    .child(div().text_sm().font_semibold().child(tr(cx, "settings.settingsGlobalPrompt")))
                    .when(dirty, |this| this.child(Tag::secondary().small().child(tr(cx, "settings.unsavedDraft")))),
            )
            .child(div().text_xs().text_color(theme.muted_foreground).child(tr(cx, "settings.settingsGlobalPromptNote")))
            .child(Textarea::new(&self.global))
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(div().text_xs().text_color(if count > max { theme.danger } else { theme.muted_foreground }).child(trf(cx, "settings.settingsGlobalPromptCount", &[("count", &count), ("max", &max)])))
                    .child(Button::new("prompts-global-save").small().outline().label(tr(cx, "chat.save")).disabled(self.guard.busy() || count > max).on_click(cx.listener(|this, _, window, cx| {
                        let text = this.global.read(cx).value().to_string();
                        this.save("prompt.global", json!({ "text": text }), "settings.settingsSaved", |this, value, _, cx| {
                            if let Ok(status) = serde_json::from_value::<ModelsStatus>(value) {
                                this.global_saved = status.global_prompt.as_ref().map(|prompt| prompt.text.clone());
                                this.store.update(cx, |store, cx| {
                                    store.models = Some(status);
                                    cx.notify();
                                });
                            }
                        }, window, cx);
                    }))),
            )
            .into_any_element()
    }

    fn render_files(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let mut card = v_flex()
            .gap_2()
            .p_4()
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.border)
            .bg(theme.group_box)
            .child(div().text_sm().font_semibold().child(tr(cx, "settings.promptsFiles")))
            .child(div().text_xs().text_color(theme.muted_foreground).child(tr(cx, "settings.promptsFilesNote")));
        let Some(status) = &self.status else {
            return card.child(h_flex().child(motion::spinner_with_id("prompts-files-spin", Size::Small, None, cx))).into_any_element();
        };
        if self.workspace.is_none() {
            card = card.child(div().text_xs().text_color(theme.muted_foreground).child(tr(cx, "settings.promptsFilesNoProject")));
        }
        let budget = status.instructions.budget_bytes;
        let used: u64 = status.instructions.files.iter().filter_map(|file| file.bytes).sum();
        card = card.child(
            v_flex().rounded(theme.radius).border_1().border_color(theme.border).children(status.instructions.files.iter().enumerate().map(|(index, file)| {
                let selected = self.file.as_deref() == Some(file.path.as_str());
                let dirty = if selected {
                    (!file.exists || file.text.is_some()) && self.file_field.read(cx).value().as_ref() != file.text.as_deref().unwrap_or_default()
                } else {
                    self.drafts.files.contains_key(&file.path)
                };
                let path = file.path.clone();
                h_flex()
                    .id(ElementId::Name(format!("prompts-file-{index}").into()))
                    .px_3()
                    .py_1p5()
                    .gap_2()
                    .items_center()
                    .text_sm()
                    .cursor_pointer()
                    .when(index > 0, |this| this.border_t_1().border_color(theme.border))
                    .when(selected, |this| this.bg(theme.list_active))
                    .when(!selected, |this| this.hover(|style| style.bg(theme.list_hover)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if this.file.as_ref() != Some(&path) {
                            this.remember_file(cx);
                            this.show_file(Some(path.clone()), window, cx);
                        }
                    }))
                    .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().font_family(theme.mono_font_family.clone()).child(file.label.clone()))
                    .when(dirty, |this| this.child(Tag::secondary().small().child(tr(cx, "settings.unsavedDraft"))))
                    .child(div().flex_shrink_0().text_xs().text_color(theme.muted_foreground).child(if file.global { tr(cx, "settings.promptsFileGlobal") } else { tr(cx, "settings.promptsFileProject") }))
                    .child(match file.bytes {
                        Some(bytes) => div().flex_shrink_0().w(px(64.)).text_xs().text_color(theme.muted_foreground).child(size_text(bytes)).into_any_element(),
                        None => h_flex().flex_shrink_0().w(px(64.)).child(Tag::secondary().small().child(tr(cx, "settings.promptsFileMissing"))).into_any_element(),
                    })
            })),
        );
        card = card.child(div().text_xs().text_color(if used > budget { theme.danger } else { theme.muted_foreground }).child(trf(cx, "settings.promptsFilesBudget", &[("used", &size_text(used)), ("max", &size_text(budget))])));
        if let Some(file) = self.current_file().cloned() {
            let too_large = file.exists && file.text.is_none();
            card = card.child(div().pt_2().text_sm().font_family(theme.mono_font_family.clone()).child(file.path.clone()));
            if too_large {
                card = card.child(notice(cx, trf(cx, "settings.promptsFileTooLarge", &[("max", &size_text(budget))]), true));
            } else {
                card = card.child(Textarea::new(&self.file_field));
            }
            let bytes = self.file_field.read(cx).value().len() as u64;
            let editable = !file.global && file.exists && Ide::global(cx).read(cx).key_from_absolute(&file.path).is_some();
            let (open_path, save_path) = (file.path.clone(), file.path.clone());
            card = card.child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().text_xs().text_color(if bytes > budget { theme.danger } else { theme.muted_foreground }).child(size_text(bytes)))
                    .child(Button::new("prompts-file-reload").small().ghost().label(tr(cx, "settings.promptsReload")).disabled(self.guard.busy()).on_click(cx.listener(|this, _, window, cx| {
                        let previous = this.file.clone().map(|path| (path, this.file_field.read(cx).value().to_string()));
                        this.fetch(previous, window, cx);
                    })))
                    .when(editable, |this| {
                        this.child(Button::new("prompts-file-open").small().ghost().label(tr(cx, "settings.promptsOpenInEditor")).on_click(cx.listener(move |_, _, window, cx| {
                            let ide = Ide::global(cx);
                            if let Some(key) = ide.read(cx).key_from_absolute(&open_path) {
                                ide.update(cx, |ide, cx| ide.open(key, true, window, cx));
                                crate::ui::agent::reveal_editor(cx);
                                cx.emit(super::CloseSettings);
                            }
                        })))
                    })
                    .child(Button::new("prompts-file-save").small().outline().label(tr(cx, "chat.save")).disabled(self.guard.busy() || too_large || bytes > budget).on_click(cx.listener(move |this, _, window, cx| {
                        this.save_file(&save_path, window, cx);
                    }))),
            );
        }
        card.into_any_element()
    }
}

impl Render for PromptsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut page = v_flex().gap_4().child(heading(cx, "settings.navPrompts", "settings.promptsLead"));
        if let Some(error) = &self.error {
            page = page.child(notice(cx, error.clone(), true));
        }
        page.child(self.render_builtin(window, cx)).child(self.render_global(cx)).child(self.render_files(cx)).child(self.render_kinds(cx))
    }
}

#[cfg(test)]
mod tests {
    use ::core::prelude::v1::test;

    use super::*;

    #[test]
    fn group_drafts_keep_edits_after_an_earlier_save() {
        let mut drafts = Drafts::default();
        drafts.remember_group("claude", "first".into(), "saved", false);
        drafts.remember_group("gpt", "other".into(), "default", false);
        drafts.remember_group("claude", "later".into(), "saved", true);
        drafts.group_saved("claude", "first");
        assert_eq!(drafts.groups["claude"], "later");
        drafts.group_saved("claude", "later");
        assert!(!drafts.groups.contains_key("claude"));
        assert_eq!(drafts.groups["gpt"], "other");
    }

    #[test]
    fn instruction_drafts_keep_original_expected_text_and_unsaved_deletions() {
        let mut drafts = Drafts::default();
        drafts.remember_file("a", "typed".into(), Some("original"), false);
        drafts.remember_file("b", "new".into(), None, false);
        drafts.remember_file("a", String::new(), Some("external change"), false);
        drafts.file_reloaded("a", "typed");
        assert_eq!(drafts.files["a"].expected.as_deref(), Some("original"));
        assert_eq!(drafts.files["a"].text, "");
        drafts.file_reloaded("a", "");
        assert!(!drafts.files.contains_key("a"));
        assert_eq!(drafts.files["b"].text, "new");
        assert!(drafts.files["b"].expected.is_none());
    }

    #[test]
    fn reverting_while_the_write_is_pending_is_also_a_subsequent_edit() {
        let mut drafts = Drafts::default();
        drafts.remember_group("gpt", "old".into(), "old", true);
        drafts.remember_file("a", "old".into(), Some("old"), true);
        drafts.group_saved("gpt", "submitted");
        drafts.file_reloaded("a", "submitted");
        assert_eq!(drafts.groups["gpt"], "old");
        assert_eq!(drafts.files["a"].text, "old");
    }

    #[test]
    fn reads_the_hosts_answer() {
        let status: Status = serde_json::from_value(json!({
            "builtin": { "maxChars": 20000, "groups": [{ "id": "claude", "custom": "", "defaultText": "You are Rainy" }] },
            "instructions": { "budgetBytes": 65536, "root": "/p", "files": [
                { "path": "/h/AGENTS.md", "label": "$RAINY_HOME/AGENTS.md", "global": true, "exists": false, "bytes": null, "text": null },
                { "path": "/p/AGENTS.md", "label": "AGENTS.md", "global": false, "exists": true, "bytes": 12, "text": "Run the tests" },
            ] },
        }))
        .unwrap();
        assert_eq!(status.builtin.groups[0].default_text, "You are Rainy");
        assert_eq!((status.instructions.files[1].bytes, status.instructions.files[1].text.as_deref()), (Some(12), Some("Run the tests")));
        assert_eq!((size_text(900), size_text(2048)), ("900 B".to_owned(), "2.0 KB".to_owned()));
    }
}
