//! External CLI agent harness (`codex app-server --stdio` and ACP servers such as `agy acp`).
//!
//! Runs entirely inside `rainy-host` over child process stdio JSON-RPC with zero extra runtime
//! dependencies, so Windows, WSL and SSH targets all support external agents uniformly.

pub mod acp;
pub mod codex;
pub mod common;
pub mod jsonrpc;
pub mod quota;
pub mod team;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rainy_protocol::chat::{
    ExternalAgentConfig, ExternalAgentStatus, ExternalBackendRef, ExternalCommand, ExternalModelInfo, ExternalQuota, ExternalStatusResponse, PendingApproval,
    UsageSummary,
};
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

use self::acp::{AcpProcess, AcpTurnControl};
use self::codex::{CodexProcess, CodexTurnControl};
use self::jsonrpc::{external_env, resolve_cli};
use crate::error::{HostError, HostResult};
use crate::locale::l;
use crate::settings::Settings;

/// Idle subprocesses with no active turn are reaped after this duration.
const IDLE_REAP_AFTER: Duration = Duration::from_secs(10 * 60);
const REAP_INTERVAL: Duration = Duration::from_secs(60);
const VERSION_TIMEOUT: Duration = Duration::from_secs(5);
const PROBE_MODELS_TIMEOUT: Duration = Duration::from_secs(15);
/// Usage limits read this recently are not read again unless asked to.
const QUOTA_FRESH_MS: i64 = 60_000;
/// `agy -p /usage` asks Google's servers; it answers within seconds.
const QUOTA_TIMEOUT: Duration = Duration::from_secs(40);
/// `agy models` asks Google's servers too.
const AGY_MODELS_TIMEOUT: Duration = Duration::from_secs(30);
/// Interactive `agy acp --login` waits for the user to finish OAuth in the browser.
const AUTH_LOGIN_TIMEOUT: Duration = Duration::from_secs(180);
/// Consecutive silent timeouts on non-interactive `agy` commands before revoking authorization so an expired
/// session that hangs waiting for a browser login never loops in the background.
const AGY_SILENT_TIMEOUT_REVOKE: u32 = 2;
/// Opening Settings and the model card together should not launch another pair of CLIs.
const CATALOG_COOLDOWN: Duration = Duration::from_secs(60);
/// Exponential backoff durations after failed background model or quota refreshes: 15m -> 30m -> 1h -> 4h.
const MODEL_BACKOFF_SECS: &[u64] = &[15 * 60, 30 * 60, 60 * 60, 4 * 60 * 60];

fn model_backoff_duration(failures: u32) -> Duration {
    let idx = failures.saturating_sub(1).min((MODEL_BACKOFF_SECS.len() - 1) as u32) as usize;
    Duration::from_secs(MODEL_BACKOFF_SECS[idx])
}

/// Whether `kind` requires explicit user authorization in Rainy before running account/network commands.
pub fn requires_authorization(kind: &str) -> bool {
    kind == "antigravity"
}

fn is_authorized_config(cfg: &ExternalAgentConfig) -> bool {
    !requires_authorization(&cfg.kind) || cfg.authorized == Some(true)
}

/// Heuristic for CLI output indicating missing/expired authentication or an interactive login prompt.
pub fn looks_like_auth_error(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    const PATTERNS: &[&str] = &[
        "not signed in",
        "not logged in",
        "sign in",
        "sign-in",
        "log in",
        "login required",
        "please login",
        "unauthenticated",
        "unauthorized",
        "authentication required",
        "authentication failed",
        "auth required",
        "oauth",
        "accounts.google.com",
        "agy acp --login",
        "session expired",
        "token expired",
        "invalid_grant",
        "http 401",
        "status 401",
        "code 401",
        "error 401",
        "未登录",
        "需要登录",
        "请先登录",
        "未授权",
    ];
    PATTERNS.iter().any(|pat| lower.contains(pat))
}

#[derive(Debug)]
enum AgyCallError {
    Auth(String),
    TimedOut(String),
    Other(String),
}

/// User decision answering an external agent's approval/permission prompt.
#[derive(Debug, Clone)]
pub enum ApprovalDecision {
    Allow,
    AllowSession,
    Deny,
}

/// Extra targets for project deny rules. The approval card can show only one path.
#[derive(Default, Debug)]
pub struct ApprovalTargets {
    pub command: Option<String>,
    pub paths: Vec<String>,
}

/// Parameters for one conversational turn sent to an external agent backend.
#[derive(Debug, Clone)]
pub struct TurnRequest {
    pub backend: ExternalBackendRef,
    pub cwd: PathBuf,
    pub thread_id: Option<String>,
    pub prompt: String,
    pub image_paths: Vec<PathBuf>,
    pub model: Option<String>,
    pub thinking: Option<String>,
    pub permission: String,
}

fn advertised_model<'a>(models: &'a [ExternalModelInfo], requested: Option<&str>) -> Option<&'a ExternalModelInfo> {
    match requested.map(str::trim).filter(|id| !id.is_empty() && *id != "default") {
        Some(id) => models.iter().find(|m| m.id == id),
        None => models.iter().find(|m| m.is_default == Some(true)),
    }
}

/// "off" and "none" cannot be used interchangeably on the wire. An unprobed CLI
/// can still use a configured nonempty effort, but disabling requires explicit support.
fn wire_effort(requested: Option<&str>, model: Option<&ExternalModelInfo>, events: &mpsc::UnboundedSender<ExternalEvent>) -> Option<String> {
    let requested = requested.map(str::trim).filter(|s| !s.is_empty())?;
    if let Some(info) = model {
        if let Some(value) = info.supported_effort(requested) {
            return Some(value.to_owned());
        }
    } else if !requested.eq_ignore_ascii_case("none") && !requested.eq_ignore_ascii_case("off") {
        return Some(requested.to_owned());
    }
    let _ = events.send(ExternalEvent::Notice {
        code: "external-effort-unavailable".into(),
        text: l(
            "当前外部模型没有声明支持所选思考程度，已保留外部 Agent 自身的设置。",
            "The external model did not advertise the selected reasoning level. Its own setting was retained.",
        ),
    });
    None
}

/// Normalized streaming & lifecycle event produced by any external agent driver.
#[derive(Debug)]
pub enum ExternalEvent {
    ThreadReady { thread_id: String },
    TextDelta(String),
    ThinkingDelta(String),
    ToolStarted { id: String, name: String, args: serde_json::Value },
    ToolProgress { id: String, name: String, partial: String },
    ToolCompleted {
        id: String,
        name: String,
        output: String,
        is_error: bool,
        details: Option<serde_json::Value>,
    },
    ApprovalRequested {
        approval: PendingApproval,
        targets: ApprovalTargets,
        respond: oneshot::Sender<ApprovalDecision>,
    },
    DiffUpdated { diff: String },
    /// The agents the backend runs for this chat changed (Codex sub-agents); `session_id` is left empty.
    TeamUpdated(rainy_protocol::chat::ExternalTeam),
    /// The slash commands the agent offers (ACP `available_commands_update`).
    CommandsUpdated(Vec<ExternalCommand>),
    UsageUpdated(UsageSummary),
    /// The models the agent offers, as a session it opened listed them (ACP `session/new` and `session/resume`).
    ModelsListed(Vec<ExternalModelInfo>),
    /// The account's usage limits, as the agent reported them during the turn (Codex `account/rateLimits/updated`).
    QuotaUpdated(ExternalQuota),
    Notice { code: String, text: String },
    TurnFinished {
        stop_reason: String,
        error: Option<String>,
        usage: Option<UsageSummary>,
        model: Option<String>,
    },
}

/// Control handle for an in-flight external turn.
#[derive(Clone)]
pub struct ExternalTurnHandle {
    inner: TurnControl,
}

#[derive(Clone)]
enum TurnControl {
    Codex(Arc<CodexTurnControl>),
    Acp(Arc<AcpTurnControl>),
}

impl ExternalTurnHandle {
    /// Deliver a live steering message if supported by the backend (`Ok(false)` means queue instead).
    pub async fn steer(&self, text: &str) -> HostResult<bool> {
        match &self.inner {
            TurnControl::Codex(ctrl) => ctrl.steer(text).await,
            TurnControl::Acp(_) => Ok(false),
        }
    }

    /// Politely cancel the in-flight turn on the backend.
    pub async fn interrupt(&self) {
        match &self.inner {
            TurnControl::Codex(ctrl) => ctrl.interrupt().await,
            TurnControl::Acp(ctrl) => ctrl.cancel_prompt(),
        }
    }

    /// Synchronize a mid-turn permission mode change when supported by the backend.
    pub async fn update_permission(&self, mode: &str) {
        if let TurnControl::Acp(ctrl) = &self.inner {
            ctrl.update_permission(mode).await;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ProcessKey {
    kind: String,
    binary: PathBuf,
    cwd: PathBuf,
}

#[derive(Clone, Debug, Default)]
struct CachedProbe {
    installed: bool,
    binary_path: Option<String>,
    version: Option<String>,
    models: Vec<ExternalModelInfo>,
    error: Option<String>,
}

/// Manages external CLI agent discovery, probing, configuration and pooled subprocess lifecycles.
pub struct ExternalManager {
    settings: Arc<Settings>,
    windows: bool,
    closed: AtomicBool,
    cache: Mutex<HashMap<String, CachedProbe>>,
    codex_pool: AsyncMutex<HashMap<ProcessKey, Arc<CodexProcess>>>,
    acp_pool: AsyncMutex<HashMap<String, (ProcessKey, Arc<AcpProcess>)>>,
    stop_reaper: CancellationToken,
    /// The slash commands each kind of agent last listed.
    commands: Mutex<HashMap<String, Vec<ExternalCommand>>>,
    /// The models each kind of agent last listed, kept in `external-models.json` so the model menu has them after
    /// a restart without starting the agent (a probe over ACP leaves an empty conversation in Antigravity's history).
    known_models: Mutex<HashMap<String, Vec<ExternalModelInfo>>>,
    models_file: PathBuf,
    /// Not persisted: the first status after each restart always revalidates the disk cache.
    models_asked: Mutex<HashMap<String, Instant>>,
    /// Per-kind consecutive failure count and last failure time for background `refresh_models` backoff.
    models_failures: Mutex<HashMap<String, (u32, Instant)>>,
    models_reading: Mutex<HashSet<String>>,
    /// Each kind's usage limits as last read, and the kinds being read now.
    quotas: Mutex<HashMap<String, ExternalQuota>>,
    quota_reading: Mutex<HashSet<String>>,
    /// Per-kind consecutive failure count and last failure time for background `refresh_quota` backoff.
    quota_failures: Mutex<HashMap<String, (u32, Instant)>>,
    /// Strict single-flight set of kinds currently running an explicit interactive authorization flow.
    authorizing: Mutex<HashSet<String>>,
    /// Cancellation + completion handles for active interactive authorization attempts (cancelled on revoke or close).
    auth_tokens: Mutex<HashMap<String, (CancellationToken, watch::Receiver<bool>)>>,
    /// Serializes account/network `agy` CLI operations so two `agy` subprocesses never race or spawn duplicate popups.
    agy_op_lock: AsyncMutex<()>,
    /// Consecutive silent timeouts on non-interactive `agy` commands.
    agy_timeouts: Mutex<u32>,
}

struct ReadingGuard<'a> {
    set: &'a Mutex<HashSet<String>>,
    kind: String,
}

impl<'a> ReadingGuard<'a> {
    fn claim(set: &'a Mutex<HashSet<String>>, kind: &str) -> Option<Self> {
        let kind = kind.to_owned();
        if !set.lock().ok()?.insert(kind.clone()) { return None; }
        Some(Self { set, kind })
    }
}

impl Drop for ReadingGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut reading) = self.set.lock() {
            reading.remove(&self.kind);
        }
    }
}

