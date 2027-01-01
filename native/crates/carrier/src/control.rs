//! Host lifecycle and its control channel (`src/main/transport.ts`, `src/host/control.ts`).
//!
//! The Host prints `RAINY_CONTROL {json}` lines on stdout: `ready` once it listens, `fatal` when it cannot start, and its
//! own requests (`credential-key`, `system-proxy`, `preview`), which the carrier answers with `{"type":"reply",…}` lines on
//! stdin. The carrier's own lines go the same way: `stop`, and `inspect-activity`, whose `activity` answer carries its id.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use serde_json::{Value, json};

use crate::locale::localized;
use crate::process_win::{contain, hide, kill_process_tree};

/// How long the Host may take to report readiness.
const START_DEADLINE: Duration = Duration::from_secs(90);
/// How long a control request waits for its answer.
const REQUEST_DEADLINE: Duration = Duration::from_secs(10);
/// How long a stopping Host gets before it is killed.
const STOP_GRACE: Duration = Duration::from_secs(8);
/// Upper bound on concurrent background worker threads answering Host control requests.
const MAX_CONTROL_WORKERS: usize = 32;

/// How to start one Host.
#[derive(Debug, Clone)]
pub struct HostCommand {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    /// Added to the inherited environment.
    pub env: Vec<(OsString, OsString)>,
    pub cwd: Option<PathBuf>,
    /// Drop inherited variables that look like secrets (the native Windows Host, whose commands inherit them).
    pub scrub_environment: bool,
    /// WSL and SSH report readiness before Windows loopback forwarding accepts connections; wait for it.
    pub wait_for_loopback: bool,
    /// An SSH Host must listen on the forwarded port.
    pub expected_port: Option<u16>,
}

/// The Host ended before it reported readiness: its exit code, when it had one. The caller can add what it said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostStopped(pub Option<i32>);

impl std::fmt::Display for HostStopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let code = self.0.map_or_else(|| "?".to_owned(), |code| code.to_string());
        f.write_str(&localized(&format!("执行后端在就绪前退出了（退出代码 {code}）。"), &format!("The execution Host stopped before it was ready (exit code {code}).")))
    }
}

impl std::error::Error for HostStopped {}

/// Verified loopback readiness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostReady {
    /// `http://127.0.0.1:<port>/?token=…`, opened once to exchange the launch token for the session cookie.
    pub url: String,
    pub port: u16,
    pub pid: u32,
    pub home: String,
}

/// Answers to the Host's own requests, and what the carrier hears about it. Called on carrier threads.
pub trait HostEvents: Send + Sync + 'static {
    /// The base64 key that encrypts the Host's API keys, or `None` to leave them unencrypted for this run.
    fn credential_key(&self) -> Option<String> {
        None
    }
    /// The system proxy for one `http(s)` URL, as `http(s)://host:port`, or `None` for direct.
    fn system_proxy(&self, _url: &str) -> Option<String> {
        None
    }
    /// Carry out one preview-window command for the agent.
    fn preview(&self, _command: Value) -> Value {
        json!({ "error": "The preview window is unavailable." })
    }
    /// A line of Host output that is not a control message.
    fn diagnostic(&self, _line: &str) {}
    /// The Host process ended.
    fn exited(&self, _code: Option<i32>) {}
}

type Pending = Arc<Mutex<HashMap<String, mpsc::Sender<Value>>>>;

/// A running Host.
pub struct HostProcess {
    child: Arc<Mutex<Child>>,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    pending: Pending,
    ready: HostReady,
    exited: Arc<Mutex<Option<Option<i32>>>>,
    stopped: AtomicBool,
    /// The distribution and Linux path of a Host in WSL, which outlives `wsl.exe` when it does not stop by itself.
    wsl: Option<(String, String)>,
    /// The SSH target and Linux path of a remote Host, tracked for remote `/proc` force-stop and reconnect.
    ssh: Option<crate::ssh::RemoteHost>,
}

impl std::fmt::Debug for HostProcess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostProcess")
            .field("port", &self.ready.port)
            .field("pid", &self.ready.pid)
            .field("ssh", &self.ssh)
            .finish()
    }
}

