//! Saved model profiles, presets, discovery and the connection probe (3.x `models.ts`).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rainy_protocol::chat::{AssistantBlock, AssistantMessage};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::budget::resolve_budget;
use super::llm::{self, Level, Llm, Message, Model, Request, ToolSpec};
use crate::error::{HostError, HostResult};
use crate::locale::l;
use crate::network::Network;
use crate::settings::{GLOBAL_PROMPT_MAX_CHARS, LOCAL_NO_KEY, ModelSelection, ModelSetup, Settings, provider_id};

fn preset(provider: &str, base_url: &str, model: &str, context_window: u64, max_tokens: u64, api: &str, thinking: &str, thinking_format: Option<&str>) -> ModelSetup {
    ModelSetup {
        provider: provider.into(),
        base_url: base_url.into(),
        model: model.into(),
        context_window,
        max_tokens: Some(max_tokens),
        local: false,
        api: Some(api.into()),
        thinking: Some(thinking.into()),
        thinking_format: thinking_format.map(str::to_owned),
        max_tokens_field: None,
        images: None,
    }
}

/// Official DeepSeek API with Rainy's context default; it takes images, which Settings can turn off.
/// Its 393,216 output cap is preserved on requests while `resolve_budget` caps the input reservation at 32,768.
pub fn deepseek_flash() -> ModelSetup {
    ModelSetup {
        images: Some(true),
        ..preset("rainy-deepseek", "https://api.deepseek.com", "deepseek-flash", 1_000_000, 393_216, "openai-responses", "max", Some("deepseek"))
    }
}

/// The presets Settings → Models offers.
pub fn presets() -> Vec<(&'static str, ModelSetup)> {
    vec![
        ("DeepSeek V4.1 Flash", deepseek_flash()),
        // A 200K window keeps long chats affordable.
        ("Claude Opus 5.5", preset("rainy-claude", "https://api.anthropic.com", "claude-opus-5-5", 200_000, 64_000, "anthropic-messages", "high", None)),
        // A 100K window keeps every request in Haiku's lower price tier.
        ("Claude Haiku 5.5", preset("rainy-claude-haiku", "https://api.anthropic.com", "claude-haiku-5-5", 100_000, 16_000, "anthropic-messages", "high", None)),
    ]
}

/// Both Claude presets share one key.
fn credential_shared(left: &str, right: &str) -> bool {
    let claude = ["rainy-claude", "rainy-claude-haiku"];
    claude.contains(&left) && claude.contains(&right)
}

/// A profile as `models.status` shows it: with the image setting in effect, so a form shows what requests do.
fn with_images(setup: &ModelSetup) -> ModelSetup {
    ModelSetup { images: Some(Model::from_setup(setup, 0).images), ..setup.clone() }
}

/// The levels a profile's model offers, weakest first (`rainy_protocol::reasoning`); none for a model without
/// reasoning control.
pub fn thinking_levels(setup: &ModelSetup) -> Vec<Level> {
    llm::reasoning_of(setup).levels().collect()
}

/// The level a request uses: the one asked for, else the profile's, else the provider's default, moved to the nearest
/// the model offers (a model that cannot turn reasoning off thinks a little instead). None for a model without levels.
pub fn effective_thinking(setup: &ModelSetup, requested: Option<&str>) -> Option<Level> {
    llm::reasoning_of(setup).choose(requested.or(setup.thinking.as_deref()))
}

/// A model resolved for one request.
#[derive(Clone, Debug)]
pub struct Resolved {
    pub setup: ModelSetup,
    pub model: Model,
    pub thinking: Option<Level>,
}

impl Resolved {
    /// The selection that names this model.
    pub fn selection(&self) -> ModelSelection {
        ModelSelection { provider: self.setup.provider.clone(), model: self.setup.model.clone(), thinking: self.thinking.map(|level| level.as_str().to_owned()) }
    }
}

fn string<'a>(input: &'a Value, field: &str) -> Option<&'a str> {
    input.get(field).and_then(Value::as_str)
}

/// Connection fields, checked without echoing a credential in an error.
struct Connection {
    provider: String,
    base_url: String,
    api: String,
    api_key: Option<String>,
}

