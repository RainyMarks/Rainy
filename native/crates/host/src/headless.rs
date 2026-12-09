//! One headless agent call for another program (`RainyAgent.exe --rainy-run`, autosci's `rainy` backend): a JSON
//! request arrives on stdin, the agent works on one of the user's models, and one JSON result line goes to stdout.
//! Progress goes out as `RAINY_PROGRESS` lines, which the carrier turns into the caller's stderr. The protocol is
//! `autosci/docs/rainy-integration.md`, section 3.
//!
//! A call never asks anyone: `read` runs the read-only tools, `auto` the chat's tools in the `workspace` permission
//! mode. With a `schema`, the model hands its result to `submit_result`, whose parameters are that schema. The
//! transcript is kept in the Host home's `runs/` folder rather than among the chats. A request that failed for a
//! passing reason (a dropped connection, a timeout, overload) is asked again after a wait, as a chat does.

use std::fs::File;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use rainy_protocol::chat::{AssistantMessage, ResultContent, UsageSummary};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::agent::compaction::{add_usage, usage_of};
use crate::agent::instructions;
use crate::agent::llm::{self, Llm, Message, reply_text};
use crate::agent::models::{Models, Resolved};
use crate::agent::permissions::{self, Decision, canonical_path};
use crate::agent::retry::{self, AUTO_RETRIES, is_passing_failure};
use crate::agent::run::{self, Blocked, Event, Hooks, State};
use crate::agent::session::tool_style;
use crate::agent::tools::web::{WebAccess, WebFetch, deepseek_key};
use crate::agent::tools::{Tool, ToolContext, ToolOutput, Updates, core_tools, spec, subagent_tools};
use crate::control::Command;
use crate::credentials::Seal;
use crate::env::HostEnv;
use crate::network::Network;
use crate::runtime::Runtime;
use crate::settings::{LOCAL_NO_KEY, PermissionRules, Settings};

/// The protocol version this Host answers.
pub const PROTOCOL: u64 = 1;
/// The tool a call with a schema answers with.
pub const SUBMIT: &str = "submit_result";
/// Steps a call may take when the request names no limit.
const READ_STEPS: usize = 40;
const AUTO_STEPS: usize = 200;
/// Minutes a call may run when the request names no limit.
const DEFAULT_MINUTES: f64 = 30.0;
/// Token budget of one tool result.
const TOOL_TOKENS: u64 = 16_000;
/// How often a model that answered without calling `submit_result` is asked to call it.
const NUDGES: usize = 2;
/// How long the Host waits for the request after it started.
const REQUEST_WAIT: Duration = Duration::from_secs(60);
/// Characters of one argument or text shown in a progress line.
const PROGRESS_CHARS: usize = 300;

/// A request as the caller sends it; every field may be missing, and what is wrong is answered with a reason.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Request {
    pub version: Option<u64>,
    pub op: Option<String>,
    pub cwd: Option<String>,
    pub add_dirs: Vec<String>,
    pub prompt: Option<String>,
    pub append_system_prompt: Option<String>,
    pub model: Option<String>,
    pub mode: Option<String>,
    pub schema: Option<Value>,
    pub max_cost_usd: Option<f64>,
    pub max_tokens: Option<f64>,
    pub max_minutes: Option<f64>,
    pub max_steps: Option<usize>,
    pub effort: Option<String>,
    pub resume: Option<String>,
    pub web: bool,
    /// Set by the carrier on a request it could not read (`op` is then `invalid`).
    pub error: Option<String>,
}

/// The tokens a budget counts, as autosci's ledger does: cache reads cost a tenth of fresh input.
pub fn equivalent_tokens(usage: &UsageSummary) -> f64 {
    usage.input + usage.cache_write + usage.output + 0.1 * usage.cache_read
}

fn usage_json(usage: &UsageSummary) -> Value {
    json!({ "input": usage.input as u64, "output": usage.output as u64, "cacheRead": usage.cache_read as u64, "cacheWrite": usage.cache_write as u64 })
}

/// The answer to a request that did not run.
fn refusal(error: impl Into<String>) -> Value {
    json!({
        "version": PROTOCOL, "result": null, "text": "", "usage": usage_json(&UsageSummary::default()), "costUsd": null,
        "sessionId": "", "transcriptPath": null, "stopReason": "error", "error": error.into(), "warnings": []
    })
}

fn cut(text: &str, chars: usize) -> String {
    if text.chars().count() <= chars { text.to_owned() } else { format!("{}…", text.chars().take(chars).collect::<String>()) }
}

