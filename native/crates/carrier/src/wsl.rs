//! Running the Linux Host in a WSL distribution (`prepareWsl` in `src/main/main.ts`, `WslHostTransport`).

use std::ffi::OsString;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use serde_json::Value;

use crate::HostCommand;
use crate::locale::localized;
use crate::process_win;

/// Converting paths also waits for a cold VM to start (3.x `wslPaths`).
const PATHS_TIMEOUT: Duration = Duration::from_secs(120);
/// Installing unpacks at most the application layer and the base (3.x `prepareWsl`).
const INSTALL_TIMEOUT: Duration = Duration::from_secs(180);
const PRUNE_TIMEOUT: Duration = Duration::from_secs(600);
const WARM_UP_TIMEOUT: Duration = Duration::from_secs(30);

/// Makes `wsl.exe` write its own messages in UTF-8 rather than UTF-16; Linux programs' output is unaffected, and the
/// variable does not reach the distribution.
const UTF8: (&str, &str) = ("WSL_UTF8", "1");

/// `wsl.exe` with arguments that are never shell-interpolated. A test can set `RAINY_DEV_WSL_HOME` so that everything
/// Rainy keeps in the distribution lives under that folder instead of the user's home.
fn wsl(distro: &str, args: &[&str]) -> Command {
    let mut command = Command::new("wsl.exe");
    command.env(UTF8.0, UTF8.1).args(["--distribution", distro, "--exec"]);
    if let Ok(home) = std::env::var("RAINY_DEV_WSL_HOME") {
        command.args(["env", &format!("HOME={home}")]);
    }
    command.args(args);
    process_win::hide(&mut command);
    command
}

/// Run `command` to completion with its output captured; its entire process tree is stopped after `timeout`.
fn output_within(mut command: Command, timeout: Duration, what: &str) -> Result<Output> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| localized("无法启动 wsl.exe，请确认已安装 WSL。", "wsl.exe could not be started. Make sure WSL is installed."))?;
    process_win::contain(&child);
    let collect = |name: &str, mut pipe: Box<dyn std::io::Read + Send>| {
        std::thread::Builder::new().name(name.into()).spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            bytes
        })
    };
    let stdout = collect("wsl-stdout", Box::new(child.stdout.take().expect("piped stdout")));
    let stderr = collect("wsl-stderr", Box::new(child.stderr.take().expect("piped stderr")));
    let (stdout, stderr) = match (stdout, stderr) {
        (Ok(stdout), Ok(stderr)) => (stdout, stderr),
        (stdout_res, stderr_res) => {
            process_win::kill_process_tree(child.id());
            let _ = child.kill();
            let _ = child.wait();
            if let Ok(handle) = stdout_res {
                let _ = handle.join();
            }
            if let Ok(handle) = stderr_res {
                let _ = handle.join();
            }
            bail!(localized("无法启动 WSL 输出读取线程。", "Starting WSL output reader threads failed."));
        }
    };
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() >= timeout {
            process_win::kill_process_tree(child.id());
            let _ = child.kill();
            let _ = child.wait();
            let _ = stdout.join();
            let _ = stderr.join();
            let seconds = timeout.as_secs();
            bail!(localized(&format!("{what}在 {seconds} 秒内没有完成。"), &format!("{what} did not finish within {seconds} s.")));
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    Ok(Output { status, stdout: stdout.join().unwrap_or_default(), stderr: stderr.join().unwrap_or_default() })
}

/// Decode UTF-16LE bytes using standard library primitives (no `encoding_rs` needed).
fn decode_utf16le(bytes: &[u8]) -> String {
    let (pairs, remainder) = bytes.as_chunks::<2>();
    let mut units = Vec::with_capacity(pairs.len());
    for pair in pairs {
        units.push(u16::from_le_bytes(*pair));
    }
    let mut text = String::from_utf16_lossy(&units);
    if !remainder.is_empty() {
        text.push('\u{FFFD}');
    }
    text
}

