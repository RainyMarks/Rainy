//! Models: saved models and the default, the model form with presets, discovery and the probe (`ModelsSection.tsx`).
//! The global prompt has moved to the prompts page.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, StyledExt as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::switch::Switch;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rainy_protocol::{ModelPreset, ModelSetup, ModelsStatus};
use serde_json::{Value, json};

use super::widgets::bind_input_change;
use super::{Section, segmented};
use crate::store::{Store, StoreEvent};
use crate::ui::chat::thinking_label;
use crate::ui::{tr, trf};

const LOCAL_CONTEXT: u64 = 100_000;
const API_CONTEXT: u64 = 1_000_000;
const APIS: [&str; 3] = ["openai-completions", "openai-responses", "anthropic-messages"];
const THINKING_FORMATS: [&str; 3] = ["openai", "deepseek", "qwen"];
const OUTPUT_FIELDS: [&str; 2] = ["max_tokens", "max_completion_tokens"];
/// A preset would replace the saved profile of the same provider, even if its model ID differs.
fn available_presets(status: &ModelsStatus) -> impl Iterator<Item = &ModelPreset> {
    status.presets.iter().filter(|preset| status.model(&preset.model.provider).is_none())
}

fn key_of(provider: &str, model: &str) -> String {
    format!("{provider}/{model}")
}

/// What the last discovery or probe found.
enum Outcome {
    Discovered(Vec<(String, Option<f64>)>),
    Probed { stream: bool, tool_call: bool, text: Option<String> },
}

pub struct ModelsPage {
    store: Entity<Store>,
    tab: Section,
    provider: Entity<InputState>,
    model: Entity<InputState>,
    base_url: Entity<InputState>,
    context: Entity<InputState>,
    output: Entity<InputState>,
    api_key: Entity<InputState>,
    local: bool,
    api: &'static str,
    /// A choice belongs to the model for which the menu offered it.
    thinking_model: String,
    thinking: String,
    thinking_format: &'static str,
    output_field: &'static str,
    /// Whether the model takes images; the form always sends it, so a saved profile says it outright.
    images: bool,
    show_compatibility: bool,
    /// The saved model the form edits (`provider/model`).
    editing: Option<String>,
    /// The preset loaded into the form and not saved yet.
    draft_preset: Option<String>,
    removing: Option<String>,
    outcome: Option<Outcome>,
    failure: Option<SharedString>,
    busy: bool,
    loaded: bool,
    // Keep drafts and ongoing probes across tabs, but don't start discovery until the tab opens.
    external_agents: Option<Entity<super::external_agents::ExternalAgentsCard>>,
    agent_server: Option<Entity<super::agent_server::AgentServerCard>>,
    proxy: Option<Entity<super::models_extra::ProxyCard>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<super::ShowSection> for ModelsPage {}

impl ModelsPage {
    pub fn new(store: Entity<Store>, tab: Section, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = |window: &mut Window, cx: &mut Context<Self>| cx.new(|cx| InputState::new(window, cx));
        let provider = input(window, cx);
        let model = input(window, cx);
        let base_url = input(window, cx);
        let context = input(window, cx);
        let output = input(window, cx);
        let api_key = cx.new(|cx| InputState::new(window, cx).masked(true));
        let subscriptions = vec![
            bind_input_change(&provider, window, cx),
            bind_input_change(&model, window, cx),
            bind_input_change(&base_url, window, cx),
            cx.subscribe_in(&store, window, |this, _, event: &StoreEvent, window, cx| match event {
                StoreEvent::PrefsChanged => {
                    this.load_saved(window, cx);
                    cx.notify();
                }
                StoreEvent::HostReconnected(_) => {
                    this.refresh_status(window, cx);
                    cx.notify();
                }
                StoreEvent::Host { name, .. } if name == "models.changed" => {
                    this.load_saved(window, cx);
                    cx.notify();
                }
                _ => {}
            }),
            cx.observe_in(&store, window, |this, store, window, cx| {
                if !this.loaded && store.read(cx).models.is_some() {
                    this.load_saved(window, cx);
                }
            }),
        ];
        let mut page = Self {
            tab,
            external_agents: None,
            agent_server: None,
            proxy: None,
            provider,
            model,
            base_url,
            context,
            output,
            api_key,
            store,
            local: true,
            api: "openai-completions",
            thinking_model: String::new(),
            thinking: String::new(),
            thinking_format: "openai",
            output_field: "max_tokens",
            images: false,
            show_compatibility: false,
            editing: None,
            draft_preset: None,
            removing: None,
            outcome: None,
            failure: None,
            busy: false,
            loaded: false,
            _subscriptions: subscriptions,
        };
        page.load_saved(window, cx);
        page
    }

