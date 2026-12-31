//! Child processes with whole-tree termination on Windows and Linux (3.x `process.ts`).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::process::{Child, Command};

use crate::locale::l;

/// Whether an environment name looks like a credential or internal Host variable; such variables are never inherited by
/// child processes. `GIT_CONFIG_KEY_<n>` names a configuration key, not a credential: dropping it while
/// `GIT_CONFIG_COUNT` and `GIT_CONFIG_VALUE_<n>` stay makes every `git` command fail with "missing config key".
pub fn sensitive(name: &str) -> bool {
    let upper = name.to_uppercase();
    if upper.strip_prefix("GIT_CONFIG_KEY_").is_some_and(|index| !index.is_empty() && index.bytes().all(|byte| byte.is_ascii_digit())) {
        return false;
    }
    if upper == "PWD" || upper == "OLDPWD" || upper == "SSH_AUTH_SOCK" {
        return false;
    }
    if upper.starts_with("RAINY_") {
        return upper != "RAINY_PHP_EXTENSION_DIR";
    }
    if ["KEY", "PASSWORD", "SECRET", "TOKEN", "CREDENTIAL", "COOKIE"].iter().any(|word| upper.contains(word)) {
        return true;
    }
    upper
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|part| matches!(part, "AUTH" | "AUTHORIZATION" | "OAUTH" | "PASS" | "PASSWD" | "PWD" | "PGPASS" | "CRED" | "CREDS"))
}

/// The Host's environment without credential-shaped variables.
pub fn scrubbed_env() -> BTreeMap<OsString, OsString> {
    std::env::vars_os().filter(|(name, _)| !sensitive(&name.to_string_lossy())).collect()
}

/// The environment of a child: the scrubbed Host environment with `overlay` on top. On Windows, names compare without
/// case, so an overlay's `PATH` replaces the inherited `Path`.
pub fn child_env(overlay: &BTreeMap<String, String>) -> BTreeMap<OsString, OsString> {
    let mut env = scrubbed_env();
    for (name, value) in overlay {
        if cfg!(windows) {
            env.retain(|known, _| !known.to_string_lossy().eq_ignore_ascii_case(name));
        }
        env.insert(name.into(), value.into());
    }
    env
}

/// The text of a program's output. On Windows, output that is not UTF-8, such as messages of programs that ignore the
/// UTF-8 console setting on a Chinese system, is read in the console's code page.
pub fn console_text(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) if cfg!(windows) => match legacy_encoding() {
            Some(encoding) => encoding.decode(bytes).0.into_owned(),
            None => String::from_utf8_lossy(bytes).into_owned(),
        },
        Err(_) => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// The encoding of the console's OEM code page when it is one of the East Asian multi-byte pages.
pub fn legacy_encoding() -> Option<&'static encoding_rs::Encoding> {
    #[cfg(windows)]
    {
        // SAFETY: no arguments; returns the code page number.
        let page = unsafe { windows_sys::Win32::Globalization::GetOEMCP() };
        match page {
            936 => Some(encoding_rs::GBK),
            950 => Some(encoding_rs::BIG5),
            932 => Some(encoding_rs::SHIFT_JIS),
            949 => Some(encoding_rs::EUC_KR),
            _ => None,
        }
    }
    #[cfg(not(windows))]
    None
}

/// The program could not be found on PATH.
pub fn executable_missing(command: &str) -> crate::error::HostError {
    crate::error::HostError::other(l(
        &format!("找不到可执行程序：{command}。请在 设置 → 运行环境 中选择或准备它。"),
        &format!("Executable not found: {command}. Choose or prepare it in Settings → Runtime."),
    ))
}

fn path_value(env: &BTreeMap<OsString, OsString>) -> OsString {
    env.iter().find(|(name, _)| if cfg!(windows) { name.to_string_lossy().eq_ignore_ascii_case("PATH") } else { name.as_os_str() == "PATH" }).map(|(_, value)| value.clone()).unwrap_or_default()
}

fn executable(path: &Path) -> bool {
    let Ok(info) = std::fs::metadata(path) else { return false };
    if !info.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        info.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    true
}