fn parse_connection(input: &Value) -> HostResult<Connection> {
    let invalid = |zh: &str, en: &str| HostError::invalid(l(zh, en));
    if !input.is_object() {
        return Err(invalid("模型设置必须是对象。", "Model settings must be an object."));
    }
    let provider = string(input, "provider").filter(|provider| provider_id(provider)).ok_or_else(|| invalid("供应商 ID 只允许小写字母、数字和连字符。", "The provider ID may contain only lowercase letters, digits and hyphens."))?;
    let base = string(input, "baseURL").ok_or_else(|| invalid("请填写服务地址。", "Enter the service address."))?;
    let url = url::Url::parse(base).map_err(|_| invalid("服务地址必须是有效的 HTTP(S) Base URL。", "The service address must be a valid HTTP(S) base URL."))?;
    if !["http", "https"].contains(&url.scheme()) || !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some() {
        return Err(invalid("服务地址必须是 HTTP(S) Base URL，不能包含密钥或查询参数。", "The service address must be an HTTP(S) base URL without credentials or query parameters."));
    }
    let api = string(input, "api").filter(|api| llm::Api::parse(api).is_some()).ok_or_else(|| invalid("不支持的 API 协议。", "This API protocol is not supported."))?;
    // A pasted full endpoint names its protocol; Rainy appends the path itself.
    let (url, api) = match rainy_protocol::models::split_endpoint(url.as_str()) {
        Some((base, endpoint_api)) => (url::Url::parse(&base).map_err(|_| invalid("服务地址无效。", "The service address is not valid."))?, endpoint_api),
        None => (url, api),
    };
    let api_key = match input.get("apiKey") {
        None | Some(Value::Null) => None,
        Some(Value::String(key)) => Some(key.clone()),
        Some(_) => return Err(invalid("密钥格式无效。", "The key format is invalid.")),
    };
    Ok(Connection { provider: provider.into(), base_url: url.as_str().trim_end_matches('/').into(), api: api.into(), api_key })
}

/// A model form: the profile, its typed key, and the provider id it was saved under before.
struct SetupInput {
    setup: ModelSetup,
    api_key: Option<String>,
    previous_provider: Option<String>,
}

fn parse_setup(input: &Value) -> HostResult<SetupInput> {
    let invalid = |zh: &str, en: &str| HostError::invalid(l(zh, en));
    if !input.is_object() {
        return Err(invalid("模型设置必须是对象。", "Model settings must be an object."));
    }
    let model = string(input, "model").map(str::trim).filter(|model| !model.is_empty()).ok_or_else(|| invalid("请填写服务地址和模型 ID。", "Enter the service address and the model ID."))?;
    let (Some(context_window), Some(local)) = (input.get("contextWindow").and_then(Value::as_u64), input.get("local").and_then(Value::as_bool)) else {
        return Err(invalid("请填写实际上下文长度并选择本地或 API 模型。", "Enter the actual context length and choose a local or API model."));
    };
    let max_tokens = match input.get("maxTokens") {
        None | Some(Value::Null) => None,
        Some(value) => Some(value.as_u64().ok_or_else(|| invalid("输出上限必须是数字。", "The output limit must be a number."))?),
    };
    resolve_budget(context_window, max_tokens)?;
    let mut with_api = input.clone();
    if input.get("api").is_none_or(Value::is_null) {
        with_api["api"] = json!(if local { "openai-completions" } else { "openai-responses" });
    }
    let connection = parse_connection(&with_api)?;
    let thinking = string(input, "thinking").map(str::to_owned);
    if input.get("thinking").is_some_and(|value| !value.is_null()) && thinking.as_deref().and_then(Level::parse).is_none() {
        return Err(invalid("推理档位无效。", "The reasoning level is invalid."));
    }
    let thinking_format = string(input, "thinkingFormat").map(str::to_owned);
    if input.get("thinkingFormat").is_some_and(|value| !value.is_null()) && !thinking_format.as_deref().is_some_and(|format| ["openai", "deepseek", "qwen"].contains(&format)) {
        return Err(invalid("推理协议无效。", "The reasoning format is invalid."));
    }
    let max_tokens_field = string(input, "maxTokensField").map(str::to_owned);
    if input.get("maxTokensField").is_some_and(|value| !value.is_null()) && !max_tokens_field.as_deref().is_some_and(|field| ["max_tokens", "max_completion_tokens"].contains(&field)) {
        return Err(invalid("输出参数格式无效。", "The output limit field is invalid."));
    }
    let images = match input.get("images") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(images)) => Some(*images),
        Some(_) => return Err(invalid("图片输入设置无效。", "The image input setting is invalid.")),
    };
    let previous_provider = string(input, "previousProvider").filter(|provider| provider_id(provider)).map(str::to_owned);
    Ok(SetupInput {
        setup: ModelSetup {
            provider: connection.provider,
            base_url: connection.base_url,
            model: model.into(),
            context_window,
            max_tokens,
            local,
            api: Some(connection.api),
            thinking,
            thinking_format,
            max_tokens_field,
            images,
        },
        api_key: connection.api_key,
        previous_provider,
    })
}

