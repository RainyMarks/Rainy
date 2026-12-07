//! Rainy as an MCP server for other agents (`RainyAgent.exe --rainy-mcp`): Claude Code, Codex or Antigravity call
//! what they may lack — web search and page reading through the user's DeepSeek key, and read-only sub-agents on the
//! models the user configured in Rainy. The carrier starts this Host with `RAINY_MCP_SERVE=1` and relays the client's
//! JSON-RPC lines; the control channel shares the pipes (`RAINY_CONTROL` lines out, `reply` lines in), so every other
//! line on stdout is an MCP message.
//!
//! It only reads Rainy's data: settings and keys are loaded again for each call, so a model added in Rainy is usable
//! at once, and nothing is written to the Host home.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};
use tokio::sync::{Semaphore, mpsc};
use tokio_util::sync::CancellationToken;

use crate::agent::llm::Llm;
use crate::agent::models::Models;
use crate::agent::permissions::{self, Decision, canonical_path};
use crate::agent::subagent;
use crate::agent::tools::task::Progress;
use crate::agent::tools::web::{WebAccess, WebFetch, WebSearch, deepseek_key};
use crate::agent::tools::{Tool, ToolContext, ToolOutput, subagent_tools};
use crate::control::Command;
use crate::credentials::Seal;
use crate::env::HostEnv;
use crate::network::Network;
use crate::runtime::Runtime;
use crate::settings::{LOCAL_NO_KEY, PermissionRules, Settings};

/// Protocol revisions this server speaks, newest first; a client asking for another one gets the newest.
const PROTOCOL_VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
/// Token budget of one tool result: Claude Code warns above 10k and cuts at 25k; longer text goes to a file.
const TOOL_TOKENS: u64 = 16_000;
/// Sub-agents running at once for one client.
const MAX_SUBAGENTS: usize = 4;

/// What the server tells the client's model about itself.
const INSTRUCTIONS: &str = "Rainy runs on this computer with the user's own model accounts. Use web_search and web_fetch when you have no web access of your own, or for Chinese-language sources. Use subagent to hand a self-contained, read-only investigation (a codebase question, a comparison, a web research task) to one of the models the user configured in Rainy; list_models shows them. Each call is paid from the user's own API keys.";

/// The Host in server mode.
pub struct Serve {
    env: HostEnv,
    seal: Option<Vec<u8>>,
    network: Arc<Network>,
    llm: Arc<Llm>,
    runtime: Arc<Runtime>,
    /// The folder the client started this server in (`RAINY_MCP_CWD`), used when a call names none.
    cwd: PathBuf,
    calls: Mutex<HashMap<String, CancellationToken>>,
    subagents: Semaphore,
}

/// A tool call's outcome: text for the client's model, and whether it failed.
struct Answer {
    text: String,
    error: bool,
}

impl Answer {
    fn ok(text: impl Into<String>) -> Self {
        Self { text: text.into(), error: false }
    }

    fn failed(text: impl Into<String>) -> Self {
        Self { text: text.into(), error: true }
    }
}

/// Write one MCP message on stdout, whole, under the lock the control channel uses too.
fn send(message: &Value) {
    let line = format!("{message}\n");
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(line.as_bytes());
    let _ = stdout.flush();
}