/// Wait before automatic retry `attempt` (1 for the first) of a failed model request, as a chat retries one: dropped
/// connections, timeouts, overload and rate limits wait 5, 10, 20 s or what the provider asks; quota, billing,
/// authentication and malformed requests, a fourth failure in a row, or a provider asking too long end the call.
fn retry_wait(reply: &AssistantMessage, attempt: u32, random: f64) -> Option<u64> {
    if attempt > AUTO_RETRIES || !is_passing_failure(reply) {
        return None;
    }
    retry::delay(attempt, reply.error_message.as_deref().unwrap_or_default(), random)
}

fn jitter() -> f64 {
    (uuid::Uuid::new_v4().as_u128() >> 75) as f64 / (1u64 << 53) as f64
}

/// One progress line for the caller's stderr.
fn progress(kind: &str, fields: Value) {
    let mut line = Map::new();
    line.insert("t".into(), json!(crate::text::now_ms() as f64 / 1000.0));
    line.insert("kind".into(), json!(kind));
    if let Value::Object(fields) = fields {
        line.extend(fields);
    }
    let text = format!("RAINY_PROGRESS {}\n", Value::Object(line));
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(text.as_bytes());
    let _ = stdout.flush();
}

/// Write the answer, the only line on stdout without a prefix.
pub fn answer(response: &Value) {
    let text = format!("{response}\n");
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(text.as_bytes());
    let _ = stdout.flush();
}

/// The bounds `schema::validate` leaves unchecked (`minimum`, `maximum`), with the path of each value outside them.
fn bounds(value: &Value, schema: &Value, path: &str, errors: &mut Vec<String>) {
    if let Some(number) = value.as_f64() {
        let at = if path.is_empty() { "/" } else { path };
        if let Some(minimum) = schema["minimum"].as_f64()
            && number < minimum
        {
            errors.push(format!("{at}: must be at least {minimum}"));
        }
        if let Some(maximum) = schema["maximum"].as_f64()
            && number > maximum
        {
            errors.push(format!("{at}: must be at most {maximum}"));
        }
    }
    match value {
        Value::Object(map) => {
            if let Some(properties) = schema["properties"].as_object() {
                for (key, child) in map {
                    if let Some(property) = properties.get(key) {
                        bounds(child, property, &format!("{path}/{key}"), errors);
                    }
                }
            }
        }
        Value::Array(items) if schema["items"].is_object() => {
            for (index, item) in items.iter().enumerate() {
                bounds(item, &schema["items"], &format!("{path}/{index}"), errors);
            }
        }
        _ => {}
    }
}

/// Keywords the result schema may use; others are refused rather than silently ignored.
const SCHEMA_KEYWORDS: &[&str] = &["type", "properties", "required", "items", "enum", "minimum", "maximum", "additionalProperties", "description", "title", "default"];

/// Why a result schema cannot be used, if it cannot.
pub fn schema_problem(schema: &Value) -> Option<String> {
    fn walk(schema: &Value, path: &str) -> Option<String> {
        let Value::Object(map) = schema else { return Some(format!("{path}: a schema must be an object")) };
        if let Some(keyword) = map.keys().find(|key| !SCHEMA_KEYWORDS.contains(&key.as_str())) {
            return Some(format!("{path}: `{keyword}` is not supported (use type, properties, required, items, enum, minimum, maximum, additionalProperties)"));
        }
        if let Some(properties) = map.get("properties").and_then(Value::as_object) {
            for (key, child) in properties {
                if let Some(problem) = walk(child, &format!("{path}/properties/{key}")) {
                    return Some(problem);
                }
            }
        }
        if let Some(items) = map.get("items") {
            return walk(items, &format!("{path}/items"));
        }
        if let Some(extra @ Value::Object(_)) = map.get("additionalProperties") {
            return walk(extra, &format!("{path}/additionalProperties"));
        }
        None
    }
    if schema.get("type").and_then(Value::as_str) != Some("object") {
        return Some("schema: the top level must be {\"type\": \"object\", ...}".into());
    }
    walk(schema, "schema")
}

/// The tool a call with a schema ends with: its parameters are the schema, and an accepted result ends the run.
struct Submit {
    spec: llm::ToolSpec,
    schema: Value,
    slot: Arc<Mutex<Option<Value>>>,
}

impl Tool for Submit {
    fn spec(&self) -> &llm::ToolSpec {
        &self.spec
    }

    fn execute(&self, _call_id: String, args: Value, _cancel: CancellationToken, _updates: Updates) -> BoxFuture<'_, Result<ToolOutput, String>> {
        Box::pin(async move {
            let mut errors = Vec::new();
            bounds(&args, &self.schema, "", &mut errors);
            if !errors.is_empty() {
                return Err(format!("The result was not accepted:\n{}\nFix these values and call {SUBMIT} again.", errors.join("\n")));
            }
            *self.slot.lock().unwrap() = Some(args);
            let mut output = ToolOutput::text("Result accepted. The run ends now.", json!({}));
            output.terminate = true;
            Ok(output)
        })
    }
}