type Listener = Box<dyn Fn(&Value) + Send + Sync>;

/// Model settings of one Host.
pub struct Models {
    settings: Arc<Settings>,
    network: Arc<Network>,
    pub llm: Arc<Llm>,
    listeners: Mutex<Vec<Listener>>,
}

impl Models {
    pub fn new(settings: Arc<Settings>, network: Arc<Network>, llm: Arc<Llm>) -> Self {
        Self { settings, network, llm, listeners: Mutex::default() }
    }

    pub fn on_change(&self, listener: impl Fn(&Value) + Send + Sync + 'static) {
        self.listeners.lock().unwrap().push(Box::new(listener));
    }

    fn publish(&self) {
        let status = self.status();
        for listener in self.listeners.lock().unwrap().iter() {
            listener(&status);
        }
    }

    /// Saved models, keys present, selection, presets and the global prompt.
    pub fn status(&self) -> Value {
        let data = self.settings.get();
        let presets = presets();
        let mut providers: Vec<String> = Vec::new();
        for provider in data.models.iter().map(|model| model.provider.clone()).chain(presets.iter().map(|(_, model)| model.provider.clone())) {
            if !providers.contains(&provider) {
                providers.push(provider);
            }
        }
        // Presets count too: a preset that shares a stored key saves without one.
        let credentials: Vec<String> = providers.into_iter().filter(|provider| self.settings.api_key(provider).is_some_and(|key| key != LOCAL_NO_KEY)).collect();
        let models: Vec<ModelSetup> = data.models.iter().map(with_images).collect();
        // The interface reads each model's levels from its profile with the same table (`ModelSetup::reasoning`).
        let mut status = json!({
            "models": models,
            "credentials": credentials,
            "keysEncrypted": self.settings.keys_sealed(),
            "selected": data.selected,
            "presets": presets.iter().map(|(name, model)| json!({ "name": name, "model": with_images(model) })).collect::<Vec<_>>(),
            "globalPrompt": { "text": data.global_prompt, "maxChars": GLOBAL_PROMPT_MAX_CHARS },
        });
        if let Some(message) = self.settings.unreadable_keys_message() {
            status["keysUnreadable"] = json!(message);
        }
        status
    }

    /// A selection resolved to a streamable model; `None` uses the default; nothing when no model is saved.
    pub fn resolve(&self, selection: Option<&ModelSelection>) -> Option<Resolved> {
        let data = self.settings.get();
        let target = selection.cloned().or(data.selected.clone());
        let setup = match &target {
            None => data.models.first()?.clone(),
            Some(target) => data.models.iter().find(|model| model.provider == target.provider && model.model == target.model)?.clone(),
        };
        let requested = target.as_ref().filter(|target| target.provider == setup.provider && target.model == setup.model).and_then(|target| target.thinking.clone()).or_else(|| setup.thinking.clone());
        let thinking = effective_thinking(&setup, requested.as_deref());
        let output = resolve_budget(setup.context_window, setup.max_tokens).map(|budget| budget.output_tokens).unwrap_or(4096);
        Some(Resolved { model: Model::from_setup(&setup, output), setup, thinking })
    }

    /// Resolve a model override hint (`"provider/model"`, `"provider"`, or `"model"`) against configured profiles.
    pub fn resolve_by_hint(&self, hint: &str) -> HostResult<ModelSelection> {
        let trimmed = hint.trim();
        let data = self.settings.get();
        let lower = trimmed.to_ascii_lowercase();
        let found = data
            .models
            .iter()
            .find(|m| format!("{}/{}", m.provider, m.model).eq_ignore_ascii_case(trimmed))
            .or_else(|| data.models.iter().find(|m| m.provider.eq_ignore_ascii_case(trimmed) || m.model.eq_ignore_ascii_case(trimmed)))
            .or_else(|| {
                let mut partial = data.models.iter().filter(|m| m.model.to_ascii_lowercase().contains(&lower) || m.provider.to_ascii_lowercase().contains(&lower));
                partial.next().filter(|_| partial.next().is_none())
            });
        match found {
            Some(setup) => Ok(ModelSelection {
                provider: setup.provider.clone(),
                model: setup.model.clone(),
                thinking: effective_thinking(setup, None).map(|level| level.as_str().to_owned()),
            }),
            None => {
                let available: Vec<String> = data.models.iter().map(|m| format!("{}/{}", m.provider, m.model)).collect();
                let list = if available.is_empty() { "none".to_owned() } else { available.join(", ") };
                Err(HostError::new(
                    "not-found",
                    l(
                        &format!("找不到模型“{trimmed}”。已配置的模型：{list}"),
                        &format!("Model \"{trimmed}\" is not configured. Available models: {list}"),
                    ),
                ))
            }
        }
    }

