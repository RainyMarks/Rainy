//! `RainyAgent.exe --rainy-mcp`: Rainy as an MCP server for another agent (Claude Code, Codex, Antigravity). The
//! client speaks JSON-RPC over this process's stdio; the Windows Host does the work in server mode
//! (`RAINY_MCP_SERVE=1`). This process passes lines between the two and answers the Host's own requests (credential
//! key, system proxy) the way the window does, so Rainy's window does not have to be open.
//!
//! `RainyAgent.exe --rainy-run` uses the same relay for one headless agent call (`RAINY_RUN=1`): the caller writes one
//! JSON request and may close stdin at once, the Host writes one JSON result line on stdout and its progress as
//! `RAINY_PROGRESS` lines, which go to this process's stderr.

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::Path;
use std::process::{ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;

use anyhow::{Context as _, Result};
use serde_json::{Value, json};

use crate::control::{HostCommand, HostEvents, inheritable};
use crate::process_win::{contain, hide};

/// The Host's diagnostics are kept up to this size, then started over.
const LOG_LIMIT: u64 = 2 * 1024 * 1024;

type Input = Arc<Mutex<Option<ChildStdin>>>;

/// What the Host is started for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// An MCP server for as long as the client keeps stdin open.
    Mcp,
    /// One `--rainy-run` request, answered with one line.
    Run,
}

/// Prefix of the Host's progress lines in [`Mode::Run`].
pub const PROGRESS_PREFIX: &str = "RAINY_PROGRESS ";

/// The request of a `--rainy-run` caller as one line, once `text` holds a whole JSON value; `None` while it may still
/// grow. At the end of input (`done`) anything else becomes a request the Host refuses with a reason.
pub fn run_request(text: &str, done: bool) -> Option<String> {
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(request)) => Some(Value::Object(request).to_string()),
        Ok(_) => Some(json!({ "op": "invalid", "error": "The request must be one JSON object." }).to_string()),
        Err(_) if done => Some(json!({ "op": "invalid", "error": if text.trim().is_empty() { "No request was given on stdin." } else { "The request on stdin is not valid JSON." } }).to_string()),
        Err(_) => None,
    }
}

fn write_line(input: &Input, line: &str) -> bool {
    match input.lock().unwrap().as_mut() {
        Some(stdin) => writeln!(stdin, "{line}").and_then(|()| stdin.flush()).is_ok(),
        None => false,
    }
}

/// The answer to one of the Host's own requests; `None` for lines that need none.
pub fn answer(message: &Value, events: &dyn HostEvents) -> Option<Value> {
    let id = message.get("id").and_then(Value::as_str)?;
    match message.get("type").and_then(Value::as_str)? {
        "credential-key" => Some(json!({ "type": "reply", "id": id, "key": events.credential_key() })),
        "system-proxy" => {
            let url = message.get("url").and_then(Value::as_str).unwrap_or_default();
            let lower = url.to_ascii_lowercase();
            let proxy = if lower.starts_with("http://") || lower.starts_with("https://") { events.system_proxy(url) } else { None };
            Some(json!({ "type": "reply", "id": id, "url": proxy }))
        }
        "preview" => Some(json!({ "type": "reply", "id": id, "answer": { "error": "The preview window is unavailable to other agents." } })),
        _ => None,
    }
}

/// The event setup sets before it waits for Rainy to close (`rainyWaitForExit` in `rainy.nsi`): servers that other
/// agents keep open end at once instead of holding the installation's files and failing the update. Their clients see
/// the server stop and can start it again afterwards.
pub const STOP_EVENT: &str = "Local\\RainyAgentMcpStop";

/// End this process when setup sets [`STOP_EVENT`]; the Host goes with it (its job ends when this process does).
#[cfg(windows)]
fn exit_on_stop_event(note: impl Fn(&str) + Send + 'static) {
    use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
    use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE, ResetEvent, WaitForSingleObject};
    let name: Vec<u16> = STOP_EVENT.encode_utf16().chain([0]).collect();
    // SAFETY: a valid name; the handle stays open for the life of the process.
    let handle = unsafe { CreateEventW(std::ptr::null(), 1, 0, name.as_ptr()) };
    if handle.is_null() {
        return;
    }
    // Left set by an earlier setup whose servers have not all ended yet: this server starts after it.
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe { ResetEvent(handle) };
    }
    let handle = handle as usize;
    let _ = thread::Builder::new().name("mcp-stop".into()).spawn(move || {
        // SAFETY: the handle is never closed.
        unsafe { WaitForSingleObject(handle as _, INFINITE) };
        note("[mcp] setup asked Rainy to close; stopping");
        std::process::exit(0);
    });
}