/// Validate the `ready` message, as `parseReady` in `transport.ts` does.
pub fn parse_ready(value: &Value) -> Result<HostReady> {
    let mismatch = || anyhow!(localized("执行后端与此版本的 Rainy 不匹配。", "The execution Host does not match this version of Rainy."));
    if value.get("protocol").and_then(Value::as_u64) != Some(1) {
        return Err(mismatch());
    }
    let url = value.get("url").and_then(Value::as_str).ok_or_else(mismatch)?;
    let pid = value.get("pid").and_then(Value::as_u64).filter(|pid| *pid >= 1 && *pid <= u32::MAX as u64).ok_or_else(mismatch)?;
    let home = value.get("home").and_then(Value::as_str).ok_or_else(mismatch)?;
    let absolute = home.starts_with('/') || home.get(1..3) == Some(":\\") || home.get(1..3) == Some(":/") || home.starts_with("\\\\");
    if !absolute || home.contains('\0') {
        return Err(mismatch());
    }
    let invalid = || anyhow!(localized("执行后端返回的地址无效。", "The execution Host returned an invalid address."));
    let rest = url.strip_prefix("http://127.0.0.1:").ok_or_else(invalid)?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let after = &rest[digits.len()..];
    if !(after.is_empty() || after.starts_with('/') || after.starts_with('?')) {
        return Err(invalid());
    }
    let port: u16 = digits.parse().ok().filter(|port| *port > 0).ok_or_else(invalid)?;
    Ok(HostReady { url: url.to_owned(), port, pid: pid as u32, home: home.to_owned() })
}

/// Whether an inherited variable may reach the native Host (`/KEY|SECRET|TOKEN|PASSWORD|^NODE_OPTIONS$|^NODE_PATH$/i`).
/// `GIT_CONFIG_KEY_<n>` names a configuration key, not a credential: without it, a `GIT_CONFIG_COUNT` that does reach the
/// Host makes every `git` command fail with "missing config key".
pub fn inheritable(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    if upper.strip_prefix("GIT_CONFIG_KEY_").is_some_and(|index| !index.is_empty() && index.bytes().all(|byte| byte.is_ascii_digit())) {
        return true;
    }
    !(["KEY", "SECRET", "TOKEN", "PASSWORD"].iter().any(|word| upper.contains(word)) || upper == "NODE_OPTIONS" || upper == "NODE_PATH")
}

fn write_line(stdin: &Mutex<Option<impl Write>>, value: &Value) -> bool {
    if let Some(stdin) = stdin.lock().unwrap().as_mut() {
        return writeln!(stdin, "{value}").and_then(|()| stdin.flush()).is_ok();
    }
    false
}

fn terminate_child(child: &mut Child) {
    if child.try_wait().ok().flatten().is_none() {
        kill_process_tree(child.id());
        let _ = child.kill();
    }
    let _ = child.wait();
}

fn record_exit(exited: &Mutex<Option<Option<i32>>>, reported: &AtomicBool, events: &dyn HostEvents, code: Option<i32>) {
    *exited.lock().unwrap() = Some(code);
    if !reported.swap(true, Ordering::SeqCst) {
        events.exited(code);
    }
}