    /// Save a profile and make it the default; one profile is kept per provider id.
    pub fn configure(&self, input: &Value) -> HostResult<ModelSelection> {
        let SetupInput { setup, api_key, previous_provider } = parse_setup(input)?;
        let data = self.settings.get();
        // Editing a profile under a new provider id moves it; the old id's key comes along unless a new one is typed.
        let renamed = previous_provider.filter(|previous| *previous != setup.provider && data.models.iter().any(|model| model.provider == *previous));
        let carried = renamed.as_deref().and_then(|renamed| self.settings.api_key(renamed));
        let stored = self.settings.api_key(&setup.provider).or(carried);
        let typed = api_key.as_deref().map(str::trim).filter(|key| !key.is_empty());
        // A local model's placeholder key is no key for an API service.
        if typed.is_none() && !setup.local && stored.as_deref().is_none_or(|key| key == LOCAL_NO_KEY) {
            return Err(HostError::new("missing-key", l("请填写 API 密钥。API 模型需要密钥才能保存。", "Enter the API key. An API model cannot be saved without one.")));
        }
        if let Some(key) = typed {
            self.settings.set_api_key(&setup.provider, Some(key))?;
        } else if self.settings.api_key(&setup.provider).is_none() {
            self.settings.set_api_key(&setup.provider, Some(stored.as_deref().unwrap_or(LOCAL_NO_KEY)))?;
        }
        let level = effective_thinking(&setup, None);
        // Keep automatic profiles unset so they follow the model's table after a restart or update.
        let saved = ModelSetup { thinking: setup.thinking.as_ref().and(level).map(|level| level.as_str().to_owned()), ..setup };
        let previous = data.models.iter().find(|model| model.provider == saved.provider && model.model == saved.model);
        // Re-saving the default with an unchanged form level keeps the level picked in the list.
        let kept = match (&data.selected, previous) {
            (Some(current), Some(previous)) if previous.thinking == saved.thinking && current.provider == saved.provider && current.model == saved.model && current.thinking.is_some() => {
                effective_thinking(&saved, current.thinking.as_deref())
            }
            _ => saved.thinking.as_ref().and(level),
        };
        // None inherits the profile's level. An explicit Off must survive re-saving
        // a profile whose default remains a higher level.
        let selection = ModelSelection { provider: saved.provider.clone(), model: saved.model.clone(), thinking: kept.map(|level| level.as_str().to_owned()) };
        let chosen = selection.clone();
        self.settings.update(|next| {
            next.models.retain(|model| model.provider != saved.provider && Some(&model.provider) != renamed.as_ref());
            next.models.push(saved);
            next.selected = Some(chosen);
            Ok(())
        })?;
        if let Some(renamed) = &renamed
            && !self.settings.get().models.iter().any(|model| credential_shared(&model.provider, renamed))
        {
            self.settings.set_api_key(renamed, None)?;
        }
        self.publish();
        Ok(selection)
    }

    /// Delete a provider's profile and key.
    pub fn remove(&self, provider: &str) -> HostResult<Value> {
        self.settings.update(|data| {
            data.models.retain(|model| model.provider != provider);
            if data.selected.as_ref().is_some_and(|selected| selected.provider == provider) {
                data.selected = data.models.first().map(|next| ModelSelection { provider: next.provider.clone(), model: next.model.clone(), thinking: None });
            }
            Ok(())
        })?;
        if !self.settings.get().models.iter().any(|model| model.provider != provider && credential_shared(&model.provider, provider)) {
            self.settings.set_api_key(provider, None)?;
        }
        self.publish();
        Ok(self.status())
    }