/// Releases `authorizing` and `auth_tokens` BEFORE signalling `done` so waiters observe `authorizing == false`.
struct AuthGuard<'a> {
    authorizing: &'a Mutex<HashSet<String>>,
    tokens: &'a Mutex<HashMap<String, (CancellationToken, watch::Receiver<bool>)>>,
    done: watch::Sender<bool>,
    kind: String,
}

impl Drop for AuthGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut reading) = self.authorizing.lock() {
            reading.remove(&self.kind);
        }
        if let Ok(mut tokens) = self.tokens.lock() {
            tokens.remove(&self.kind);
        }
        let _ = self.done.send(true);
    }
}

#[derive(serde::Deserialize, serde::Serialize)]
struct KnownModels {
    version: u8,
    models: std::collections::BTreeMap<String, Vec<ExternalModelInfo>>,
}

impl ExternalManager {
    pub fn new(settings: Arc<Settings>, windows: bool) -> Arc<Self> {
        let models_file = settings.home().join("external-models.json");
        let known_models = match crate::store::read_json::<KnownModels>(&models_file) {
            Ok(Some(file)) => file.models.into_iter().collect(),
            Ok(None) => HashMap::new(),
            Err(error) => {
                log::warn!("{error}; the external agents' models are listed again by the next probe or chat");
                HashMap::new()
            }
        };
        let manager = Arc::new(Self {
            settings,
            windows,
            closed: AtomicBool::new(false),
            cache: Mutex::new(HashMap::new()),
            codex_pool: AsyncMutex::new(HashMap::new()),
            acp_pool: AsyncMutex::new(HashMap::new()),
            stop_reaper: CancellationToken::new(),
            commands: Mutex::new(HashMap::new()),
            known_models: Mutex::new(known_models),
            models_reading: Mutex::new(HashSet::new()),
            models_file,
            models_asked: Mutex::new(HashMap::new()),
            models_failures: Mutex::new(HashMap::new()),
            quotas: Mutex::new(HashMap::new()),
            quota_reading: Mutex::new(HashSet::new()),
            quota_failures: Mutex::new(HashMap::new()),
            authorizing: Mutex::new(HashSet::new()),
            auth_tokens: Mutex::new(HashMap::new()),
            agy_op_lock: AsyncMutex::new(()),
            agy_timeouts: Mutex::new(0),
        });
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let weak = Arc::downgrade(&manager);
            let stop = manager.stop_reaper.clone();
            handle.spawn(async move {
                loop {
                    tokio::select! {
                        () = tokio::time::sleep(REAP_INTERVAL) => {
                            let Some(mgr) = weak.upgrade() else { break };
                            mgr.reap_idle().await;
                        }
                        () = stop.cancelled() => break,
                    }
                }
            });
        }
        manager
    }

    /// Whether `kind` is currently authorized for account/network CLI invocations.
    pub fn is_authorized(&self, kind: &str) -> bool {
        let normalized = kind.trim().to_ascii_lowercase();
        if !requires_authorization(&normalized) {
            return true;
        }
        self.effective_configs()
            .into_iter()
            .find(|cfg| cfg.kind == normalized)
            .is_some_and(|cfg| cfg.authorized == Some(true))
    }

    fn is_authorizing(&self, kind: &str) -> bool {
        self.authorizing.lock().ok().is_some_and(|set| set.contains(kind))
    }

    /// Return current status of all built-in (`codex`, `antigravity`) and user-configured ACP backends.
    /// Does not spawn external subprocesses; performs a fast PATH lookup if no probe cache exists yet.
    pub fn status(&self) -> ExternalStatusResponse {
        let configs = self.effective_configs();
        let cache = self.cache.lock().map(|g| g.clone()).unwrap_or_default();
        let env = external_env();
        let agents = configs
            .into_iter()
            .map(|cfg| {
                let auth_required = requires_authorization(&cfg.kind);
                let authorized = is_authorized_config(&cfg);
                let authorizing = self.is_authorizing(&cfg.kind);
                let cached = cache.get(&cfg.kind);
                // A failed probe may update the error but must not mask a usable catalog.
                let models = self.known_models.lock().ok().and_then(|known| known.get(&cfg.kind).cloned()).unwrap_or_default();
                let (installed, binary_path, version, error) = match cached {
                    Some(hit) => (hit.installed, hit.binary_path.clone(), hit.version.clone(), hit.error.clone()),
                    None => {
                        let cmd = command_name_for(&cfg);
                        let resolved = resolve_cli(&cmd, &env);
                        let missing = (resolved.is_none() && !cmd.is_empty()).then(|| jsonrpc::explain_missing(&cmd, &env));
                        (
                            resolved.is_some(),
                            resolved.map(|p| p.to_string_lossy().into_owned()),
                            None,
                            missing,
                        )
                    }
                };
                ExternalAgentStatus {
                    label: display_label(&cfg),
                    install_hint: install_hint(&cfg.kind, self.windows),
                    login_hint: login_hint(&cfg.kind, self.windows),
                    commands: self.commands.lock().ok().and_then(|known| known.get(&cfg.kind).cloned()).unwrap_or_default(),
                    quota: if authorized { self.quotas.lock().ok().and_then(|known| known.get(&cfg.kind).cloned()) } else { None },
                    kind: cfg.kind,
                    enabled: cfg.enabled,
                    installed,
                    binary: cfg.binary,
                    args: cfg.args,
                    binary_path,
                    version,
                    models,
                    default_model: cfg.default_model,
                    default_thinking: cfg.default_thinking,
                    error,
                    auth_required,
                    authorized,
                    authorizing,
                }
            })
            .collect();
        ExternalStatusResponse { agents }
    }

    /// Actively probe one or all external backends (binary resolution, `--version`, and model catalog).
    pub async fn probe(
        &self,
        kind: Option<&str>,
        binary_override: Option<&str>,
        args_override: Option<&[String]>,
        cwd: &Path,
    ) -> HostResult<ExternalStatusResponse> {
        let wanted = match kind.map(str::trim).filter(|k| !k.is_empty()) {
            Some(raw) => {
                let normalized = raw.to_ascii_lowercase();
                if !is_valid_kind(&normalized) {
                    return Err(HostError::invalid(l(
                        "外部 Agent 标识只能包含 1–32 个小写字母、数字或连字符。",
                        "External agent kind must be 1–32 lowercase letters, digits or hyphens.",
                    )));
                }
                Some(normalized)
            }
            None => None,
        };
        if let Some(bin) = binary_override {
            check_binary_str(bin)?;
        }
        if let Some(args) = args_override {
            check_args_slice(args)?;
        }
        let mut targets = self.effective_configs();
        if let Some(wanted) = &wanted {
            targets.retain(|cfg| cfg.kind == *wanted);
            if targets.is_empty() {
                let custom = ExternalAgentConfig {
                    kind: wanted.clone(),
                    enabled: true,
                    binary: binary_override.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned),
                    args: args_override.map(|a| a.to_vec()).unwrap_or_default(),
                    label: None,
                    default_model: None,
                    default_thinking: None,
                    authorized: None,
                };
                check_external_agent(&custom)?;
                targets.push(custom);
            }
        }
        let env = external_env();
        for mut cfg in targets {
            if wanted.is_some() {
                if let Some(bin) = binary_override {
                    let trimmed = bin.trim();
                    cfg.binary = (!trimmed.is_empty()).then(|| trimmed.to_owned());
                }
                if let Some(args) = args_override {
                    cfg.args = args.to_vec();
                }
                check_external_agent(&cfg)?;
            }
            let (mut result, auth_failed) = if cfg.kind == "antigravity" && is_authorized_config(&cfg) {
                let _lock = self.agy_op_lock.lock().await;
                if self.is_authorized("antigravity") {
                    probe_one(&cfg, &env, cwd).await
                } else {
                    let mut unauth = cfg.clone();
                    unauth.authorized = Some(false);
                    probe_one(&unauth, &env, cwd).await
                }
            } else {
                probe_one(&cfg, &env, cwd).await
            };
            if auth_failed && requires_authorization(&cfg.kind) {
                let err_msg = result.error.clone();
                self.revoke_authorization(&cfg.kind, err_msg).await;
                if let Ok(mut cache) = self.cache.lock() {
                    cache.insert(cfg.kind.clone(), result);
                }
                continue;
            }
            let succeeded = result.error.is_none();
            self.remember_models(&cfg.kind, std::mem::take(&mut result.models));
            if succeeded {
                self.reset_model_backoff(&cfg.kind);
                if cfg.kind == "antigravity" && is_authorized_config(&cfg) {
                    self.reset_agy_timeouts();
                }
            }
            if let Ok(mut cache) = self.cache.lock() {
                cache.insert(cfg.kind.clone(), result);
            }
        }
        Ok(self.status())
    }

    /// Persist configuration for one external agent backend (`remove: true` removes a custom ACP entry).
    pub async fn configure(&self, mut config: ExternalAgentConfig, remove: bool) -> HostResult<ExternalStatusResponse> {
        config.kind = config.kind.trim().to_ascii_lowercase();
        if !remove {
            check_external_agent(&config)?;
        } else if !is_valid_kind(&config.kind) {
            return Err(HostError::invalid(l("外部 Agent 标识无效。", "Invalid external agent kind.")));
        }
        let target_kind = config.kind.clone();
        let explicitly_revoked = !remove && config.authorized == Some(false);
        self.settings.update(|data| {
            let previous_auth = data.external_agents.iter().find(|item| item.kind == target_kind).and_then(|item| item.authorized);
            data.external_agents.retain(|item| item.kind != target_kind);
            if !remove {
                if config.authorized.is_none() {
                    config.authorized = previous_auth;
                }
                data.external_agents.push(config);
            }
            Ok(())
        })?;
        if explicitly_revoked || remove {
            self.cancel_auth_token(&target_kind);
            if let Ok(mut quotas) = self.quotas.lock() {
                quotas.remove(&target_kind);
            }
        }
        // Invalidate any outstanding read of the previous executable and allow an immediate refresh.
        if let Ok(mut asked) = self.models_asked.lock() {
            asked.remove(&target_kind);
        }
        self.reset_model_backoff(&target_kind);
        self.reset_quota_backoff(&target_kind);
        if target_kind == "antigravity" {
            self.reset_agy_timeouts();
        }
        if let Ok(mut cache) = self.cache.lock() {
            cache.remove(&target_kind);
        }
        self.evict_kind(&target_kind).await;
        Ok(self.status())
    }

    /// Explicitly authorize (or revoke authorization for) an interactive external agent such as Antigravity.
    /// Strictly single-flight: concurrent calls while an authorization is in flight fail immediately without
    /// spawning a second login window, and failed or cancelled attempts stop cleanly with zero retries.
    pub async fn authorize<F>(&self, kind: &str, cwd: &Path, revoke: bool, on_change: F) -> HostResult<ExternalStatusResponse>
    where
        F: Fn(ExternalStatusResponse),
    {
        let normalized = kind.trim().to_ascii_lowercase();
        if !is_valid_kind(&normalized) || !requires_authorization(&normalized) {
            return Err(HostError::invalid(l(
                "该外部 Agent 不需要单独的交互授权流程。",
                "This external agent does not use the interactive authorization flow.",
            )));
        }
        if revoke {
            if let Some(mut done_rx) = self.cancel_auth_token(&normalized) {
                // Wait briefly for the cancelled `authorize(false)` to tear down its child and drop `AuthGuard`
                // so the status returned by revoke already reflects `authorizing: false`.
                let _ = tokio::time::timeout(Duration::from_secs(2), done_rx.wait_for(|done| *done)).await;
            }
            self.revoke_authorization(&normalized, None).await;
            self.reset_model_backoff(&normalized);
            self.reset_quota_backoff(&normalized);
            if let Ok(mut cache) = self.cache.lock()
                && let Some(hit) = cache.get_mut(&normalized)
            {
                hit.error = None;
            }
            let status = self.status();
            on_change(status.clone());
            return Ok(status);
        }
        if self.closed.load(Ordering::Acquire) {
            return Err(HostError::other(l("外部 Agent 服务已关闭。", "External agent manager is closed.")));
        }
        let claimed = self.authorizing.lock().ok().is_some_and(|mut set| set.insert(normalized.clone()));
        if !claimed {
            return Err(HostError::new(
                "external-authorizing",
                l(
                    "Antigravity 正在授权登录中，请在已打开的登录窗口完成操作。",
                    "Antigravity authorization is already in progress. Complete sign-in in the open login window.",
                ),
            ));
        }
        let cancel = CancellationToken::new();
        let (done_tx, done_rx) = watch::channel(false);
        if let Ok(mut tokens) = self.auth_tokens.lock() {
            tokens.insert(normalized.clone(), (cancel.clone(), done_rx));
        }
        let auth_guard = AuthGuard { authorizing: &self.authorizing, tokens: &self.auth_tokens, done: done_tx, kind: normalized.clone() };
        on_change(self.status());

        let op_guard = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                drop(auth_guard);
                on_change(self.status());
                return Err(HostError::new("aborted", l("已取消授权。", "Authorization cancelled.")));
            }
            guard = self.agy_op_lock.lock() => guard,
        };
        if self.closed.load(Ordering::Acquire) || cancel.is_cancelled() {
            drop(op_guard);
            drop(auth_guard);
            on_change(self.status());
            return Err(HostError::new("aborted", l("已取消授权。", "Authorization cancelled.")));
        }

        let cfg = self
            .effective_configs()
            .into_iter()
            .find(|c| c.kind == normalized)
            .unwrap_or_else(|| default_config(&normalized));
        let env = external_env();
        let cmd = command_name_for(&cfg);
        let Some(binary) = resolve_cli(&cmd, &env) else {
            let err_msg = jsonrpc::explain_missing(&cmd, &env);
            if let Ok(mut cache) = self.cache.lock() {
                cache.insert(normalized.clone(), CachedProbe { installed: false, error: Some(err_msg.clone()), ..CachedProbe::default() });
            }
            drop(op_guard);
            drop(auth_guard);
            on_change(self.status());
            return Err(HostError::new("external-missing", err_msg));
        };
        let binary_path = Some(binary.to_string_lossy().into_owned());
        let probe_args = if !cfg.args.is_empty() { cfg.args.clone() } else { default_args(&cfg.kind) };
        let mut login_args = probe_args.clone();
        if !login_args.iter().any(|arg| arg == "--login") {
            login_args.push("--login".to_owned());
        }

        let record_fail = |error_msg: String| {
            if let Ok(mut cache) = self.cache.lock() {
                let prev_ver = cache.get(&normalized).and_then(|hit| hit.version.clone());
                cache.insert(
                    normalized.clone(),
                    CachedProbe { installed: true, binary_path: binary_path.clone(), version: prev_ver, models: Vec::new(), error: Some(error_msg) },
                );
            }
        };

        let login_res = crate::process::run_captured(&binary, &login_args, cwd, &env, 64 * 1024, Some(AUTH_LOGIN_TIMEOUT), Some(&cancel)).await;
        match login_res {
            Err(error) => {
                let msg = l(&format!("无法启动 Antigravity 登录：{error}"), &format!("Could not start Antigravity sign-in: {error}"));
                record_fail(msg.clone());
                drop(op_guard);
                drop(auth_guard);
                on_change(self.status());
                return Err(HostError::new("external-auth-failed", msg));
            }
            Ok(out) if out.cancelled => {
                drop(op_guard);
                drop(auth_guard);
                on_change(self.status());
                return Err(HostError::new("aborted", l("已取消授权。", "Authorization cancelled.")));
            }
            Ok(out) if out.timed_out => {
                let msg = l("Antigravity 登录超时，请重试或在终端运行 agy acp --login。", "Antigravity sign-in timed out. Try again or run `agy acp --login` in a terminal.");
                record_fail(msg.clone());
                drop(op_guard);
                drop(auth_guard);
                on_change(self.status());
                return Err(HostError::new("external-auth-timeout", msg));
            }
            Ok(out) if !out.success => {
                let said = first_output_line(&out.stdout, &out.stderr, 200);
                let msg = if said.is_empty() {
                    l("Antigravity 授权登录未完成，请重试。", "Antigravity sign-in did not complete. Please try again.")
                } else {
                    l(&format!("Antigravity 授权登录失败：{said}"), &format!("Antigravity sign-in failed: {said}"))
                };
                record_fail(msg.clone());
                drop(op_guard);
                drop(auth_guard);
                on_change(self.status());
                return Err(HostError::new("external-auth-failed", msg));
            }
            Ok(_) => {}
        }

        if cancel.is_cancelled() || self.closed.load(Ordering::Acquire) {
            drop(op_guard);
            drop(auth_guard);
            on_change(self.status());
            return Err(HostError::new("aborted", l("已取消授权。", "Authorization cancelled.")));
        }
        let version = probe_version_cancellable(&binary, cwd, &env, Some(&cancel)).await;
        let verified_models = if cancel.is_cancelled() || self.closed.load(Ordering::Acquire) {
            Err(HostError::new("aborted", l("已取消授权。", "Authorization cancelled.")))
        } else {
            match list_agy_models(&binary, cwd, &env, Some(&cancel)).await {
                Ok(models) => Ok(models),
                Err(AgyCallError::Auth(msg)) | Err(AgyCallError::TimedOut(msg)) => Err(HostError::new("external-auth-failed", msg)),
                Err(AgyCallError::Other(_)) => {
                    if cancel.is_cancelled() || self.closed.load(Ordering::Acquire) {
                        Err(HostError::new("aborted", l("已取消授权。", "Authorization cancelled.")))
                    } else {
                        match AcpProcess::spawn(&cfg.kind, &binary, &probe_args, cwd).await {
                            Ok(proc) => {
                                if cancel.is_cancelled() || self.closed.load(Ordering::Acquire) {
                                    proc.close().await;
                                    Err(HostError::new("aborted", l("已取消授权。", "Authorization cancelled.")))
                                } else {
                                    let outcome = tokio::time::timeout(PROBE_MODELS_TIMEOUT, proc.probe_session(cwd, &cancel)).await;
                                    proc.close().await;
                                    match outcome {
                                        Ok(Ok(meta)) => Ok(meta.models),
                                        Ok(Err(err)) => Err(err),
                                        Err(_) => Err(HostError::new(
                                            "external-auth-timeout",
                                            l("外部 ACP Agent 探测超时，请确认已完成登录。", "External ACP probe timed out; verify CLI login."),
                                        )),
                                    }
                                }
                            }
                            Err(err) => Err(err),
                        }
                    }
                }
            }
        };

        let models = match verified_models {
            Ok(models) if !cancel.is_cancelled() && !self.closed.load(Ordering::Acquire) => models,
            Ok(_) => {
                drop(op_guard);
                drop(auth_guard);
                on_change(self.status());
                return Err(HostError::new("aborted", l("已取消授权。", "Authorization cancelled.")));
            }
            Err(err) => {
                if err.code != "aborted" {
                    record_fail(err.message.clone());
                }
                drop(op_guard);
                drop(auth_guard);
                on_change(self.status());
                return Err(err);
            }
        };

        // Atomically check cancellation under `Settings`'s mutex so a concurrent `revoke: true` can never be overwritten.
        if let Err(err) = self.set_authorized_persisted(&normalized, true, true, Some(&cancel)) {
            drop(op_guard);
            drop(auth_guard);
            on_change(self.status());
            return Err(err);
        }
        self.remember_models(&normalized, models);
        self.reset_model_backoff(&normalized);
        self.reset_quota_backoff(&normalized);
        self.reset_agy_timeouts();
        if let Ok(mut cache) = self.cache.lock() {
            cache.insert(normalized.clone(), CachedProbe { installed: true, binary_path, version, models: Vec::new(), error: None });
        }
        drop(op_guard);
        drop(auth_guard);
        let status = self.status();
        on_change(status.clone());
        Ok(status)
    }

    /// Inspect an error from an external turn; revokes persisted authorization if an auth-gated agent reports an
    /// authentication failure so background tasks stop immediately. Returns whether status changed.
    pub async fn note_turn_error(&self, kind: &str, message: &str) -> bool {
        let normalized = kind.trim().to_ascii_lowercase();
        if !requires_authorization(&normalized) || !looks_like_auth_error(message) || !self.is_authorized(&normalized) {
            return false;
        }
        self.revoke_authorization(&normalized, Some(message.to_owned())).await;
        true
    }

    fn set_authorized_persisted(&self, kind: &str, authorized: bool, force_enable: bool, cancel: Option<&CancellationToken>) -> HostResult<()> {
        let base = self.effective_configs().into_iter().find(|c| c.kind == kind).unwrap_or_else(|| default_config(kind));
        self.settings.update(|data| {
            if cancel.is_some_and(CancellationToken::is_cancelled) || (cancel.is_some() && self.closed.load(Ordering::Acquire)) {
                return Err(HostError::new("aborted", l("已取消授权。", "Authorization cancelled.")));
            }
            let mut entry = data.external_agents.iter().find(|item| item.kind == kind).cloned().unwrap_or(base);
            entry.authorized = Some(authorized);
            if force_enable {
                entry.enabled = true;
            }
            data.external_agents.retain(|item| item.kind != kind);
            data.external_agents.push(entry);
            Ok(())
        })?;
        Ok(())
    }

    fn cancel_auth_token(&self, kind: &str) -> Option<watch::Receiver<bool>> {
        let tokens = self.auth_tokens.lock().ok()?;
        let (token, done_rx) = tokens.get(kind)?;
        token.cancel();
        Some(done_rx.clone())
    }

    async fn revoke_authorization(&self, kind: &str, error: Option<String>) {
        if let Err(err) = self.set_authorized_persisted(kind, false, false, None) {
            log::warn!("{kind}: could not persist revoked authorization state: {err}");
        }
        if let Ok(mut quotas) = self.quotas.lock() {
            quotas.remove(kind);
        }
        if let Ok(mut asked) = self.models_asked.lock() {
            asked.remove(kind);
        }
        if kind == "antigravity" {
            self.reset_agy_timeouts();
        }
        if let Some(error_msg) = error
            && let Ok(mut cache) = self.cache.lock()
        {
            if let Some(hit) = cache.get_mut(kind) {
                hit.error = Some(error_msg);
            } else {
                let env = external_env();
                let cfg = self.effective_configs().into_iter().find(|c| c.kind == kind).unwrap_or_else(|| default_config(kind));
                let resolved = resolve_cli(&command_name_for(&cfg), &env);
                cache.insert(
                    kind.to_owned(),
                    CachedProbe {
                        installed: resolved.is_some(),
                        binary_path: resolved.map(|p| p.to_string_lossy().into_owned()),
                        version: None,
                        models: Vec::new(),
                        error: Some(error_msg),
                    },
                );
            }
        }
        self.evict_kind(kind).await;
    }

    fn reset_agy_timeouts(&self) {
        if let Ok(mut count) = self.agy_timeouts.lock() {
            *count = 0;
        }
    }

    async fn record_agy_timeout(&self, error: &str) -> bool {
        let count = {
            let mut guard = self.agy_timeouts.lock().unwrap_or_else(|e| e.into_inner());
            *guard = guard.saturating_add(1);
            *guard
        };
        if count >= AGY_SILENT_TIMEOUT_REVOKE {
            log::warn!("antigravity: {count} consecutive CLI timeouts; revoking authorization to prevent login popup loops");
            self.revoke_authorization(
                "antigravity",
                Some(l(
                    "Antigravity 多次响应超时，可能已退出登录。请重新点击「授权登录」。",
                    "Antigravity timed out repeatedly and may be signed out. Click \"Authorize\" to sign in again.",
                )),
            )
            .await;
            return true;
        }
        log::info!("antigravity: CLI timed out ({count}/{AGY_SILENT_TIMEOUT_REVOKE}): {error}");
        false
    }

    /// Start one turn on the requested external agent backend, returning a control handle and event stream.
    pub async fn start_turn(
        self: &Arc<Self>,
        session_id: &str,
        req: TurnRequest,
        cancel: CancellationToken,
    ) -> HostResult<(ExternalTurnHandle, mpsc::UnboundedReceiver<ExternalEvent>)> {
        let kind = req.backend.kind.trim().to_ascii_lowercase();
        if !self.is_authorized(&kind) {
            return Err(HostError::new(
                "external-unauthorized",
                l(
                    "Antigravity 尚未授权登录。请先在「设置 → 模型」中点击「授权登录」。",
                    "Antigravity is not authorized yet. Click \"Authorize\" in Settings → Models first.",
                ),
            ));
        }
        let (binary, args) = self.resolve_launch(&req.backend)?;
        let key = ProcessKey { kind: kind.clone(), binary: binary.clone(), cwd: req.cwd.clone() };
        let (tx, rx) = mpsc::unbounded_channel();
        let advertised = self.known_models.lock().ok().and_then(|catalog| {
            advertised_model(catalog.get(&kind)?, req.model.as_deref()).cloned()
        });

        if kind == "codex" {
            let process = self.get_or_spawn_codex(key, &args).await?;
            let control = Arc::new(CodexTurnControl::new(process.rpc.clone()));
            let handle = ExternalTurnHandle { inner: TurnControl::Codex(control.clone()) };
            let session_id = session_id.to_owned();
            tokio::spawn(async move {
                if let Err(err) = process.run_turn(&session_id, &req, advertised.as_ref(), tx.clone(), control, cancel).await {
                    let _ = tx.send(ExternalEvent::TurnFinished {
                        stop_reason: if err.code == "aborted" { "aborted".into() } else { "error".into() },
                        error: (err.code != "aborted").then_some(err.message),
                        usage: None,
                        model: req.model.clone(),
                    });
                }
            });
            Ok((handle, rx))
        } else {
            let process = self.get_or_spawn_acp(session_id, key, &args).await?;
            let control = Arc::new(AcpTurnControl::new(process.rpc.clone()));
            let handle = ExternalTurnHandle { inner: TurnControl::Acp(control.clone()) };
            tokio::spawn(async move {
                if let Err(err) = process.run_turn(&req, advertised.as_ref(), tx.clone(), control, cancel).await {
                    let _ = tx.send(ExternalEvent::TurnFinished {
                        stop_reason: if err.code == "aborted" { "aborted".into() } else { "error".into() },
                        error: (err.code != "aborted").then_some(err.message),
                        usage: None,
                        model: req.model.clone(),
                    });
                }
            });
            Ok((handle, rx))
        }
    }

    /// Keep the models an agent listed; whether they differ from what was known (then they are saved too).
    pub fn remember_models(&self, kind: &str, models: Vec<ExternalModelInfo>) -> bool {
        if models.is_empty() {
            return false;
        }
        self.reset_model_backoff(kind);
        let Ok(mut asked) = self.models_asked.lock() else { return false };
        asked.insert(kind.to_owned(), Instant::now());
        self.save_models(kind, models)
    }

    fn reset_model_backoff(&self, kind: &str) {
        if let Ok(mut failures) = self.models_failures.lock() {
            failures.remove(kind);
        }
    }

    fn record_model_failure(&self, kind: &str) -> (u32, Duration) {
        let mut failures = self.models_failures.lock().unwrap_or_else(|e| e.into_inner());
        let entry = failures.entry(kind.to_owned()).or_insert((0, Instant::now()));
        entry.0 = entry.0.saturating_add(1);
        entry.1 = Instant::now();
        (entry.0, model_backoff_duration(entry.0))
    }

    fn in_model_backoff(&self, kind: &str) -> bool {
        self.models_failures
            .lock()
            .ok()
            .and_then(|failures| failures.get(kind).copied())
            .is_some_and(|(count, at)| count > 0 && at.elapsed() < model_backoff_duration(count))
    }

    fn reset_quota_backoff(&self, kind: &str) {
        if let Ok(mut failures) = self.quota_failures.lock() {
            failures.remove(kind);
        }
    }

    fn record_quota_failure(&self, kind: &str) -> (u32, Duration) {
        let mut failures = self.quota_failures.lock().unwrap_or_else(|e| e.into_inner());
        let entry = failures.entry(kind.to_owned()).or_insert((0, Instant::now()));
        entry.0 = entry.0.saturating_add(1);
        entry.1 = Instant::now();
        (entry.0, model_backoff_duration(entry.0))
    }

    fn in_quota_backoff(&self, kind: &str) -> bool {
        self.quota_failures
            .lock()
            .ok()
            .and_then(|failures| failures.get(kind).copied())
            .is_some_and(|(count, at)| count > 0 && at.elapsed() < model_backoff_duration(count))
    }

    /// Whether a background `model_watch` refresh should run for `kind`: enabled in Settings, installed,
    /// explicitly authorized when required (Antigravity), not currently authorizing, and not in failure backoff.
    pub fn should_background_refresh(&self, kind: &str) -> bool {
        if !matches!(kind, "codex" | "antigravity")
            || self.closed.load(Ordering::Acquire)
            || self.is_authorizing(kind)
            || self.in_model_backoff(kind)
        {
            return false;
        }
        let Some(cfg) = self.effective_configs().into_iter().find(|cfg| cfg.kind == kind && cfg.enabled) else {
            return false;
        };
        if !is_authorized_config(&cfg) {
            return false;
        }
        let env = external_env();
        resolve_cli(&command_name_for(&cfg), &env).is_some()
    }

    /// Call with models_asked held to serialize the snapshot and its atomic write.
    fn save_models(&self, kind: &str, models: Vec<ExternalModelInfo>) -> bool {
        let snapshot = {
            let Ok(mut known) = self.known_models.lock() else { return false };
            if known.get(kind) == Some(&models) {
                return false;
            }
            known.insert(kind.to_owned(), models);
            KnownModels { version: 1, models: known.iter().map(|(kind, models)| (kind.clone(), models.clone())).collect() }
        };
        if let Err(error) = crate::store::write_json(&self.models_file, &snapshot) {
            log::warn!("could not save {}: {error}", self.models_file.display());
        }
        true
    }

    /// Refresh only conversation-free catalogs. A newer probe, chat or configuration wins over a late result.
    /// Non-forced background refreshes honor exponential failure backoff (15m -> 30m -> 1h -> 4h) and skip
    /// disabled, unauthorized or uninstalled agents; forced refreshes (Settings/model card) reset backoff immediately
    /// for already-authorized agents, but never bypass explicit authorization for Antigravity.
    pub async fn refresh_models(&self, kind: &str, force: bool, cwd: &Path) -> bool {
        if !matches!(kind, "codex" | "antigravity")
            || self.closed.load(Ordering::Acquire)
            || !self.is_authorized(kind)
            || self.is_authorizing(kind)
        {
            return false;
        }
        let Some(_reading) = ReadingGuard::claim(&self.models_reading, kind) else { return false };
        if force {
            self.reset_model_backoff(kind);
        } else if self.in_model_backoff(kind) {
            return false;
        }
        let started = Instant::now();
        {
            let Ok(mut asked) = self.models_asked.lock() else { return false };
            if !force && asked.get(kind).is_some_and(|at| at.elapsed() < CATALOG_COOLDOWN) {
                return false;
            }
            asked.insert(kind.to_owned(), started);
        }
        let Some(cfg) = self.effective_configs().into_iter().find(|cfg| cfg.kind == kind && cfg.enabled) else { return false };
        if !is_authorized_config(&cfg) {
            return false;
        }
        let env = external_env();
        let Some(binary) = resolve_cli(&command_name_for(&cfg), &env) else {
            self.record_model_failure(kind);
            return false;
        };
        if kind == "codex" {
            let Ok(models) = list_codex_models(&binary, &cfg.args, cwd).await else {
                let (count, backoff) = self.record_model_failure(kind);
                log::info!("{kind}: model refresh failed (attempt {count}); keeping the previous catalog and backing off for {}m", backoff.as_secs() / 60);
                return false;
            };
            self.reset_model_backoff(kind);
            let Ok(asked) = self.models_asked.lock() else { return false };
            if asked.get(kind) != Some(&started) || self.closed.load(Ordering::Acquire) {
                return false;
            }
            let recovered = self.cache.lock().is_ok_and(|mut cache| {
                let stale = cache.get(kind).is_some_and(|hit| !hit.installed || hit.error.is_some());
                if stale {
                    cache.remove(kind);
                }
                stale
            });
            return self.save_models(kind, models) || recovered;
        }

        // Antigravity: serialize CLI operations and re-check authorization under the lock so an auth failure
        // immediately halts any concurrent refresh without spawning a second login window.
        let _lock = self.agy_op_lock.lock().await;
        if self.closed.load(Ordering::Acquire) || !self.is_authorized(kind) || self.is_authorizing(kind) {
            return false;
        }
        match list_agy_models(&binary, cwd, &env, None).await {
            Ok(models) => {
                self.reset_model_backoff(kind);
                self.reset_agy_timeouts();
                let Ok(asked) = self.models_asked.lock() else { return false };
                if asked.get(kind) != Some(&started) || self.closed.load(Ordering::Acquire) {
                    return false;
                }
                let recovered = self.cache.lock().is_ok_and(|mut cache| {
                    let stale = cache.get(kind).is_some_and(|hit| !hit.installed || hit.error.is_some());
                    if stale {
                        cache.remove(kind);
                    }
                    stale
                });
                self.save_models(kind, models) || recovered
            }
            Err(AgyCallError::Auth(msg)) => {
                log::warn!("antigravity: sign-in required during model refresh; revoking authorization to stop popups");
                self.record_model_failure(kind);
                self.revoke_authorization(kind, Some(msg)).await;
                true
            }
            Err(AgyCallError::TimedOut(msg)) => {
                let (count, backoff) = self.record_model_failure(kind);
                log::info!("antigravity: model refresh timed out (attempt {count}); backing off for {}m", backoff.as_secs() / 60);
                self.record_agy_timeout(&msg).await
            }
            Err(AgyCallError::Other(_)) => {
                let (count, backoff) = self.record_model_failure(kind);
                log::info!("antigravity: model refresh failed (attempt {count}); keeping the previous catalog and backing off for {}m", backoff.as_secs() / 60);
                false
            }
        }
    }

    pub fn remember_commands(&self, kind: &str, commands: Vec<ExternalCommand>) {
        if let Ok(mut known) = self.commands.lock() {
            known.insert(kind.to_owned(), commands);
        }
    }

    /// Keep usage limits an agent of `kind` reported; whether they differ from those known (ignoring when read).
    pub fn note_quota(&self, kind: &str, quota: ExternalQuota) -> bool {
        let Ok(mut known) = self.quotas.lock() else { return false };
        let same = known.get(kind).is_some_and(|old| old.plan == quota.plan && old.windows == quota.windows && old.error == quota.error);
        known.insert(kind.to_owned(), quota);
        !same
    }

    /// Read the usage limits of `kind` again, unless they were read within the last minute and `force` is off: Codex
    /// answers `account/rateLimits/read`, Antigravity prints them for `agy -p /usage` (neither opens a conversation).
    /// Never invokes `agy` when Antigravity is disabled, unauthorized or authorizing; applies exponential backoff on
    /// repeated non-forced failures. Returns whether what is known changed.
    pub async fn refresh_quota(&self, kind: &str, force: bool, cwd: &Path) -> bool {
        if !matches!(kind, "codex" | "antigravity")
            || self.closed.load(Ordering::Acquire)
            || !self.is_authorized(kind)
            || self.is_authorizing(kind)
        {
            return false;
        }
        let Some(cfg) = self.effective_configs().into_iter().find(|cfg| cfg.kind == kind && cfg.enabled) else {
            return false;
        };
        if !is_authorized_config(&cfg) {
            return false;
        }
        if force {
            self.reset_quota_backoff(kind);
        } else if self.in_quota_backoff(kind) || (kind == "antigravity" && self.in_model_backoff(kind)) {
            return false;
        }
        let fresh = self.quotas.lock().ok().and_then(|known| known.get(kind).map(|quota| quota::now_ms() - quota.fetched_at < QUOTA_FRESH_MS)).unwrap_or(false);
        if fresh && !force {
            return false;
        }
        let Some(_guard) = ReadingGuard::claim(&self.quota_reading, kind) else { return false };
        if kind == "codex" {
            let read = self.read_codex_quota(&cfg, cwd).await;
            drop(_guard);
            let quota = match read {
                Ok(quota) => {
                    self.reset_quota_backoff(kind);
                    quota
                }
                Err(error) => {
                    self.record_quota_failure(kind);
                    let mut last = self.quotas.lock().ok().and_then(|known| known.get(kind).cloned()).unwrap_or_default();
                    last.fetched_at = quota::now_ms();
                    last.error = Some(error);
                    last
                }
            };
            return self.note_quota(kind, quota);
        }

        let _lock = self.agy_op_lock.lock().await;
        if self.closed.load(Ordering::Acquire) || !self.is_authorized(kind) || self.is_authorizing(kind) {
            return false;
        }
        let read = self.read_agy_quota(&cfg, cwd).await;
        drop(_guard);
        match read {
            Ok(quota) => {
                self.reset_quota_backoff(kind);
                self.reset_agy_timeouts();
                self.note_quota(kind, quota)
            }
            Err(AgyCallError::Auth(error)) => {
                log::warn!("antigravity: sign-in required while reading usage limits; revoking authorization to stop popups");
                self.record_quota_failure(kind);
                self.revoke_authorization(kind, Some(error)).await;
                true
            }
            Err(AgyCallError::TimedOut(error)) => {
                self.record_quota_failure(kind);
                if self.record_agy_timeout(&error).await {
                    return true;
                }
                let mut last = self.quotas.lock().ok().and_then(|known| known.get(kind).cloned()).unwrap_or_default();
                last.fetched_at = quota::now_ms();
                last.error = Some(error);
                self.note_quota(kind, last)
            }
            Err(AgyCallError::Other(error)) => {
                self.record_quota_failure(kind);
                let mut last = self.quotas.lock().ok().and_then(|known| known.get(kind).cloned()).unwrap_or_default();
                last.fetched_at = quota::now_ms();
                last.error = Some(error);
                self.note_quota(kind, last)
            }
        }
    }

    async fn read_codex_quota(&self, cfg: &ExternalAgentConfig, cwd: &Path) -> Result<ExternalQuota, String> {
        let env = external_env();
        let command = command_name_for(cfg);
        let binary = resolve_cli(&command, &env).ok_or_else(|| jsonrpc::explain_missing(&command, &env))?;
        let args = if cfg.args.is_empty() { default_args(&cfg.kind) } else { cfg.args.clone() };
        // A Codex already running for a chat answers as well as a new one, and sooner.
        let running = self.codex_pool.lock().await.values().find(|process| process.is_alive()).cloned();
        let started = running.is_none();
        let process = match running {
            Some(process) => process,
            None => CodexProcess::spawn(&binary, &args, cwd).await.map_err(|error| error.message)?,
        };
        let cancel = CancellationToken::new();
        let read = tokio::time::timeout(QUOTA_TIMEOUT, process.read_rate_limits(&cancel)).await;
        if started {
            process.close().await;
        }
        match read {
            Ok(Ok(value)) => quota::codex(&value).ok_or_else(|| l("Codex 没有返回额度信息。", "Codex sent no usage limits.")),
            Ok(Err(error)) => Err(error.message),
            Err(_) => Err(l("读取 Codex 额度超时。", "Reading Codex's usage limits timed out.")),
        }
    }

    async fn read_agy_quota(&self, cfg: &ExternalAgentConfig, cwd: &Path) -> Result<ExternalQuota, AgyCallError> {
        let env = external_env();
        let command = command_name_for(cfg);
        let binary = resolve_cli(&command, &env).ok_or_else(|| AgyCallError::Other(jsonrpc::explain_missing(&command, &env)))?;
        let output = crate::process::run_captured(&binary, &["-p", "/usage"], cwd, &env, 64 * 1024, Some(QUOTA_TIMEOUT), None)
            .await
            .map_err(|error| AgyCallError::Other(l(&format!("无法运行 agy 读取额度：{error}"), &format!("Could not run agy to read the usage limits: {error}"))))?;
        let text = crate::process::console_text(&output.stdout);
        let errors = crate::process::console_text(&output.stderr);
        if !output.timed_out
            && let Some(quota) = quota::agy_usage(&text)
        {
            return Ok(quota);
        }
        let combined = format!("{text}\n{errors}");
        let said = first_output_line(&output.stdout, &output.stderr, 160);
        if looks_like_auth_error(&combined) {
            return Err(AgyCallError::Auth(if said.is_empty() {
                l("Antigravity 需要重新授权登录。", "Antigravity requires sign-in.")
            } else {
                l(&format!("Antigravity 需要重新授权登录：{said}"), &format!("Antigravity requires sign-in: {said}"))
            }));
        }
        if output.timed_out {
            return Err(AgyCallError::TimedOut(l("读取 Antigravity 额度超时。", "Reading Antigravity's usage limits timed out.")));
        }
        Err(AgyCallError::Other(if said.is_empty() {
            l("agy 没有返回额度信息。", "agy printed no usage limits.")
        } else {
            l(&format!("agy 没有返回额度信息：{said}"), &format!("agy printed no usage limits: {said}"))
        }))
    }

    /// The latest steps of a Codex sub-agent of the main thread `main`.
    pub async fn codex_activity(&self, main: &str, member: &str, limit: usize) -> Option<Vec<rainy_protocol::chat::TeamActivity>> {
        self.codex_pool.lock().await.values().find_map(|process| process.agent_activity(main, member, limit))
    }

    /// Release any per-session external process and Codex team cache when a Rainy chat is closed or deleted.
    pub async fn close_session(&self, session_id: &str) {
        let removed = self.acp_pool.lock().await.remove(session_id);
        if let Some((_, process)) = removed {
            process.close().await;
        }
        let codex_procs: Vec<Arc<CodexProcess>> = self.codex_pool.lock().await.values().cloned().collect();
        for proc in codex_procs {
            proc.remove_session_team(session_id);
        }
    }

    /// Shut down the reaper and terminate every running external agent subprocess cleanly.
    pub async fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.stop_reaper.cancel();
        if let Ok(tokens) = self.auth_tokens.lock() {
            for (token, _) in tokens.values() {
                token.cancel();
            }
        }
        let codex_list: Vec<Arc<CodexProcess>> = self.codex_pool.lock().await.drain().map(|(_, p)| p).collect();
        let acp_list: Vec<Arc<AcpProcess>> = self.acp_pool.lock().await.drain().map(|(_, (_, p))| p).collect();
        futures::future::join_all(codex_list.iter().map(|p| p.close())).await;
        futures::future::join_all(acp_list.iter().map(|p| p.close())).await;
    }

    async fn drain_pools(
        &self,
        codex_evict: impl Fn(&ProcessKey, &CodexProcess) -> bool,
        acp_evict: impl Fn(&ProcessKey, &AcpProcess) -> bool,
    ) {
        let mut stale_codex = Vec::new();
        {
            let mut pool = self.codex_pool.lock().await;
            pool.retain(|k, proc| {
                if codex_evict(k, proc) {
                    stale_codex.push(proc.clone());
                    false
                } else {
                    true
                }
            });
        }
        let mut stale_acp = Vec::new();
        {
            let mut pool = self.acp_pool.lock().await;
            pool.retain(|_, (k, proc)| {
                if acp_evict(k, proc) {
                    stale_acp.push(proc.clone());
                    false
                } else {
                    true
                }
            });
        }
        for proc in stale_codex {
            proc.close().await;
        }
        for proc in stale_acp {
            proc.close().await;
        }
    }

    async fn reap_idle(&self) {
        self.drain_pools(
            |_, proc| !proc.is_alive() || proc.idle_for() >= IDLE_REAP_AFTER,
            |_, proc| !proc.is_alive() || proc.idle_for() >= IDLE_REAP_AFTER,
        )
        .await;
    }

    async fn evict_kind(&self, kind: &str) {
        self.drain_pools(|k, _| k.kind == kind, |k, _| k.kind == kind).await;
    }

    async fn get_or_spawn_codex(&self, key: ProcessKey, args: &[String]) -> HostResult<Arc<CodexProcess>> {
        if self.closed.load(Ordering::Acquire) {
            return Err(HostError::other(l("外部 Agent 服务已关闭。", "External agent manager is closed.")));
        }
        if let Some(existing) = self.codex_pool.lock().await.get(&key).filter(|proc| proc.is_alive()).cloned() {
            return Ok(existing);
        }
        // Spawn and complete the handshake outside the pool lock so other workspaces never stall.
        let spawned = CodexProcess::spawn(&key.binary, args, &key.cwd).await?;
        let (selected, to_close) = {
            let mut pool = self.codex_pool.lock().await;
            if self.closed.load(Ordering::Acquire) {
                (None, Some(spawned))
            } else if let Some(existing) = pool.get(&key).filter(|proc| proc.is_alive()).cloned() {
                (Some(existing), Some(spawned))
            } else {
                let replaced = pool.insert(key, spawned.clone());
                (Some(spawned), replaced)
            }
        };
        if let Some(stale) = to_close {
            stale.close().await;
        }
        selected.ok_or_else(|| HostError::other(l("外部 Agent 服务已关闭。", "External agent manager is closed.")))
    }

    async fn get_or_spawn_acp(&self, session_id: &str, key: ProcessKey, args: &[String]) -> HostResult<Arc<AcpProcess>> {
        if self.closed.load(Ordering::Acquire) {
            return Err(HostError::other(l("外部 Agent 服务已关闭。", "External agent manager is closed.")));
        }
        let old = {
            let mut pool = self.acp_pool.lock().await;
            match pool.get(session_id) {
                Some((existing_key, existing_proc)) if *existing_key == key && existing_proc.is_alive() => {
                    return Ok(existing_proc.clone());
                }
                _ => pool.remove(session_id).map(|(_, p)| p),
            }
        };
        if let Some(old) = old {
            old.close().await;
        }
        let spawned = AcpProcess::spawn(&key.kind, &key.binary, args, &key.cwd).await?;
        let (selected, to_close) = {
            let mut pool = self.acp_pool.lock().await;
            if self.closed.load(Ordering::Acquire) {
                (None, Some(spawned))
            } else if let Some((existing_key, existing_proc)) = pool.get(session_id)
                && *existing_key == key
                && existing_proc.is_alive()
            {
                (Some(existing_proc.clone()), Some(spawned))
            } else {
                let replaced = pool.insert(session_id.to_owned(), (key, spawned.clone())).map(|(_, p)| p);
                (Some(spawned), replaced)
            }
        };
        if let Some(stale) = to_close {
            stale.close().await;
        }
        selected.ok_or_else(|| HostError::other(l("外部 Agent 服务已关闭。", "External agent manager is closed.")))
    }

    fn effective_configs(&self) -> Vec<ExternalAgentConfig> {
        let stored = self.settings.get().external_agents;
        let find = |kind: &str| stored.iter().find(|c| c.kind == kind).cloned();
        let mut out = vec![
            find("codex").unwrap_or_else(|| default_config("codex")),
            find("antigravity").unwrap_or_else(|| default_config("antigravity")),
        ];
        for cfg in stored {
            if cfg.kind != "codex" && cfg.kind != "antigravity" {
                out.push(cfg);
            }
        }
        out
    }

    fn resolve_launch(&self, backend: &ExternalBackendRef) -> HostResult<(PathBuf, Vec<String>)> {
        let kind = backend.kind.trim().to_ascii_lowercase();
        let configured = self.settings.get().external_agents.into_iter().find(|c| c.kind == kind);
        let cmd = backend
            .binary
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| configured.as_ref().and_then(|c| c.binary.as_deref()).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned))
            .unwrap_or_else(|| default_command(&kind).to_owned());
        if cmd.is_empty() {
            return Err(HostError::invalid(l(
                "请先在 设置 → 外部 Agent 中配置该 ACP Agent 的可执行命令。",
                "Configure the executable command for this ACP agent in Settings → External Agents first.",
            )));
        }
        let env = external_env();
        let binary = resolve_cli(&cmd, &env).ok_or_else(|| {
            let hint = install_hint(&kind, self.windows).map(|h| format!(" ({h})")).unwrap_or_default();
            HostError::new(
                "external-missing",
                l(
                    &format!("未找到外部 Agent 命令 `{cmd}`。请先在当前执行环境中安装它{hint}。"),
                    &format!("External agent command `{cmd}` was not found. Install it in this execution environment{hint}."),
                ),
            )
        })?;
        let args = if !backend.args.is_empty() {
            backend.args.clone()
        } else if let Some(cfg) = configured.filter(|c| !c.args.is_empty()) {
            cfg.args
        } else {
            default_args(&kind)
        };
        Ok((binary, args))
    }
}