impl HostProcess {
    /// Start the Host and wait until it is ready.
    pub fn start(command: &HostCommand, events: Arc<dyn HostEvents>) -> Result<Self> {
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
        if let Some(cwd) = &command.cwd {
            process.current_dir(cwd);
        }
        hide(&mut process);
        let mut child = process.spawn().with_context(|| localized(&format!("无法启动 {}", command.program.display()), &format!("Starting {}", command.program.display())))?;
        contain(&child);
        let stdin = Arc::new(Mutex::new(child.stdin.take()));
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        let pending: Pending = Arc::default();
        let exited = Arc::new(Mutex::new(None));
        let exit_reported = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::channel::<Result<HostReady>>();
        let child = Arc::new(Mutex::new(child));

        let spawn_stderr = {
            let events = events.clone();
            thread::Builder::new().name("host-stderr".into()).spawn(move || {
                let mut reader = BufReader::new(stderr);
                let mut line = Vec::new();
                while reader.read_until(b'\n', &mut line).map(|n| n > 0).unwrap_or(false) {
                    events.diagnostic(String::from_utf8_lossy(&line).trim_end());
                    line.clear();
                }
            })
        };
        if let Err(error) = spawn_stderr {
            terminate_child(&mut child.lock().unwrap());
            return Err(error.into());
        }
        let spawn_control = {
            let events = events.clone();
            let stdin = stdin.clone();
            let pending = pending.clone();
            // An SSH Host runs on another computer: this computer's loopback services are not its to look at.
            let local = crate::ssh::host_of(command).is_none() && !is_ssh_program(&command.program);
            thread::Builder::new().name("host-control".into()).spawn(move || {
                read_control(stdout, &stdin, &pending, &ready_tx, &events, local);
            })
        };
        if let Err(error) = spawn_control {
            terminate_child(&mut child.lock().unwrap());
            return Err(error.into());
        }

        let deadline = Instant::now() + START_DEADLINE;
        let outcome = loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match ready_rx.recv_timeout(left.min(Duration::from_millis(200))) {
                Ok(result) => break result,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    let code = child.lock().unwrap().wait().ok().and_then(|status| status.code());
                    break Err(HostStopped(code).into());
                }
                Err(mpsc::RecvTimeoutError::Timeout) if left.is_zero() => {
                    let seconds = START_DEADLINE.as_secs();
                    break Err(anyhow!(localized(&format!("执行后端在 {seconds} 秒内没有就绪。"), &format!("The execution Host was not ready within {seconds} s."))));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        };
        let wsl = crate::wsl::host_of(command);
        let ssh = crate::ssh::host_of(command);
        let mut started_pid: Option<u32> = None;
        let ready = match outcome.and_then(|ready| {
            started_pid = Some(ready.pid);
            if let Some(port) = command.expected_port
                && ready.port != port
            {
                bail!(localized("远程执行后端没有使用转发的端口。", "The remote execution Host did not use the forwarded port."));
            }
            if command.wait_for_loopback {
                wait_for_loopback(ready.port, deadline)?;
            }
            Ok(ready)
        }) {
            Ok(ready) => ready,
            Err(error) => {
                if let Some(pid) = started_pid {
                    if let Some((distro, host)) = &wsl
                        && let Err(stop_err) = crate::wsl::force_stop(distro, host, pid)
                    {
                        log::warn!("The WSL Host did not stop after failed start: {stop_err:#}");
                    }
                    if let Some(remote) = &ssh
                        && let Err(stop_err) = crate::ssh::force_stop(&remote.target, &remote.host, pid)
                    {
                        log::warn!("The SSH Host did not stop after failed start: {stop_err:#}");
                    }
                }
                terminate_child(&mut child.lock().unwrap());
                return Err(error);
            }
        };

        let host = Self {
            child: child.clone(),
            stdin,
            pending,
            ready,
            exited: exited.clone(),
            stopped: AtomicBool::new(false),
            wsl,
            ssh,
        };
        // Report the exit once, from a thread that only polls the child.
        let child_ref = child;
        if let Err(error) = thread::Builder::new().name("host-exit".into()).spawn(move || {
            loop {
                let status = child_ref.lock().unwrap().try_wait();
                match status {
                    Ok(Some(status)) => {
                        record_exit(&exited, &exit_reported, &*events, status.code());
                        return;
                    }
                    Ok(None) => thread::sleep(Duration::from_millis(250)),
                    Err(_) => return,
                }
            }
        }) {
            host.stop();
            return Err(error.into());
        }
        Ok(host)
    }

    pub fn ready(&self) -> &HostReady {
        &self.ready
    }

    /// Remote SSH target and Host path when this Host runs over SSH.
    pub fn remote_ssh(&self) -> Option<&crate::ssh::RemoteHost> {
        self.ssh.as_ref()
    }

    /// Whether the Host process has ended.
    pub fn has_exited(&self) -> bool {
        self.exited.lock().unwrap().is_some()
    }