    /// Choose the model future chats start with.
    pub fn select(&self, selection: &ModelSelection) -> HostResult<Value> {
        let setup = self
            .settings
            .get()
            .models
            .into_iter()
            .find(|model| model.provider == selection.provider && model.model == selection.model)
            .ok_or_else(|| HostError::new("not-found", l("模型尚未配置。", "This model is not configured.")))?;
        let level = selection.thinking.as_deref().and_then(|choice| effective_thinking(&setup, Some(choice)));
        self.settings.update(|data| {
            data.selected = Some(ModelSelection { provider: setup.provider.clone(), model: setup.model.clone(), thinking: level.map(|level| level.as_str().to_owned()) });
            Ok(())
        })?;
        self.publish();
        Ok(self.status())
    }

    /// Save the text added to every system prompt; empty removes it.
    pub fn set_global_prompt(&self, text: &str) -> HostResult<Value> {
        let trimmed = text.trim();
        if trimmed.chars().count() > GLOBAL_PROMPT_MAX_CHARS {
            return Err(HostError::new(
                "too-large",
                l(&format!("全局提示词最多 {GLOBAL_PROMPT_MAX_CHARS} 个字符。"), &format!("The global prompt can be at most {GLOBAL_PROMPT_MAX_CHARS} characters.")),
            ));
        }
        self.settings.update(|data| {
            data.global_prompt = trimmed.to_owned();
            Ok(())
        })?;
        self.publish();
        Ok(self.status())
    }

    /// The models an endpoint offers; nothing is saved.
    pub async fn discover(&self, input: &Value) -> HostResult<Value> {
        let connection = parse_connection(input)?;
        let key = connection.api_key.as_deref().map(str::trim).filter(|key| !key.is_empty()).map(str::to_owned).or_else(|| self.settings.api_key(&connection.provider));
        let base = connection.base_url.trim_end_matches('/');
        let anthropic = connection.api == "anthropic-messages";
        let url = if anthropic { format!("{}/v1/models?limit=1000", base.strip_suffix("/v1").unwrap_or(base)) } else { format!("{base}/models") };
        let failed = |message: String| HostError::new("discovery-failed", message);
        let parsed = url::Url::parse(&url).map_err(|error| failed(error.to_string()))?;
        let mut request = self.network.client(&parsed).await.get(&url).timeout(Duration::from_secs(10)).header("accept", "application/json");
        if anthropic {
            request = request.header("anthropic-version", "2023-06-01");
            if let Some(key) = &key {
                request = request.header("x-api-key", key);
            }
        } else if let Some(key) = &key {
            request = request.header("authorization", format!("Bearer {key}"));
        }
        let response = request.send().await.map_err(|error| {
            let error = crate::agent::llm::transport_error(&error);
            failed(l(&format!("无法连接 {url}：{error}"), &format!("Could not connect to {url}: {error}")))
        })?;
        if response.status().is_redirection() || !response.status().is_success() {
            let status = response.status().as_u16();
            return Err(failed(l(&format!("模型列表请求失败（HTTP {status}）。"), &format!("The model list request failed (HTTP {status})."))));
        }
        let bytes = crate::agent::util::read_http_body_limited(response, 8 * 1024 * 1024 + 1)
            .await
            .map_err(|error| failed(crate::agent::llm::transport_error(&error)))?;
        if bytes.len() > 8 * 1024 * 1024 {
            return Err(failed(l("模型列表过大。", "The model list is too large.")));
        }
        let body: Value = serde_json::from_slice(&bytes).map_err(|error| failed(error.to_string()))?;
        let listed: Vec<Value> = match (&body["data"], &body["models"]) {
            (Value::Array(data), _) => data.clone(),
            (_, Value::Array(models)) => models.clone(),
            (_, Value::Object(models)) => models
                .iter()
                .map(|(id, entry)| {
                    let mut entry = if entry.is_object() { entry.clone() } else { json!({}) };
                    entry["id"] = json!(id);
                    entry
                })
                .collect(),
            _ => return Err(failed(l("该服务的模型列表格式无法识别，请手动填写模型 ID。", "This service lists its models in an unknown format. Enter the model ID yourself."))),
        };
        Ok(Value::Array(
            listed
                .iter()
                .filter_map(|entry| {
                    let id = entry["id"].as_str().filter(|id| !id.is_empty())?;
                    let window = [&entry["contextWindow"], &entry["context_window"], &entry["context_length"], &entry["max_input_tokens"], &entry["limit"]["context"]]
                        .into_iter()
                        .find_map(|value| value.as_u64().filter(|window| *window > 0 && *window < (1 << 53)));
                    let mut item = json!({ "id": id });
                    if let Some(window) = window {
                        item["contextWindow"] = json!(window);
                    }
                    Some(item)
                })
                .collect(),
        ))
    }