async fn probe_one(
    cfg: &ExternalAgentConfig,
    env: &std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString>,
    cwd: &Path,
) -> (CachedProbe, bool) {
    let cmd = command_name_for(cfg);
    if cmd.is_empty() {
        return (CachedProbe { installed: false, ..CachedProbe::default() }, false);
    }
    let Some(binary) = resolve_cli(&cmd, env) else {
        return (CachedProbe { installed: false, error: Some(jsonrpc::explain_missing(&cmd, env)), ..CachedProbe::default() }, false);
    };
    let binary_path = Some(binary.to_string_lossy().into_owned());
    let version = probe_version(&binary, cwd, env).await;
    // Never spawn interactive/network Antigravity commands (`agy models` or `agy acp`) before explicit user authorization.
    if requires_authorization(&cfg.kind) && !is_authorized_config(cfg) {
        return (CachedProbe { installed: true, binary_path, version, models: Vec::new(), error: None }, false);
    }
    let cancel = CancellationToken::new();
    let probe_args = if !cfg.args.is_empty() { cfg.args.clone() } else { default_args(&cfg.kind) };

    // `spawn` enforces its own 15s handshake timeout and always calls `rpc.close().await` on failure,
    // so we never drop an in-flight `spawn` future without cleaning up its child process group.
    let (models, error, auth_failed) = if cfg.kind == "codex" {
        match list_codex_models(&binary, &probe_args, cwd).await {
            Ok(models) => (models, None, false),
            Err(error) => (Vec::new(), Some(error), false),
        }
    } else if cfg.kind == "antigravity" {
        // Antigravity lists its models without the empty conversation a probe over ACP leaves in its history.
        // Do not fall back to `agy acp` on auth failures or timeouts (which would spawn a second login window).
        match list_agy_models(&binary, cwd, env, None).await {
            Ok(models) => (models, None, false),
            Err(AgyCallError::Auth(msg)) => (Vec::new(), Some(msg), true),
            Err(AgyCallError::TimedOut(msg)) => (Vec::new(), Some(msg), false),
            Err(AgyCallError::Other(_)) => match AcpProcess::spawn(&cfg.kind, &binary, &probe_args, cwd).await {
                Ok(proc) => {
                    let outcome = tokio::time::timeout(PROBE_MODELS_TIMEOUT, proc.probe_session(cwd, &cancel)).await;
                    proc.close().await;
                    match outcome {
                        Ok(Ok(meta)) => (meta.models, None, false),
                        Ok(Err(err)) => {
                            let is_auth = looks_like_auth_error(&err.message);
                            (Vec::new(), Some(err.message), is_auth)
                        }
                        Err(_) => (
                            Vec::new(),
                            Some(l("外部 ACP Agent 探测超时，请确认已完成登录。", "External ACP probe timed out; verify CLI login.")),
                            false,
                        ),
                    }
                }
                Err(err) => {
                    let is_auth = looks_like_auth_error(&err.message);
                    (Vec::new(), Some(err.message), is_auth)
                }
            },
        }
    } else {
        match AcpProcess::spawn(&cfg.kind, &binary, &probe_args, cwd).await {
            Ok(proc) => {
                let outcome = tokio::time::timeout(PROBE_MODELS_TIMEOUT, proc.probe_session(cwd, &cancel)).await;
                proc.close().await;
                match outcome {
                    Ok(Ok(meta)) => (meta.models, None, false),
                    Ok(Err(err)) => (Vec::new(), Some(err.message), false),
                    Err(_) => (
                        Vec::new(),
                        Some(l("外部 ACP Agent 探测超时，请确认已完成登录。", "External ACP probe timed out; verify CLI login.")),
                        false,
                    ),
                }
            }
            Err(err) => (Vec::new(), Some(err.message), false),
        }
    };

    (CachedProbe { installed: true, binary_path, version, models, error }, auth_failed)
}