/// Find a program the way the platform's shell would, on the PATH of `env` (the Host's when `None`).
pub fn resolve_executable(command: &str, env: Option<&BTreeMap<OsString, OsString>>) -> Option<PathBuf> {
    let own;
    let env = match env {
        Some(env) => env,
        None => {
            own = scrubbed_env();
            &own
        }
    };
    // Windows runs a file only by a PATHEXT extension: a bare `npx` is `npx.cmd`, never Node's extensionless shell
    // script beside it; a name that already ends in such an extension is taken as it is.
    let extensions: Vec<String> = if cfg!(windows) {
        let pathext = env.iter().find(|(name, _)| name.to_string_lossy().eq_ignore_ascii_case("PATHEXT")).map(|(_, value)| value.to_string_lossy().into_owned());
        let known: Vec<String> = pathext.unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".into()).split(';').filter(|ext| !ext.is_empty()).map(str::to_lowercase).collect();
        let named = Path::new(command).extension().is_some_and(|ext| known.contains(&format!(".{}", ext.to_string_lossy().to_lowercase())));
        if named { vec![String::new()] } else { known }
    } else {
        vec![String::new()]
    };
    let with = |base: &Path, ext: &str| -> PathBuf {
        let mut text = base.as_os_str().to_owned();
        text.push(ext);
        PathBuf::from(text)
    };
    let direct = Path::new(command).is_absolute() || command.contains('/') || (cfg!(windows) && command.contains('\\'));
    if direct {
        return extensions.iter().map(|ext| with(Path::new(command), ext)).find(|path| executable(path));
    }
    for directory in std::env::split_paths(&path_value(env)) {
        if directory.as_os_str().is_empty() {
            continue;
        }
        let directory = PathBuf::from(directory.to_string_lossy().trim_matches('"'));
        for ext in &extensions {
            let candidate = with(&directory.join(command), ext);
            if executable(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

/// The PowerShell of commands and terminals on Windows: an explicit path, the Windows basic component's PowerShell 7,
/// Program Files, PATH, and finally the Windows PowerShell 5.1 every installation has. `true` for PowerShell 7+.
pub fn resolve_powershell(configured: Option<&Path>, component: Option<&Path>) -> (PathBuf, bool) {
    let mut candidates: Vec<PathBuf> = configured.into_iter().chain(component).map(Path::to_path_buf).collect();
    let program_files = std::env::var_os("ProgramFiles").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
    candidates.push(program_files.join("PowerShell").join("7").join("pwsh.exe"));
    if let Some(path) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&path).filter(|entry| !entry.as_os_str().is_empty()).map(|entry| PathBuf::from(entry.to_string_lossy().trim_matches('"')).join("pwsh.exe")));
    }
    // symlink_metadata sees the Microsoft Store execution alias, which metadata reports as inaccessible.
    if let Some(found) = candidates.into_iter().find(|candidate| std::fs::symlink_metadata(candidate).is_ok()) {
        let core = !found.file_name().is_some_and(|name| name.eq_ignore_ascii_case("powershell.exe"));
        return (found, core);
    }
    let root = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    (root.join("System32").join("WindowsPowerShell").join("v1.0").join("powershell.exe"), false)
}

/// A command ready to start: no shell, a hidden window on Windows, its own process group on Linux.
pub fn command(program: impl AsRef<std::ffi::OsStr>, args: &[impl AsRef<std::ffi::OsStr>], cwd: &Path, env: &BTreeMap<OsString, OsString>) -> Command {
    let mut command = Command::new(program);
    command.args(args).current_dir(cwd).env_clear().envs(env).kill_on_drop(false);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    command.process_group(0);
    command
}

/// Start a program with piped output and, when `stdin`, piped input.
pub fn spawn(program: impl AsRef<std::ffi::OsStr>, args: &[impl AsRef<std::ffi::OsStr>], cwd: &Path, env: &BTreeMap<OsString, OsString>, stdin: bool) -> std::io::Result<Child> {
    let mut command = command(program, args, cwd, env);
    command.stdin(if stdin { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
    let child = command.spawn()?;
    contain_child(&child);
    Ok(child)
}

/// An isolated Windows Job Object with `KILL_ON_JOB_CLOSE` so one operation's entire process tree (including detached
/// grandchildren holding inherited pipes) terminates cleanly on `terminate()`, drop, or Host exit.
#[cfg(windows)]
pub struct ProcessJob {
    handle: usize,
}

#[cfg(windows)]
impl ProcessJob {
    pub fn new() -> Option<Self> {
        Self::create(true)
    }

    /// Job object without `KILL_ON_JOB_CLOSE`: explicit `terminate()` kills the entire process tree, while closing
    /// the handle after a clean exit leaves detached descendants (such as a browser opened for OAuth) untouched.
    pub fn new_manual() -> Option<Self> {
        Self::create(false)
    }

    fn create(kill_on_close: bool) -> Option<Self> {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::JobObjects::{
            CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
        };
        // SAFETY: unnamed non-inheritable job configured with plain POD limits.
        let job = unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return None;
            }
            if kill_on_close {
                let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let size = std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32;
                if SetInformationJobObject(job, JobObjectExtendedLimitInformation, (&raw const limits).cast(), size) == 0 {
                    CloseHandle(job);
                    return None;
                }
            }
            job
        };
        Some(Self { handle: job as usize })
    }

    pub fn assign_handle(&self, process: windows_sys::Win32::Foundation::HANDLE) -> bool {
        use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
        if self.handle == 0 || process.is_null() {
            return false;
        }
        // SAFETY: both handles are valid for the duration of this call.
        unsafe { AssignProcessToJobObject(self.handle as windows_sys::Win32::Foundation::HANDLE, process) != 0 }
    }

    pub fn assign_child(&self, child: &Child) -> bool {
        child.raw_handle().is_some_and(|handle| self.assign_handle(handle as windows_sys::Win32::Foundation::HANDLE))
    }

    pub fn assign_pid(&self, pid: u32) -> bool {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE};
        if pid == 0 {
            return false;
        }
        // SAFETY: opens the process with minimal rights needed by AssignProcessToJobObject, then closes the handle.
        unsafe {
            let handle = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
            if handle.is_null() {
                return false;
            }
            let ok = self.assign_handle(handle);
            CloseHandle(handle);
            ok
        }
    }

    pub fn terminate(&self) {
        use windows_sys::Win32::System::JobObjects::TerminateJobObject;
        if self.handle != 0 {
            // SAFETY: valid job handle owned by `self`.
            unsafe {
                TerminateJobObject(self.handle as windows_sys::Win32::Foundation::HANDLE, 1);
            }
        }
    }
}