    fn status(&self, cx: &App) -> Option<ModelsStatus> {
        self.store.read(cx).models.clone()
    }

    /// The first time models are known, the form shows the default model.
    fn load_saved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.loaded {
            return;
        }
        let Some(status) = self.status(cx) else { return };
        self.loaded = true;
        let selected = status.selected.as_ref().and_then(|selected| {
            status.models.iter().find(|model| model.provider == selected.provider && model.model == selected.model).cloned()
        });
        match selected {
            Some(model) => self.load(&model, Some(key_of(&model.provider, &model.model)), None, window, cx),
            None => self.load_empty(window, cx),
        }
    }

    fn set_input(&self, input: &Entity<InputState>, value: String, window: &mut Window, cx: &mut Context<Self>) {
        input.update(cx, |state, cx| state.set_value(value, window, cx));
    }

    fn load(&mut self, model: &ModelSetup, editing: Option<String>, preset: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.set_input(&self.provider.clone(), model.provider.clone(), window, cx);
        self.set_input(&self.model.clone(), model.model.clone(), window, cx);
        self.set_input(&self.base_url.clone(), model.base_url.clone(), window, cx);
        self.set_input(&self.context.clone(), format!("{}", model.context_window as u64), window, cx);
        let output = model.max_tokens.map(|tokens| format!("{}", tokens as u64)).unwrap_or_default();
        self.set_input(&self.output.clone(), output, window, cx);
        self.set_input(&self.api_key.clone(), String::new(), window, cx);
        self.local = model.local;
        let api = model.api.clone().unwrap_or_else(|| if model.local { "openai-completions".into() } else { "openai-responses".into() });
        self.api = APIS.iter().copied().find(|value| *value == api).unwrap_or("openai-completions");
        self.thinking_model = model.model.clone();
        self.thinking = model.thinking.clone().unwrap_or_default();
        self.thinking_format = THINKING_FORMATS.iter().copied().find(|value| Some(*value) == model.thinking_format.as_deref()).unwrap_or("openai");
        self.output_field = OUTPUT_FIELDS.iter().copied().find(|value| Some(*value) == model.max_tokens_field.as_deref()).unwrap_or("max_tokens");
        // The Host reports the setting in effect for saved models and presets; a new model starts without images.
        self.images = model.images.unwrap_or(false);
        self.editing = editing;
        self.draft_preset = preset;
        self.outcome = None;
        self.removing = None;
        self.failure = None;
        cx.notify();
    }

    fn load_empty(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let empty = ModelSetup {
            provider: String::new(),
            base_url: String::new(),
            model: String::new(),
            context_window: LOCAL_CONTEXT as f64,
            max_tokens: None,
            local: true,
            api: Some("openai-completions".into()),
            thinking: None,
            thinking_format: None,
            max_tokens_field: None,
            images: None,
        };
        self.load(&empty, None, None, window, cx);
    }

    fn value(&self, input: &Entity<InputState>, cx: &App) -> String {
        input.read(cx).value().trim().to_owned()
    }

    /// The connection fields discovery needs.
    fn connection(&self, cx: &App) -> Result<Value, SharedString> {
        let (provider, base_url) = (self.value(&self.provider, cx), self.value(&self.base_url, cx));
        if provider.is_empty() || base_url.is_empty() {
            return Err(tr(cx, "settings.settingsRequiredDiscovery"));
        }
        let mut value = json!({ "provider": provider, "baseURL": base_url, "api": self.api });
        let key = self.api_key.read(cx).value().to_string();
        if !key.trim().is_empty() {
            value["apiKey"] = json!(key);
        }
        Ok(value)
    }

    /// The profile the form describes now, for the reasoning levels its model offers.
    fn form_profile(&self, cx: &App) -> ModelSetup {
        ModelSetup {
            provider: self.value(&self.provider, cx),
            base_url: self.value(&self.base_url, cx),
            model: self.value(&self.model, cx),
            context_window: 0.,
            max_tokens: None,
            local: self.local,
            api: Some(self.api.to_owned()),
            thinking: Some(self.thinking.clone()),
            thinking_format: (self.api == "openai-completions").then(|| self.thinking_format.to_owned()),
            max_tokens_field: None,
            images: None,
        }
    }