/// A fresh app-server sees CLI upgrades and account changes without interrupting active chats.
async fn list_codex_models(binary: &Path, args: &[String], cwd: &Path) -> Result<Vec<ExternalModelInfo>, String> {
    let process = CodexProcess::spawn(binary, args, cwd).await.map_err(|error| error.message)?;
    let listed = tokio::time::timeout(PROBE_MODELS_TIMEOUT, process.list_models(&CancellationToken::new())).await;
    process.close().await;
    match listed {
        Ok(Ok(models)) if !models.is_empty() => Ok(models),
        Ok(Ok(_)) => Err(l("Codex 没有列出模型。", "Codex listed no models.")),
        Ok(Err(error)) => Err(error.message),
        Err(_) => Err(l("Codex 获取模型列表超时。", "Codex's model list timed out.")),
    }
}

fn first_output_line(stdout: &[u8], stderr: &[u8], max_chars: usize) -> String {
    let out = crate::process::console_text(stdout);
    let err = crate::process::console_text(stderr);
    out.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .or_else(|| err.lines().map(str::trim).rfind(|line| !line.is_empty()))
        .unwrap_or_default()
        .chars()
        .take(max_chars)
        .collect()
}

/// The models `agy models` lists (it opens no conversation), or why it failed.
async fn list_agy_models(
    binary: &Path,
    cwd: &Path,
    env: &std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString>,
    cancel: Option<&CancellationToken>,
) -> Result<Vec<ExternalModelInfo>, AgyCallError> {
    let output = crate::process::run_captured(binary, &["models"], cwd, env, 256 * 1024, Some(AGY_MODELS_TIMEOUT), cancel)
        .await
        .map_err(|error| AgyCallError::Other(l(&format!("无法运行 agy 列出模型：{error}"), &format!("Could not run agy to list the models: {error}"))))?;
    let text = crate::process::console_text(&output.stdout);
    let models = acp::parse_agy_models(&text);
    if output.success && !output.timed_out && !output.cancelled && output.stdout.len() < 256 * 1024 && !models.is_empty() {
        return Ok(models);
    }
    let errors = crate::process::console_text(&output.stderr);
    let combined = format!("{text}\n{errors}");
    let said = first_output_line(&output.stdout, &output.stderr, 160);
    if looks_like_auth_error(&combined) {
        return Err(AgyCallError::Auth(if said.is_empty() {
            l("Antigravity 需要重新授权登录。", "Antigravity requires sign-in.")
        } else {
            l(&format!("Antigravity 需要重新授权登录：{said}"), &format!("Antigravity requires sign-in: {said}"))
        }));
    }
    if output.timed_out {
        return Err(AgyCallError::TimedOut(l("agy 获取模型列表超时。", "agy timed out listing models.")));
    }
    if output.cancelled {
        return Err(AgyCallError::Other(l("已停止。", "Stopped.")));
    }
    Err(AgyCallError::Other(l(&format!("agy 没有列出模型：{said}"), &format!("agy listed no models: {said}"))))
}