/// Refuses a call with the reason the model reads, or lets it run.
type Guard = Arc<dyn Fn(&str, &Value) -> Option<String> + Send + Sync>;

#[derive(Default)]
struct Track {
    steps: usize,
    calls: usize,
    usage: UsageSummary,
    text: String,
    error: Option<String>,
    last_stop: String,
    stopped: Option<&'static str>,
}

struct Limits {
    steps: usize,
    tokens: Option<f64>,
    cost: Option<f64>,
}

struct RunHooks {
    track: Mutex<Track>,
    limits: Limits,
    limit: CancellationToken,
    guard: Guard,
    submitted: Arc<Mutex<Option<Value>>>,
    transcript: Mutex<Option<File>>,
}

impl RunHooks {
    fn record(&self, line: Value) {
        if let Some(file) = self.transcript.lock().unwrap().as_mut() {
            let _ = writeln!(file, "{line}");
        }
    }

    fn submitted(&self) -> bool {
        self.submitted.lock().unwrap().is_some()
    }
}

fn shown_arguments(args: &Map<String, Value>) -> Value {
    Value::Object(
        args.iter()
            .filter_map(|(key, value)| match value {
                Value::String(text) => Some((key.clone(), json!(cut(text, PROGRESS_CHARS)))),
                Value::Number(_) | Value::Bool(_) => Some((key.clone(), value.clone())),
                _ => None,
            })
            .collect(),
    )
}