/// Output of `wsl.exe`: its own messages in UTF-16LE when an older WSL ignores `WSL_UTF8` (with or without a byte
/// order mark, possibly followed by a Linux program's UTF-8), otherwise UTF-8.
pub fn decode_output(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return decode_utf16le(rest);
    }
    let mut text = String::new();
    let mut rest = bytes;
    while let Some(length) = utf16_line(rest) {
        text.push_str(&decode_utf16le(&rest[..length]));
        rest = &rest[length..];
    }
    text.push_str(&String::from_utf8_lossy(rest));
    text
}

fn is_plausible_cjk_utf16(bytes: &[u8]) -> bool {
    if bytes.is_empty() || !bytes.len().is_multiple_of(2) || std::str::from_utf8(bytes).is_ok() {
        return false;
    }
    let (pairs, _) = bytes.as_chunks::<2>();
    let units: Vec<u16> = pairs.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
    char::decode_utf16(units).all(|decoded| {
        decoded.is_ok_and(|ch| {
            matches!(
                ch,
                '\u{3000}'..='\u{303F}'
                    | '\u{4E00}'..='\u{9FFF}'
                    | '\u{FF00}'..='\u{FFEF}'
                    | '\u{2000}'..='\u{206F}'
            ) || ch.is_ascii_whitespace()
        })
    })
}

/// The length of a leading UTF-16LE line, through its `\n` or to the end.
/// Handles both ASCII-bearing UTF-16LE lines (zero high byte) and pure-Chinese UTF-16LE lines (with or without newline).
fn utf16_line(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < 2 {
        return None;
    }
    let mut has_ascii_u16 = false;
    let (pairs, _) = bytes.as_chunks::<2>();
    for (index, &[low, high]) in pairs.iter().enumerate() {
        match (low, high) {
            (0, 0) => return None,
            (b'\n', 0) => {
                let end = index * 2 + 2;
                let prefix = &bytes[..index * 2];
                // A UTF-16LE newline `\n\0` at an even offset is conclusive unless the prefix is valid NUL-free UTF-8
                // followed by a stray NUL (e.g. a NUL-terminated UTF-8 C string).
                if has_ascii_u16 || prefix.is_empty() || std::str::from_utf8(prefix).is_err() {
                    return Some(end);
                }
                return None;
            }
            (low, 0) if low == b'\r' || low == b'\t' || (0x20..=0x7E).contains(&low) => has_ascii_u16 = true,
            (_, 0) => return None,
            _ => {}
        }
    }
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    (has_ascii_u16 || is_plausible_cjk_utf16(bytes)).then_some(bytes.len())
}

/// What the distribution or `wsl.exe` said about a failure: the last lines of both outputs.
fn said(output: &Output) -> String {
    let text = format!("{}\n{}", decode_output(&output.stderr), decode_output(&output.stdout));
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
    lines[lines.len().saturating_sub(6)..].join("\n")
}

/// A failed `wsl.exe` call explained: a distribution that is gone, a missing `python3`, or what was said.
fn failure(distro: &str, output: &Output, what: &str) -> anyhow::Error {
    let said = said(output);
    if said.contains("WSL_E_DISTRO_NOT_FOUND") {
        return anyhow!(localized(
            &format!("找不到 WSL 发行版 {distro}，它可能已被卸载或改名。请改用 Windows 原生运行，或在设置中选择其他执行环境。"),
            &format!("The WSL distribution {distro} was not found; it may have been removed or renamed. Run on Windows instead, or choose another execution environment in Settings."),
        ));
    }
    if said.contains("execvpe(python3) failed") {
        return anyhow!(localized(
            &format!("WSL 发行版 {distro} 中没有 python3。Rainy 需要它来安装运行环境，请先在该发行版中安装 python3（例如 sudo apt install python3）。"),
            &format!("The WSL distribution {distro} has no python3, which Rainy needs to install its runtime. Install python3 there first (for example sudo apt install python3)."),
        ));
    }
    let code = output.status.code().map_or_else(|| localized("无", "none"), |code| code.to_string());
    anyhow!(localized(&format!("{what}失败（退出代码 {code}）。\n{said}"), &format!("{what} failed (exit code {code}).\n{said}")).trim_end().to_owned())
}