async fn probe_version(
    binary: &Path,
    cwd: &Path,
    env: &std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString>,
) -> Option<String> {
    probe_version_cancellable(binary, cwd, env, None).await
}

async fn probe_version_cancellable(
    binary: &Path,
    cwd: &Path,
    env: &std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString>,
    cancel: Option<&CancellationToken>,
) -> Option<String> {
    let out = crate::process::run_captured(binary, &["--version"], cwd, env, 4096, Some(VERSION_TIMEOUT), cancel).await.ok()?;
    if out.timed_out || out.cancelled {
        return None;
    }
    let text = if !out.stdout.is_empty() {
        crate::process::console_text(&out.stdout)
    } else {
        crate::process::console_text(&out.stderr)
    };
    text.lines().map(str::trim).find(|line| !line.is_empty()).map(|line| line.chars().take(80).collect())
}

fn default_config(kind: &str) -> ExternalAgentConfig {
    ExternalAgentConfig {
        kind: kind.to_owned(),
        enabled: true,
        binary: None,
        args: default_args(kind),
        label: None,
        default_model: None,
        default_thinking: None,
        authorized: None,
    }
}

fn default_command(kind: &str) -> &'static str {
    match kind {
        "codex" => "codex",
        "antigravity" => "agy",
        _ => "",
    }
}