    /// Check a saved profile with one plain reply and one tool call.
    pub async fn probe(&self, input: &Value) -> HostResult<Value> {
        let SetupInput { setup: form, .. } = parse_setup(input)?;
        let saved = self.settings.get().models.into_iter().find(|model| model.provider == form.provider && model.model == form.model);
        let output = |setup: &ModelSetup| resolve_budget(setup.context_window, setup.max_tokens).map(|budget| budget.output_tokens).ok();
        let same = saved.as_ref().is_some_and(|saved| {
            saved.base_url == form.base_url
                && saved.api == form.api
                && saved.context_window == form.context_window
                && output(saved) == output(&form)
                && effective_thinking(saved, None) == effective_thinking(&form, None)
                && (form.api.as_deref() != Some("openai-completions")
                    || (saved.thinking_format.as_deref().unwrap_or("openai") == form.thinking_format.as_deref().unwrap_or("openai")
                        && saved.max_tokens_field.as_deref().unwrap_or("max_tokens") == form.max_tokens_field.as_deref().unwrap_or("max_tokens")))
        });
        let Some(saved) = saved.filter(|_| same) else {
            return Err(HostError::new("not-saved", l("请先保存当前模型设置，再验证这份已保存的配置。", "Save the current model settings first, then check the saved configuration.")));
        };
        let resolved = self.resolve(Some(&ModelSelection { provider: saved.provider.clone(), model: saved.model.clone(), thinking: saved.thinking.clone() })).ok_or_else(|| HostError::other("model"))?;
        let reply = self.complete(&resolved, "Connection diagnostic. Reply only with Rainy connected.", &[], Duration::from_secs(180), Completion::default()).await;
        if reply.stop_reason == "error" || reply.stop_reason == "aborted" {
            let message = reply.error_message.unwrap_or_else(|| l("连接失败。", "The connection failed."));
            // Many relays and self-hosted servers take only Chat Completions: say so when that is what works.
            if reply.stop_reason == "error" && resolved.model.api == llm::Api::Responses && self.completions_work(&resolved).await {
                return Err(HostError::new(
                    "probe-failed",
                    l(
                        &format!("{message}\n这个服务不支持 OpenAI Responses 协议，但 Chat Completions 能连通：把“API 协议”改成 openai-completions 后保存再试。"),
                        &format!("{message}\nThis service does not take the OpenAI Responses protocol, but Chat Completions works: set API protocol to openai-completions, save and check again."),
                    ),
                ));
            }
            return Err(HostError::new("probe-failed", message));
        }
        let mut text: String = llm::reply_text(&reply).chars().take(300).collect();
        let tools = [ToolSpec {
            name: "rainy_probe".into(),
            description: "Harmless connection diagnostic; returns the supplied integer.".into(),
            parameters: json!({ "type": "object", "properties": { "value": { "type": "integer" } }, "required": ["value"] }),
            freeform: None,
        }];
        let tool_reply = self.complete(&resolved, "Connection diagnostic. Call rainy_probe with value 7 exactly once. Do not access files or run commands.", &tools, Duration::from_secs(180), Completion::default()).await;
        let mut tool_call = false;
        if tool_reply.stop_reason == "error" || tool_reply.stop_reason == "aborted" {
            let reason: String = tool_reply.error_message.unwrap_or_else(|| l("未通过", "failed")).chars().take(200).collect();
            text.push_str(&l(&format!("\n工具诊断：{reason}"), &format!("\nTool check: {reason}")));
        } else {
            tool_call = tool_reply.content.iter().any(|block| matches!(block, AssistantBlock::ToolCall { name, .. } if name == "rainy_probe"));
        }
        Ok(json!({ "stream": !text.is_empty(), "toolCall": tool_call, "text": text }))
    }

    /// Whether the same profile answers over Chat Completions (for the model check's hint).
    async fn completions_work(&self, resolved: &Resolved) -> bool {
        let setup = ModelSetup { api: Some("openai-completions".into()), ..resolved.setup.clone() };
        let output = resolve_budget(setup.context_window, setup.max_tokens).map(|budget| budget.output_tokens).unwrap_or(4096);
        let thinking = effective_thinking(&setup, resolved.thinking.map(Level::as_str));
        let alternative = Resolved { model: Model::from_setup(&setup, output), setup, thinking };
        let reply = self.complete(&alternative, "Connection diagnostic. Reply only with Rainy connected.", &[], Duration::from_secs(60), Completion::default()).await;
        reply.stop_reason != "error" && reply.stop_reason != "aborted" && !llm::reply_text(&reply).trim().is_empty()
    }