#[cfg(windows)]
impl Drop for ProcessJob {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        if self.handle != 0 {
            // SAFETY: valid job handle owned exclusively by `self`.
            unsafe {
                CloseHandle(self.handle as windows_sys::Win32::Foundation::HANDLE);
            }
            self.handle = 0;
        }
    }
}

#[cfg(not(windows))]
pub struct ProcessJob;

#[cfg(not(windows))]
impl ProcessJob {
    pub fn new() -> Option<Self> {
        None
    }

    pub fn new_manual() -> Option<Self> {
        None
    }

    pub fn assign_child(&self, _child: &Child) -> bool {
        false
    }

    pub fn assign_pid(&self, _pid: u32) -> bool {
        false
    }

    pub fn terminate(&self) {}
}

#[cfg(windows)]
fn host_job() -> Option<&'static ProcessJob> {
    static JOB: std::sync::OnceLock<Option<ProcessJob>> = std::sync::OnceLock::new();
    JOB.get_or_init(ProcessJob::new).as_ref()
}

/// Bind a spawned child process (and its descendants) to the Host's `KILL_ON_JOB_CLOSE` job on Windows.
pub fn contain_child(child: &Child) {
    #[cfg(windows)]
    if let Some(job) = host_job() {
        let _ = job.assign_child(child);
    }
    #[cfg(not(windows))]
    let _ = child;
}

/// Bind a process by PID to the Host's `KILL_ON_JOB_CLOSE` job on Windows (for PTY children spawned via `portable-pty`).
pub fn contain_pid(pid: u32) {
    #[cfg(windows)]
    if let Some(job) = host_job() {
        let _ = job.assign_pid(pid);
    }
    #[cfg(not(windows))]
    let _ = pid;
}