fn default_args(kind: &str) -> Vec<String> {
    match kind {
        "antigravity" => vec!["acp".to_owned()],
        _ => Vec::new(),
    }
}

fn command_name_for(cfg: &ExternalAgentConfig) -> String {
    cfg.binary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| default_command(&cfg.kind).to_owned())
}

fn display_label(cfg: &ExternalAgentConfig) -> String {
    if let Some(label) = cfg.label.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return label.to_owned();
    }
    match cfg.kind.as_str() {
        "codex" => "Codex".into(),
        "antigravity" => "Antigravity".into(),
        other => other.to_owned(),
    }
}

fn install_hint(kind: &str, windows: bool) -> Option<String> {
    match kind {
        "codex" => Some("npm i -g @openai/codex".into()),
        "antigravity" if windows => Some("irm https://antigravity.google/cli/install.ps1 | iex".into()),
        "antigravity" => Some("curl -fsSL https://antigravity.google/cli/install.sh | bash".into()),
        _ => None,
    }
}

fn login_hint(kind: &str, windows: bool) -> Option<String> {
    match kind {
        "codex" => Some("codex login".into()),
        "antigravity" if windows => Some("agy acp --login".into()),
        "antigravity" => Some("agy acp --login".into()),
        _ => None,
    }
}

pub fn is_valid_kind(kind: &str) -> bool {
    let mut chars = kind.chars();
    (1..=32).contains(&kind.len())
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn check_binary_str(bin: &str) -> HostResult<()> {
    if bin.chars().count() > 512 || bin.chars().any(|c| c == '\0' || c == '\n' || c == '\r') {
        return Err(HostError::invalid(l("外部 Agent 命令路径无效。", "External agent binary path is invalid.")));
    }
    Ok(())
}

fn check_args_slice(args: &[String]) -> HostResult<()> {
    if args.len() > 32 || args.iter().any(|a| a.chars().count() > 512 || a.contains('\0')) {
        return Err(HostError::invalid(l("外部 Agent 启动参数无效。", "External agent arguments are invalid.")));
    }
    Ok(())
}

/// Validate a persisted [`ExternalAgentConfig`].
pub fn check_external_agent(config: &ExternalAgentConfig) -> HostResult<()> {
    if !is_valid_kind(&config.kind) {
        return Err(HostError::invalid(l(
            "外部 Agent 标识只能包含 1–32 个小写字母、数字或连字符。",
            "External agent kind must be 1–32 lowercase letters, digits or hyphens.",
        )));
    }
    if let Some(bin) = &config.binary {
        check_binary_str(bin)?;
    }
    check_args_slice(&config.args)?;
    if config.kind != "codex" && config.kind != "antigravity" && config.binary.as_deref().map(str::trim).unwrap_or("").is_empty() {
        return Err(HostError::invalid(l("自定义 ACP Agent 必须指定可执行命令。", "A custom ACP agent must specify a binary command.")));
    }
    Ok(())
}

/// Validate an [`ExternalBackendRef`] passed to `sessions.create`.
pub fn check_backend_ref(backend: &ExternalBackendRef) -> HostResult<ExternalBackendRef> {
    let kind = backend.kind.trim().to_ascii_lowercase();
    if !is_valid_kind(&kind) {
        return Err(HostError::invalid(l("外部 Agent 类型无效。", "Invalid external backend kind.")));
    }
    if let Some(bin) = &backend.binary {
        check_binary_str(bin)?;
    }
    check_args_slice(&backend.args)?;
    Ok(ExternalBackendRef {
        kind,
        binary: backend.binary.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned),
        args: backend.args.clone(),
        label: backend.label.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned),
    })
}