    /// Send one control request and wait for the answer with the same id.
    fn request(&self, mut message: Value) -> Result<Value> {
        let id = random_id();
        message["id"] = Value::String(id.clone());
        let (tx, rx) = mpsc::channel();
        self.pending.lock().unwrap().insert(id.clone(), tx);
        if !write_line(&self.stdin, &message) {
            self.pending.lock().unwrap().remove(&id);
            bail!(localized("执行后端控制通道已关闭。", "The execution Host control channel is closed."));
        }
        let answer = rx.recv_timeout(REQUEST_DEADLINE);
        self.pending.lock().unwrap().remove(&id);
        answer.map_err(|_| anyhow!(localized("执行后端没有及时响应。", "The execution Host did not answer in time.")))
    }

    /// Observe whether the Host is busy; `freeze` also stops new work until `resume`.
    pub fn inspect_activity(&self, mode: &str) -> Result<bool> {
        let answer = self.request(json!({ "type": "inspect-activity", "mode": mode }))?;
        let invalid = || anyhow!(localized("执行后端返回的运行状态无效。", "Host activity inspection returned an invalid response."));
        answer.get("active").and_then(Value::as_bool).ok_or_else(invalid)
    }

    fn force_stop_remote(&self) {
        if let Some((distro, host)) = &self.wsl
            && let Err(error) = crate::wsl::force_stop(distro, host, self.ready.pid)
        {
            log::warn!("The WSL Host did not stop: {error:#}");
        }
        if let Some(remote) = &self.ssh
            && let Err(error) = crate::ssh::force_stop(&remote.target, &remote.host, self.ready.pid)
        {
            log::warn!("The SSH Host did not stop: {error:#}");
        }
    }

    /// Ask the Host to stop, and kill it when it has not exited after the grace period.
    pub fn stop(&self) {
        if self.stopped.swap(true, Ordering::SeqCst) {
            return;
        }
        // If `wsl.exe` or `ssh.exe` died unexpectedly before `stop()`, the remote Host may still be alive.
        if self.has_exited() {
            self.force_stop_remote();
            return;
        }
        write_line(&self.stdin, &json!({ "type": "stop" }));
        self.stdin.lock().unwrap().take();
        let deadline = Instant::now() + STOP_GRACE;
        while Instant::now() < deadline {
            if self.has_exited() {
                return;
            }
            if let Ok(Some(status)) = self.child.lock().unwrap().try_wait() {
                *self.exited.lock().unwrap() = Some(status.code());
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
        self.force_stop_remote();
        let mut child = self.child.lock().unwrap();
        terminate_child(&mut child);
        let code = child.try_wait().ok().flatten().and_then(|status| status.code());
        *self.exited.lock().unwrap() = Some(code);
    }
}

impl Drop for HostProcess {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Whether `program` is the `ssh` client, whose Host runs on another computer.
fn is_ssh_program(program: &std::path::Path) -> bool {
    program.file_stem().is_some_and(|stem| stem.eq_ignore_ascii_case("ssh"))
}

/// Run a control-channel responder on a bounded pool of short-lived threads without ever panicking on spawn failure.
fn dispatch_worker(active: &Arc<AtomicUsize>, task: impl FnOnce() + Send + 'static) {
    let prev = active.fetch_add(1, Ordering::AcqRel);
    if prev >= MAX_CONTROL_WORKERS {
        active.fetch_sub(1, Ordering::AcqRel);
        task();
        return;
    }
    let counter = active.clone();
    let spawned = thread::Builder::new().name("host-control-reply".into()).spawn(move || {
        struct Release(Arc<AtomicUsize>);
        impl Drop for Release {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::AcqRel);
            }
        }
        let _guard = Release(counter);
        task();
    });
    if let Err(error) = spawned {
        active.fetch_sub(1, Ordering::AcqRel);
        log::warn!("Control reply thread could not start: {error}");
    }
}

// Windows file locks and Linux flock on a WSL mount need not share a lock domain. All
// local Hosts of a desktop pass through the same carrier. The guard belongs to the
// reader of that Host's pipe, so EOF also frees it after a crash.
static STATE_WRITER: Mutex<()> = Mutex::new(());

#[derive(Default)]
struct SharedWrite<'a>(Option<(String, std::sync::MutexGuard<'a, ()>)>);