#[cfg(windows)]
async fn taskkill(pid: u32, force: bool) {
    let mut args = vec!["/PID".to_owned(), pid.to_string(), "/T".to_owned()];
    if force {
        args.push("/F".into());
    }
    let mut command = Command::new("taskkill.exe");
    command.args(&args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
    let _ = command.status().await;
}

#[cfg(any(unix, test))]
fn valid_signal_pid(pid: u32) -> Option<i32> {
    (pid > 1 && pid <= i32::MAX as u32).then_some(pid as i32)
}

#[cfg(unix)]
fn signal_group(pid: u32, signal: i32) {
    let Some(pid) = valid_signal_pid(pid) else { return };
    // SAFETY: plain signal delivery; a negative pid names the process group the child leads.
    unsafe {
        if libc::kill(-pid, signal) != 0 {
            libc::kill(pid, signal);
        }
    }
}

#[cfg(unix)]
fn signal_group_only(pid: u32, signal: i32) {
    let Some(pid) = valid_signal_pid(pid) else { return };
    // SAFETY: signals only the process group after the leader has been reaped, never an arbitrary reused pid.
    unsafe {
        let _ = libc::kill(-pid, signal);
    }
}

/// Stop a process and everything it started: a polite request first, the forced stop after `grace` unless the process
/// exited by then. On Linux the process must lead its own group, as [`command`] arranges.
pub async fn kill_tree(child: &mut Child, grace: Duration) {
    let Some(pid) = child.id() else { return };
    #[cfg(windows)]
    {
        // Console programs ignore the polite request, so the forced stop follows after the grace period either way.
        taskkill(pid, false).await;
        if tokio::time::timeout(grace, child.wait()).await.is_err() {
            taskkill(pid, true).await;
            let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
        }
    }
    #[cfg(unix)]
    {
        signal_group(pid, libc::SIGTERM);
        let exited = tokio::time::timeout(grace, child.wait()).await.is_ok();
        if exited {
            signal_group_only(pid, libc::SIGKILL);
        } else {
            signal_group(pid, libc::SIGKILL);
            let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
        }
    }
}

/// Stop a process tree by id, when only the id is known (a terminal's shell).
pub async fn kill_pid_tree(pid: u32) {
    #[cfg(windows)]
    taskkill(pid, true).await;
    #[cfg(unix)]
    {
        signal_group(pid, libc::SIGTERM);
        tokio::time::sleep(Duration::from_millis(500)).await;
        signal_group_only(pid, libc::SIGKILL);
    }
}

/// Exit code and signal of a finished process, as the page shows them.
pub fn outcome(status: &std::process::ExitStatus) -> (Option<i32>, Option<String>) {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;
        if let Some(signal) = status.signal() {
            let name = match signal {
                libc::SIGTERM => "SIGTERM",
                libc::SIGKILL => "SIGKILL",
                libc::SIGINT => "SIGINT",
                libc::SIGHUP => "SIGHUP",
                libc::SIGSEGV => "SIGSEGV",
                libc::SIGABRT => "SIGABRT",
                _ => "SIGNAL",
            };
            return (None, Some(name.to_owned()));
        }
    }
    (status.code(), None)
}

/// Ensures a spawned child tree is killed if the owning future is dropped mid-flight.
struct ChildCleanup {
    pid: Option<u32>,
    job: Option<ProcessJob>,
    armed: bool,
}

impl ChildCleanup {
    fn new(child: &Child) -> Self {
        // Use a manual-terminate job so `disarm()` on a clean exit never kills surviving detached descendants
        // (e.g. a browser opened by interactive CLI sign-in), while timeout/cancel/drop still terminate the tree.
        let job = ProcessJob::new_manual();
        if let Some(job) = job.as_ref() {
            let _ = job.assign_child(child);
        }
        Self { pid: child.id(), job, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ChildCleanup {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Some(job) = self.job.as_ref() {
            job.terminate();
        }
        #[cfg(unix)]
        if let Some(pid) = self.pid {
            signal_group(pid, libc::SIGKILL);
        }
        #[cfg(not(unix))]
        let _ = self.pid;
    }
}

/// Run a program to completion; output past `limit` bytes per stream is dropped.
pub async fn run(program: impl AsRef<std::ffi::OsStr>, args: &[impl AsRef<std::ffi::OsStr>], cwd: &Path, env: &BTreeMap<OsString, OsString>, limit: usize, timeout: Option<Duration>) -> std::io::Result<Output> {
    let captured = run_captured(program, args, cwd, env, limit, timeout, None).await?;
    if captured.timed_out {
        return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "The program did not finish in time."));
    }
    Ok(Output { code: captured.code, success: captured.success, stdout: captured.stdout, stderr: captured.stderr })
}