/// Canonical provider string stored in [`ModelSelection`] for an external backend (`"external:<kind>"`).
pub fn external_provider_id(kind: &str) -> String {
    format!("external:{kind}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_only_the_requested_models_advertised_off_spelling() {
        let (events, mut replies) = mpsc::unbounded_channel();
        let models = [
            ExternalModelInfo {
                id: "a".into(), is_default: Some(true), default_effort: Some("high".into()),
                reasoning_efforts: vec!["none".into(), "low".into(), "high".into()], ..Default::default()
            },
            ExternalModelInfo {
                id: "b".into(), reasoning_efforts: vec!["off".into(), "max".into()], ..Default::default()
            },
            ExternalModelInfo {
                id: "c".into(), reasoning_efforts: vec!["low".into(), "high".into()], ..Default::default()
            },
        ];
        assert_eq!(models[0].preferred_effort(Some("low")), Some("low"));
        assert_eq!(models[0].preferred_effort(Some("max")), Some("high"));
        assert_eq!(wire_effort(Some("off"), advertised_model(&models, None), &events).as_deref(), Some("none"));
        assert_eq!(wire_effort(Some("none"), advertised_model(&models, Some("b")), &events).as_deref(), Some("off"));
        assert!(replies.try_recv().is_err());
        for id in ["c", "missing"] {
            assert!(wire_effort(Some("off"), advertised_model(&models, Some(id)), &events).is_none());
            assert!(matches!(replies.try_recv(), Ok(ExternalEvent::Notice { .. })));
        }
    }

    #[tokio::test]
    async fn probe_rejects_invalid_kind_binary_and_args() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Arc::new(Settings::load(dir.path(), None).unwrap());
        let mgr = ExternalManager::new(settings, cfg!(windows));
        assert!(mgr.probe(Some("INVALID KIND!"), None, None, dir.path()).await.is_err());
        assert!(mgr.probe(Some("codex"), Some("bad\nbin"), None, dir.path()).await.is_err());
        let bad_args = vec!["arg\0bad".to_owned()];
        assert!(mgr.probe(Some("codex"), None, Some(&bad_args), dir.path()).await.is_err());
        assert!(mgr.probe(Some("custom-acp"), None, None, dir.path()).await.is_err());
        mgr.close().await;
    }

    /// The model menu lists an agent's models after a restart, from what its last probe or chat listed.
    #[tokio::test]
    async fn listed_models_outlive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Arc::new(Settings::load(dir.path(), None).unwrap());
        let models = vec![ExternalModelInfo {
            id: "gemini-4-neon".into(),
            display_name: Some("Gemini 4 Neon".into()),
            reasoning_efforts: vec!["low".into(), "high".into()],
            default_effort: Some("high".into()),
            is_default: Some(true),
        }];
        let mgr = ExternalManager::new(settings.clone(), cfg!(windows));
        let agy = |mgr: &ExternalManager| mgr.status().agents.into_iter().find(|agent| agent.kind == "antigravity").unwrap();
        assert!(agy(&mgr).models.is_empty());
        assert!(mgr.remember_models("antigravity", models.clone()), "news");
        assert!(!mgr.remember_models("antigravity", models.clone()), "nothing new");
        assert!(!mgr.remember_models("antigravity", Vec::new()), "an empty list forgets nothing");
        assert_eq!(agy(&mgr).models, models);
        mgr.close().await;
        let again = ExternalManager::new(settings, cfg!(windows));
        assert_eq!(agy(&again).models, models);
        again.close().await;
    }

    /// An `agy` that notes each run (with its arguments) in `calls.txt` and prints `listed`.
    async fn fake_agy(dir: &Path, listed: &str, authorized: Option<bool>) -> (Arc<ExternalManager>, PathBuf) {
        let calls = dir.join("calls.txt");
        let output = dir.join("listed.txt");
        std::fs::write(&output, listed).unwrap();
        let script = if cfg!(windows) {
            let script = dir.join("agy.cmd");
            std::fs::write(&script, format!("@echo off\r\necho run %*>>\"{}\"\r\ntype \"{}\"\r\n", calls.display(), output.display())).unwrap();
            script
        } else {
            let script = dir.join("agy");
            std::fs::write(&script, format!("#!/bin/sh\necho \"run $*\" >> '{}'\ncat '{}'\n", calls.display(), output.display())).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            script
        };
        let settings = Arc::new(Settings::load(dir, None).unwrap());
        let mgr = ExternalManager::new(settings, cfg!(windows));
        let config = ExternalAgentConfig {
            binary: Some(script.to_string_lossy().into_owned()),
            authorized,
            ..default_config("antigravity")
        };
        mgr.configure(config, false).await.unwrap();
        (mgr, calls)
    }

    /// Cross-platform scriptable fake `agy` that logs every invocation (`--version`, `acp --login`, `models`, `-p /usage`)
    /// and reads behavior flags (`login_ok`, `login_delay_ms`, `models_out`, `usage_out`) from files in `dir`.
    async fn fake_agy_scripted(dir: &Path, authorized: Option<bool>) -> (Arc<ExternalManager>, PathBuf) {
        let calls = dir.join("calls.txt");
        let py_path = dir.join("fake_agy.py");
        let py_src = format!(
            r#"import os, sys, time
root = {root:?}
args = sys.argv[1:]
with open(os.path.join(root, "calls.txt"), "a", encoding="utf-8") as f:
    f.write(" ".join(args) + "\n")
if "--version" in args:
    print("agy 1.5.18-test")
    sys.exit(0)
if "--login" in args:
    delay_file = os.path.join(root, "login_delay_ms.txt")
    if os.path.exists(delay_file):
        ms = int(open(delay_file, encoding="utf-8").read().strip() or "0")
        if ms > 0:
            time.sleep(ms / 1000.0)
    ok_file = os.path.join(root, "login_ok.txt")
    ok = os.path.exists(ok_file) and open(ok_file, encoding="utf-8").read().strip() == "1"
    if not ok:
        sys.stderr.write("login cancelled by user\n")
        sys.exit(1)
    print("Signed in")
    sys.exit(0)
if args[:1] == ["models"]:
    p = os.path.join(root, "models_out.txt")
    text = open(p, encoding="utf-8").read() if os.path.exists(p) else ""
    sys.stdout.write(text)
    sys.exit(0 if "\t" in text else 1)
if args[:2] == ["-p", "/usage"]:
    p = os.path.join(root, "usage_out.txt")
    text = open(p, encoding="utf-8").read() if os.path.exists(p) else ""
    sys.stdout.write(text)
    sys.exit(0 if "%" in text else 1)
sys.stderr.write("unexpected invocation: " + " ".join(args) + "\n")
sys.exit(2)
"#,
            root = dir.to_string_lossy().into_owned(),
        );
        std::fs::write(&py_path, py_src).unwrap();
        let python = ["python3", "python"]
            .into_iter()
            .find(|cand| std::process::Command::new(cand).arg("--version").output().is_ok_and(|o| o.status.success()))
            .expect("python3 or python on PATH");
        let wrapper = if cfg!(windows) {
            let script = dir.join("fake_agy.cmd");
            std::fs::write(&script, format!("@echo off\r\n\"{python}\" -u \"{}\" %*\r\n", py_path.display())).unwrap();
            script
        } else {
            let script = dir.join("fake_agy");
            std::fs::write(&script, format!("#!/bin/sh\nexec \"{python}\" -u \"{}\" \"$@\"\n", py_path.display())).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            script
        };
        let settings = Arc::new(Settings::load(dir, None).unwrap());
        let mgr = ExternalManager::new(settings, cfg!(windows));
        let config = ExternalAgentConfig {
            binary: Some(wrapper.to_string_lossy().into_owned()),
            authorized,
            ..default_config("antigravity")
        };
        mgr.configure(config, false).await.unwrap();
        (mgr, calls)
    }

    fn runs(calls: &Path) -> usize {
        std::fs::read_to_string(calls).map(|text| text.lines().count()).unwrap_or(0)
    }

    fn call_lines(calls: &Path) -> Vec<String> {
        std::fs::read_to_string(calls)
            .map(|text| text.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned).collect())
            .unwrap_or_default()
    }

    /// A persisted catalog is usable immediately but has no freshness claim after restart.
    #[tokio::test]
    async fn refreshes_saved_catalog_and_keeps_it_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let (mgr, calls) = fake_agy(dir.path(), "old\tOld model\n", Some(true)).await;
        assert!(mgr.refresh_models("antigravity", false, dir.path()).await);
        mgr.close().await;
        let models = |m: &ExternalManager| m.status().agents.into_iter().find(|a| a.kind == "antigravity").unwrap().models;
        let restart = || ExternalManager::new(Arc::new(Settings::load(dir.path(), None).unwrap()), cfg!(windows));
        let mgr = restart();
        assert_eq!(models(&mgr)[0].id, "old");
        let list = dir.path().join("listed.txt");
        std::fs::write(&list, "new-low\tNew (Low)\nnew-high\tNew (High)\n").unwrap();
        let (a, b) = tokio::join!(mgr.refresh_models("antigravity", false, dir.path()), mgr.refresh_models("antigravity", true, dir.path()));
        assert_ne!(a, b);
        assert_eq!(runs(&calls), 2);
        let updated = models(&mgr);
        assert_eq!(updated.len(), 1);
        assert_eq!(updated[0].id, "new");
        assert_eq!(updated[0].reasoning_efforts, ["low", "high"]);
        std::fs::write(&list, "offline\n").unwrap();
        assert!(!mgr.refresh_models("antigravity", true, dir.path()).await);
        assert_eq!(models(&mgr), updated);
        assert_eq!(models(&restart()), updated);
        std::fs::write(&list, "later\tLater\n").unwrap();
        assert!(!mgr.refresh_models("antigravity", false, dir.path()).await);
        assert!(mgr.refresh_models("antigravity", true, dir.path()).await);
        assert_eq!(models(&mgr)[0].id, "later");
        mgr.close().await;
    }

    #[tokio::test]
    async fn throttles_antigravity_listing_after_success_and_failure() {
        let dir = tempfile::tempdir().unwrap();
        let (mgr, calls) = fake_agy(dir.path(), "gemini-4-neon-high\tGemini 4 Neon (High)\ngemini-4-neon-low\tGemini 4 Neon (Low)\n", Some(true)).await;
        assert!(!mgr.refresh_models("custom-acp", false, dir.path()).await, "only Codex and Antigravity");
        assert!(mgr.refresh_models("antigravity", false, dir.path()).await);
        let agy = mgr.status().agents.into_iter().find(|agent| agent.kind == "antigravity").unwrap();
        assert_eq!(agy.models.len(), 1);
        assert_eq!(agy.models[0].id, "gemini-4-neon");
        assert_eq!(agy.models[0].reasoning_efforts, ["low", "high"]);
        assert!(!mgr.refresh_models("antigravity", false, dir.path()).await, "fresh");
        assert_eq!(runs(&calls), 1);
        mgr.close().await;

        let dir = tempfile::tempdir().unwrap();
        let (mgr, calls) = fake_agy(dir.path(), "Error: temporary service error\n", Some(true)).await;
        assert!(!mgr.refresh_models("antigravity", false, dir.path()).await);
        assert!(!mgr.refresh_models("antigravity", false, dir.path()).await);
        assert_eq!(runs(&calls), 1, "not asked again within a minute");
        assert!(mgr.is_authorized("antigravity"), "non-auth error keeps authorization");
        assert!(mgr.status().agents.into_iter().find(|agent| agent.kind == "antigravity").unwrap().models.is_empty());
        mgr.close().await;

        // Auth failure revokes authorization immediately so background refreshes stop completely.
        let dir = tempfile::tempdir().unwrap();
        let (mgr, calls) = fake_agy(dir.path(), "Error: not signed in\n", Some(true)).await;
        assert!(mgr.refresh_models("antigravity", false, dir.path()).await, "revocation changes status");
        assert!(!mgr.is_authorized("antigravity"));
        assert!(!mgr.should_background_refresh("antigravity"));
        assert!(!mgr.refresh_models("antigravity", true, dir.path()).await, "forced refresh does not bypass auth");
        assert_eq!(runs(&calls), 1, "never spawns agy again once auth is revoked");
        mgr.close().await;
    }

    #[tokio::test]
    async fn model_refresh_applies_exponential_backoff_and_skips_disabled_agents() {
        assert_eq!(model_backoff_duration(1), Duration::from_secs(15 * 60));
        assert_eq!(model_backoff_duration(2), Duration::from_secs(30 * 60));
        assert_eq!(model_backoff_duration(3), Duration::from_secs(60 * 60));
        assert_eq!(model_backoff_duration(4), Duration::from_secs(4 * 60 * 60));
        assert_eq!(model_backoff_duration(9), Duration::from_secs(4 * 60 * 60));

        let dir = tempfile::tempdir().unwrap();
        let (mgr, calls) = fake_agy(dir.path(), "Error: offline\n", Some(true)).await;
        assert!(mgr.should_background_refresh("antigravity"));
        assert!(!mgr.refresh_models("antigravity", false, dir.path()).await);
        assert_eq!(runs(&calls), 1);
        // Backoff suppresses background refreshes even if the short cooldown were cleared.
        mgr.models_asked.lock().unwrap().clear();
        assert!(!mgr.should_background_refresh("antigravity"));
        assert!(!mgr.refresh_models("antigravity", false, dir.path()).await);
        assert_eq!(runs(&calls), 1);

        // Forced refresh clears backoff and retries; succeeding resets backoff completely.
        std::fs::write(dir.path().join("listed.txt"), "m1\tModel One\n").unwrap();
        assert!(mgr.refresh_models("antigravity", true, dir.path()).await);
        assert_eq!(runs(&calls), 2);
        assert!(!mgr.in_model_backoff("antigravity"));

        // Disabled external agent is skipped cleanly without running its CLI.
        let mut disabled = mgr.effective_configs().into_iter().find(|c| c.kind == "antigravity").unwrap();
        disabled.enabled = false;
        mgr.configure(disabled, false).await.unwrap();
        assert!(!mgr.should_background_refresh("antigravity"));
        assert!(!mgr.refresh_models("antigravity", true, dir.path()).await);
        assert_eq!(runs(&calls), 2);
        mgr.close().await;
    }

    #[tokio::test]
    async fn unauthorized_antigravity_never_spawns_interactive_or_network_cli_commands() {
        let dir = tempfile::tempdir().unwrap();
        let (mgr, calls) = fake_agy_scripted(dir.path(), None).await;
        let status = mgr.status();
        let agy = status.agents.iter().find(|a| a.kind == "antigravity").unwrap();
        assert!(agy.installed);
        assert!(agy.auth_required);
        assert!(!agy.authorized);
        assert!(agy.needs_authorization());
        assert_eq!(runs(&calls), 0, "status must never spawn agy");

        // Background model_watch, refresh_models (forced & non-forced), and refresh_quota (forced & non-forced) must be no-ops.
        assert!(!mgr.should_background_refresh("antigravity"));
        assert!(!mgr.refresh_models("antigravity", false, dir.path()).await);
        assert!(!mgr.refresh_models("antigravity", true, dir.path()).await);
        assert!(!mgr.refresh_quota("antigravity", false, dir.path()).await);
        assert!(!mgr.refresh_quota("antigravity", true, dir.path()).await);
        assert_eq!(runs(&calls), 0, "must not spawn agy before explicit authorization");

        // Active probe on unauthorized Antigravity may only check `--version`, never `models` or `acp`.
        let probed = mgr.probe(Some("antigravity"), None, None, dir.path()).await.unwrap();
        let agy_probed = probed.agents.iter().find(|a| a.kind == "antigravity").unwrap();
        assert_eq!(agy_probed.version.as_deref(), Some("agy 1.5.18-test"));
        assert!(agy_probed.needs_authorization());
        assert_eq!(call_lines(&calls), vec!["--version"]);

        // Starting a chat turn while unauthorized fails cleanly without spawning `agy acp`.
        let err = mgr
            .start_turn(
                "sess-unauth",
                TurnRequest {
                    backend: ExternalBackendRef { kind: "antigravity".into(), binary: None, args: Vec::new(), label: None },
                    cwd: dir.path().to_path_buf(),
                    thread_id: None,
                    prompt: "hello".into(),
                    image_paths: Vec::new(),
                    model: None,
                    thinking: None,
                    permission: "ask".into(),
                },
                CancellationToken::new(),
            )
            .await
            .err()
            .expect("must reject unauthorized turn");
        assert_eq!(err.code, "external-unauthorized");
        assert_eq!(call_lines(&calls), vec!["--version"], "start_turn must not spawn agy");
        mgr.close().await;
    }

    #[tokio::test]
    async fn explicit_authorize_is_single_flight_stops_on_failure_and_unlocks_on_success() {
        let dir = tempfile::tempdir().unwrap();
        let (mgr, calls) = fake_agy_scripted(dir.path(), None).await;
        std::fs::write(dir.path().join("login_ok.txt"), "0").unwrap();
        std::fs::write(dir.path().join("login_delay_ms.txt"), "600").unwrap();

        // 1. Two concurrent authorize calls: strictly single-flight (only ONE `acp --login` runs), failure does NOT retry or fall back.
        let (r1, r2) = tokio::join!(
            mgr.authorize("antigravity", dir.path(), false, |_| {}),
            async {
                let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
                while !mgr.is_authorizing("antigravity") && tokio::time::Instant::now() < deadline {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                mgr.authorize("antigravity", dir.path(), false, |_| {}).await
            }
        );
        let e1 = r1.unwrap_err();
        let e2 = r2.unwrap_err();
        assert!(
            (e1.code == "external-auth-failed" && e2.code == "external-authorizing")
                || (e2.code == "external-auth-failed" && e1.code == "external-authorizing"),
            "unexpected errors: e1={e1:?} e2={e2:?}"
        );
        assert_eq!(call_lines(&calls), vec!["acp --login"], "failed login must spawn once and never fall back");
        assert!(!mgr.is_authorized("antigravity"));
        assert!(!mgr.should_background_refresh("antigravity"));

        // 2. Successful explicit authorize runs `acp --login`, `--version`, `models`, persists `authorized: true`, and unlocks quota/models.
        std::fs::write(dir.path().join("login_ok.txt"), "1").unwrap();
        std::fs::write(dir.path().join("login_delay_ms.txt"), "0").unwrap();
        std::fs::write(dir.path().join("models_out.txt"), "gemini-4-neon-high\tGemini 4 Neon (High)\ngemini-4-neon-low\tGemini 4 Neon (Low)\n").unwrap();
        std::fs::write(dir.path().join("usage_out.txt"), "Gemini Models\tFive Hour Limit Remaining\t95%\t2026-11-24T13:14:38Z\n").unwrap();

        let authorized_status = mgr.authorize("antigravity", dir.path(), false, |_| {}).await.unwrap();
        let agy = authorized_status.agents.iter().find(|a| a.kind == "antigravity").unwrap();
        assert!(agy.authorized && !agy.needs_authorization());
        assert_eq!(agy.models.len(), 1);
        assert_eq!(agy.models[0].id, "gemini-4-neon");
        assert!(mgr.should_background_refresh("antigravity"));

        // Quota discovery is now unlocked.
        assert!(mgr.refresh_quota("antigravity", true, dir.path()).await);
        let agy = mgr.status().agents.into_iter().find(|a| a.kind == "antigravity").unwrap();
        assert_eq!(agy.quota.as_ref().unwrap().windows[0].remaining, 95);

        // Authorization persists across a Host restart.
        mgr.close().await;
        let restarted = ExternalManager::new(Arc::new(Settings::load(dir.path(), None).unwrap()), cfg!(windows));
        assert!(restarted.is_authorized("antigravity"));
        assert!(restarted.should_background_refresh("antigravity"));

        // 3. Quota returning an auth error revokes authorization immediately so nothing loops.
        std::fs::write(dir.path().join("usage_out.txt"), "Error: Please sign in via agy acp --login\n").unwrap();
        assert!(restarted.refresh_quota("antigravity", true, dir.path()).await);
        assert!(!restarted.is_authorized("antigravity"));
        assert!(!restarted.should_background_refresh("antigravity"));
        let before = runs(&calls);
        assert!(!restarted.refresh_quota("antigravity", true, dir.path()).await);
        assert!(!restarted.refresh_models("antigravity", true, dir.path()).await);
        assert_eq!(runs(&calls), before, "revoked auth stops all further agy invocations");
        restarted.close().await;
    }

    #[tokio::test]
    async fn revoke_cancels_in_flight_authorize_and_disables_background_calls() {
        let dir = tempfile::tempdir().unwrap();
        let (mgr, calls) = fake_agy_scripted(dir.path(), None).await;
        std::fs::write(dir.path().join("login_ok.txt"), "1").unwrap();
        std::fs::write(dir.path().join("login_delay_ms.txt"), "5000").unwrap();

        let (auth_res, revoke_res) = tokio::join!(
            mgr.authorize("antigravity", dir.path(), false, |_| {}),
            async {
                let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
                while call_lines(&calls).is_empty() && tokio::time::Instant::now() < deadline {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                mgr.authorize("antigravity", dir.path(), true, |_| {}).await
            }
        );
        assert_eq!(auth_res.unwrap_err().code, "aborted");
        let revoked_status = revoke_res.expect("revoke succeeded");
        let agy = revoked_status.agents.iter().find(|a| a.kind == "antigravity").unwrap();
        assert!(!agy.authorizing, "revoke must return authorizing=false after cancelled login settles");
        assert!(!agy.authorized);
        assert!(!mgr.is_authorized("antigravity"));
        assert!(!mgr.is_authorizing("antigravity"));
        assert_eq!(call_lines(&calls), vec!["acp --login"]);
        // Atomic cancel check under Settings lock refuses to overwrite a revoke with authorized=true.
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let err = mgr.set_authorized_persisted("antigravity", true, true, Some(&cancelled)).unwrap_err();
        assert_eq!(err.code, "aborted");
        assert!(!mgr.is_authorized("antigravity"));
        mgr.close().await;
    }
}