fn checked(output: Output, distro: &str, what: &str) -> Result<String> {
    if !output.status.success() {
        return Err(failure(distro, &output, what));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Start the distribution's VM early with a bounded timeout; the first `wsl.exe` call of a boot can take seconds.
pub fn warm_up(distro: &str) {
    let _ = output_within(wsl(distro, &["true"]), WARM_UP_TIMEOUT, "WSL warm-up");
}

/// Translate Windows paths with one `wsl.exe` call; one absolute Linux path per input.
pub fn linux_paths(distro: &str, paths: &[&Path]) -> Result<Vec<String>> {
    let mut args: Vec<String> = vec!["sh".into(), "-c".into(), r#"for p in "$@"; do wslpath -u "$p"; done"#.into(), "sh".into()];
    args.extend(paths.iter().map(|path| path.display().to_string()));
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let what = localized("WSL 路径转换", "Converting paths for WSL");
    let output = checked(output_within(wsl(distro, &refs), PATHS_TIMEOUT, &what)?, distro, &what)?;
    let lines: Vec<String> = output.lines().map(|line| line.trim_end_matches('\r').to_owned()).filter(|line| !line.is_empty()).collect();
    if lines.len() != paths.len() || !lines.iter().all(|line| line.starts_with('/')) {
        bail!(localized("WSL 没有正确转换路径。", "WSL did not convert the paths correctly."));
    }
    Ok(lines)
}

/// Files of this version's Linux runtime that ship with the desktop.
#[derive(Debug, Clone)]
pub struct RuntimeFiles {
    /// `linux-runtime.json`: digests of the base and the application layer.
    pub metadata: PathBuf,
    /// `linux-app.tar.gz`: the Host, the interface and the small resources; downloaded, so it may not be there yet.
    pub app: PathBuf,
    /// `install-runtime.py`.
    pub installer: PathBuf,
    /// The base archive, when it was downloaded or a development checkout has it.
    pub base: Option<PathBuf>,
}

/// What the installer answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Installed {
    /// The Host is installed: the absolute Linux path of `rainy-host`.
    Ready { host: String },
    /// The base of this version is not installed and no archive was given; download it and try again.
    NeedsArchive,
    /// This version is not installed and its application layer was not given; download it and try again.
    NeedsApp,
}

/// Install (or find) this version's runtime in the distribution (`install-runtime.py BASE APP METADATA`).
pub fn install_runtime(distro: &str, files: &RuntimeFiles) -> Result<Installed> {
    let base = files.base.clone().unwrap_or_else(|| files.metadata.with_file_name("linux-runtime.tar.xz"));
    let paths = linux_paths(distro, &[&base, &files.app, &files.metadata, &files.installer])?;
    let what = localized("在 WSL 中安装 Linux 运行环境", "Installing the Linux runtime in WSL");
    let output = output_within(wsl(distro, &["python3", &paths[3], &paths[0], &paths[1], &paths[2]]), INSTALL_TIMEOUT, &what)?;
    let text = checked(output, distro, &what)?;
    parse_installed(&text)
}

/// Add IDE tools without needing the application archive that startup may already have cleaned up.
pub fn install_tools(distro: &str, files: &RuntimeFiles, base: &Path) -> Result<Installed> {
    let paths = linux_paths(distro, &[base, &files.metadata, &files.installer])?;
    let what = localized("在 WSL 中安装编程工具", "Installing development tools in WSL");
    let output = output_within(wsl(distro, &["python3", &paths[2], "--tools", &paths[0], &paths[1]]), INSTALL_TIMEOUT, &what)?;
    parse_installed(&checked(output, distro, &what)?)
}

/// Parse the installer's last line.
pub fn parse_installed(text: &str) -> Result<Installed> {
    let invalid = || localized("Linux 运行环境安装程序的回答无效：", "The Linux runtime installer gave an invalid answer:");
    let line = text.lines().rev().find(|line| !line.trim().is_empty()).ok_or_else(|| anyhow!("{} {}", invalid(), localized("没有输出", "nothing")))?;
    let value: Value = serde_json::from_str(line.trim()).map_err(|_| anyhow!("{} {}", invalid(), line.trim()))?;
    if value.get("needsArchive").is_some() {
        return Ok(Installed::NeedsArchive);
    }
    if value.get("needsApp").is_some() {
        return Ok(Installed::NeedsApp);
    }
    match value.get("host").and_then(Value::as_str).filter(|path| path.starts_with('/')) {
        Some(host) => Ok(Installed::Ready { host: host.to_owned() }),
        None => bail!("{} {}", invalid(), line.trim()),
    }
}

/// Delete runtimes earlier versions unpacked (`install-runtime.py --prune METADATA`).
pub fn prune_runtimes(distro: &str, files: &RuntimeFiles) -> Result<Vec<String>> {
    let paths = linux_paths(distro, &[&files.installer, &files.metadata])?;
    let what = "install-runtime.py --prune";
    let text = checked(output_within(wsl(distro, &["python3", &paths[0], "--prune", &paths[1]]), PRUNE_TIMEOUT, what)?, distro, what)?;
    let value: Value = serde_json::from_str(text.lines().last().unwrap_or("{}")).unwrap_or(Value::Null);
    Ok(value
        .get("removed")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(|item| item.as_str().map(str::to_owned)).collect())
        .unwrap_or_default())
}

/// Ends the process `argv[1]` and everything it started, with SIGKILL, while `/proc/<pid>/cmdline` still begins with
/// the Host's path `argv[2]`, so a pid the system gave to another process since is left alone (3.x `forceStop`).
pub(crate) const FORCE_STOP: &str = r#"import os,signal,sys
pid,host=int(sys.argv[1]),os.fsencode(sys.argv[2])
def argv(p):
    try:
        with open("/proc/%d/cmdline"%p,"rb") as f: return f.read().split(b"\0")
    except OSError: return []
if argv(pid)[:1]!=[host]: sys.exit(3)
children={}
for name in os.listdir("/proc"):
    if name.isdigit():
        try:
            with open("/proc/%s/stat"%name,"rb") as f: stat=f.read()
            children.setdefault(int(stat[stat.rindex(b")")+2:].split()[1]),[]).append(int(name))
        except (OSError,ValueError,IndexError): pass
tree=[pid]
for p in tree: tree.extend(children.get(p,[]))
for p in tree:
    try: os.kill(p,signal.SIGKILL)
    except OSError: pass
"#;

/// The distribution and the Linux path of the Host a command of [`host_command`] starts.
pub(crate) fn host_of(command: &HostCommand) -> Option<(String, String)> {
    if !command.program.file_name().is_some_and(|name| name.eq_ignore_ascii_case("wsl.exe")) {
        return None;
    }
    let args: Vec<&str> = command.args.iter().map(|arg| arg.to_str()).collect::<Option<_>>()?;
    match args.as_slice() {
        ["--distribution", distro, "--exec", "env", .., host] if host.starts_with('/') => Some(((*distro).to_owned(), (*host).to_owned())),
        _ => None,
    }
}

/// End a Host that did not stop when asked, with the language servers, terminals and commands it started: killing
/// `wsl.exe` on Windows leaves them running in the distribution. Only while `pid` is still that Host.
pub(crate) fn force_stop(distro: &str, host: &str, pid: u32) -> Result<()> {
    let what = localized("结束 WSL 中的执行后端", "Stopping the execution Host in WSL");
    let output = output_within(wsl(distro, &["python3", "-c", FORCE_STOP, &pid.to_string(), host]), Duration::from_secs(20), &what)?;
    match output.status.code() {
        Some(0) => Ok(()),
        Some(3) => Ok(()),
        _ => Err(failure(distro, &output, &what)),
    }
}

/// The Host inside the distribution: `wsl.exe --distribution D --exec env K=V… rainy-host` (`WslHostTransport`).
pub fn host_command(distro: &str, host: &str, env: &[(String, String)]) -> HostCommand {
    let mut args: Vec<OsString> = ["--distribution", distro, "--exec", "env"].into_iter().map(OsString::from).collect();
    if let Ok(home) = std::env::var("RAINY_DEV_WSL_HOME") {
        args.push(format!("HOME={home}").into());
    }
    args.extend(env.iter().map(|(name, value)| OsString::from(format!("{name}={value}"))));
    args.push(host.into());
    HostCommand {
        program: "wsl.exe".into(),
        args,
        env: vec![(UTF8.0.into(), UTF8.1.into())],
        cwd: None,
        scrub_environment: false,
        wait_for_loopback: true,
        expected_port: None,
    }
}

#[cfg(test)]
mod tests {
    use ::core::prelude::v1::test;

    use super::*;

    #[test]
    fn parses_installer_answers() {
        assert_eq!(parse_installed("noise\n{\"needsArchive\": true}\n").unwrap(), Installed::NeedsArchive);
        assert_eq!(parse_installed("{\"needsApp\": true}").unwrap(), Installed::NeedsApp);
        assert_eq!(
            parse_installed(r#"{"host": "/h/.rainy-agent/runtime/x/rainy-host"}"#).unwrap(),
            Installed::Ready { host: "/h/.rainy-agent/runtime/x/rainy-host".into() }
        );
        assert!(parse_installed(r#"{"host": "relative"}"#).is_err());
        assert!(parse_installed("").is_err());
    }

    fn utf16(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    #[test]
    fn reads_what_wsl_exe_says_in_any_encoding() {
        let missing = "There is no distribution with the supplied name.\r\nError code: Wsl/Service/WSL_E_DISTRO_NOT_FOUND\r\n";
        assert_eq!(decode_output(&utf16(missing)), missing);
        let mut marked = vec![0xFF, 0xFE];
        marked.extend(utf16("不存在具有所提供名称的分发。\r\n"));
        assert_eq!(decode_output(&marked), "不存在具有所提供名称的分发。\r\n");
        // Pure Chinese UTF-16LE without BOM (with and without newline).
        assert_eq!(decode_output(&utf16("不存在具有所提供名称的分发。\r\n")), "不存在具有所提供名称的分发。\r\n");
        assert_eq!(decode_output(&utf16("不存在具有所提供名称的分发。")), "不存在具有所提供名称的分发。");
        let mut mixed = utf16("wsl: 检测到 localhost 代理配置\r\n");
        mixed.extend("<3>WSL (1599 - Relay) ERROR: CreateProcessCommon:818: execvpe(python3) failed: No such file or directory\n".as_bytes());
        assert_eq!(
            decode_output(&mixed),
            "wsl: 检测到 localhost 代理配置\r\n<3>WSL (1599 - Relay) ERROR: CreateProcessCommon:818: execvpe(python3) failed: No such file or directory\n"
        );
        // UTF-8 ending with a trailing NUL byte should not be misclassified as UTF-16LE.
        assert_eq!(decode_output(b"ok\n\0"), "ok\n\0");
        for plain in ["", "a", "ok\n", "路径/中文\n", "/mnt/c/Users/x\n/mnt/c/y\n"] {
            assert_eq!(decode_output(plain.as_bytes()), plain);
        }
    }

    #[cfg(windows)]
    #[test]
    fn explains_failed_wsl_calls() {
        use std::os::windows::process::ExitStatusExt as _;
        let output = |code: u32, stdout: Vec<u8>, stderr: &[u8]| Output { status: std::process::ExitStatus::from_raw(code), stdout, stderr: stderr.to_vec() };
        let either = |text: &str, chinese: &str, english: &str| assert!(text.starts_with(chinese) || text.starts_with(english), "{text}");
        let gone = failure("Ubuntu", &output(0xFFFF_FFFF, utf16("There is no distribution with the supplied name.\r\nError code: Wsl/Service/WSL_E_DISTRO_NOT_FOUND\r\n"), b""), "x").to_string();
        either(&gone, "找不到 WSL 发行版 Ubuntu", "The WSL distribution Ubuntu was not found");
        let python = failure("Debian", &output(1, Vec::new(), b"<3>WSL (9 - Relay) ERROR: CreateProcessCommon:818: execvpe(python3) failed: No such file or directory\n"), "x").to_string();
        either(&python, "WSL 发行版 Debian 中没有 python3", "The WSL distribution Debian has no python3");
        let full = failure("Ubuntu", &output(1, Vec::new(), b"Traceback (most recent call last):\nOSError: [Errno 28] No space left on device\n"), "Install").to_string();
        either(&full, "Install失败（退出代码 1）。\n", "Install failed (exit code 1).\n");
        assert!(full.ends_with("\nTraceback (most recent call last):\nOSError: [Errno 28] No space left on device"), "{full}");
        let quiet = failure("Ubuntu", &output(1, Vec::new(), b""), "Install").to_string();
        assert!(quiet == "Install失败（退出代码 1）。" || quiet == "Install failed (exit code 1).", "{quiet}");
    }

    #[cfg(windows)]
    #[test]
    fn stops_a_command_that_takes_too_long() {
        let mut slow = Command::new("cmd.exe");
        slow.args(["/c", "ping -n 30 127.0.0.1 >NUL"]);
        let started = Instant::now();
        let error = output_within(slow, Duration::from_secs(1), "ping").unwrap_err().to_string();
        assert!(error.starts_with("ping") && error.contains('1'), "{error}");
        assert!(started.elapsed() < Duration::from_secs(10));
        let mut quick = Command::new("cmd.exe");
        quick.args(["/c", "echo done"]);
        let output = output_within(quick, Duration::from_secs(30), "echo").unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "done");
    }

    #[test]
    fn builds_the_host_command() {
        let command = host_command("Ubuntu", "/r/rainy-host", &[("RAINY_HOME".into(), "/home/u/.rainy-agent".into())]);
        let args: Vec<String> = command.args.iter().map(|arg| arg.to_string_lossy().into_owned()).collect();
        assert_eq!(&args[..4], ["--distribution", "Ubuntu", "--exec", "env"]);
        assert!(args.contains(&"RAINY_HOME=/home/u/.rainy-agent".to_owned()));
        assert_eq!(args.last().map(String::as_str), Some("/r/rainy-host"));
        assert!(command.wait_for_loopback);
        assert_eq!(host_of(&command), Some(("Ubuntu".to_owned(), "/r/rainy-host".to_owned())));
        assert_eq!(host_of(&host_command("Debian", "/r/rainy-host", &[])), Some(("Debian".to_owned(), "/r/rainy-host".to_owned())));
        assert_eq!(host_of(&HostCommand { program: r"C:\Rainy\resources\windows-host\rainy-host.exe".into(), ..command.clone() }), None);
        assert_eq!(host_of(&HostCommand { args: command.args[..3].to_vec(), ..command }), None);
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "needs a WSL distribution"]
    fn force_stops_a_wsl_host_that_ignores_stop() {
        use std::sync::Arc;

        use crate::control::{HostEvents, HostProcess};

        struct Quiet;
        impl HostEvents for Quiet {}

        let distro = std::env::var("RAINY_TEST_WSL").unwrap_or_else(|_| "Ubuntu".to_owned());
        let folder = format!("/tmp/rainy-force-stop-{}", std::process::id());
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let script = format!(
            r#"trap '' TERM HUP INT
(exec -a "$0-child" sleep 600) &
echo 'RAINY_CONTROL {{"type":"ready","protocol":1,"url":"http://127.0.0.1:{port}/","pid":'$$',"home":"/tmp"}}'
while :; do sleep 1; done
"#
        );
        let setup = r#"mkdir -p "$1" && cp /bin/bash "$1/fake-host" && printf '%s' "$2" > "$1/env.sh""#;
        let made = output_within(wsl(&distro, &["sh", "-c", setup, "sh", &folder, &script]), Duration::from_secs(120), "setup").unwrap();
        assert!(made.status.success(), "{}", said(&made));
        let count = || {
            let code = "import os,sys\nn=0\nfor p in os.listdir('/proc'):\n    if p.isdigit() and int(p)!=os.getpid():\n        try: n+=sys.argv[1].encode() in open('/proc/%s/cmdline'%p,'rb').read()\n        except OSError: pass\nprint(n)";
            let output = output_within(wsl(&distro, &["python3", "-c", code, &folder]), Duration::from_secs(60), "count").unwrap();
            String::from_utf8_lossy(&output.stdout).trim().parse::<usize>().unwrap()
        };
        let host = format!("{folder}/fake-host");
        let process = HostProcess::start(&host_command(&distro, &host, &[("BASH_ENV".into(), format!("{folder}/env.sh"))]), Arc::new(Quiet)).unwrap();
        assert_eq!(count(), 2);
        let started = Instant::now();
        process.stop();
        assert!(started.elapsed() < Duration::from_secs(40));
        assert_eq!(count(), 0);
        force_stop(&distro, &host, process.ready().pid).unwrap();
        let _ = output_within(wsl(&distro, &["rm", "-rf", &folder]), Duration::from_secs(60), "cleanup");
    }
}