/// Run a program with optional timeout and cancellation, preserving any stdout/stderr captured before a timeout or
/// cancellation so callers can distinguish auth prompts from silent hangs.
pub async fn run_captured(
    program: impl AsRef<std::ffi::OsStr>,
    args: &[impl AsRef<std::ffi::OsStr>],
    cwd: &Path,
    env: &BTreeMap<OsString, OsString>,
    limit: usize,
    timeout: Option<Duration>,
    cancel: Option<&tokio_util::sync::CancellationToken>,
) -> std::io::Result<CapturedOutput> {
    let mut child = spawn(program, args, cwd, env, false)?;
    let mut cleanup = ChildCleanup::new(&child);
    let (stdout, stderr) = (child.stdout.take().expect("piped"), child.stderr.take().expect("piped"));
    let out_buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let err_buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let work = async {
        let ((), (), status) = tokio::join!(
            read_limited_into(stdout, limit, out_buf.clone()),
            read_limited_into(stderr, limit, err_buf.clone()),
            child.wait(),
        );
        status
    };
    enum Outcome {
        Done(std::io::Result<std::process::ExitStatus>),
        TimedOut,
        Cancelled,
    }
    let outcome = match (timeout, cancel) {
        (Some(limit), Some(token)) => tokio::select! {
            biased;
            () = token.cancelled() => Outcome::Cancelled,
            status = work => Outcome::Done(status),
            () = tokio::time::sleep(limit) => Outcome::TimedOut,
        },
        (Some(limit), None) => tokio::select! {
            status = work => Outcome::Done(status),
            () = tokio::time::sleep(limit) => Outcome::TimedOut,
        },
        (None, Some(token)) => tokio::select! {
            biased;
            () = token.cancelled() => Outcome::Cancelled,
            status = work => Outcome::Done(status),
        },
        (None, None) => Outcome::Done(work.await),
    };
    let take = |buf: &std::sync::Arc<std::sync::Mutex<Vec<u8>>>| std::mem::take(&mut *buf.lock().unwrap_or_else(|e| e.into_inner()));
    match outcome {
        Outcome::Done(status) => {
            cleanup.disarm();
            let status = status?;
            Ok(CapturedOutput { code: status.code(), success: status.success(), timed_out: false, cancelled: false, stdout: take(&out_buf), stderr: take(&err_buf) })
        }
        Outcome::TimedOut | Outcome::Cancelled => {
            if let Some(job) = cleanup.job.as_ref() {
                job.terminate();
            }
            kill_tree(&mut child, Duration::from_millis(500)).await;
            cleanup.disarm();
            let timed_out = matches!(outcome, Outcome::TimedOut);
            Ok(CapturedOutput { code: None, success: false, timed_out, cancelled: !timed_out, stdout: take(&out_buf), stderr: take(&err_buf) })
        }
    }
}

async fn read_limited_into(mut stream: impl tokio::io::AsyncRead + Unpin, limit: usize, out: std::sync::Arc<std::sync::Mutex<Vec<u8>>>) {
    use tokio::io::AsyncReadExt as _;
    let mut buffer = [0u8; 16384];
    loop {
        match stream.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                if let Ok(mut kept) = out.lock() {
                    let room = limit.saturating_sub(kept.len());
                    if room > 0 {
                        kept.extend_from_slice(&buffer[..read.min(room)]);
                    }
                }
            }
        }
    }
}

/// Everything a stream yields, keeping the first `limit` bytes.
pub async fn read_limited(mut stream: impl tokio::io::AsyncRead + Unpin, limit: usize) -> Vec<u8> {
    use tokio::io::AsyncReadExt as _;
    let mut kept = Vec::new();
    let mut buffer = [0u8; 16384];
    loop {
        match stream.read(&mut buffer).await {
            Ok(0) | Err(_) => break kept,
            Ok(read) => {
                let room = limit.saturating_sub(kept.len());
                kept.extend_from_slice(&buffer[..read.min(room)]);
            }
        }
    }
}