impl<'a> SharedWrite<'a> {
    fn acquire(&mut self, lock: &'a Mutex<()>, lease: &str) -> bool {
        if lease.is_empty() || lease.len() > 64 || self.0.is_some() { return false; }
        let guard = match lock.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::WouldBlock) => return false,
            Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
        };
        self.0 = Some((lease.to_owned(), guard));
        true
    }

    fn release(&mut self, lease: &str) {
        if self.0.as_ref().is_some_and(|(id, _)| id == lease) { self.0 = None; }
    }
}

/// Answers the Host's control messages. `local`: the Host runs on this computer and may drive the preview window,
/// which opens this computer's loopback addresses; a remote Host is refused, whatever it asks.
fn read_control<W: Write + Send + 'static>(
    stdout: impl Read,
    stdin: &Arc<Mutex<Option<W>>>,
    pending: &Pending,
    ready: &mpsc::Sender<Result<HostReady>>,
    events: &Arc<dyn HostEvents>,
    local: bool,
) {
    let mut reader = BufReader::new(stdout);
    let mut raw = Vec::new();
    let mut announced = false;
    let mut shared = SharedWrite::default();
    let active_workers = Arc::new(AtomicUsize::new(0));
    while reader.read_until(b'\n', &mut raw).map(|n| n > 0).unwrap_or(false) {
        let line = String::from_utf8_lossy(&raw).trim_end_matches(['\r', '\n']).to_owned();
        raw.clear();
        let Some(body) = line.strip_prefix("RAINY_CONTROL ") else {
            events.diagnostic(&line);
            continue;
        };
        let Ok(message) = serde_json::from_str::<Value>(body) else {
            if !announced {
                let _ = ready.send(Err(anyhow!(localized("执行后端发来的控制消息无效。", "The execution Host sent an invalid control message."))));
            }
            continue;
        };
        let kind = message.get("type").and_then(Value::as_str).unwrap_or_default();
        let id = message.get("id").and_then(Value::as_str).map(str::to_owned);
        match (kind, id) {
            ("ready", _) if !announced => {
                announced = true;
                let _ = ready.send(parse_ready(&message));
            }
            ("fatal", _) if !announced => {
                announced = true;
                let text = message.get("message").and_then(Value::as_str).map_or_else(|| localized("执行后端启动失败。", "Host startup failed."), str::to_owned);
                let _ = ready.send(Err(anyhow!(text)));
            }
            ("credential-key", Some(id)) => {
                let (events, stdin) = (events.clone(), stdin.clone());
                dispatch_worker(&active_workers, move || {
                    let key = events.credential_key();
                    write_line(&stdin, &json!({ "type": "reply", "id": id, "key": key, "sharedWrite": local }));
                });
            }
            ("shared-write", Some(id)) => {
                let lease = message["lease"].as_str().unwrap_or_default();
                let granted = local && shared.acquire(&STATE_WRITER, lease);
                if !write_line(stdin, &json!({ "type": "reply", "id": id, "granted": granted })) && granted {
                    shared.release(lease);
                }
            }
            ("shared-release", _) if local => shared.release(message["lease"].as_str().unwrap_or_default()),
            ("system-proxy", Some(id)) => {
                let url = message.get("url").and_then(Value::as_str).unwrap_or_default().to_owned();
                let (events, stdin) = (events.clone(), stdin.clone());
                dispatch_worker(&active_workers, move || {
                    let lower = url.to_ascii_lowercase();
                    let proxy = if lower.starts_with("http://") || lower.starts_with("https://") { events.system_proxy(&url) } else { None };
                    write_line(&stdin, &json!({ "type": "reply", "id": id, "url": proxy }));
                });
            }
            ("preview", Some(id)) if !local => {
                let error = localized("预览窗口只能由这台电脑上的执行后端打开。", "The preview window is only available to a Host on this computer.");
                write_line(stdin, &json!({ "type": "reply", "id": id, "answer": { "error": error } }));
            }
            ("preview", Some(id)) => {
                let command = message.get("command").filter(|value| value.is_object()).cloned().unwrap_or_else(|| json!({}));
                let (events, stdin) = (events.clone(), stdin.clone());
                dispatch_worker(&active_workers, move || {
                    let answer = events.preview(command);
                    write_line(&stdin, &json!({ "type": "reply", "id": id, "answer": answer }));
                });
            }
            ("activity", Some(id)) => {
                if let Some(waiting) = pending.lock().unwrap().remove(&id) {
                    let _ = waiting.send(message);
                }
            }
            _ => {}
        }
    }
}