fn reply(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn failure(id: &Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// The tools as `tools/list` describes them.
pub fn tool_list() -> Value {
    json!([
        {
            "name": "web_search",
            "title": "Web search (Rainy)",
            "description": "Search the web for current or external information: documentation, papers, news, error messages, library versions. Works well for Chinese and English sources. Returns titles, URLs, dates and a summary of each result; read a page in full with web_fetch. Uses the DeepSeek search API with the user's DeepSeek key from Rainy.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search terms, at most 128 characters. Supports site:, -site:, \"exact phrase\", -word, lang:zh,en, after:2025-01-01 and before:2026." },
                    "count": { "type": "number", "description": "Number of results, 1-20. Defaults to 8." }
                },
                "required": ["query"]
            },
            "annotations": { "readOnlyHint": true, "openWorldHint": true }
        },
        {
            "name": "web_fetch",
            "title": "Read a web page (Rainy)",
            "description": "Read one public web page as Markdown, for URLs from web_search or from the user. DeepSeek's servers fetch the page, so pages on this computer or a private network cannot be read. A very long page is cut, and the full text saved to a file whose path the result names.",
            "inputSchema": {
                "type": "object",
                "properties": { "url": { "type": "string", "description": "The http(s) URL of the page to read." } },
                "required": ["url"]
            },
            "annotations": { "readOnlyHint": true, "openWorldHint": true }
        },
        {
            "name": "list_models",
            "title": "Models configured in Rainy",
            "description": "List the models the user configured in Rainy, with the default one marked, and whether web search is available. Pass a name from this list as subagent's `model`.",
            "inputSchema": { "type": "object", "properties": {} },
            "annotations": { "readOnlyHint": true, "openWorldHint": false }
        },
        {
            "name": "subagent",
            "title": "Rainy sub-agent",
            "description": "Hand a self-contained investigation to a sub-agent that runs on one of the user's models in Rainy (a different model from you, such as DeepSeek, Qwen, GLM or Kimi). It reads files, greps and globs inside `cwd`, and searches the web when a DeepSeek key is set, then answers in one report. It cannot change files, run commands or ask questions, and it sees nothing but `task`, so state the task in full and say exactly what to report. Good for second opinions, codebase questions in another folder, and research that would fill your own context. It may take a few minutes (at most 5).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task": { "type": "string", "description": "The task, written for an assistant that cannot see your conversation: what to find out, where to start, and what to report." },
                    "cwd": { "type": "string", "description": "Absolute path of the folder it may read. Defaults to the folder this server was started in (usually your project)." },
                    "model": { "type": "string", "description": "A model from list_models (provider/model, provider or model name). Defaults to the model selected in Rainy." }
                },
                "required": ["task"]
            },
            "annotations": { "readOnlyHint": true, "openWorldHint": true }
        }
    ])
}