    /// The whole form as `ModelSetupInput`.
    fn setup(&self, cx: &App) -> Result<Value, SharedString> {
        let mut value = self.connection(cx).map_err(|_| tr(cx, "settings.settingsRequiredModel"))?;
        let (model, context, output) = (self.value(&self.model, cx), self.value(&self.context, cx), self.value(&self.output, cx));
        if model.is_empty() || context.is_empty() {
            return Err(tr(cx, "settings.settingsRequiredModel"));
        }
        let positive = |text: &str| text.parse::<u64>().ok().filter(|value| *value > 0);
        let Some(context) = positive(&context) else { return Err(tr(cx, "settings.settingsInvalidNumber")) };
        let output = if output.is_empty() { None } else { Some(positive(&output).ok_or_else(|| tr(cx, "settings.settingsInvalidNumber"))?) };
        value["model"] = json!(model);
        value["contextWindow"] = json!(context);
        value["local"] = json!(self.local);
        if self.thinking_model == model && !self.thinking.is_empty() {
            value["thinking"] = json!(self.thinking);
        }
        value["images"] = json!(self.images);
        if let Some(output) = output {
            value["maxTokens"] = json!(output);
        }
        if self.api == "openai-completions" {
            value["thinkingFormat"] = json!(self.thinking_format);
            value["maxTokensField"] = json!(self.output_field);
        }
        Ok(value)
    }

    /// Run one Host request at a time; `done` gets the result, a failure shows under the form.
    fn request(&mut self, method: &'static str, params: Value, done: impl FnOnce(&mut Self, Value, &mut Window, &mut Context<Self>) + 'static, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.failure = None;
        cx.notify();
        let request = self.store.read(cx).call(method, params);
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(value) => done(this, value, window, cx),
                    Err(error) => this.failure = Some(crate::ui::error_text(cx, &error)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn accept_status(&mut self, value: Value, cx: &mut Context<Self>) {
        if let Ok(status) = serde_json::from_value::<ModelsStatus>(value) {
            self.store.update(cx, |store, cx| {
                store.models = Some(status);
                cx.notify();
            });
        }
    }

    fn refresh_status(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let request = self.store.read(cx).call("models.status", Value::Null);
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(value) = request.await {
                let _ = this.update(cx, |this, cx| this.accept_status(value, cx));
            }
        })
        .detach();
    }

    fn notify_success(&self, key: &str, window: &mut Window, cx: &mut App) {
        window.push_notification(Notification::success(tr(cx, key)), cx);
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut setup = match self.setup(cx) {
            Ok(setup) => setup,
            Err(error) => {
                self.failure = Some(error);
                cx.notify();
                return;
            }
        };
        if let Some(editing) = &self.editing {
            setup["previousProvider"] = json!(editing.split('/').next().unwrap_or_default());
        }
        self.request("models.configure", setup, |this, saved, window, cx| {
            let provider = saved.get("provider").and_then(Value::as_str).unwrap_or_default();
            let model = saved.get("model").and_then(Value::as_str).unwrap_or_default();
            this.editing = Some(key_of(provider, model));
            this.draft_preset = None;
            this.outcome = None;
            let key = this.api_key.clone();
            key.update(cx, |state, cx| state.set_value("", window, cx));
            this.refresh_status(window, cx);
            this.notify_success("settings.settingsSaved", window, cx);
        }, window, cx);
    }

    fn select(&mut self, model: &ModelSetup, thinking: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let mut params = json!({ "provider": model.provider, "model": model.model });
        if let Some(thinking) = thinking {
            params["thinking"] = json!(thinking);
        }
        self.removing = None;
        self.request("models.select", params, |this, status, window, cx| {
            this.accept_status(status, cx);
            this.notify_success("settings.settingsApplied", window, cx);
        }, window, cx);
    }

    fn remove(&mut self, model: &ModelSetup, window: &mut Window, cx: &mut Context<Self>) {
        let key = key_of(&model.provider, &model.model);
        if self.removing.as_deref() != Some(key.as_str()) {
            self.removing = Some(key);
            cx.notify();
            return;
        }
        self.removing = None;
        self.request("models.remove", json!({ "provider": model.provider }), move |this, status, window, cx| {
            this.accept_status(status, cx);
            if this.editing.as_deref() == Some(key.as_str()) {
                this.load_empty(window, cx);
            }
        }, window, cx);
    }