    /// One request outside a chat (probe, compaction, memory, titles, commit messages); failures are recorded in the
    /// reply's `stopReason`.
    pub async fn complete(&self, resolved: &Resolved, prompt: &str, tools: &[ToolSpec], timeout: Duration, options: Completion) -> AssistantMessage {
        let messages = [Message::user(prompt)];
        let request = Request {
            system: options.system.as_deref().unwrap_or(""),
            messages: &messages,
            tools,
            reasoning: options.thinking.or(resolved.thinking),
            max_tokens: options.max_tokens,
            session_id: None,
            unmark_last_user: false,
            no_cache: false,
            no_tool_calls: false,
            thread: None,
        };
        let cancel = options.cancel.clone().unwrap_or_default();
        let key = self.settings.api_key(&resolved.setup.provider);
        let mut ignore = |_: llm::Event, _: &AssistantMessage| {};
        let timed = tokio::time::timeout(timeout, self.llm.stream(&resolved.model, &request, key, &cancel, &mut ignore)).await;
        match timed {
            Ok(reply) => reply,
            Err(_) => {
                let mut reply = llm::empty_reply(&resolved.model);
                reply.stop_reason = "aborted".into();
                reply.error_message = Some(l("请求超时。", "The request timed out."));
                reply
            }
        }
    }

    /// The API key of a provider.
    pub fn api_key(&self, provider: &str) -> Option<String> {
        self.settings.api_key(provider)
    }
}

/// Options of [`Models::complete`].
#[derive(Default)]
pub struct Completion {
    pub system: Option<String>,
    pub max_tokens: Option<u64>,
    pub thinking: Option<Level>,
    pub cancel: Option<CancellationToken>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_levels_per_model() {
        let presets = presets();
        let (deepseek, opus) = (&presets[0].1, &presets[1].1);
        // Claude Opus 5.5 cannot turn reasoning off; it thinks a little instead.
        assert_eq!(thinking_levels(opus), vec![Level::Low, Level::Medium, Level::High, Level::XHigh, Level::Max]);
        assert_eq!(effective_thinking(opus, Some("off")), Some(Level::Low));
        assert_eq!(effective_thinking(opus, None), Some(Level::High));
        assert_eq!(thinking_levels(deepseek), vec![Level::Off, Level::Low, Level::High, Level::Max]);
        // DeepSeek has no medium; it maps medium to high itself.
        assert_eq!(effective_thinking(deepseek, Some("medium")), Some(Level::High));
        // Without a level anywhere, the provider's default.
        let unset = ModelSetup { thinking: None, ..deepseek.clone() };
        assert_eq!(effective_thinking(&unset, None), Some(Level::High));
        // A model the table does not know reasons only when its profile has a level.
        let house = ModelSetup { model: "house-model".into(), base_url: "https://llm.example.com/v1".into(), ..unset };
        assert_eq!((thinking_levels(&house), effective_thinking(&house, Some("high"))), (Vec::new(), None));
        let reasoning = ModelSetup { thinking: Some("max".into()), ..house };
        assert_eq!(effective_thinking(&reasoning, None), Some(Level::High));
    }