fn result_text(content: &[ResultContent]) -> String {
    content
        .iter()
        .filter_map(|part| match part {
            ResultContent::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

impl Hooks for RunHooks {
    type Meta = ();

    fn steering(&self) -> Vec<(Message, ())> {
        Vec::new()
    }

    async fn event(&self, event: Event<'_, ()>) {
        match event {
            Event::ToolStarted { id, name, args } => {
                self.track.lock().unwrap().calls += 1;
                self.record(json!({ "kind": "toolCall", "t": crate::text::now_ms(), "id": id, "name": name, "args": args }));
                progress("tool", json!({ "name": name, "args": shown_arguments(args) }));
            }
            Event::Result(result) => {
                let text = result_text(&result.content);
                self.record(json!({ "kind": "toolResult", "t": crate::text::now_ms(), "id": result.tool_call_id, "name": result.tool_name, "isError": result.is_error, "text": text }));
                if result.is_error {
                    progress("toolError", json!({ "name": result.tool_name, "text": cut(&text, PROGRESS_CHARS) }));
                }
            }
            Event::Reply(message) => self.reply(message),
            _ => {}
        }
    }

    fn streaming(&self, _event: llm::Event, _reply: &AssistantMessage) {}

    async fn before_tool(&self, _id: &str, name: &str, args: &Value, _cancel: &CancellationToken) -> Option<Blocked> {
        if self.limit.is_cancelled() {
            return Some(Blocked { reason: "The run was stopped.".into(), terminate: true });
        }
        (self.guard)(name, args).map(|reason| Blocked { reason, terminate: false })
    }

    fn finish_turn(&self) -> bool {
        self.submitted()
    }

    async fn prepare_request(&self, _state: &mut State, _cancel: &CancellationToken) {}
}

impl RunHooks {
    fn reply(&self, message: &AssistantMessage) {
        self.record(json!({ "kind": "assistant", "t": crate::text::now_ms(), "message": message }));
        let used = usage_of(message);
        let said = reply_text(message);
        let (usage, steps) = {
            let mut track = self.track.lock().unwrap();
            // A run stopped at a limit ends with an aborted reply that never reached the model, and a failed request
            // is retried or ends the call; neither is a step unless the model already worked on it.
            if !matches!(message.stop_reason.as_str(), "aborted" | "error") || used.input + used.output > 0.0 {
                track.steps += 1;
            }
            track.last_stop = message.stop_reason.clone();
            if !said.trim().is_empty() {
                track.text = said.clone();
            }
            if message.stop_reason == "error" {
                track.error = Some(message.error_message.clone().unwrap_or_else(|| "The model request failed.".into()));
            }
            track.usage = add_usage(&track.usage, &used);
            if track.stopped.is_none() {
                if track.steps >= self.limits.steps {
                    track.stopped = Some("steps");
                } else if self.limits.tokens.is_some_and(|limit| equivalent_tokens(&track.usage) >= limit) || self.limits.cost.is_some_and(|limit| track.usage.cost.unwrap_or(0.0) >= limit) {
                    track.stopped = Some("budget");
                }
                if track.stopped.is_some() && !self.submitted() {
                    self.limit.cancel();
                }
            }
            (track.usage.clone(), track.steps)
        };
        progress("usage", json!({ "step": steps, "usage": usage_json(&usage), "costUsd": usage.cost }));
        if !said.trim().is_empty() {
            progress("text", json!({ "text": cut(&said, PROGRESS_CHARS * 4) }));
        }
    }
}

/// The models a caller may name: `op: "models"`.
fn models_answer(settings: &Settings) -> Value {
    let data = settings.get();
    let selected = data.selected.as_ref();
    let models: Vec<Value> = data
        .models
        .iter()
        .map(|model| {
            let priced = llm::Model::from_setup(model, 0).cost;
            json!({
                "model": format!("{}/{}", model.provider, model.model),
                "default": selected.is_some_and(|selected| selected.provider == model.provider && selected.model == model.model),
                "local": model.local,
                "hasKey": model.local || settings.api_key(&model.provider).is_some_and(|key| !key.is_empty() && key != LOCAL_NO_KEY),
                "priceKnown": priced.input > 0.0 || priced.output > 0.0,
                "reasoning": llm::reasoning_of(model).levels().map(|level| level.as_str()).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({ "version": PROTOCOL, "models": models, "webSearch": deepseek_key(settings).is_some(), "error": null })
}

fn system_prompt(request: &Request, cwd: &Path, reads: &[PathBuf], auto: bool, windows: bool, instructions: Option<String>) -> String {
    let platform = if windows { "Windows" } else { "Linux" };
    let folders = if reads.is_empty() { String::new() } else { format!(" These folders are read-only: {}.", reads.iter().map(|path| path.display().to_string()).collect::<Vec<_>>().join(", ")) };
    let mut parts = vec![if auto {
        format!(
            "You are an agent that Rainy runs for another program; no user reads along or answers questions, so do not ask any. \
             Do the task with your tools: read, search, write and edit files and run commands in the working directory.{folders} \
             The file tools cannot change anything outside the working directory, and commands start in it; do not write elsewhere from commands either. \
             One command may run at most 10 minutes. Verify your work before you finish.\n\nWorking directory: {} ({platform}).",
            cwd.display()
        )
    } else {
        format!(
            "You are an agent that Rainy runs for another program; no user reads along or answers questions, so do not ask any. \
             Do the task by reading: read, grep and glob in the working directory and the other folders named here{}. You cannot change files or run commands.{folders}\
             \n\nWorking directory: {} ({platform}).",
            if request.web { ", and the web" } else { "" },
            cwd.display()
        )
    }];
    parts.push(if request.schema.is_some() {
        format!("When you are done, call {SUBMIT} once with your result; its parameters are the result's format. A reply without that call is not a result. If the call reports errors, fix them and call it again.")
    } else {
        "When you are done, answer with your final report; it is all the caller receives.".into()
    });
    parts.extend(instructions);
    parts.extend(request.append_system_prompt.as_deref().map(str::trim).filter(|text| !text.is_empty()).map(str::to_owned));
    parts.join("\n\n")
}

fn absolute_dir(given: &str, field: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(given.trim());
    if !path.is_absolute() || !path.is_dir() {
        return Err(format!("{field}: {given} is not an absolute path to an existing folder"));
    }
    Ok(crate::paths::normalize(&path))
}

/// The Host for one `--rainy-run` request.
pub struct Headless {
    env: HostEnv,
    seal: Option<Vec<u8>>,
    network: Arc<Network>,
    llm: Arc<Llm>,
    runtime: Arc<Runtime>,
}

impl Headless {
    pub fn new(env: HostEnv, seal: Option<Vec<u8>>, network: Arc<Network>, runtime: Arc<Runtime>) -> Self {
        let llm = Arc::new(Llm::new(network.clone(), env.version));
        Self { env, seal, network, llm, runtime }
    }

    fn settings(&self) -> Result<Arc<Settings>, String> {
        if !self.env.home.join("settings.json").is_file() {
            return Err("Rainy has no settings yet: open Rainy and add a model in Settings → Models first.".into());
        }
        let seal = match &self.seal {
            Some(bytes) => Some(Seal::new(bytes).map_err(|error| error.to_string())?),
            None => None,
        };
        let settings = Settings::load(&self.env.home, seal).map_err(|error| format!("Rainy's settings could not be read: {error}"))?;
        self.network.configure(settings.get().proxy);
        Ok(Arc::new(settings))
    }

    /// Wait for the request and answer it.
    pub async fn serve(&self, mut commands: mpsc::UnboundedReceiver<Command>) {
        let request = match tokio::time::timeout(REQUEST_WAIT, commands.recv()).await {
            Ok(Some(command)) => serde_json::from_value::<Request>(Value::Object(command)).map_err(|error| format!("The request does not fit the protocol: {error}")),
            Ok(None) | Err(_) => Err("No request arrived on stdin.".into()),
        };
        let response = match request {
            Ok(request) => self.handle(request).await,
            Err(error) => refusal(error),
        };
        answer(&response);
    }

    async fn handle(&self, request: Request) -> Value {
        if let Some(version) = request.version
            && version != PROTOCOL
        {
            return refusal(format!("Protocol version {version} is not supported; this Rainy ({}) speaks version {PROTOCOL}.", self.env.version));
        }
        let settings = match self.settings() {
            Ok(settings) => settings,
            Err(error) => return refusal(error),
        };
        match request.op.as_deref().unwrap_or("run") {
            "run" => match self.run(request, settings).await {
                Ok(response) | Err(response) => response,
            },
            "models" => models_answer(&settings),
            "invalid" => refusal(request.error.unwrap_or_else(|| "The request could not be read.".into())),
            other => refusal(format!("Unknown op `{other}`: this Rainy knows run and models.")),
        }
    }

    async fn run(&self, request: Request, settings: Arc<Settings>) -> Result<Value, Value> {
        let cwd = absolute_dir(request.cwd.as_deref().unwrap_or_default(), "cwd").map_err(refusal)?;
        let reads = request.add_dirs.iter().map(|dir| absolute_dir(dir, "addDirs")).collect::<Result<Vec<_>, _>>().map_err(refusal)?;
        let prompt = request.prompt.clone().filter(|prompt| !prompt.trim().is_empty()).ok_or_else(|| refusal("prompt: the task is empty"))?;
        let auto = match request.mode.as_deref().unwrap_or("read") {
            "read" => false,
            "auto" => true,
            other => return Err(refusal(format!("mode: `{other}` is not read or auto"))),
        };
        if request.resume.is_some() {
            return Err(refusal("resume: continuing an earlier call is not supported yet; send null"));
        }
        if let Some(problem) = request.schema.as_ref().and_then(schema_problem) {
            return Err(refusal(problem));
        }
        let models = Models::new(settings.clone(), self.network.clone(), self.llm.clone());
        let mut selection = match request.model.as_deref().map(str::trim).filter(|hint| !hint.is_empty()) {
            Some(hint) => Some(models.resolve_by_hint(hint).map_err(|error| refusal(error.message))?),
            None => None,
        };
        if let Some(effort) = request.effort.as_deref().filter(|effort| !effort.is_empty()) {
            if llm::Level::parse(effort).is_none() {
                return Err(refusal(format!("effort: `{effort}` is not one of off, minimal, low, medium, high, xhigh, max")));
            }
            let mut chosen = selection.clone().or_else(|| models.resolve(None).map(|resolved| resolved.selection())).ok_or_else(|| refusal("No model is configured in Rainy yet."))?;
            chosen.thinking = Some(effort.to_owned());
            selection = Some(chosen);
        }
        let resolved: Resolved = models.resolve(selection.as_ref()).ok_or_else(|| refusal("No model is configured in Rainy yet: add one in Rainy's Settings → Models."))?;
        let provider = resolved.setup.provider.clone();
        let priced = resolved.model.cost.input > 0.0 || resolved.model.cost.output > 0.0;

        let session = uuid::Uuid::new_v4().to_string();
        let scratch = self.env.tmp.join(format!("run-{session}"));
        crate::store::create_private_dir(&scratch).map_err(|error| refusal(format!("The run's temporary folder cannot be created: {error}")))?;
        let outcome = self.work(&request, &settings, &models, resolved, &session, &scratch, cwd, reads, prompt, auto, priced, &provider).await;
        let _ = std::fs::remove_dir_all(&scratch);
        Ok(outcome)
    }

    #[allow(clippy::too_many_arguments)]
    async fn work(&self, request: &Request, settings: &Arc<Settings>, models: &Models, resolved: Resolved, session: &str, scratch: &Path, cwd: PathBuf, reads: Vec<PathBuf>, prompt: String, auto: bool, priced: bool, provider: &str) -> Value {
        let mut warnings: Vec<String> = Vec::new();
        let windows = self.env.windows;
        let spill = scratch.join("spill");
        let context = ToolContext {
            cwd: cwd.clone(),
            workspace_id: None,
            session_id: format!("run-{session}"),
            runtime: self.runtime.clone(),
            spill_dir: spill.clone(),
            tool_tokens: Arc::new(|| TOOL_TOKENS),
            observations: Arc::default(),
            pwsh_path: None,
            on_file_touched: None,
            record_change: None,
            jobs: None,
            languages: None,
            maps: None,
            deny_paths: None,
        };
        let web = if request.web {
            if deepseek_key(settings).is_some() {
                let settings = settings.clone();
                Some(WebAccess { api_key: Arc::new(move || deepseek_key(&settings)), network: self.network.clone() })
            } else {
                warnings.push("web: no web tools, because Rainy has no DeepSeek model with a saved key".into());
                None
            }
        } else {
            None
        };
        let mut tools = if auto {
            core_tools(&context, windows, web, None, tool_style(&resolved.model))
        } else {
            let mut tools = subagent_tools(&context, web.clone());
            if let Some(web) = web {
                tools.push(Arc::new(WebFetch::new(web, context.clone())));
            }
            tools
        };
        let submitted: Arc<Mutex<Option<Value>>> = Arc::default();
        if let Some(schema) = &request.schema {
            let description = "Hand in the result of this task. Its parameters are the result's format; call it once, when you are done.";
            tools.push(Arc::new(Submit { spec: spec(SUBMIT, description, schema.clone()), schema: schema.clone(), slot: submitted.clone() }));
        }

        let instructions = match instructions::load_baseline(scratch, &cwd) {
            Ok(files) => instructions::render_baseline(&files),
            Err(error) => {
                warnings.push(format!("AGENTS.md: {error}"));
                None
            }
        };
        let system = system_prompt(request, &cwd, &reads, auto, windows, instructions);
        let guard = guard(&cwd, &reads, &spill, auto, windows);

        let runs = self.env.home.join("runs");
        let transcript_path = runs.join(format!("{session}.jsonl"));
        let transcript = crate::store::create_private_dir(&runs).ok().and_then(|()| File::create(&transcript_path).ok());
        let (model_name, thinking) = (format!("{}/{}", resolved.setup.provider, resolved.setup.model), resolved.thinking.map(|level| level.as_str()));
        let limit = CancellationToken::new();
        let max_steps = request.max_steps.filter(|steps| *steps > 0).unwrap_or(if auto { AUTO_STEPS } else { READ_STEPS });
        let hooks = RunHooks {
            track: Mutex::default(),
            limits: Limits { steps: max_steps, tokens: request.max_tokens.filter(|tokens| *tokens > 0.0), cost: request.max_cost_usd.filter(|cost| *cost > 0.0) },
            limit: limit.clone(),
            guard,
            submitted: submitted.clone(),
            transcript: Mutex::new(transcript),
        };
        if let Some(asked) = request.effort.as_deref().filter(|effort| !effort.is_empty()) {
            match resolved.thinking {
                None if asked != "off" => warnings.push(format!("effort: {model_name} offers no reasoning levels in Rainy, so `{asked}` has no effect")),
                Some(level) if level.as_str() != asked => warnings.push(format!("effort: {model_name} has no `{asked}`; the nearest level `{}` is used", level.as_str())),
                _ => {}
            }
        }
        if hooks.limits.cost.is_some() && !priced {
            warnings.push("maxCostUsd: Rainy has no price for this model, so only maxTokens and maxSteps limit the run".into());
        }
        hooks.record(json!({
            "kind": "request", "t": crate::text::now_ms(), "sessionId": session, "model": model_name, "effort": thinking, "mode": if auto { "auto" } else { "read" },
            "cwd": cwd, "addDirs": reads, "system": system, "prompt": prompt, "schema": request.schema, "rainy": self.env.version,
        }));
        progress("start", json!({ "sessionId": session, "model": model_name, "effort": thinking, "mode": if auto { "auto" } else { "read" }, "transcriptPath": transcript_path }));

        let timed_out = Arc::new(AtomicBool::new(false));
        let minutes = request.max_minutes.filter(|minutes| *minutes > 0.0).unwrap_or(DEFAULT_MINUTES);
        let timer = tokio::spawn({
            let (limit, timed_out) = (limit.clone(), timed_out.clone());
            async move {
                tokio::time::sleep(Duration::from_secs_f64(minutes * 60.0)).await;
                timed_out.store(true, Ordering::SeqCst);
                limit.cancel();
            }
        });
        let mut state = State {
            model: resolved.model.clone(),
            reasoning: resolved.thinking,
            system,
            tools,
            messages: Vec::new(),
            session_id: Some(session.to_owned()),
            api_key: models.api_key(provider),
            thread: Some(Arc::default()),
        };
        let mut prompts = vec![(Message::user(prompt), ())];
        let mut nudges = 0;
        // Automatic retries in a row, and where the transcript stood when the last one started: a call that got further
        // since then starts counting again.
        let (mut retries, mut resumed_at) = (0, None::<usize>);
        loop {
            run::run(&self.llm, &mut state, std::mem::take(&mut prompts), &hooks, &limit).await;
            if resumed_at.is_some_and(|at| state.messages.len() > at + 1) {
                retries = 0;
            }
            let failed = match state.messages.last() {
                Some(Message::Assistant(reply)) if reply.stop_reason == "error" && !limit.is_cancelled() && !hooks.submitted() => Some(reply.clone()),
                _ => None,
            };
            if let Some(reply) = failed
                && let Some(wait) = retry_wait(&reply, retries + 1, jitter())
            {
                retries += 1;
                let reason = reply.error_message.unwrap_or_default();
                hooks.record(json!({ "kind": "retry", "t": crate::text::now_ms(), "attempt": retries, "waitMs": wait, "error": reason }));
                progress("retry", json!({ "attempt": retries, "max": AUTO_RETRIES, "waitMs": wait, "error": cut(&reason, PROGRESS_CHARS) }));
                tokio::select! {
                    () = tokio::time::sleep(Duration::from_millis(wait)) => {}
                    () = limit.cancelled() => break,
                }
                // Ask again from where the call stood, without the failed reply.
                state.messages.pop();
                resumed_at = Some(state.messages.len());
                continue;
            }
            let errored = matches!(hooks.track.lock().unwrap().last_stop.as_str(), "error" | "aborted");
            if request.schema.is_none() || hooks.submitted() || limit.is_cancelled() || errored || nudges >= NUDGES {
                break;
            }
            nudges += 1;
            let nudge = format!("You answered without calling {SUBMIT}. Call {SUBMIT} now with your result; a reply in text is not a result.");
            hooks.record(json!({ "kind": "user", "t": crate::text::now_ms(), "text": nudge }));
            prompts = vec![(Message::user(nudge), ())];
        }
        timer.abort();

        let result = submitted.lock().unwrap().clone();
        let track = std::mem::take(&mut *hooks.track.lock().unwrap());
        let (stop, error) = if result.is_some() {
            ("submitted", None)
        } else if let Some(stopped) = track.stopped {
            (stopped, None)
        } else if timed_out.load(Ordering::SeqCst) {
            ("timeout", None)
        } else if let Some(error) = track.error.clone().filter(|_| track.last_stop == "error") {
            ("error", Some(error))
        } else if request.schema.is_some() {
            ("error", Some(format!("The model ended without calling {SUBMIT}, also after being asked {NUDGES} times.")))
        } else {
            ("end_turn", None)
        };
        let cost = if priced { Some(track.usage.cost.unwrap_or(0.0)) } else { None };
        let response = json!({
            "version": PROTOCOL,
            "result": result,
            "text": track.text,
            "usage": usage_json(&track.usage),
            "costUsd": cost,
            "sessionId": session,
            "transcriptPath": hooks.transcript.lock().unwrap().is_some().then_some(&transcript_path),
            "stopReason": stop,
            "error": error,
            "warnings": warnings,
            "model": model_name,
            "effort": thinking,
            "steps": track.steps,
            "toolCalls": track.calls,
        });
        hooks.record(json!({ "kind": "response", "t": crate::text::now_ms(), "response": response }));
        response
    }
}

/// The permission check of a call: `read-only` over `cwd` and the extra folders, or `workspace` for `auto`.
fn guard(cwd: &Path, reads: &[PathBuf], spill: &Path, auto: bool, windows: bool) -> Guard {
    let cwd = cwd.to_path_buf();
    let spill = spill.to_path_buf();
    let mut roots: Vec<PathBuf> = reads.iter().map(|path| canonical_path(path)).collect();
    roots.push(canonical_path(&cwd));
    let rules = PermissionRules::default();
    Arc::new(move |name: &str, args: &Value| {
        // Handing in the result and reading the web are this call's own tools, given only when asked for.
        if name == SUBMIT || (!auto && name == "web_fetch") {
            return None;
        }
        let decision = permissions::decide(&permissions::Input {
            mode: if auto { "workspace" } else { "read-only" },
            tool: name,
            args,
            cwd: &cwd,
            roots: &|| roots.clone(),
            rules: &rules,
            read_only_tools: &Default::default(),
            can_remember: false,
            windows,
            spill_dir: Some(&spill),
        });
        match decision {
            Decision::Allow => None,
            Decision::Deny(reason) => Some(reason),
            Decision::Ask(_) => Some(format!("`{name}` was not run: it reaches outside the folders this run may read.")),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budgets_count_cache_reads_at_a_tenth() {
        let usage = UsageSummary { input: 1000.0, output: 200.0, cache_read: 5000.0, cache_write: 300.0, ..Default::default() };
        assert_eq!(equivalent_tokens(&usage), 2000.0);
    }

    #[test]
    fn result_schemas_keep_to_the_supported_keywords() {
        let good = json!({ "type": "object", "properties": { "ideas": { "type": "array", "items": { "type": "object", "properties": { "score": { "type": "integer", "minimum": 1, "maximum": 10 }, "verdict": { "enum": ["novel", "known"] } }, "required": ["score"] } } }, "required": ["ideas"] });
        assert_eq!(schema_problem(&good), None);
        assert!(schema_problem(&json!({ "type": "array" })).unwrap().contains("top level"));
        let any_of = json!({ "type": "object", "properties": { "x": { "anyOf": [{ "type": "string" }] } } });
        assert!(schema_problem(&any_of).unwrap().contains("`anyOf`"));
    }

    #[tokio::test]
    async fn the_result_tool_checks_bounds_and_ends_the_run() {
        let schema = json!({ "type": "object", "properties": { "scores": { "type": "array", "items": { "type": "integer", "minimum": 1, "maximum": 10 } } }, "required": ["scores"] });
        let slot: Arc<Mutex<Option<Value>>> = Arc::default();
        let tool = Submit { spec: spec(SUBMIT, "", schema.clone()), schema, slot: slot.clone() };
        let refused = tool.execute("1".into(), json!({ "scores": [3, 11] }), CancellationToken::new(), Arc::new(|_| {})).await.unwrap_err();
        assert!(refused.contains("/scores/1: must be at most 10"));
        assert!(slot.lock().unwrap().is_none());
        let accepted = tool.execute("2".into(), json!({ "scores": [3, 10] }), CancellationToken::new(), Arc::new(|_| {})).await.unwrap();
        assert!(accepted.terminate);
        assert_eq!(slot.lock().unwrap().clone(), Some(json!({ "scores": [3, 10] })));
    }

    #[test]
    fn a_dropped_connection_waits_and_is_asked_again_three_times() {
        let reply = |stop: &str, error: Option<&str>| AssistantMessage {
            content: Vec::new(),
            api: "openai-responses".into(),
            provider: "p".into(),
            model: "m".into(),
            usage: llm::usage(0, 0, 0, 0, None),
            stop_reason: stop.into(),
            error_message: error.map(Into::into),
            timestamp: 0.0,
            rest: Map::new(),
        };
        let failed = |text: &str| reply("error", Some(text));
        let dropped = failed("Connection error: client error (Connect): tls handshake eof");
        assert_eq!(retry_wait(&dropped, 1, 0.5), Some(5_000));
        assert_eq!(retry_wait(&dropped, 3, 0.5), Some(20_000));
        assert_eq!(retry_wait(&dropped, 4, 0.5), None);
        assert_eq!(retry_wait(&failed("503 Service Unavailable"), 1, 0.5), Some(5_000));
        assert_eq!(retry_wait(&failed("402 insufficient_quota: available balance is 0"), 1, 0.5), None);
        assert_eq!(retry_wait(&failed("401 invalid api key"), 1, 0.5), None);
        assert_eq!(retry_wait(&reply("stop", None), 1, 0.5), None);
    }

    #[test]
    fn requests_read_with_defaults_and_camel_case() {
        let request: Request = serde_json::from_value(json!({ "version": 1, "cwd": "/w", "addDirs": ["/r"], "prompt": "p", "maxTokens": 2e5, "maxMinutes": 5, "web": true, "extra": 1 })).unwrap();
        assert_eq!((request.add_dirs.len(), request.max_tokens, request.web, request.op), (1, Some(200_000.0), true, None));
        let refused = refusal("x");
        assert_eq!((refused["stopReason"].as_str(), refused["error"].as_str()), (Some("error"), Some("x")));
    }

    #[test]
    fn the_prompt_says_what_the_mode_allows_and_how_to_answer() {
        let request = Request { schema: Some(json!({ "type": "object" })), append_system_prompt: Some("Shared rules.".into()), ..Default::default() };
        let read = system_prompt(&request, Path::new("/w"), &[PathBuf::from("/run")], false, false, None);
        assert!(read.contains("cannot change files") && read.contains("/run") && read.contains(SUBMIT) && read.ends_with("Shared rules."));
        let auto = system_prompt(&Request::default(), Path::new("/w"), &[], true, true, Some("AGENTS".into()));
        assert!(auto.contains("(Windows)") && auto.contains("final report") && auto.ends_with("AGENTS"));
    }
}