/// WSL and SSH can report readiness before Windows loopback forwarding accepts connections.
fn wait_for_loopback(port: u16, deadline: Instant) -> Result<()> {
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let timeout = left.min(Duration::from_secs(2)).max(Duration::from_millis(50));
        match TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), timeout) {
            Ok(_) => return Ok(()),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::TimedOut | std::io::ErrorKind::ConnectionReset
                ) && Instant::now() < deadline =>
            {
                thread::sleep(Duration::from_millis(100));
            }
            Err(error) => return Err(error).context(localized("无法通过本机回环地址连接执行后端。", "The execution Host is not reachable on this computer's loopback address.")),
        }
    }
}

fn random_id() -> String {
    let mut bytes = [0u8; 16];
    crate::text::fill_random(&mut bytes).expect("system random source");
    crate::text::hex(&bytes)
}

#[cfg(test)]
mod tests {
    use ::core::prelude::v1::test;

    use super::*;

    #[test]
    fn carrier_serializes_local_writers_without_blocking_the_control_reader() {
        let lock = Mutex::new(());
        let mut windows = SharedWrite::default();
        let mut wsl = SharedWrite::default();
        assert!(windows.acquire(&lock, "w"));
        assert!(!wsl.acquire(&lock, "l"));
        windows.release("stale");
        assert!(!wsl.acquire(&lock, "l"));
        windows.release("w");
        assert!(wsl.acquire(&lock, "l"));
        drop(wsl);
        assert!(windows.acquire(&lock, "next"));
    }

    #[test]
    fn remote_hosts_cannot_reserve_the_desktop_writer() {
        let request = b"RAINY_CONTROL {\"type\":\"shared-write\",\"id\":\"1\",\"lease\":\"try\"}\n";
        let events: Arc<dyn HostEvents> = Arc::new(PreviewEvents::default());
        let stdin = Arc::new(Mutex::new(Some(Vec::<u8>::new())));
        let (ready, _) = mpsc::channel();
        read_control(&request[..], &stdin, &Pending::default(), &ready, &events, false);
        let written = stdin.lock().unwrap().take().unwrap();
        let reply: Value = serde_json::from_slice(written.trim_ascii()).unwrap();
        assert_eq!(reply["granted"], false);
    }

    #[derive(Default)]
    struct PreviewEvents(std::sync::atomic::AtomicBool);

    impl HostEvents for PreviewEvents {
        fn preview(&self, _command: Value) -> Value {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            json!({ "ok": true })
        }
    }

    #[test]
    fn a_remote_host_cannot_drive_the_preview_window() {
        let request = b"RAINY_CONTROL {\"type\":\"preview\",\"id\":\"p1\",\"command\":{\"action\":\"open\",\"url\":\"http://127.0.0.1:8888/\"}}\n";
        let opened = Arc::new(PreviewEvents::default());
        let events: Arc<dyn HostEvents> = opened.clone();
        let stdin = Arc::new(Mutex::new(Some(Vec::<u8>::new())));
        let (ready, _) = mpsc::channel();
        read_control(&request[..], &stdin, &Pending::default(), &ready, &events, false);
        assert!(!opened.0.load(std::sync::atomic::Ordering::SeqCst), "a remote Host reached the preview window");
        let written = stdin.lock().unwrap().take().unwrap();
        let reply: Value = serde_json::from_slice(written.trim_ascii()).unwrap();
        assert_eq!((reply["type"].as_str(), reply["id"].as_str()), (Some("reply"), Some("p1")));
        assert!(reply["answer"]["error"].is_string());
    }