fn text_of(output: &ToolOutput) -> String {
    output
        .content
        .iter()
        .filter_map(|content| match content {
            rainy_protocol::chat::ResultContent::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Read refusal for a sub-agent: Rainy's read-only rules over the folder it was given.
fn guard_for(cwd: &Path, rules: PermissionRules, spill: PathBuf, windows: bool) -> subagent::Guard {
    let cwd = cwd.to_path_buf();
    let roots = vec![canonical_path(&cwd)];
    Arc::new(move |name: &str, args: &Value| {
        let decision = permissions::decide(&permissions::Input {
            mode: "read-only",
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
            Decision::Ask(_) => Some(format!("`{name}` was not run: it reaches outside {}, the only folder this sub-agent may read. Report what you could not check.", cwd.display())),
        }
    })
}

impl Serve {
    pub fn new(env: HostEnv, seal: Option<Vec<u8>>, network: Arc<Network>, runtime: Arc<Runtime>) -> Arc<Self> {
        let cwd = std::env::var_os("RAINY_MCP_CWD").map(PathBuf::from).filter(|path| path.is_dir()).or_else(|| std::env::current_dir().ok()).unwrap_or_default();
        let llm = Arc::new(Llm::new(network.clone(), env.version));
        Arc::new(Self { env, seal, network, llm, runtime, cwd, calls: Mutex::default(), subagents: Semaphore::new(MAX_SUBAGENTS) })
    }

    /// Rainy's settings as they are now; none before Rainy was set up.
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

    fn web(&self, settings: &Arc<Settings>) -> WebAccess {
        let settings = settings.clone();
        WebAccess { api_key: Arc::new(move || deepseek_key(&settings)), network: self.network.clone() }
    }

    fn context(&self, cwd: &Path) -> ToolContext {
        ToolContext {
            cwd: cwd.to_path_buf(),
            workspace_id: None,
            session_id: format!("mcp-{}", std::process::id()),
            runtime: self.runtime.clone(),
            spill_dir: self.env.tmp.join("spill"),
            tool_tokens: Arc::new(|| TOOL_TOKENS),
            observations: Arc::default(),
            pwsh_path: None,
            on_file_touched: None,
            record_change: None,
            jobs: None,
            languages: None,
            maps: None,
            deny_paths: None,
        }
    }

    /// Serve until the client closes stdin.
    pub async fn run(self: Arc<Self>, mut messages: mpsc::UnboundedReceiver<Command>) {
        while let Some(message) = messages.recv().await {
            self.clone().dispatch(message);
        }
        for cancel in self.calls.lock().unwrap().values() {
            cancel.cancel();
        }
    }

    fn dispatch(self: Arc<Self>, message: Map<String, Value>) {
        let method = message.get("method").and_then(Value::as_str).map(str::to_owned);
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        match (method, message.get("id").cloned()) {
            (Some(method), Some(id)) => {
                tokio::spawn(async move {
                    // A cancelled request gets no answer.
                    if let Some(answer) = self.request(&method, params, &id).await {
                        send(&answer);
                    }
                });
            }
            (Some(method), None) if method == "notifications/cancelled" => {
                if let Some(id) = params.get("requestId")
                    && let Some(cancel) = self.calls.lock().unwrap().get(&id.to_string())
                {
                    cancel.cancel();
                }
            }
            // Other notifications (`initialized`, roots changed) and replies need nothing.
            _ => {}
        }
    }

    async fn request(&self, method: &str, params: Value, id: &Value) -> Option<Value> {
        Some(match method {
            "initialize" => {
                let asked = params.get("protocolVersion").and_then(Value::as_str).unwrap_or_default();
                let version = PROTOCOL_VERSIONS.iter().find(|version| **version == asked).unwrap_or(&PROTOCOL_VERSIONS[0]);
                reply(
                    id,
                    json!({
                        "protocolVersion": version,
                        "capabilities": { "tools": { "listChanged": false } },
                        "serverInfo": { "name": "rainy", "title": "Rainy", "version": self.env.version },
                        "instructions": INSTRUCTIONS,
                    }),
                )
            }
            "ping" => reply(id, json!({})),
            "tools/list" => reply(id, json!({ "tools": tool_list() })),
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or_default().to_owned();
                if !tool_list().as_array().unwrap().iter().any(|tool| tool["name"] == name.as_str()) {
                    return Some(failure(id, -32602, &format!("Unknown tool: {name}")));
                }
                let args = params.get("arguments").cloned().filter(Value::is_object).unwrap_or_else(|| json!({}));
                let progress = params.pointer("/_meta/progressToken").cloned();
                let cancel = CancellationToken::new();
                let key = id.to_string();
                self.calls.lock().unwrap().insert(key.clone(), cancel.clone());
                let answer = self.call(&name, args, progress, cancel.clone()).await;
                self.calls.lock().unwrap().remove(&key);
                if cancel.is_cancelled() {
                    return None;
                }
                reply(id, json!({ "content": [{ "type": "text", "text": answer.text }], "isError": answer.error }))
            }
            _ => failure(id, -32601, &format!("Method not found: {method}")),
        })
    }

    async fn call(&self, name: &str, args: Value, progress: Option<Value>, cancel: CancellationToken) -> Answer {
        let settings = match self.settings() {
            Ok(settings) => settings,
            Err(error) => return Answer::failed(error),
        };
        let call_id = uuid::Uuid::new_v4().to_string();
        let ignore: crate::agent::tools::Updates = Arc::new(|_| {});
        match name {
            "web_search" => match WebSearch::new(self.web(&settings)).execute(call_id, args, cancel, ignore).await {
                Ok(output) => Answer::ok(text_of(&output)),
                Err(error) => Answer::failed(error),
            },
            "web_fetch" => {
                let _ = crate::store::create_private_dir(&self.env.tmp);
                match WebFetch::new(self.web(&settings), self.context(&self.cwd)).execute(call_id, args, cancel, ignore).await {
                    Ok(output) => Answer::ok(text_of(&output)),
                    Err(error) => Answer::failed(error),
                }
            }
            "list_models" => Answer::ok(self.list_models(&settings)),
            _ => self.subagent(&settings, args, progress, cancel).await,
        }
    }

    fn list_models(&self, settings: &Settings) -> String {
        let data = settings.get();
        if data.models.is_empty() {
            return "No model is configured in Rainy yet; the user can add one in Rainy's Settings → Models.".into();
        }
        let selected = data.selected.as_ref();
        let mut lines = vec!["Models configured in Rainy (pass provider/model as subagent's `model`):".to_owned()];
        for model in &data.models {
            let mut notes = Vec::new();
            if selected.is_some_and(|selected| selected.provider == model.provider && selected.model == model.model) {
                notes.push("default");
            }
            if model.local {
                notes.push("runs locally");
            } else if !settings.api_key(&model.provider).is_some_and(|key| !key.is_empty() && key != LOCAL_NO_KEY) {
                notes.push("no API key saved");
            }
            if crate::agent::llm::Model::from_setup(model, 0).images {
                notes.push("reads images");
            }
            let notes = if notes.is_empty() { String::new() } else { format!(" ({})", notes.join(", ")) };
            lines.push(format!("- {}/{}{notes}, context {} tokens", model.provider, model.model, model.context_window));
        }
        lines.push(if deepseek_key(settings).is_some() { "Web search: available.".into() } else { "Web search: unavailable (needs a DeepSeek model with its key in Rainy).".into() });
        lines.join("\n")
    }

    async fn subagent(&self, settings: &Arc<Settings>, args: Value, progress: Option<Value>, cancel: CancellationToken) -> Answer {
        let task = args.get("task").and_then(Value::as_str).map(str::trim).unwrap_or_default().to_owned();
        if task.is_empty() {
            return Answer::failed("invalid task: expected the task for the sub-agent");
        }
        let cwd = match args.get("cwd").and_then(Value::as_str).map(str::trim).filter(|cwd| !cwd.is_empty()) {
            Some(given) => {
                let path = PathBuf::from(given);
                if !path.is_absolute() || !path.is_dir() {
                    return Answer::failed(format!("invalid cwd: {given} is not an absolute path to an existing folder"));
                }
                crate::paths::normalize(&path)
            }
            None => self.cwd.clone(),
        };
        let models = Models::new(settings.clone(), self.network.clone(), self.llm.clone());
        let resolved = match args.get("model").and_then(Value::as_str).map(str::trim).filter(|hint| !hint.is_empty()) {
            Some(hint) => match models.resolve_by_hint(hint) {
                Ok(selection) => models.resolve(Some(&selection)),
                Err(error) => return Answer::failed(error.message),
            },
            None => models.resolve(None),
        };
        let Some(resolved) = resolved else {
            return Answer::failed("No model is configured in Rainy yet; the user can add one in Rainy's Settings → Models.");
        };
        let _slot = tokio::select! {
            slot = self.subagents.acquire() => match slot {
                Ok(slot) => slot,
                Err(_) => return Answer::failed("the server is closing"),
            },
            () = cancel.cancelled() => return Answer::failed("cancelled"),
        };
        let _ = crate::store::create_private_dir(&self.env.tmp);
        let context = self.context(&cwd);
        let web = deepseek_key(settings).is_some().then(|| self.web(settings));
        let (provider, model) = (resolved.setup.provider.clone(), resolved.setup.model.clone());
        log::info!("sub-agent for an MCP client on {provider}/{model} in {}", cwd.display());
        let input = subagent::Input {
            prompt: task,
            api_key: models.api_key(&provider),
            resolved,
            tools: subagent_tools(&context, web),
            cwd: cwd.to_string_lossy().into_owned(),
            windows: self.env.windows,
            progress: progress_sender(progress),
            usage: Arc::new(|_| {}),
            max_time: subagent::MAX_TIME,
            guard: guard_for(&cwd, PermissionRules::default(), context.spill_dir.clone(), self.env.windows),
        };
        let report = match subagent::run_subagent(&self.llm, input, cancel).await {
            Ok(report) => report,
            Err(error) => return Answer::failed(format!("The sub-agent on {provider}/{model} failed: {error}")),
        };
        let note = match report.stopped {
            Some("steps") => "\n\n[the sub-agent reached its step limit; its report may be incomplete]",
            Some("budget") => "\n\n[the sub-agent reached its token budget; its report may be incomplete]",
            Some(_) => "\n\n[the sub-agent reached its time limit; its report may be incomplete]",
            None => "",
        };
        let text = if report.text.trim().is_empty() { "(the sub-agent reported nothing)".to_owned() } else { report.text };
        let usage = &report.usage;
        let cost = usage.cost.filter(|cost| *cost > 0.0).map_or_else(String::new, |cost| format!(", about ${cost:.4}"));
        let footer = format!(
            "\n\n[Rainy sub-agent on {}/{}: {} steps, {} tool calls, {} input and {} output tokens{cost}]",
            report.provider,
            report.model,
            report.steps,
            report.calls,
            (usage.input + usage.cache_read + usage.cache_write) as u64,
            usage.output as u64
        );
        Answer::ok(context.limit_output("subagent", text + note) + &footer)
    }
}

/// `notifications/progress` for a client that asked for them, once per new step or tool call.
fn progress_sender(token: Option<Value>) -> Arc<dyn Fn(Progress) + Send + Sync> {
    let Some(token) = token else { return Arc::new(|_| {}) };
    let sent = AtomicU64::new(0);
    Arc::new(move |progress: Progress| {
        let count = (progress.steps + progress.calls) as u64;
        if count <= sent.load(Ordering::Relaxed) {
            return;
        }
        sent.store(count, Ordering::Relaxed);
        let doing = progress.activity.last().and_then(|call| call["name"].as_str()).map_or_else(String::new, |name| format!(", last: {name}"));
        let message = format!("{} steps, {} tool calls{doing}", progress.steps, progress.calls);
        send(&json!({ "jsonrpc": "2.0", "method": "notifications/progress", "params": { "progressToken": token, "progress": count, "message": message } }));
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tool_has_an_object_schema() {
        let tools = tool_list();
        let names: Vec<&str> = tools.as_array().unwrap().iter().map(|tool| tool["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["web_search", "web_fetch", "list_models", "subagent"]);
        for tool in tools.as_array().unwrap() {
            assert_eq!(tool["inputSchema"]["type"], "object");
            assert!(tool["description"].as_str().unwrap().len() > 40);
        }
    }

    #[test]
    fn a_subagent_reads_only_inside_its_folder() {
        let root = std::env::temp_dir().join(format!("rainy-serve-guard-{}", std::process::id()));
        let project = root.join("project");
        std::fs::create_dir_all(project.join("src")).unwrap();
        let guard = guard_for(&project, PermissionRules::default(), root.join("spill"), cfg!(windows));
        assert!(guard("read", &json!({ "file_path": "src/main.rs" })).is_none());
        assert!(guard("grep", &json!({ "pattern": "x" })).is_none());
        let outside = root.join("secret.txt").to_string_lossy().into_owned();
        assert!(guard("read", &json!({ "file_path": outside })).is_some());
        assert!(guard("read", &json!({ "file_path": "../secret.txt" })).is_some());
        assert!(guard("glob", &json!({ "pattern": "*", "path": ".." })).is_some());
        // Rainy's own spill folder stays readable, for outputs cut short.
        let spilled = root.join("spill").join("x-read.txt").to_string_lossy().into_owned();
        assert!(guard("read", &json!({ "file_path": spilled })).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn replies_carry_the_request_id() {
        assert_eq!(reply(&json!(7), json!({}))["id"], 7);
        let error = failure(&json!("a"), -32601, "x");
        assert_eq!((error["id"].as_str(), error["error"]["code"].as_i64()), (Some("a"), Some(-32601)));
    }
}