    fn render_list(&self, status: &ModelsStatus, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let name_of = |key: &str| {
            status.presets.iter().find(|preset| key_of(&preset.model.provider, &preset.model.model) == key).map_or_else(|| key.to_owned(), |preset| preset.name.clone())
        };
        let mut rows: Vec<AnyElement> = Vec::new();
        for model in &status.models {
            let key = key_of(&model.provider, &model.model);
            let default = status.selected.as_ref().is_some_and(|selected| key_of(&selected.provider, &selected.model) == key);
            let kind = tr(cx, if model.local { "settings.settingsLocalModel" } else { "settings.settingsApiModel" });
            let detail = trf(cx, "settings.modelContext", &[("kind", &kind), ("context", &(model.context_window as u64))]);
            // The default model's level, as chats start with it; only a model with levels to choose from shows it.
            let reasoning = model.reasoning();
            let toggle = reasoning.toggle();
            let current = reasoning.choose(status.selected.as_ref().and_then(|selected| selected.thinking.as_deref()).or(model.thinking.as_deref()));
            let (select_model, edit_model, remove_model) = (model.clone(), model.clone(), model.clone());
            let edit_key = key.clone();
            let thinking_model = model.clone();
            let page = cx.weak_entity();
            let locale = self.store.read(cx).locale();
            let actions = h_flex()
                .gap_1()
                .when_some(current.filter(|_| default && reasoning.adjustable()), |this, current| {
                    this.child(
                        Button::new(ElementId::Name(format!("thinking-{key}").into()))
                            .small()
                            .outline()
                            .label(thinking_label(locale, current, toggle))
                            .tooltip(tr(cx, "chat.thinkingTitle"))
                            .dropdown_caret(true)
                            .dropdown_menu(move |mut menu, _, _| {
                                for level in reasoning.levels() {
                                    let (page, model) = (page.clone(), thinking_model.clone());
                                    menu = menu.item(PopupMenuItem::new(thinking_label(locale, level, toggle)).checked(level == current).on_click(move |_, window, cx| {
                                        let _ = page.update(cx, |this, cx| this.select(&model, Some(level.as_str().to_owned()), window, cx));
                                    }));
                                }
                                menu
                            }),
                    )
                })
                .when(!default, |this| {
                    this.child(
                        Button::new(ElementId::Name(format!("default-{key}").into()))
                            .small()
                            .outline()
                            .label(tr(cx, "settings.modelUseDefault"))
                            .disabled(self.busy)
                            .on_click(cx.listener(move |this, _, window, cx| this.select(&select_model, None, window, cx))),
                    )
                })
                .child(
                    Button::new(ElementId::Name(format!("edit-{key}").into()))
                        .small()
                        .ghost()
                        .label(tr(cx, "settings.modelEdit"))
                        .disabled(self.busy)
                        .on_click(cx.listener(move |this, _, window, cx| this.load(&edit_model, Some(edit_key.clone()), None, window, cx))),
                )
                .child(
                    Button::new(ElementId::Name(format!("remove-{key}").into()))
                        .small()
                        .ghost()
                        .label(tr(cx, if self.removing.as_deref() == Some(key.as_str()) { "settings.modelRemoveConfirm" } else { "settings.modelRemove" }))
                        .disabled(self.busy)
                        .on_click(cx.listener(move |this, _, window, cx| this.remove(&remove_model, window, cx))),
                );
            rows.push(self.item(name_of(&key).into(), detail, default, status.credentials.contains(&model.provider), false, self.editing.as_deref() == Some(key.as_str()), actions.into_any_element(), cx));
        }
        // On first use, show the presets directly. Once configured, keep them in the Add menu.
        if status.models.is_empty() {
            for preset in &status.presets {
                let kind = tr(cx, if preset.model.local { "settings.settingsLocalModel" } else { "settings.settingsApiModel" });
                let detail = trf(cx, "settings.modelContext", &[("kind", &kind), ("context", &(preset.model.context_window as u64))]);
                let (model, name) = (preset.model.clone(), preset.name.clone());
                let action = Button::new(ElementId::Name(format!("preset-{}", preset.name).into()))
                    .small()
                    .outline()
                    .label(tr(cx, "settings.modelLoadPreset"))
                    .disabled(self.busy)
                    .on_click(cx.listener(move |this, _, window, cx| this.load(&model, None, Some(name.clone()), window, cx)));
                rows.push(self.item(preset.name.clone().into(), detail, false, false, true, self.draft_preset.as_deref() == Some(preset.name.as_str()), action.into_any_element(), cx));
            }
        }
        v_flex()
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.border)
            .bg(theme.group_box)
            .when(status.models.is_empty(), |this| {
                this.child(div().px_4().py_3().text_sm().text_color(theme.muted_foreground).child(tr(cx, "settings.modelsEmpty")))
            })
            .children(rows.into_iter().enumerate().map(|(index, row)| div().when(index > 0, |this| this.border_t_1().border_color(theme.border)).child(row)))
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn item(&self, title: SharedString, detail: SharedString, default: bool, key_stored: bool, preset: bool, current: bool, actions: AnyElement, cx: &App) -> AnyElement {
        let theme = cx.theme();
        h_flex()
            .px_4()
            .py_2p5()
            .gap_3()
            .items_center()
            .when(current, |this| this.bg(theme.list_active))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(div().text_sm().font_medium().child(title))
                            .when(default, |this| this.child(Tag::success().small().child(tr(cx, "settings.modelDefault"))))
                            .when(key_stored, |this| this.child(Tag::secondary().small().child(tr(cx, "settings.modelKeyStored"))))
                            .when(preset, |this| this.child(Tag::secondary().small().child(tr(cx, "settings.modelPreset")))),
                    )
                    .child(div().text_xs().text_color(theme.muted_foreground).child(detail)),
            )
            .child(actions)
            .into_any_element()
    }

    fn field(&self, label: SharedString, input: &Entity<InputState>, cx: &App) -> impl IntoElement {
        v_flex().gap_1().flex_1().min_w(px(200.)).child(div().text_xs().text_color(cx.theme().muted_foreground).child(label)).child(Input::new(input).small())
    }

    fn choice(&self, id: &str, label: SharedString, current: &str, items: Vec<(String, SharedString)>, change: impl Fn(&mut Self, String) + 'static, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = items.iter().find(|(value, _)| value == current).map_or_else(|| SharedString::from(current.to_owned()), |(_, label)| label.clone());
        let page = cx.weak_entity();
        let change = std::rc::Rc::new(change);
        let current = current.to_owned();
        v_flex().gap_1().flex_1().min_w(px(200.)).child(div().text_xs().text_color(cx.theme().muted_foreground).child(label)).child(
            Button::new(ElementId::Name(id.to_owned().into())).small().outline().label(shown).dropdown_caret(true).dropdown_menu(move |mut menu, _, _| {
                for (value, label) in &items {
                    let (page, change, value) = (page.clone(), change.clone(), value.clone());
                    menu = menu.item(PopupMenuItem::new(label.clone()).checked(*value == current).on_click(move |_, _, cx| {
                        let value = value.clone();
                        let change = change.clone();
                        let _ = page.update(cx, |this, cx| {
                            change(this, value);
                            cx.notify();
                        });
                    }));
                }
                menu
            }),
        )
    }

    fn render_form(&self, status: Option<&ModelsStatus>, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let provider = self.value(&self.provider, cx);
        let key_stored = status.is_some_and(|status| status.credentials.contains(&provider));
        let key_label = if !key_stored {
            if self.local { "settings.settingsApiKey" } else { "settings.settingsApiKeyRequired" }
        } else if status.and_then(|status| status.keys_encrypted) == Some(true) {
            "settings.settingsApiKeyEncrypted"
        } else {
            "settings.settingsApiKeyStored"
        };
        let title = match (&self.editing, &self.draft_preset) {
            (Some(editing), _) => trf(cx, "settings.modelEditTitle", &[("name", editing)]),
            (None, Some(preset)) => trf(cx, "settings.settingsPreset", &[("name", preset)]),
            _ => tr(cx, "settings.settingsAddModel"),
        };
        // The levels of the model the form describes now, saved or not: the same table the Host and the composer use.
        let profile = self.form_profile(cx);
        let reasoning = profile.reasoning();
        let locale = self.store.read(cx).locale();
        let mut levels = vec![(String::new(), tr(cx, "settings.modelThinkingAuto"))];
        levels.extend(reasoning.levels().map(|level| (level.as_str().to_owned(), thinking_label(locale, level, reasoning.toggle()).into())));
        let shown_thinking = if profile.model == self.thinking_model && !self.thinking.is_empty() {
            reasoning.choose(Some(&self.thinking)).map_or("", |level| level.as_str())
        } else {
            ""
        };
        let local = self.local;
        let kind_items = vec![("local", tr(cx, "settings.settingsLocalModel")), ("api", tr(cx, "settings.settingsApiModel"))];
        let kind_page = cx.weak_entity();
        let kind_seg = segmented(
            "model-kind",
            kind_items,
            if local { "local" } else { "api" },
            window,
            cx,
            move |value, window, cx| {
                let _ = kind_page.update(cx, |this, cx| {
                    let local = value == "local";
                    if this.local != local {
                        this.local = local;
                        this.api = if local { "openai-completions" } else { "openai-responses" };
                        if this.editing.is_none() && this.draft_preset.is_none() {
                            let context = this.context.clone();
                            let value = format!("{}", if local { LOCAL_CONTEXT } else { API_CONTEXT });
                            context.update(cx, |state, cx| state.set_value(value, window, cx));
                        }
                        cx.notify();
                    }
                });
            },
        );
        let mut form = v_flex()
            .gap_3()
            .p_4()
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.border)
            .bg(theme.group_box)
            .child(div().text_sm().font_semibold().child(title))
            .child(kind_seg)
            .child(h_flex().gap_3().flex_wrap().child(self.field(tr(cx, "settings.settingsProvider"), &self.provider, cx)).child(self.field(tr(cx, "settings.settingsModelId"), &self.model, cx)))
            .child(self.field(tr(cx, "settings.settingsBaseUrl"), &self.base_url, cx))
            .child(h_flex().gap_3().flex_wrap().child(self.field(tr(cx, "settings.settingsContext"), &self.context, cx)).child(self.field(tr(cx, "settings.settingsOutput"), &self.output, cx)))
            .child(self.field(tr(cx, key_label), &self.api_key, cx))
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(Switch::new("model-images").checked(self.images).on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.images = *checked;
                        cx.notify();
                    })))
                    .child(
                        v_flex()
                            .flex_1()
                            .child(div().text_sm().child(tr(cx, "settings.modelImages")))
                            .child(div().text_xs().text_color(theme.muted_foreground).child(tr(cx, "settings.modelImagesHint"))),
                    ),
            )
            .child(
                div()
                    .id("compatibility")
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_compatibility = !this.show_compatibility;
                        cx.notify();
                    }))
                    .child(format!("{} {}", if self.show_compatibility { "▾" } else { "▸" }, tr(cx, "settings.settingsCompatibility"))),
            );
        if self.show_compatibility {
            let apis: Vec<(String, SharedString)> = APIS.iter().map(|api| ((*api).to_owned(), SharedString::from(*api))).collect();
            let formats: Vec<(String, SharedString)> = THINKING_FORMATS.iter().map(|value| ((*value).to_owned(), SharedString::from(*value))).collect();
            let fields: Vec<(String, SharedString)> = OUTPUT_FIELDS.iter().map(|value| ((*value).to_owned(), SharedString::from(*value))).collect();
            let thinking: AnyElement = if reasoning.adjustable() {
                self.choice("model-thinking", tr(cx, "settings.settingsThinking"), shown_thinking, levels, move |this, value| {
                    this.thinking_model = profile.model.clone();
                    this.thinking = value;
                }, cx).into_any_element()
            } else {
                let note = if self.api != "anthropic-messages" && profile.base_url.split('/').nth(2).is_some_and(|host| host.eq_ignore_ascii_case("api.anthropic.com")) {
                    "settings.modelThinkingMessages"
                } else if reasoning.reasons() { "chat.thinkingFixed" } else { "chat.thinkingNone" };
                v_flex()
                    .gap_1()
                    .flex_1()
                    .min_w(px(200.))
                    .child(div().text_xs().text_color(theme.muted_foreground).child(tr(cx, "settings.settingsThinking")))
                    .child(div().text_sm().text_color(theme.muted_foreground).child(tr(cx, note)))
                    .into_any_element()
            };
            let mut row = h_flex()
                .gap_3()
                .flex_wrap()
                .child(self.choice("model-api", tr(cx, "settings.settingsProtocol"), self.api, apis, |this, value| {
                    this.api = APIS.iter().copied().find(|api| *api == value).unwrap_or("openai-completions");
                }, cx))
                .child(thinking);
            if self.api == "openai-completions" {
                row = row
                    .child(self.choice("model-thinking-format", tr(cx, "settings.settingsThinkingFormat"), self.thinking_format, formats, |this, value| {
                        this.thinking_format = THINKING_FORMATS.iter().copied().find(|format| *format == value).unwrap_or("openai");
                    }, cx))
                    .child(self.choice("model-output-field", tr(cx, "settings.settingsOutputField"), self.output_field, fields, |this, value| {
                        this.output_field = OUTPUT_FIELDS.iter().copied().find(|field| *field == value).unwrap_or("max_tokens");
                    }, cx));
            }
            form = form.child(row);
        }
        form = form.child(
            h_flex()
                .gap_2()
                .child(Button::new("model-save").primary().small().label(tr(cx, "settings.settingsSaveModel")).loading(self.busy).on_click(cx.listener(|this, _, window, cx| this.save(window, cx))))
                .child(Button::new("model-discover").outline().small().label(tr(cx, "settings.settingsDiscoverModels")).disabled(self.busy).on_click(cx.listener(|this, _, window, cx| {
                    match this.connection(cx) {
                        Ok(params) => this.request("models.discover", params, |this, value, _, _| {
                            let models = value.as_array().cloned().unwrap_or_default().into_iter().filter_map(|model| {
                                Some((model.get("id")?.as_str()?.to_owned(), model.get("contextWindow").and_then(Value::as_f64)))
                            }).collect();
                            this.outcome = Some(Outcome::Discovered(models));
                        }, window, cx),
                        Err(error) => {
                            this.failure = Some(error);
                            cx.notify();
                        }
                    }
                })))
                .child(Button::new("model-probe").outline().small().label(tr(cx, "settings.settingsProbeModel")).disabled(self.busy).on_click(cx.listener(|this, _, window, cx| {
                    match this.setup(cx) {
                        Ok(params) => this.request("models.probe", params, |this, value, _, _| {
                            this.outcome = Some(Outcome::Probed {
                                stream: value.get("stream").and_then(Value::as_bool).unwrap_or(false),
                                tool_call: value.get("toolCall").and_then(Value::as_bool).unwrap_or(false),
                                text: value.get("text").and_then(Value::as_str).map(str::to_owned),
                            });
                        }, window, cx),
                        Err(error) => {
                            this.failure = Some(error);
                            cx.notify();
                        }
                    }
                }))),
        );
        if let Some(failure) = &self.failure {
            form = form.child(div().text_sm().text_color(theme.danger).child(failure.clone()));
        }
        match &self.outcome {
            Some(Outcome::Probed { stream, tool_call, text }) => {
                let verdict = |passed: bool| tr(cx, if passed { "settings.settingsPass" } else { "settings.settingsNotVerified" });
                let mut message = trf(cx, "settings.settingsProbeResult", &[("stream", &verdict(*stream)), ("tools", &verdict(*tool_call))]).to_string();
                if let Some(text) = text.as_ref().filter(|text| !text.is_empty()) {
                    message.push('\n');
                    message.push_str(&trf(cx, "settings.settingsProbeReply", &[("text", text)]));
                }
                form = form.child(div().p_3().rounded(theme.radius).bg(theme.muted).text_sm().whitespace_normal().child(message));
            }
            Some(Outcome::Discovered(models)) if models.is_empty() => {
                form = form.child(div().p_3().rounded(theme.radius).bg(theme.muted).text_sm().child(tr(cx, "settings.settingsNoModels")));
            }
            Some(Outcome::Discovered(models)) => {
                let current = self.value(&self.model, cx);
                form = form.child(
                    v_flex()
                        .gap_2()
                        .p_3()
                        .rounded(theme.radius)
                        .bg(theme.muted)
                        .child(div().text_sm().child(trf(cx, "settings.settingsDiscovered", &[("count", &models.len())])))
                        .child(h_flex().gap_1().flex_wrap().children(models.iter().map(|(id, context)| {
                            let (id, context) = (id.clone(), *context);
                            Button::new(ElementId::Name(format!("found-{id}").into()))
                                .xsmall()
                                .outline()
                                .selected(current == id)
                                .label(id.clone())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let (model, context_input) = (this.model.clone(), this.context.clone());
                                    model.update(cx, |state, cx| state.set_value(id.clone(), window, cx));
                                    if let (Some(context), true) = (context, this.editing.is_none()) {
                                        context_input.update(cx, |state, cx| state.set_value(format!("{}", context as u64), window, cx));
                                    }
                                    cx.notify();
                                }))
                        }))),
                );
            }
            None => {}
        }
        form.into_any_element()
    }

    fn presets_menu(&self, status: &ModelsStatus, cx: &mut Context<Self>) -> Option<AnyElement> {
        if status.models.is_empty() {
            return None;
        }
        let presets: Vec<_> = available_presets(status).cloned().collect();
        if presets.is_empty() {
            return None;
        }
        let page = cx.weak_entity();
        Some(
            Button::new("model-add-preset")
                .small()
                .outline()
                .label(tr(cx, "settings.modelsAddPreset"))
                .disabled(self.busy)
                .dropdown_caret(true)
                .dropdown_menu(move |mut menu, _, _| {
                    for preset in &presets {
                        let (page, preset) = (page.clone(), preset.clone());
                        menu = menu.item(PopupMenuItem::new(preset.name.clone()).on_click(move |_, window, cx| {
                            let _ = page.update(cx, |this, cx| this.load(&preset.model, None, Some(preset.name.clone()), window, cx));
                        }));
                    }
                    menu
                })
                .into_any_element(),
        )
    }

    fn render_profiles(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let status = self.status(cx);
        let presets = status.as_ref().and_then(|status| self.presets_menu(status, cx));
        let list = status.as_ref().map(|status| self.render_list(status, cx));
        let form = self.render_form(status.as_ref(), window, cx);
        let unreadable = status.as_ref().and_then(|status| status.keys_unreadable.clone());
        let theme = cx.theme();
        v_flex()
            .gap_4()
            .when_some(unreadable, |this, text| this.child(div().p_3().rounded(theme.radius).border_1().border_color(theme.danger).text_sm().child(text)))
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .items_center()
                    .child(div().flex_1().text_sm().font_semibold().child(tr(cx, "settings.settingsDefaultModel")))
                    .children(presets)
                    .child(Button::new("model-add").small().outline().label(tr(cx, "settings.settingsAddModel")).disabled(self.busy).on_click(cx.listener(|this, _, window, cx| this.load_empty(window, cx)))),
            )
            .children(list)
            .child(form)
            .into_any_element()
    }

    pub(super) fn select_tab(&mut self, tab: Section, cx: &mut Context<Self>) {
        if self.tab != tab {
            self.tab = tab;
            self.removing = None;
            cx.notify();
        }
    }
}