    #[test]
    fn fatal_message_marks_announced_so_later_ready_is_ignored() {
        let stream = b"RAINY_CONTROL {\"type\":\"fatal\",\"message\":\"boom\"}\nRAINY_CONTROL {\"type\":\"ready\",\"protocol\":1,\"url\":\"http://127.0.0.1:4310/\",\"pid\":7,\"home\":\"/h\"}\n";
        let events: Arc<dyn HostEvents> = Arc::new(PreviewEvents::default());
        let stdin = Arc::new(Mutex::new(Some(Vec::<u8>::new())));
        let (ready_tx, ready_rx) = mpsc::channel();
        read_control(&stream[..], &stdin, &Pending::default(), &ready_tx, &events, true);
        let first = ready_rx.try_recv().unwrap();
        assert!(first.is_err());
        assert!(ready_rx.try_recv().is_err());
    }

    #[test]
    fn git_config_keys_reach_the_host_but_credentials_do_not() {
        assert!(inheritable("GIT_CONFIG_KEY_0") && inheritable("GIT_CONFIG_COUNT") && inheritable("GIT_CONFIG_VALUE_0"));
        assert!(!inheritable("GIT_CONFIG_KEY_X") && !inheritable("OPENAI_API_KEY") && !inheritable("GH_TOKEN") && !inheritable("NODE_OPTIONS"));
    }

    #[test]
    fn the_ssh_client_is_recognized_by_name() {
        assert!(is_ssh_program(std::path::Path::new(r"C:\Windows\System32\OpenSSH\ssh.exe")) || !cfg!(windows));
        assert!(is_ssh_program(std::path::Path::new("/usr/bin/ssh")));
        assert!(!is_ssh_program(std::path::Path::new("wsl.exe")) && !is_ssh_program(std::path::Path::new("rainy-host.exe")));
    }

    #[test]
    fn accepts_only_loopback_readiness() {
        let ready = parse_ready(&json!({"protocol": 1, "url": "http://127.0.0.1:4310/?token=abc", "pid": 7, "home": "C:\\Users\\a\\h"})).unwrap();
        assert_eq!((ready.port, ready.pid), (4310, 7));
        assert!(parse_ready(&json!({"protocol": 1, "url": "http://127.0.0.1:4310/", "pid": 7, "home": "/home/a/.rainy-agent"})).is_ok());
        for bad in [
            json!({"protocol": 2, "url": "http://127.0.0.1:1/", "pid": 7, "home": "/h"}),
            json!({"protocol": 1, "url": "http://localhost:1/", "pid": 7, "home": "/h"}),
            json!({"protocol": 1, "url": "http://127.0.0.1:1@evil/", "pid": 7, "home": "/h"}),
            json!({"protocol": 1, "url": "http://127.0.0.1:0/", "pid": 7, "home": "/h"}),
            json!({"protocol": 1, "url": "http://127.0.0.1:1/", "pid": 0, "home": "/h"}),
            json!({"protocol": 1, "url": "http://127.0.0.1:1/", "pid": 7, "home": "relative"}),
        ] {
            assert!(parse_ready(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn an_early_stop_is_told_apart_from_other_failures() {
        let error = anyhow::Error::from(HostStopped(Some(3))).context("starting");
        assert!(error.downcast_ref::<HostStopped>().is_some_and(|stopped| stopped.0 == Some(3)));
        assert!(format!("{error:#}").contains('3'));
        assert!(anyhow!("other").downcast_ref::<HostStopped>().is_none());
    }

    #[test]
    fn scrubs_secret_variables() {
        assert!(inheritable("PATH"));
        assert!(!inheritable("DEEPSEEK_API_KEY"));
        assert!(!inheritable("github_token"));
        assert!(!inheritable("NODE_OPTIONS"));
        assert!(inheritable("NODE_ENV"));
    }
}