#[cfg(not(windows))]
fn exit_on_stop_event(_note: impl Fn(&str) + Send + 'static) {}

/// Held by every `--rainy-run` call for as long as it runs; the mutex exists while any call holds it.
pub const RUN_MUTEX: &str = "Local\\RainyAgentRun";

/// Hold [`RUN_MUTEX`] for the life of this process, so Rainy's window does not install an update under the call (setup
/// would end it through [`STOP_EVENT`]).
#[cfg(windows)]
fn hold_run_mutex() {
    use windows_sys::Win32::System::Threading::CreateMutexW;
    let name: Vec<u16> = RUN_MUTEX.encode_utf16().chain([0]).collect();
    // SAFETY: a valid name; the handle is never closed, so the mutex lives as long as this process.
    unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
}

#[cfg(not(windows))]
fn hold_run_mutex() {}

/// Whether a `--rainy-run` call (an autosci step, say) is running in this Windows session.
#[cfg(windows)]
pub fn run_in_progress() -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::OpenMutexW;
    /// SYNCHRONIZE: the least access that opens the mutex.
    const SYNCHRONIZE: u32 = 0x0010_0000;
    let name: Vec<u16> = RUN_MUTEX.encode_utf16().chain([0]).collect();
    // SAFETY: a valid name; a handle that opened is closed at once.
    let handle = unsafe { OpenMutexW(SYNCHRONIZE, 0, name.as_ptr()) };
    if handle.is_null() {
        return false;
    }
    unsafe { CloseHandle(handle) };
    true
}

#[cfg(not(windows))]
pub fn run_in_progress() -> bool {
    false
}

/// Run the Host for one client until either side ends; the exit code for this process.
pub fn run(command: &HostCommand, events: Arc<dyn HostEvents>, log: &Path) -> Result<i32> {
    run_mode(command, events, log, Mode::Mcp)
}