impl Render for ModelsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.load_saved(window, cx);
        let content = v_flex().gap_4();
        match self.tab {
            Section::External => {
                let store = self.store.clone();
                let agents = self.external_agents.get_or_insert_with(|| cx.new(|cx| super::external_agents::ExternalAgentsCard::new(store.clone(), window, cx))).clone();
                let server = self.agent_server.get_or_insert_with(|| cx.new(|cx| super::agent_server::AgentServerCard::new(store, cx))).clone();
                content.child(agents).child(server)
            }
            Section::EditorAi => {
                let store = self.store.read(cx);
                content
                    .child(super::models_extra::editor_ai(&store.prefs, store.models.as_ref(), cx))
                    .child(super::models_extra::web_search(&store.prefs, store.models.as_ref(), cx))
                    .child(h_flex().child(Button::new("model-prompts").small().ghost().label(tr(cx, "settings.promptsOpen")).on_click(cx.listener(|_, _, _, cx| {
                        cx.emit(super::ShowSection(super::Section::Prompts));
                    }))))
            }
            Section::Proxy => {
                let store = self.store.clone();
                let proxy = self.proxy.get_or_insert_with(|| cx.new(|cx| super::models_extra::ProxyCard::new(store, window, cx))).clone();
                content.child(proxy)
            }
            _ => content.child(self.render_profiles(window, cx)),
        }
    }
}

#[cfg(test)]
mod tests {
    use ::core::prelude::v1::test;
    use super::*;

    #[test]
    fn available_presets_exclude_saved_providers_and_keep_their_order() {
        let setup = |provider: &str, model: &str| json!({ "provider": provider, "model": model, "baseURL": "https://example.org" });
        let mut status: ModelsStatus = serde_json::from_value(json!({
            "presets": [
                { "name": "First", "model": setup("one", "a") },
                { "name": "Second", "model": setup("two", "b") },
            ],
        })).unwrap();
        let names = |status: &ModelsStatus| available_presets(status).map(|preset| preset.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&status), ["First", "Second"]);
        status.models.push(serde_json::from_value(setup("one", "custom")).unwrap());
        assert_eq!(names(&status), ["Second"]);
        status.models.push(serde_json::from_value(setup("two", "b")).unwrap());
        assert!(names(&status).is_empty());
    }
}