pub struct Output {
    pub code: Option<i32>,
    pub success: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

pub struct CapturedOutput {
    pub code: Option<i32>,
    pub success: bool,
    pub timed_out: bool,
    pub cancelled: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_config_keys_are_inherited_but_credentials_are_not() {
        assert!(!sensitive("GIT_CONFIG_KEY_0") && !sensitive("git_config_key_12"));
        assert!(!sensitive("GIT_CONFIG_COUNT") && !sensitive("GIT_CONFIG_VALUE_0"));
        assert!(!sensitive("PWD") && !sensitive("OLDPWD") && !sensitive("SSH_AUTH_SOCK") && !sensitive("CLASSPATH"));
        assert!(!sensitive("RAINY_PHP_EXTENSION_DIR"));
        assert!(sensitive("RAINY_HOME") && sensitive("RAINY_PORT") && sensitive("RAINY_SSH_EXTRA_ENV") && sensitive("RAINY_ADMIN_PASSWORD"));
        assert!(sensitive("GIT_CONFIG_KEY_") && sensitive("GIT_CONFIG_KEY_X") && sensitive("GIT_CONFIG_KEYS"));
        assert!(sensitive("OPENAI_API_KEY") && sensitive("GITHUB_TOKEN") && sensitive("DB_PASSWORD") && sensitive("CLIENT_SECRET"));
        assert!(sensitive("AWS_CREDENTIAL_FILE") && sensitive("HTTP_AUTH") && sensitive("SMTP_PASS") && sensitive("MYSQL_PWD") && sensitive("SESSION_COOKIE"));
    }

    #[test]
    fn signal_pid_rejects_zero_one_and_overflow() {
        assert_eq!(valid_signal_pid(0), None);
        assert_eq!(valid_signal_pid(1), None);
        assert_eq!(valid_signal_pid(u32::MAX), None);
        assert_eq!(valid_signal_pid(i32::MAX as u32 + 1), None);
        assert_eq!(valid_signal_pid(42), Some(42));
    }

    #[cfg(windows)]
    #[test]
    fn bare_names_take_a_pathext_extension_on_windows() {
        let dir = std::env::temp_dir().join(format!("rainy-resolve-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("tool"), "#!/bin/sh\n").unwrap();
        std::fs::write(dir.join("tool.cmd"), "@echo off\r\n").unwrap();
        let env = BTreeMap::from([(OsString::from("PATH"), dir.clone().into_os_string()), (OsString::from("PATHEXT"), OsString::from(".EXE;.CMD"))]);
        assert_eq!(resolve_executable("tool", Some(&env)).map(|path| path.file_name().unwrap().to_ascii_lowercase()), Some("tool.cmd".into()));
        assert_eq!(resolve_executable("tool.cmd", Some(&env)).map(|path| path.file_name().unwrap().to_ascii_lowercase()), Some("tool.cmd".into()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn process_job_terminates_child_and_binds_to_host_job() {
        let job = ProcessJob::new().expect("windows job object");
        let env = scrubbed_env();
        let mut child = command("cmd.exe", &["/c", "ping -n 30 127.0.0.1 >NUL"], &std::env::temp_dir(), &env)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        assert!(job.assign_child(&child));
        job.terminate();
        let status = tokio::time::timeout(Duration::from_secs(3), child.wait()).await.expect("job killed child promptly").unwrap();
        assert!(!status.success());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn manual_process_job_survives_drop_when_disarmed_and_kills_on_terminate() {
        let env = scrubbed_env();
        let mut child = command("cmd.exe", &["/c", "ping -n 30 127.0.0.1 >NUL"], &std::env::temp_dir(), &env)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        {
            let mut cleanup = ChildCleanup::new(&child);
            cleanup.disarm();
        }
        // Closing a disarmed manual job must leave the child alive.
        assert!(child.try_wait().unwrap().is_none(), "disarmed manual job must not kill surviving process");
        // An armed manual job must kill the process on explicit terminate.
        let job = ProcessJob::new_manual().expect("manual job");
        assert!(job.assign_child(&child));
        job.terminate();
        let status = tokio::time::timeout(Duration::from_secs(3), child.wait()).await.expect("terminate killed child").unwrap();
        assert!(!status.success());
    }
}
