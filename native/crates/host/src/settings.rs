//! `settings.json` and the API keys under the Host home (3.x `settings.ts`). The file format is 3.x's: a 3.x or 4.0 Host
//! reads what this one writes and the other way round.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rainy_protocol::reasoning;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::credentials::{CredentialFiles, Keys, Seal};
use crate::error::{HostError, HostResult};
use crate::locale::l;
use crate::store::write_json;

/// Longest global prompt, in characters.
pub const GLOBAL_PROMPT_MAX_CHARS: usize = 4000;
/// Characters of the built-in prompt the user writes for one group of models.
pub const BUILTIN_PROMPT_MAX_CHARS: usize = 20000;
/// Placeholder stored for local models that accept any key.
pub const LOCAL_NO_KEY: &str = "rainy-local-no-key";
/// Remembered approvals per project are capped, so a runaway model cannot grow the file without bound.
const MAX_RULES: usize = 200;
/// Maximum number of trusted workspaces remembered in Settings.
const MAX_TRUSTED_WORKSPACES: usize = 500;

/// A saved model profile. `thinking` names any reasoning level and is stored as `thinking` with the nearest name 3.x
/// and 4.0–4.2 read, plus `thinkingLevel` with the level itself when that differs (`rainy_protocol::reasoning`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(from = "StoredModel", into = "StoredModel")]
pub struct ModelSetup {
    pub provider: String,
    pub base_url: String,
    pub model: String,
    pub context_window: u64,
    pub max_tokens: Option<u64>,
    pub local: bool,
    pub api: Option<String>,
    pub thinking: Option<String>,
    pub thinking_format: Option<String>,
    pub max_tokens_field: Option<String>,
    /// Whether requests may carry images; unset, only a model of the Claude catalog takes them.
    pub images: Option<bool>,
}