/// Run the Host in `mode` until it ends; the exit code for this process.
pub fn run_mode(command: &HostCommand, events: Arc<dyn HostEvents>, log: &Path, mode: Mode) -> Result<i32> {
    let mut process = Command::new(&command.program);
    process.args(&command.args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if command.scrub_environment {
        process.env_clear();
        for (name, value) in std::env::vars_os() {
            if name.to_str().is_some_and(inheritable) {
                process.env(name, value);
            }
        }
    }
    process.envs(command.env.iter().map(|(name, value)| (name, value)));
    process.env(if mode == Mode::Run { "RAINY_RUN" } else { "RAINY_MCP_SERVE" }, "1");
    if let Ok(cwd) = std::env::current_dir() {
        process.env("RAINY_MCP_CWD", cwd);
    }
    if let Some(cwd) = &command.cwd {
        process.current_dir(cwd);
    }
    hide(&mut process);
    let mut child = process.spawn().with_context(|| format!("Starting {}", command.program.display()))?;
    contain(&child);
    let input: Input = Arc::new(Mutex::new(child.stdin.take()));
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");

    if std::fs::metadata(log).is_ok_and(|metadata| metadata.len() > LOG_LIMIT) {
        let _ = std::fs::remove_file(log);
    }
    let log = std::fs::OpenOptions::new().create(true).append(true).open(log).ok();
    let log = Arc::new(Mutex::new(log));
    let note = {
        let log = log.clone();
        move |line: &str| {
            if let Some(file) = log.lock().unwrap().as_mut() {
                let _ = writeln!(file, "{line}");
            }
        }
    };

    exit_on_stop_event(note.clone());
    if mode == Mode::Run {
        hold_run_mutex();
    }
    thread::Builder::new().name("mcp-stderr".into()).spawn({
        let note = note.clone();
        move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                note(&line);
            }
        }
    })?;

    thread::Builder::new().name("mcp-host-out".into()).spawn({
        let (input, events, note) = (input.clone(), events.clone(), note.clone());
        move || {
            let mut out = std::io::stdout();
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if mode == Mode::Run
                    && let Some(progress) = line.strip_prefix(PROGRESS_PREFIX)
                {
                    let _ = writeln!(std::io::stderr(), "{progress}");
                    continue;
                }
                let Some(body) = line.strip_prefix("RAINY_CONTROL ") else {
                    if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
                        break;
                    }
                    continue;
                };
                let Ok(message) = serde_json::from_str::<Value>(body) else { continue };
                if message.get("type").and_then(Value::as_str) == Some("fatal") {
                    note(&format!("[host] fatal: {}", message.get("message").and_then(Value::as_str).unwrap_or_default()));
                    continue;
                }
                // Answered off this thread: the credential key can wait for Windows, and MCP output must keep flowing.
                let (input, events) = (input.clone(), events.clone());
                thread::spawn(move || {
                    if let Some(reply) = answer(&message, events.as_ref()) {
                        write_line(&input, &reply.to_string());
                    }
                });
            }
        }
    })?;

    thread::Builder::new().name("mcp-client-in".into()).spawn({
        let input = input.clone();
        move || {
            if mode == Mode::Run {
                // The Host still asks for the credential key and the proxy after the caller closed stdin, so its
                // input stays open; it ends by itself once it has answered.
                let mut text = String::new();
                let mut sent = false;
                for line in std::io::stdin().lock().lines().map_while(Result::ok) {
                    text.push_str(&line);
                    text.push('\n');
                    if let Some(request) = run_request(&text, false) {
                        sent = write_line(&input, &request);
                        break;
                    }
                }
                if !sent && let Some(request) = run_request(&text, true) {
                    write_line(&input, &request);
                }
                return;
            }
            for line in std::io::stdin().lock().lines().map_while(Result::ok) {
                if line.trim().is_empty() {
                    continue;
                }
                if !write_line(&input, &line) {
                    break;
                }
            }
            // The client is gone: closing the Host's stdin ends it.
            input.lock().unwrap().take();
        }
    })?;

    let status = child.wait().context("Waiting for the Host")?;
    note(&format!("[mcp] the Host ended: {status}"));
    Ok(status.code().unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn a_held_run_mutex_is_seen() {
        // Only this way round: a real `--rainy-run` elsewhere in the session would make "not running" untrue.
        hold_run_mutex();
        assert!(run_in_progress());
    }

    struct Events;

    impl HostEvents for Events {
        fn credential_key(&self) -> Option<String> {
            Some("a2V5".into())
        }
        fn system_proxy(&self, url: &str) -> Option<String> {
            url.contains("proxied").then(|| "http://127.0.0.1:7890".to_owned())
        }
    }

    #[test]
    fn a_run_request_is_passed_on_as_one_line_once_it_is_whole() {
        assert_eq!(run_request("{\"op\": \"models\",
", false), None);
        assert_eq!(run_request("{\"op\": \"models\",
\"version\": 1}
", false).as_deref(), Some(r#"{"op":"models","version":1}"#));
        let refused = |text: &str| serde_json::from_str::<Value>(&run_request(text, true).unwrap()).unwrap();
        assert_eq!(refused("[1, 2]")["op"], "invalid");
        assert_eq!(refused("{\"op\":")["error"], "The request on stdin is not valid JSON.");
        assert_eq!(refused("  ")["error"], "No request was given on stdin.");
    }

    #[test]
    fn answers_the_hosts_requests_like_the_window() {
        let key = answer(&json!({ "type": "credential-key", "id": "1" }), &Events).unwrap();
        assert_eq!((key["type"].as_str(), key["id"].as_str(), key["key"].as_str()), (Some("reply"), Some("1"), Some("a2V5")));
        let proxy = answer(&json!({ "type": "system-proxy", "id": "2", "url": "https://proxied.example/" }), &Events).unwrap();
        assert_eq!(proxy["url"].as_str(), Some("http://127.0.0.1:7890"));
        let direct = answer(&json!({ "type": "system-proxy", "id": "3", "url": "file:///c:/x" }), &Events).unwrap();
        assert!(direct["url"].is_null());
        assert!(answer(&json!({ "type": "preview", "id": "4", "command": {} }), &Events).unwrap()["answer"]["error"].is_string());
        assert!(answer(&json!({ "type": "activity", "id": "5" }), &Events).is_none());
        assert!(answer(&json!({ "type": "credential-key" }), &Events).is_none());
    }
}