    #[test]
    fn resaving_a_profile_preserves_explicit_off_and_unset_still_inherits() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Arc::new(Settings::load(dir.path(), None).unwrap());
        let network = Arc::new(Network::new(false, None));
        let models = Models::new(settings.clone(), network.clone(), Arc::new(Llm::new(network, "test")));
        let form = json!({
            "provider":"local-test", "baseURL":"http://127.0.0.1:8123/v1", "model":"gpt-5.5",
            "contextWindow":16000, "maxTokens":2048, "local":true, "thinking":"high"
        });
        let inherit = ModelSelection { provider: "local-test".into(), model: "gpt-5.5".into(), thinking: None };
        models.configure(&form).unwrap();
        models.select(&ModelSelection { thinking: Some("off".into()), ..inherit.clone() }).unwrap();
        models.configure(&form).unwrap();
        assert_eq!(settings.get().selected.unwrap().thinking.as_deref(), Some("off"));
        assert_eq!(models.resolve(None).unwrap().thinking, Some(Level::Off));
        assert_eq!(models.resolve(Some(&inherit)).unwrap().thinking, Some(Level::High));
    }

    #[test]
    fn saves_finer_levels_where_older_versions_read_them() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Arc::new(Settings::load(dir.path(), None).unwrap());
        let network = Arc::new(Network::new(false, None));
        let models = Models::new(settings.clone(), network.clone(), Arc::new(Llm::new(network, "test")));
        let form = json!({ "provider": "my-ai", "baseURL": "https://api.openai.com/v1", "model": "gpt-5.5", "contextWindow": 400000, "local": false, "apiKey": "k", "thinking": "medium" });
        models.configure(&form).unwrap();
        models.select(&ModelSelection { provider: "my-ai".into(), model: "gpt-5.5".into(), thinking: Some("xhigh".into()) }).unwrap();
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(dir.path().join("settings.json")).unwrap()).unwrap();
        // 3.x and 4.0–4.2 read `thinking`; this version reads `thinkingLevel` first.
        assert_eq!((&saved["models"][0]["thinking"], &saved["models"][0]["thinkingLevel"]), (&json!("high"), &json!("medium")));
        assert_eq!((&saved["selected"]["thinking"], &saved["selected"]["thinkingLevel"]), (&json!("high"), &json!("xhigh")));
        assert_eq!(models.resolve(None).unwrap().thinking, Some(Level::XHigh));
        // A level the model lacks moves to the nearest it offers: GPT-5.5 stops at xhigh.
        models.select(&ModelSelection { provider: "my-ai".into(), model: "gpt-5.5".into(), thinking: Some("max".into()) }).unwrap();
        assert_eq!(settings.get().selected.unwrap().thinking.as_deref(), Some("xhigh"));
        assert!(parse_setup(&json!({ "provider": "x", "baseURL": "https://h", "model": "m", "contextWindow": 128000, "local": false, "thinking": "ultra" })).is_err());
    }

    #[test]
    fn checks_forms() {
        let form = json!({ "provider": "my-ai", "baseURL": "https://api.example.com/v1/", "model": " m ", "contextWindow": 128000, "local": false, "apiKey": "k" });
        let input = parse_setup(&form).unwrap();
        assert_eq!((input.setup.base_url.as_str(), input.setup.model.as_str(), input.setup.api.as_deref()), ("https://api.example.com/v1", "m", Some("openai-responses")));
        assert!(parse_setup(&json!({ "provider": "x", "baseURL": "https://u:p@h", "model": "m", "contextWindow": 128000, "local": false })).is_err());
        assert!(parse_setup(&json!({ "provider": "x", "baseURL": "https://h", "model": "m", "contextWindow": 8192, "maxTokens": 8000, "local": false })).is_err());
    }

    #[test]
    fn image_input_follows_the_profile() {
        let presets = presets();
        let (deepseek, opus) = (&presets[0].1, &presets[1].1);
        // Unset keeps the 3.x rule: only the Claude catalog takes images. The DeepSeek preset says so itself.
        assert!(Model::from_setup(opus, 0).images && opus.images.is_none());
        assert_eq!((deepseek.images, Model::from_setup(deepseek, 0).images), (Some(true), true));
        let text_only = ModelSetup { images: Some(false), ..opus.clone() };
        assert!(!Model::from_setup(&text_only, 0).images);
        let plain = ModelSetup { images: None, ..deepseek.clone() };
        assert_eq!((with_images(&plain).images, with_images(opus).images), (Some(false), Some(true)));
        // Forms carry a bool or nothing; an old file without the field reads as unset.
        let form = json!({ "provider": "my-ai", "baseURL": "https://h", "model": "m", "contextWindow": 128000, "local": false, "images": true });
        assert_eq!(parse_setup(&form).unwrap().setup.images, Some(true));
        let with = |images: Value| {
            let mut form = form.clone();
            form["images"] = images;
            parse_setup(&form).map(|input| input.setup.images)
        };
        assert_eq!(with(Value::Null).ok(), Some(None));
        assert!(with(json!("yes")).is_err());
        let old: ModelSetup = serde_json::from_value(json!({ "provider": "p", "baseURL": "https://h", "model": "m", "contextWindow": 1000, "local": false })).unwrap();
        assert_eq!(old.images, None);
        assert!(serde_json::to_value(&old).unwrap().get("images").is_none());
    }

    #[test]
    fn deepseek_flash_preset_keeps_full_output_cap_and_700k_compaction_line() {
        let setup = deepseek_flash();
        let budget = resolve_budget(setup.context_window, setup.max_tokens).unwrap();
        assert_eq!(budget.output_tokens, 393_216);
        assert_eq!(budget.compact_at, 700_000);
        assert!(budget.input_limit > 850_000);
    }
}