impl ModelSetup {
    /// Take a base URL saved as a full endpoint apart (`rainy_protocol::models::split_endpoint`).
    pub fn fix_endpoint(&mut self) {
        if let Some((base, api)) = rainy_protocol::models::split_endpoint(&self.base_url) {
            self.base_url = base;
            self.api = Some(api.into());
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredModel {
    #[serde(default)]
    provider: String,
    #[serde(default, rename = "baseURL")]
    base_url: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    context_window: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u64>,
    #[serde(default)]
    local: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    api: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thinking: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thinking_level: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thinking_format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_tokens_field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    images: Option<bool>,
}

impl From<StoredModel> for ModelSetup {
    fn from(stored: StoredModel) -> Self {
        Self {
            provider: stored.provider,
            base_url: stored.base_url,
            model: stored.model,
            context_window: stored.context_window,
            max_tokens: stored.max_tokens,
            local: stored.local,
            api: stored.api,
            thinking: reasoning::read_level(stored.thinking, stored.thinking_level),
            thinking_format: stored.thinking_format,
            max_tokens_field: stored.max_tokens_field,
            images: stored.images,
        }
    }
}

impl From<ModelSetup> for StoredModel {
    fn from(setup: ModelSetup) -> Self {
        let (thinking, thinking_level) = reasoning::store_level(setup.thinking.as_deref());
        Self {
            provider: setup.provider,
            base_url: setup.base_url,
            model: setup.model,
            context_window: setup.context_window,
            max_tokens: setup.max_tokens,
            local: setup.local,
            api: setup.api,
            thinking,
            thinking_level,
            thinking_format: setup.thinking_format,
            max_tokens_field: setup.max_tokens_field,
            images: setup.images,
        }
    }
}

/// The model a chat or future chats use; the page reads the same type.
pub use rainy_protocol::models::ModelSelection;

/// Default per-call MCP timeout in seconds when `callTimeoutSec` is omitted.
pub const DEFAULT_MCP_CALL_TIMEOUT_SEC: u64 = 120;
/// Bounds accepted for per-server MCP `callTimeoutSec`.
pub const MIN_MCP_CALL_TIMEOUT_SEC: u64 = 5;
pub const MAX_MCP_CALL_TIMEOUT_SEC: u64 = 1800;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpServerConfig {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub transport: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<BTreeMap<String, String>>,
    /// Tools the server lists that are allowed; empty allows all.
    #[serde(default)]
    pub tools: Vec<String>,
    /// Tools turned off in Settings; a tool the server adds later is on.
    #[serde(default, rename = "disabledTools", skip_serializing_if = "Vec::is_empty")]
    pub disabled_tools: Vec<String>,
    /// Optional per-call timeout in seconds (`5..=1800`); omitted uses [`DEFAULT_MCP_CALL_TIMEOUT_SEC`].
    #[serde(default, rename = "callTimeoutSec", skip_serializing_if = "Option::is_none")]
    pub call_timeout_sec: Option<u64>,
}

impl McpServerConfig {
    /// Whether the agent may call a tool of this server, by its own name or as `mcp__<server>__<tool>`.
    pub fn allows(&self, tool: &str, qualified: &str) -> bool {
        let listed = |names: &[String]| names.iter().any(|name| name == tool || name == qualified);
        (self.tools.is_empty() || listed(&self.tools)) && !listed(&self.disabled_tools)
    }

    /// Whether a connection made for `other` serves this config too: tool switches and call timeout never need a reconnect.
    pub fn same_connection(&self, other: &Self) -> bool {
        let bare = |config: &Self| Self { tools: Vec::new(), disabled_tools: Vec::new(), call_timeout_sec: None, ..config.clone() };
        bare(self) == bare(other)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRules {
    #[serde(default)]
    pub commands: Vec<String>,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny_commands: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny_tools: Vec<String>,
}

impl PermissionRules {
    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
            && self.tools.is_empty()
            && self.deny_commands.is_empty()
            && self.deny_paths.is_empty()
            && self.deny_tools.is_empty()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Security {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules: Option<BTreeMap<String, PermissionRules>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trusted_workspaces: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProxySettings {
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

impl Default for ProxySettings {
    fn default() -> Self {
        Self { mode: "system".into(), url: None }
    }
}

fn default_settings_version() -> u8 {
    1
}

/// The persisted settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsData {
    #[serde(default = "default_settings_version")]
    pub version: u8,
    #[serde(default)]
    pub models: Vec<ModelSetup>,
    #[serde(default)]
    pub selected: Option<ModelSelection>,
    #[serde(default)]
    pub global_prompt: String,
    /// The built-in prompt the user wrote for a group of models (`claude`, `gpt`, `gemini`), used instead of Rainy's.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub builtin_prompts: BTreeMap<String, String>,
    #[serde(default)]
    pub mcp_servers: Vec<McpServerConfig>,
    /// Interface preferences as stored; values this version does not accept are dropped when read.
    #[serde(default)]
    pub ui: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workbench: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security: Option<Security>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<ProxySettings>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hooks: Vec<crate::agent::hooks::HookRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub external_agents: Vec<rainy_protocol::chat::ExternalAgentConfig>,
    /// Preserves unknown top-level fields written by newer versions for forward/backward compatibility.
    #[serde(default, flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl Default for SettingsData {
    fn default() -> Self {
        Self {
            version: 1,
            models: Vec::new(),
            selected: None,
            global_prompt: String::new(),
            builtin_prompts: BTreeMap::new(),
            mcp_servers: Vec::new(),
            ui: Map::new(),
            workbench: None,
            security: None,
            proxy: None,
            hooks: Vec::new(),
            external_agents: Vec::new(),
            extra: BTreeMap::new(),
        }
    }
}

/// Interface defaults for a new installation.
pub fn default_prefs() -> Map<String, Value> {
    let Value::Object(map) = json!({
        "locale": "zh", "theme": "system", "uiFontSize": 14, "codeFontSize": 13, "busyEnter": "queue", "stepDetail": "standard",
        "showUsage": true, "liveDetails": true, "colorScheme": "graphite", "accent": "auto", "uiFont": "", "codeFont": "", "inlineCompletion": false,
        "completionModel": "", "autoKeepChanges": true, "rainEffects": true, "webSearch": true, "markdownFocus": false,
        "markdownTypewriter": false, "markdownImages": "assets", "contextStrategy": "recall", "notify": true, "optics": false
    }) else {
        unreachable!()
    };
    map
}

fn one_of(value: &Value, allowed: &[&str]) -> bool {
    value.as_str().is_some_and(|text| allowed.contains(&text))
}

fn int_value_between(value: &Value, min: i64, max: i64) -> Option<i64> {
    let number = value.as_i64().or_else(|| {
        let float = value.as_f64()?;
        (float.is_finite() && float.fract() == 0.0 && float >= min as f64 && float <= max as f64).then_some(float as i64)
    })?;
    (min..=max).contains(&number).then_some(number)
}

fn int_between(value: &Value, min: i64, max: i64) -> bool {
    int_value_between(value, min, max).is_some()
}

/// Retain accepted UI preferences and normalize integral float font sizes (from older clients/files) to integers.
fn normalize_ui_prefs(ui: &mut Map<String, Value>) {
    ui.retain(|key, value| valid_pref(key, value));
    for (key, min, max) in [("uiFontSize", 11, 20), ("codeFontSize", 10, 24)] {
        if let Some(value) = ui.get_mut(key)
            && let Some(number) = int_value_between(value, min, max)
        {
            *value = Value::from(number);
        }
    }
}

/// Font families as Settings accepts them: up to four names of letters, digits and a few marks, optionally quoted.
pub fn font_families(value: &str) -> Option<Vec<String>> {
    if value.chars().count() > 160 {
        return None;
    }
    if value.trim().is_empty() {
        return Some(Vec::new());
    }
    let names: Vec<String> = value
        .split(',')
        .map(|name| {
            let name = name.trim();
            let unquoted = ['\'', '"'].iter().find_map(|quote| name.strip_prefix(*quote).and_then(|rest| rest.strip_suffix(*quote))).unwrap_or(name);
            unquoted.trim().to_owned()
        })
        .collect();
    let valid = |name: &String| {
        (1..=64).contains(&name.chars().count())
            && name.chars().all(|c| c.is_alphanumeric() || matches!(c, ' ' | '.' | '_' | '+' | '&' | '(' | ')' | '-') || unicode_mark(c))
    };
    (names.len() <= 4 && names.iter().all(valid)).then_some(names)
}

fn unicode_mark(c: char) -> bool {
    // Combining marks, as `\p{M}` accepts.
    matches!(c as u32, 0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F)
}

pub fn provider_id(text: &str) -> bool {
    let mut chars = text.chars();
    chars.next().is_some_and(|first| first.is_ascii_lowercase())
        && text.len() <= 48
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Whether one interface preference holds a value this version accepts.
pub fn valid_pref(key: &str, value: &Value) -> bool {
    const SCHEMES: [&str; 7] = ["graphite", "slate", "midnight", "sand", "forest", "rose", "black"];
    const ACCENTS: [&str; 7] = ["auto", "blue", "violet", "green", "orange", "pink", "teal"];
    match key {
        "locale" => one_of(value, &["zh", "en"]),
        "theme" => one_of(value, &["system", "light", "dark"]),
        "uiFontSize" => int_between(value, 11, 20),
        "codeFontSize" => int_between(value, 10, 24),
        "busyEnter" => one_of(value, &["queue", "steer"]),
        "stepDetail" => one_of(value, &["compact", "standard", "detailed"]),
        "colorScheme" => one_of(value, &SCHEMES),
        "accent" => one_of(value, &ACCENTS),
        "uiFont" | "codeFont" => value.as_str().is_some_and(|text| font_families(text).is_some()),
        "showUsage" | "liveDetails" | "inlineCompletion" | "autoKeepChanges" | "rainEffects" | "webSearch" | "markdownFocus" | "markdownTypewriter" | "notify" | "optics" => value.is_boolean(),
        "markdownImages" => one_of(value, &["assets", "named", "same"]),
        "contextStrategy" => one_of(value, &["recall", "summary", "auto"]),
        "completionModel" => value.as_str().is_some_and(|text| text.is_empty() || provider_id(text)),
        _ => false,
    }
}

fn valid_url(text: &str) -> bool {
    url::Url::parse(text).is_ok()
}

fn header_name(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
}

fn header_value(value: &str) -> bool {
    value.bytes().all(|byte| byte == b'\t' || (byte >= 0x20 && byte != 0x7f))
}

pub fn check_model(model: &ModelSetup) -> HostResult<()> {
    let ok = provider_id(&model.provider)
        && valid_url(&model.base_url)
        && !model.model.is_empty()
        && model.context_window >= 4096
        && model.max_tokens.is_none_or(|tokens| tokens > 0)
        && model.api.as_deref().is_none_or(|api| ["openai-completions", "openai-responses", "anthropic-messages"].contains(&api))
        && model.thinking.as_deref().is_none_or(|level| reasoning::Level::parse(level).is_some())
        && model.thinking_format.as_deref().is_none_or(|format| ["openai", "deepseek", "qwen"].contains(&format))
        && model.max_tokens_field.as_deref().is_none_or(|field| ["max_tokens", "max_completion_tokens"].contains(&field));
    if ok { Ok(()) } else { Err(HostError::invalid(l("模型设置无效。", "The model settings are not valid."))) }
}

pub fn check_server(server: &McpServerConfig) -> HostResult<()> {
    let name = (1..=32).contains(&server.name.len()) && server.name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-');
    let transport = match server.transport.as_str() {
        "stdio" => server.command.as_deref().is_some_and(|command| !command.is_empty()),
        "streamable-http" => server.url.as_deref().is_some_and(valid_url),
        _ => false,
    };
    let headers = server.headers.as_ref().is_none_or(|headers| {
        let mut seen = std::collections::HashSet::new();
        headers.iter().all(|(name, value)| header_name(name) && header_value(value) && seen.insert(name.to_lowercase()))
    });
    if !name {
        return Err(HostError::invalid(l("MCP 服务器名称只能包含 1–32 个字母、数字、_ 或 -。", "MCP server names are 1–32 letters, digits, _ or -.")));
    }
    if !transport {
        return Err(HostError::invalid(l("stdio 服务器需要命令，HTTP 服务器需要网址。", "stdio servers need a command; HTTP servers need a URL.")));
    }
    if !headers {
        return Err(HostError::invalid(l("MCP 请求头需要有效且互不相同的名称和值。", "MCP request headers need valid, distinct names and values.")));
    }
    if server.call_timeout_sec.is_some_and(|secs| !(MIN_MCP_CALL_TIMEOUT_SEC..=MAX_MCP_CALL_TIMEOUT_SEC).contains(&secs)) {
        return Err(HostError::invalid(l("MCP 调用超时需在 5–1800 秒之间。", "MCP call timeout must be between 5 and 1800 seconds.")));
    }
    Ok(())
}

fn valid_builtin(group: &str, text: &str) -> bool {
    crate::agent::profile::PROMPT_GROUPS.contains(&group) && !text.trim().is_empty() && text.chars().count() <= BUILTIN_PROMPT_MAX_CHARS
}

fn check_data(data: &SettingsData) -> HostResult<()> {
    for model in &data.models {
        check_model(model)?;
    }
    for server in &data.mcp_servers {
        check_server(server)?;
    }
    if data.global_prompt.chars().count() > GLOBAL_PROMPT_MAX_CHARS {
        return Err(HostError::invalid(l("全局提示词太长。", "The global prompt is too long.")));
    }
    if data.builtin_prompts.iter().any(|(group, text)| !valid_builtin(group, text)) {
        return Err(HostError::invalid(l("内置提示词无效或太长。", "A built-in prompt is invalid or too long.")));
    }
    if let Some(security) = &data.security {
        if let Some(rules) = &security.rules {
            for rule in rules.values() {
                let fits = |list: &Vec<String>, max: usize| list.len() <= MAX_RULES && list.iter().all(|item| (1..=max).contains(&item.chars().count()));
                if !fits(&rule.commands, 200)
                    || !fits(&rule.tools, 128)
                    || !fits(&rule.deny_commands, 200)
                    || !fits(&rule.deny_paths, 260)
                    || !fits(&rule.deny_tools, 128)
                {
                    return Err(HostError::invalid(l("一条权限规则无效。", "A permission rule is not valid.")));
                }
            }
        }
        if security.trusted_workspaces.len() > MAX_TRUSTED_WORKSPACES
            || security.trusted_workspaces.iter().any(|item| item.trim().is_empty() || item.chars().count() > 1024)
        {
            return Err(HostError::invalid(l("受信任工作区列表无效。", "The trusted workspaces list is not valid.")));
        }
    }
    if data.hooks.len() > crate::agent::hooks::MAX_HOOKS {
        return Err(HostError::invalid(l("Hook 规则数量超过上限。", "Too many hook rules.")));
    }
    for hook in &data.hooks {
        crate::agent::hooks::check_rule(hook)?;
    }
    if data.external_agents.len() > 32 {
        return Err(HostError::invalid(l("外部 Agent 配置数量超过上限。", "Too many external agent entries.")));
    }
    for ext in &data.external_agents {
        crate::agent::external::check_external_agent(ext)?;
    }
    Ok(())
}

/// Read `settings.json` as 3.x does: preferences this version does not accept are dropped instead of failing the file.
fn parse_file(raw: Value) -> io::Result<SettingsData> {
    let mut data: SettingsData = serde_json::from_value(raw).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, format!("settings.json: {error}")))?;
    // A base URL saved as a full endpoint (before 5.0.12) works from now on, with the protocol its path names.
    data.models.iter_mut().for_each(|model| {
        model.fix_endpoint();
    });
    normalize_ui_prefs(&mut data.ui);
    check_data(&data).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, format!("settings.json: {}", error.message)))?;
    Ok(data)
}

/// What can be kept of a `settings.json` that [`parse_file`] refuses (edited by hand, or written by another version):
/// every part that is valid on its own, so one bad model or server does not take the others, or the Host, down.
fn salvage(raw: Option<Value>) -> SettingsData {
    let Some(Value::Object(raw)) = raw else { return SettingsData::default() };
    let field = |name: &str| raw.get(name).cloned().unwrap_or(Value::Null);
    let each = |name: &str| match field(name) {
        Value::Array(items) => items,
        _ => Vec::new(),
    };
    let mut data = SettingsData {
        models: each("models")
            .into_iter()
            .filter_map(|item| serde_json::from_value::<ModelSetup>(item).ok())
            .map(|mut model| {
                model.fix_endpoint();
                model
            })
            .filter(|model| check_model(model).is_ok())
            .collect(),
        selected: serde_json::from_value(field("selected")).unwrap_or_default(),
        global_prompt: serde_json::from_value::<String>(field("globalPrompt"))
            .ok()
            .filter(|prompt| prompt.chars().count() <= GLOBAL_PROMPT_MAX_CHARS)
            .unwrap_or_default(),
        builtin_prompts: serde_json::from_value::<BTreeMap<String, String>>(field("builtinPrompts"))
            .unwrap_or_default()
            .into_iter()
            .filter(|(group, text)| valid_builtin(group, text))
            .collect(),
        mcp_servers: each("mcpServers").into_iter().filter_map(|item| serde_json::from_value(item).ok()).filter(|server| check_server(server).is_ok()).collect(),
        ui: serde_json::from_value(field("ui")).unwrap_or_default(),
        workbench: serde_json::from_value(field("workbench")).unwrap_or_default(),
        security: salvage_security(&field("security")),
        proxy: serde_json::from_value(field("proxy")).unwrap_or_default(),
        hooks: each("hooks")
            .into_iter()
            .take(crate::agent::hooks::MAX_HOOKS)
            .filter_map(|item| serde_json::from_value(item).ok())
            .filter(|hook| crate::agent::hooks::check_rule(hook).is_ok())
            .collect(),
        external_agents: each("externalAgents")
            .into_iter()
            .take(32)
            .filter_map(|item| serde_json::from_value(item).ok())
            .filter(|ext| crate::agent::external::check_external_agent(ext).is_ok())
            .collect(),
        ..SettingsData::default()
    };
    normalize_ui_prefs(&mut data.ui);
    if check_data(&data).is_err() { SettingsData::default() } else { data }
}

/// The valid parts of saved security settings. Each rule list keeps its valid entries, so one bad entry does not drop
/// every project's deny rules and leave the chats under looser defaults.
fn salvage_security(raw: &Value) -> Option<Security> {
    let Value::Object(raw) = raw else { return None };
    let strings = |value: Option<&Value>, max: usize, keep: usize| -> Vec<String> {
        let Some(Value::Array(items)) = value else { return Vec::new() };
        items.iter().filter_map(Value::as_str).filter(|item| (1..=max).contains(&item.chars().count())).take(keep).map(str::to_owned).collect()
    };
    let rules = raw.get("rules").and_then(Value::as_object).map(|rules| {
        rules
            .iter()
            .filter_map(|(project, rule)| {
                let rule = rule.as_object()?;
                Some((
                    project.clone(),
                    PermissionRules {
                        commands: strings(rule.get("commands"), 200, MAX_RULES),
                        tools: strings(rule.get("tools"), 128, MAX_RULES),
                        deny_commands: strings(rule.get("denyCommands"), 200, MAX_RULES),
                        deny_paths: strings(rule.get("denyPaths"), 260, MAX_RULES),
                        deny_tools: strings(rule.get("denyTools"), 128, MAX_RULES),
                    },
                ))
            })
            .collect()
    });
    let trusted_workspaces = strings(raw.get("trustedWorkspaces"), 1024, MAX_TRUSTED_WORKSPACES).into_iter().filter(|item| !item.trim().is_empty()).collect();
    Some(Security { default_mode: raw.get("defaultMode").and_then(Value::as_str).map(str::to_owned), rules, trusted_workspaces })
}

/// Credential name of a provider: the DeepSeek preset uses `DEEPSEEK_API_KEY`, both Claude presets share
/// `ANTHROPIC_API_KEY`, every other provider has its own name. An environment variable of that name overrides it.
pub fn credential_name(provider: &str) -> String {
    match provider {
        "rainy-deepseek" => "DEEPSEEK_API_KEY".into(),
        "rainy-claude" | "rainy-claude-haiku" => "ANTHROPIC_API_KEY".into(),
        _ => format!("RAINY_{}_KEY", provider.replace('-', "_").to_uppercase()),
    }
}

fn credential_label(name: &str) -> String {
    match name {
        "DEEPSEEK_API_KEY" => "DeepSeek".into(),
        "ANTHROPIC_API_KEY" => "Claude".into(),
        _ => name.strip_prefix("RAINY_").and_then(|rest| rest.strip_suffix("_KEY")).map_or_else(|| name.to_owned(), |provider| provider.to_lowercase().replace('_', "-")),
    }
}

struct Inner {
    data: SettingsData,
    keys: Keys,
    credentials: CredentialFiles,
}

/// Settings and credentials of one Host. Every change is written before it is visible.
pub struct Settings {
    file: PathBuf,
    inner: Mutex<Inner>,
}

impl Settings {
    /// The folder `settings.json` is in.
    pub fn home(&self) -> &Path {
        self.file.parent().unwrap_or(Path::new("."))
    }

    /// Load both files; a missing `settings.json` starts empty and keeps the stored keys.
    pub fn load(home: &Path, seal: Option<Seal>) -> io::Result<Self> {
        let file = home.join("settings.json");
        let mut credentials = CredentialFiles::new(home, seal);
        let keys = credentials.read()?;
        let bytes = match std::fs::read(&file) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        let data = match bytes {
            Some(bytes) => {
                let raw = serde_json::from_slice::<Value>(&bytes);
                match raw.as_ref().map_err(|error| io::Error::new(io::ErrorKind::InvalidData, format!("settings.json: {error}"))).and_then(|raw| parse_file(raw.clone())) {
                    Ok(data) => data,
                    Err(error) => {
                        // The file as it was stays beside the one written now, for the user to look at.
                        let kept = home.join(format!("settings.json.damaged-{}", crate::text::now_ms()));
                        std::fs::write(&kept, &bytes)?;
                        let data = salvage(raw.ok());
                        log::warn!("{error}; kept what is valid and the file as it was in {}", kept.display());
                        write_json(&file, &data)?;
                        data
                    }
                }
            }
            None => {
                let data = SettingsData::default();
                write_json(&file, &data)?;
                data
            }
        };
        Ok(Self { file, inner: Mutex::new(Inner { data, keys, credentials }) })
    }

    pub fn get(&self) -> SettingsData {
        self.inner.lock().unwrap().data.clone()
    }

    pub fn keys_sealed(&self) -> bool {
        self.inner.lock().unwrap().credentials.sealed()
    }

    /// Apply a change and persist it; the change is refused when the result is not valid.
    pub fn update(&self, change: impl FnOnce(&mut SettingsData) -> HostResult<()>) -> HostResult<SettingsData> {
        let mut inner = self.inner.lock().unwrap();
        let mut next = inner.data.clone();
        change(&mut next)?;
        normalize_ui_prefs(&mut next.ui);
        check_data(&next)?;
        write_json(&self.file, &next)?;
        inner.data = next;
        Ok(inner.data.clone())
    }

    /// Interface preferences with defaults filled in.
    pub fn prefs(&self) -> Map<String, Value> {
        let mut prefs = default_prefs();
        prefs.extend(self.inner.lock().unwrap().data.ui.clone());
        prefs
    }

    pub fn locale(&self) -> String {
        self.inner.lock().unwrap().data.ui.get("locale").and_then(Value::as_str).unwrap_or("zh").to_owned()
    }

    /// Update interface preferences; every given field must be valid.
    pub fn set_prefs(&self, change: Map<String, Value>) -> HostResult<Map<String, Value>> {
        if let Some((key, _)) = change.iter().find(|(key, value)| default_prefs().contains_key(*key) && !valid_pref(key, value)) {
            return Err(HostError::invalid(format!("Invalid preference {key}")));
        }
        self.update(|data| {
            data.ui.extend(change);
            Ok(())
        })?;
        Ok(self.prefs())
    }

    pub fn default_permission(&self) -> String {
        self.inner.lock().unwrap().data.security.as_ref().and_then(|security| security.default_mode.clone())
            .unwrap_or_else(|| rainy_protocol::DEFAULT_PERMISSION_MODE.into())
    }

    pub fn set_default_permission(&self, mode: &str) -> HostResult<String> {
        if !["read-only", "ask", "auto"].contains(&mode) {
            return Err(HostError::invalid("Unknown permission mode"));
        }
        self.update(|data| {
            data.security.get_or_insert_with(Security::default).default_mode = Some(mode.to_owned());
            Ok(())
        })?;
        Ok(self.default_permission())
    }

    pub fn permission_rules(&self, workspace_id: &str) -> PermissionRules {
        let inner = self.inner.lock().unwrap();
        inner.data.security.as_ref().and_then(|security| security.rules.as_ref()).and_then(|rules| rules.get(workspace_id)).cloned().unwrap_or_default()
    }

    /// Remember (`present`) or forget an approval for a project: a command prefix or a tool name.
    pub fn set_permission_rule(&self, workspace_id: &str, command: bool, rule: &str, present: bool) -> HostResult<PermissionRules> {
        self.set_permission_rule_kind(workspace_id, if command { "command" } else { "tool" }, rule, present)
    }

    /// Add (`present`) or remove a permission rule of any supported kind (`command`, `tool`, `denyCommand`, `denyPath`, `denyTool`).
    pub fn set_permission_rule_kind(&self, workspace_id: &str, kind: &str, rule: &str, present: bool) -> HostResult<PermissionRules> {
        let rule = rule.trim();
        let max_len = match kind {
            "command" | "denyCommand" => 200,
            "tool" | "denyTool" => 128,
            "denyPath" => 260,
            _ => return Err(HostError::invalid(l("未知的权限规则类型。", "Unknown permission rule kind."))),
        };
        if rule.is_empty() || rule.chars().count() > max_len {
            return Err(HostError::invalid(l("权限规则无效。", "Invalid permission rule.")));
        }
        self.update(|data| {
            let security = data.security.get_or_insert_with(Security::default);
            let all = security.rules.get_or_insert_with(BTreeMap::new);
            let mut current = all.get(workspace_id).cloned().unwrap_or_default();
            let list = match kind {
                "command" => &mut current.commands,
                "tool" => &mut current.tools,
                "denyCommand" => &mut current.deny_commands,
                "denyPath" => &mut current.deny_paths,
                "denyTool" => &mut current.deny_tools,
                _ => unreachable!(),
            };
            list.retain(|item| item != rule);
            if present {
                list.push(rule.to_owned());
            }
            let excess = list.len().saturating_sub(MAX_RULES);
            list.drain(..excess);
            if current.is_empty() {
                all.remove(workspace_id);
            } else {
                all.insert(workspace_id.to_owned(), current);
            }
            Ok(())
        })?;
        Ok(self.permission_rules(workspace_id))
    }

    /// Normalize a workspace trust entry for cross-platform comparison.
    fn trust_key(raw: &str) -> String {
        let trimmed = raw.trim().replace('\\', "/");
        let trimmed = trimmed.trim_end_matches('/');
        if cfg!(windows) { trimmed.to_lowercase() } else { trimmed.to_owned() }
    }

    /// Workspaces explicitly marked trusted by the user.
    pub fn trusted_workspaces(&self) -> Vec<String> {
        self.inner.lock().unwrap().data.security.as_ref().map(|security| security.trusted_workspaces.clone()).unwrap_or_default()
    }

    /// Whether a workspace (matched by id or normalized path) is trusted to auto-load `.rainy/skills`, `.mcp.json` or `.rainy/hooks.json`.
    pub fn is_workspace_trusted(&self, workspace_id: Option<&str>, path: Option<&Path>) -> bool {
        let list = self.trusted_workspaces();
        if list.is_empty() {
            return false;
        }
        let path_key = path.map(|p| Self::trust_key(&crate::paths::normalize(p).to_string_lossy()));
        let id_key = workspace_id.filter(|id| !id.trim().is_empty()).map(Self::trust_key);
        list.iter().any(|entry| {
            let key = Self::trust_key(entry);
            id_key.as_deref() == Some(key.as_str()) || path_key.as_deref() == Some(key.as_str())
        })
    }

    /// Mark a workspace id or path trusted (`true`) or untrusted (`false`).
    pub fn set_workspace_trusted(&self, target: &str, trusted: bool) -> HostResult<Vec<String>> {
        let trimmed = target.trim();
        if trimmed.is_empty() || trimmed.chars().count() > 1024 {
            return Err(HostError::invalid(l("工作区标识或路径无效。", "Invalid workspace id or path.")));
        }
        let target_key = Self::trust_key(trimmed);
        self.update(|data| {
            let security = data.security.get_or_insert_with(Security::default);
            security.trusted_workspaces.retain(|item| Self::trust_key(item) != target_key);
            if trusted {
                security.trusted_workspaces.push(trimmed.to_owned());
                let excess = security.trusted_workspaces.len().saturating_sub(MAX_TRUSTED_WORKSPACES);
                security.trusted_workspaces.drain(..excess);
            }
            Ok(())
        })?;
        Ok(self.trusted_workspaces())
    }

    /// Global declarative lifecycle hooks stored in Settings.
    pub fn hooks(&self) -> Vec<crate::agent::hooks::HookRule> {
        self.inner.lock().unwrap().data.hooks.clone()
    }

    /// Replace global declarative lifecycle hooks in Settings.
    pub fn set_hooks(&self, hooks: Vec<crate::agent::hooks::HookRule>) -> HostResult<Vec<crate::agent::hooks::HookRule>> {
        self.update(|data| {
            data.hooks = hooks;
            Ok(())
        })?;
        Ok(self.hooks())
    }

    /// A provider's API key; an environment variable with the credential's name takes precedence.
    pub fn api_key(&self, provider: &str) -> Option<String> {
        let name = credential_name(provider);
        std::env::var(&name).ok().filter(|value| !value.is_empty()).or_else(|| self.inner.lock().unwrap().keys.get(&name).cloned())
    }

    /// Credential names of stored keys this Host cannot open and no environment variable replaces.
    pub fn unreadable_keys(&self) -> Vec<String> {
        let inner = self.inner.lock().unwrap();
        inner.credentials.unreadable_names().into_iter().filter(|name| std::env::var(name).is_err() && !inner.keys.contains_key(name)).collect()
    }

    /// Settings → Models' explanation of keys that could not be opened, in the interface language.
    pub fn unreadable_keys_message(&self) -> Option<String> {
        let names = self.unreadable_keys();
        if names.is_empty() {
            return None;
        }
        let labels: Vec<String> = names.iter().map(|name| credential_label(name)).collect();
        let (zh, en) = (labels.join("、"), labels.join(", "));
        Some(if self.keys_sealed() {
            l(
                &format!("已保存的 {zh} API 密钥无法用当前的 Windows 数据保护密钥解开（例如重置过 Windows 账户密码后），请重新填写。原来的加密内容仍保留在 .credentials.sealed.json 中。"),
                &format!("The saved API keys for {en} cannot be opened with the current Windows data protection key, for example after the Windows account password was reset. Enter them again; the encrypted values stay in .credentials.sealed.json."),
            )
        } else {
            l(
                &format!("Windows 数据保护当前不可用，无法读取加密保存的 {zh} API 密钥。可以稍后重启 Rainy 再试，或重新填写密钥（将不加密保存）。"),
                &format!("Windows data protection is unavailable, so the encrypted API keys for {en} cannot be read. Restart Rainy later, or enter the keys again; they will then be stored unencrypted."),
            )
        })
    }

    /// Store (`Some`) or remove a provider's API key.
    pub fn set_api_key(&self, provider: &str, key: Option<&str>) -> HostResult<()> {
        let mut inner = self.inner.lock().unwrap();
        let name = credential_name(provider);
        let mut next = inner.keys.clone();
        match key {
            Some(key) => next.insert(name.clone(), key.to_owned()),
            None => next.remove(&name),
        };
        let removed = if key.is_none() { vec![name] } else { Vec::new() };
        inner.credentials.write(&next, &removed)?;
        inner.keys = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_switches_keep_an_mcp_connection() {
        let server = McpServerConfig { name: "files".into(), enabled: true, transport: "stdio".into(), command: Some("npx".into()), args: None, env: None, url: None, headers: None, tools: Vec::new(), disabled_tools: Vec::new(), call_timeout_sec: None };
        let switched = McpServerConfig { disabled_tools: vec!["write_file".into()], call_timeout_sec: Some(300), ..server.clone() };
        assert!(server.same_connection(&switched));
        assert!(!server.same_connection(&McpServerConfig { command: Some("uvx".into()), ..server.clone() }));
        assert!(check_server(&switched).is_ok());
        assert!(check_server(&McpServerConfig { call_timeout_sec: Some(5), ..server.clone() }).is_ok());
        assert!(check_server(&McpServerConfig { call_timeout_sec: Some(1800), ..server.clone() }).is_ok());
        assert!(check_server(&McpServerConfig { call_timeout_sec: Some(4), ..server.clone() }).is_err());
        assert!(check_server(&McpServerConfig { call_timeout_sec: Some(1801), ..server.clone() }).is_err());
    }

    #[test]
    fn reads_a_3x_file_and_drops_unknown_preferences() {
        let dir = tempfile::tempdir().unwrap();
        let text = r#"{"version":1,"models":[{"provider":"rainy-deepseek","baseURL":"https://api.deepseek.com","model":"deepseek-v4","contextWindow":1000000,"local":false,"api":"openai-completions","thinking":"high","thinkingFormat":"deepseek"}],"selected":{"provider":"rainy-deepseek","model":"deepseek-v4","thinking":"high"},"globalPrompt":"","mcpServers":[],"ui":{"locale":"en","colorScheme":"future-scheme","uiFontSize":15},"security":{"defaultMode":"auto"}}"#;
        std::fs::write(dir.path().join("settings.json"), text).unwrap();
        let settings = Settings::load(dir.path(), None).unwrap();
        let prefs = settings.prefs();
        assert_eq!(prefs["locale"], "en");
        assert_eq!(prefs["colorScheme"], "graphite");
        assert_eq!(prefs["uiFontSize"], 15);
        assert_eq!(settings.default_permission(), "auto");
        settings.set_prefs(Map::from_iter([("theme".to_owned(), json!("dark"))])).unwrap();
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(dir.path().join("settings.json")).unwrap()).unwrap();
        assert_eq!(saved["ui"], json!({"locale": "en", "uiFontSize": 15, "theme": "dark"}));
        assert_eq!(saved["models"][0]["baseURL"], "https://api.deepseek.com");
        assert!(settings.set_prefs(Map::from_iter([("uiFontSize".to_owned(), json!(30))])).is_err());
    }

    #[test]
    fn stores_finer_levels_beside_the_names_older_versions_read() {
        let dir = tempfile::tempdir().unwrap();
        let model = r#"{"provider":"my-ai","baseURL":"https://api.openai.com/v1","model":"gpt-5.5","contextWindow":400000,"local":false,"thinking":"high","thinkingLevel":"medium"}"#;
        let text = format!(r#"{{"version":1,"models":[{model}],"selected":{{"provider":"my-ai","model":"gpt-5.5","thinking":"high","thinkingLevel":"xhigh"}},"globalPrompt":"","mcpServers":[],"ui":{{}}}}"#);
        std::fs::write(dir.path().join("settings.json"), text).unwrap();
        let settings = Settings::load(dir.path(), None).unwrap();
        let data = settings.get();
        assert_eq!(data.models[0].thinking.as_deref(), Some("medium"));
        assert_eq!(data.selected.as_ref().and_then(|selected| selected.thinking.as_deref()), Some("xhigh"));
        settings.set_prefs(Map::from_iter([("theme".to_owned(), json!("dark"))])).unwrap();
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(dir.path().join("settings.json")).unwrap()).unwrap();
        assert_eq!(saved["models"][0], serde_json::from_str::<Value>(model).unwrap());
        // Every level is valid; a name no version knows is not.
        assert!(check_model(&ModelSetup { thinking: Some("minimal".into()), ..data.models[0].clone() }).is_ok());
        assert!(check_model(&ModelSetup { thinking: Some("ultra".into()), ..data.models[0].clone() }).is_err());
    }

    #[test]
    fn keeps_what_is_valid_of_a_damaged_file() {
        let dir = tempfile::tempdir().unwrap();
        let good = r#"{"provider":"rainy-deepseek","baseURL":"https://api.deepseek.com","model":"deepseek-v4","contextWindow":1000000,"local":false}"#;
        let text = format!(
            r#"{{"version":1,"models":[{good},{{"provider":"bad","baseURL":"nope","model":"","contextWindow":1,"local":false}}],"selected":{{"provider":"rainy-deepseek","model":"deepseek-v4"}},"globalPrompt":"始终用中文","mcpServers":[{{"name":"no command","enabled":true,"transport":"stdio","tools":[]}}],"ui":{{"locale":"en"}}}}"#
        );
        std::fs::write(dir.path().join("settings.json"), &text).unwrap();
        let settings = Settings::load(dir.path(), None).unwrap();
        let data = settings.get();
        assert_eq!(data.models.len(), 1);
        assert_eq!(data.global_prompt, "始终用中文");
        assert!(data.mcp_servers.is_empty());
        assert_eq!(settings.prefs()["locale"], "en");
        let kept: Vec<_> = std::fs::read_dir(dir.path()).unwrap().filter_map(|entry| entry.ok()).filter(|entry| entry.file_name().to_string_lossy().starts_with("settings.json.damaged-")).collect();
        assert_eq!(kept.len(), 1);
        assert_eq!(std::fs::read_to_string(kept[0].path()).unwrap(), text);

        // Not JSON at all: defaults, and the text kept.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("settings.json"), "{ \"models\": [ ,").unwrap();
        assert_eq!(Settings::load(dir.path(), None).unwrap().get(), SettingsData::default());
    }

    #[test]
    fn names_credentials_like_3x() {
        assert_eq!(credential_name("rainy-deepseek"), "DEEPSEEK_API_KEY");
        assert_eq!(credential_name("rainy-claude-haiku"), "ANTHROPIC_API_KEY");
        assert_eq!(credential_name("my-local"), "RAINY_MY_LOCAL_KEY");
        assert_eq!(credential_label("RAINY_MY_LOCAL_KEY"), "my-local");
    }

    #[test]
    fn validates_and_normalizes_font_size_preferences() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings::load(dir.path(), None).unwrap();

        // Integral JSON floats (from older clients/files) are accepted and normalized to integers.
        let prefs = settings.set_prefs(Map::from_iter([("uiFontSize".to_owned(), json!(15.0)), ("codeFontSize".to_owned(), json!(18.0))])).unwrap();
        assert_eq!(prefs["uiFontSize"].as_i64(), Some(15));
        assert_eq!(prefs["codeFontSize"].as_i64(), Some(18));
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(dir.path().join("settings.json")).unwrap()).unwrap();
        assert_eq!(saved["ui"]["uiFontSize"].as_i64(), Some(15));
        assert_eq!(saved["ui"]["codeFontSize"].as_i64(), Some(18));

        // Full UI (11..=20) and code (10..=24) ranges are accepted.
        for size in [11, 20] {
            let prefs = settings.set_prefs(Map::from_iter([("uiFontSize".to_owned(), json!(size))])).unwrap();
            assert_eq!(prefs["uiFontSize"].as_i64(), Some(size));
        }
        for size in [10, 24] {
            let prefs = settings.set_prefs(Map::from_iter([("codeFontSize".to_owned(), json!(size))])).unwrap();
            assert_eq!(prefs["codeFontSize"].as_i64(), Some(size));
        }

        // Fractional, non-numeric, and out-of-range values are rejected.
        for bad in [json!(10), json!(21), json!(15.5), json!("14"), json!(true)] {
            assert!(settings.set_prefs(Map::from_iter([("uiFontSize".to_owned(), bad.clone())])).is_err(), "uiFontSize={bad}");
        }
        for bad in [json!(9), json!(25), json!(13.25), json!("13"), json!(null)] {
            assert!(settings.set_prefs(Map::from_iter([("codeFontSize".to_owned(), bad.clone())])).is_err(), "codeFontSize={bad}");
        }

        // Persisted files normalize integral floats and drop out-of-range font sizes on load/salvage.
        let parsed = parse_file(json!({ "version": 1, "ui": { "uiFontSize": 20.0, "codeFontSize": 10.0 } })).unwrap();
        assert_eq!(parsed.ui["uiFontSize"].as_i64(), Some(20));
        assert_eq!(parsed.ui["codeFontSize"].as_i64(), Some(10));
        let dropped = parse_file(json!({ "version": 1, "ui": { "uiFontSize": 10, "codeFontSize": 25 } })).unwrap();
        assert!(!dropped.ui.contains_key("uiFontSize"));
        assert!(!dropped.ui.contains_key("codeFontSize"));
        let salvaged = salvage(Some(json!({ "version": 1, "ui": { "uiFontSize": 11.0, "codeFontSize": 24.0 } })));
        assert_eq!(salvaged.ui["uiFontSize"].as_i64(), Some(11));
        assert_eq!(salvaged.ui["codeFontSize"].as_i64(), Some(24));
    }

    #[test]
    fn checks_fonts_like_the_page() {
        assert_eq!(font_families("'Microsoft YaHei', monospace"), Some(vec!["Microsoft YaHei".into(), "monospace".into()]));
        assert_eq!(font_families("霞鹜文楷"), Some(vec!["霞鹜文楷".into()]));
        assert!(font_families("a;b").is_none());
        assert!(font_families("a,b,c,d,e").is_none());
    }

    #[test]
    fn remembers_rules_per_project() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings::load(dir.path(), None).unwrap();
        settings.set_permission_rule("w", true, "python3", true).unwrap();
        settings.set_permission_rule("w", false, "mcp__a__b", true).unwrap();
        settings.set_permission_rule_kind("w", "denyCommand", "rm -rf *", true).unwrap();
        settings.set_permission_rule_kind("w", "denyPath", ".env", true).unwrap();
        settings.set_permission_rule_kind("w", "denyTool", "mcp__bad__*", true).unwrap();
        assert_eq!(
            settings.permission_rules("w"),
            PermissionRules {
                commands: vec!["python3".into()],
                tools: vec!["mcp__a__b".into()],
                deny_commands: vec!["rm -rf *".into()],
                deny_paths: vec![".env".into()],
                deny_tools: vec!["mcp__bad__*".into()],
            }
        );
        settings.set_permission_rule("w", true, "python3", false).unwrap();
        settings.set_permission_rule("w", false, "mcp__a__b", false).unwrap();
        settings.set_permission_rule_kind("w", "denyCommand", "rm -rf *", false).unwrap();
        settings.set_permission_rule_kind("w", "denyPath", ".env", false).unwrap();
        settings.set_permission_rule_kind("w", "denyTool", "mcp__bad__*", false).unwrap();
        assert!(settings.get().security.unwrap().rules.unwrap().is_empty());

        // Workspace trust persistence and reload compatibility.
        let project_dir = dir.path().join("proj");
        assert!(!settings.is_workspace_trusted(Some("w"), Some(&project_dir)));
        settings.set_workspace_trusted(&project_dir.to_string_lossy(), true).unwrap();
        assert!(settings.is_workspace_trusted(Some("w"), Some(&project_dir)));
        let reloaded = Settings::load(dir.path(), None).unwrap();
        assert!(reloaded.is_workspace_trusted(Some("w"), Some(&project_dir)));
        reloaded.set_workspace_trusted(&project_dir.to_string_lossy(), false).unwrap();
        assert!(!reloaded.is_workspace_trusted(Some("w"), Some(&project_dir)));
    }

    #[test]
    fn persists_and_salvages_external_agents() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings::load(dir.path(), None).unwrap();
        settings
            .update(|data| {
                data.external_agents.push(rainy_protocol::chat::ExternalAgentConfig {
                    kind: "codex".into(),
                    enabled: true,
                    binary: Some("/usr/local/bin/codex".into()),
                    args: Vec::new(),
                    label: None,
                    default_model: Some("gpt-5.3-codex".into()),
                    default_thinking: Some("high".into()),
                    authorized: None,
                });
                Ok(())
            })
            .unwrap();
        let reloaded = Settings::load(dir.path(), None).unwrap();
        assert_eq!(reloaded.get().external_agents.len(), 1);
        assert_eq!(reloaded.get().external_agents[0].kind, "codex");
        assert_eq!(reloaded.get().external_agents[0].authorized, None);
        // Salvage drops invalid custom ACP entries while preserving valid ones (both legacy and authorized).
        let salvaged = salvage(Some(json!({
            "version": 1,
            "externalAgents": [
                { "kind": "antigravity", "enabled": true, "args": ["acp"] },
                { "kind": "codex", "enabled": true, "authorized": true },
                { "kind": "BAD KIND!", "enabled": true },
                { "kind": "custom-acp", "enabled": true }
            ]
        })));
        assert_eq!(salvaged.external_agents.len(), 2);
        assert_eq!(salvaged.external_agents[0].kind, "antigravity");
        assert_eq!(salvaged.external_agents[0].authorized, None);
        assert_eq!(salvaged.external_agents[1].kind, "codex");
        assert_eq!(salvaged.external_agents[1].authorized, Some(true));
    }

    #[test]
    fn salvage_keeps_the_valid_deny_rules_of_damaged_security_settings() {
        let salvaged = salvage(Some(json!({
            "version": 1,
            "security": {
                "defaultMode": "ask",
                "rules": {
                    "w1": { "commands": ["git status", 7], "denyPaths": ["secrets/**", "", "x".repeat(300)], "denyTools": ["bash"] },
                    "w2": { "denyCommands": ["rm -rf /"] }
                },
                "trustedWorkspaces": ["/home/a/project", "  "]
            }
        })));
        let security = salvaged.security.expect("security kept");
        assert_eq!(security.default_mode.as_deref(), Some("ask"));
        let rules = security.rules.expect("rules kept");
        assert_eq!(rules["w1"].commands, ["git status"]);
        assert_eq!(rules["w1"].deny_paths, ["secrets/**"]);
        assert_eq!(rules["w1"].deny_tools, ["bash"]);
        assert_eq!(rules["w2"].deny_commands, ["rm -rf /"]);
        assert_eq!(security.trusted_workspaces, ["/home/a/project"]);
    }

    #[test]
    fn preserves_unknown_top_level_fields_and_reads_locale_directly() {
        let dir = tempfile::tempdir().unwrap();
        let text = r#"{"version":1,"futureFeature":{"enabled":true},"models":[],"selected":null,"globalPrompt":"","mcpServers":[],"ui":{"locale":"en"}}"#;
        std::fs::write(dir.path().join("settings.json"), text).unwrap();
        let settings = Settings::load(dir.path(), None).unwrap();
        assert_eq!(settings.locale(), "en");
        settings.set_prefs(Map::from_iter([("theme".to_owned(), json!("dark"))])).unwrap();
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(dir.path().join("settings.json")).unwrap()).unwrap();
        assert_eq!(saved["futureFeature"], json!({"enabled": true}));
    }

    #[test]
    fn a_base_url_saved_as_a_full_endpoint_is_taken_apart_on_load() {
        let model = |url: &str, api: &str| json!({ "provider": "blade", "baseURL": url, "model": "blade", "contextWindow": 1000000, "local": false, "api": api });
        let raw = json!({ "version": 1, "models": [
            model("https://aibalance.yaklang.com/v1/chat/completions", "openai-responses"),
            model("https://co.air-outer.com/v1", "openai-responses"),
        ] });
        let data = parse_file(raw.clone()).unwrap();
        assert_eq!((data.models[0].base_url.as_str(), data.models[0].api.as_deref()), ("https://aibalance.yaklang.com/v1", Some("openai-completions")));
        assert_eq!((data.models[1].base_url.as_str(), data.models[1].api.as_deref()), ("https://co.air-outer.com/v1", Some("openai-responses")));
        let salvaged = salvage(Some(raw));
        assert_eq!(salvaged.models[0].base_url, "https://aibalance.yaklang.com/v1");
    }

}
