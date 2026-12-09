//! Rainy as an MCP server for other agents: the `--rainy-mcp` switch, which runs the Windows Host in server mode
//! without a window (`rainy_carrier::mcp_relay`), and adding it to Claude Code, Codex and Antigravity through their own
//! `mcp add` commands, so none of their configuration files is written by Rainy except Codex's tool timeout.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow};
use rainy_carrier::mcp_relay::Mode;
use rainy_carrier::{HostEvents, credential, proxy};

use crate::boot;

/// The switch that starts Rainy as an MCP server on stdio.
pub const SWITCH: &str = "--rainy-mcp";
/// The switch for one headless agent call: a JSON request on stdin, a JSON result line on stdout (`autosci`'s
/// `rainy` backend; the protocol is in `autosci/docs/rainy-integration.md`).
pub const RUN_SWITCH: &str = "--rainy-run";
/// The name Rainy is added under.
pub const SERVER_NAME: &str = "rainy";
/// Codex stops waiting for a tool after 60 s by default; a sub-agent may take five minutes.
pub const CODEX_TOOL_TIMEOUT_SECS: u64 = 600;

/// Run as an MCP server when started with [`SWITCH`]: the exit code, or `None` for an ordinary start.
pub fn serve_if_asked(args: &[OsString]) -> Option<i32> {
    let mode = if args.iter().skip(1).any(|arg| arg == RUN_SWITCH) {
        Mode::Run
    } else if args.iter().skip(1).any(|arg| arg == SWITCH) {
        Mode::Mcp
    } else {
        return None;
    };
    match serve(mode) {
        Ok(code) => Some(code),
        Err(error) if mode == Mode::Run => {
            eprintln!("Rainy could not start the run: {error:#}");
            Some(1)
        }
        Err(error) => {
            eprintln!("Rainy could not start as an MCP server: {error:#}");
            Some(1)
        }
    }
}

/// Set by the research panel for autosci when this Rainy runs with `--user-data-dir`, so that the headless calls autosci
/// makes use that profile too. Only a headless call reads it, and only without `--user-data-dir` of its own.
pub const RUN_USER_DATA_ENV: &str = "RAINY_USER_DATA_DIR";

fn serve(mode: Mode) -> Result<i32> {
    let inherited = std::env::var_os(RUN_USER_DATA_ENV).map(PathBuf::from).filter(|path| path.is_absolute());
    let explicit = rainy_carrier::launch::switch_value(&std::env::args_os().collect::<Vec<_>>(), "--user-data-dir").is_some();
    let user_data = match inherited {
        Some(path) if mode == Mode::Run && !explicit => {
            std::fs::create_dir_all(&path)?;
            path
        }
        _ => boot::user_data_dir()?,
    };
    let paths = boot::Paths::discover(user_data.clone())?;
    let command = boot::windows_host(&paths)?;
    let events = Arc::new(RelayEvents { user_data: user_data.clone() });
    let log = user_data.join(if mode == Mode::Run { "rainy-run.log" } else { "mcp.log" });
    rainy_carrier::mcp_relay::run_mode(&command, events, &log, mode)
}

/// The Host's requests answered as the window answers them, without its alerts.
struct RelayEvents {
    user_data: PathBuf,
}

impl HostEvents for RelayEvents {
    fn credential_key(&self) -> Option<String> {
        credential::load_credential_key(&self.user_data, &credential::Dpapi, &|_| {}).ok().map(|loaded| loaded.key)
    }

    fn system_proxy(&self, url: &str) -> Option<String> {
        proxy::system_proxy(url)
    }
}

/// An agent Rainy can be added to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Client {
    ClaudeCode,
    Codex,
    Antigravity,
}

impl Client {
    pub const ALL: [Client; 3] = [Client::ClaudeCode, Client::Codex, Client::Antigravity];

    pub fn id(self) -> &'static str {
        match self {
            Client::ClaudeCode => "claude",
            Client::Codex => "codex",
            Client::Antigravity => "antigravity",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Client::ClaudeCode => "Claude Code",
            Client::Codex => "Codex",
            Client::Antigravity => "Antigravity",
        }
    }

    /// Its command-line program.
    pub fn program(self) -> &'static str {
        match self {
            Client::ClaudeCode => "claude",
            Client::Codex => "codex",
            Client::Antigravity => "agy",
        }
    }
}

/// How another agent starts this Rainy as a server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launch {
    pub program: String,
    pub args: Vec<String>,
    /// Variables a development build needs to find its Host.
    pub env: Vec<(String, String)>,
}

/// This Rainy, for the profile it runs with: a profile other than the default one is named.
pub fn launch(user_data: &Path) -> Launch {
    let program = std::env::current_exe().map(|exe| exe.display().to_string()).unwrap_or_else(|_| "RainyAgent.exe".into());
    let mut args = vec![SWITCH.to_owned()];
    let default = std::env::var_os("APPDATA").map(|appdata| PathBuf::from(appdata).join("RainyAgent"));
    if default.as_deref() != Some(user_data) {
        args.extend(["--user-data-dir".to_owned(), user_data.display().to_string()]);
    }
    let env = if cfg!(debug_assertions) { std::env::var("RAINY_DEV_RESOURCES").ok().map(|value| ("RAINY_DEV_RESOURCES".to_owned(), value)).into_iter().collect() } else { Vec::new() };
    Launch { program, args, env }
}

/// The arguments of the client's `mcp add` that adds `launch` (after the program name).
pub fn add_arguments(client: Client, launch: &Launch) -> Vec<String> {
    let mut args: Vec<String> = vec!["mcp".into(), "add".into()];
    if client == Client::ClaudeCode {
        args.extend(["--scope".into(), "user".into()]);
    }
    let flag = if client == Client::ClaudeCode { "-e" } else { "--env" };
    for (name, value) in &launch.env {
        args.extend([flag.to_owned(), format!("{name}={value}")]);
    }
    args.extend([SERVER_NAME.to_owned(), "--".to_owned(), launch.program.clone()]);
    args.extend(launch.args.iter().cloned());
    args
}

fn quoted(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '"', '\'', '&', '|', '(', ')', ';', '$', '`']) {
        arg.to_owned()
    } else {
        format!("\"{}\"", arg.replace('"', "\\\""))
    }
}

/// The command as typed in a terminal, for copying.
pub fn display_command(client: Client, launch: &Launch) -> String {
    std::iter::once(client.program().to_owned()).chain(add_arguments(client, launch).iter().map(|arg| quoted(arg))).collect::<Vec<_>>().join(" ")
}

/// A program on PATH, the way the Windows shell finds it (`claude` is `claude.cmd`).
pub fn find_program(name: &str) -> Option<PathBuf> {
    let extensions: Vec<String> = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into()).split(';').filter(|ext| !ext.is_empty()).map(str::to_owned).collect();
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).find_map(|folder| {
        let folder = PathBuf::from(folder.to_string_lossy().trim_matches('"'));
        extensions.iter().map(|ext| folder.join(format!("{name}{ext}"))).find(|candidate| candidate.is_file())
    })
}

/// What adding Rainy to a client came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Added {
    Added,
    /// The client had a server of that name already.
    Present,
}

/// Add Rainy to one client with its own command; blocks for a few seconds.
pub fn add_to(client: Client, launch: &Launch) -> Result<Added> {
    let program = find_program(client.program()).ok_or_else(|| anyhow!("{} was not found on PATH", client.program()))?;
    let mut command = std::process::Command::new(&program);
    command.args(add_arguments(client, launch)).stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        // CREATE_NO_WINDOW: `claude.cmd` would flash a console.
        command.creation_flags(0x0800_0000);
    }
    let output = command.output().with_context(|| format!("Running {}", program.display()))?;
    let said = format!("{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    if !output.status.success() {
        if said.to_lowercase().contains("already exists") {
            return Ok(Added::Present);
        }
        let said = said.trim();
        return Err(anyhow!("{} {}", client.program(), if said.is_empty() { format!("exited with {}", output.status) } else { said.chars().take(400).collect() }));
    }
    if client == Client::Codex {
        let config = codex_home().context("The Codex home folder is unknown")?.join("config.toml");
        let text = std::fs::read_to_string(&config).with_context(|| format!("Reading {}", config.display()))?;
        if let Some(changed) = with_tool_timeout(&text, SERVER_NAME, CODEX_TOOL_TIMEOUT_SECS) {
            std::fs::write(&config, changed).with_context(|| format!("Writing {}", config.display()))?;
        }
    }
    Ok(Added::Added)
}

fn codex_home() -> Option<PathBuf> {
    std::env::var_os("CODEX_HOME").map(PathBuf::from).or_else(|| std::env::var_os("USERPROFILE").map(|home| PathBuf::from(home).join(".codex")))
}

/// Codex's `config.toml` with `tool_timeout_sec` set in `[mcp_servers.<name>]`; `None` when the table is missing or
/// already has a timeout. Everything else stays as written.
pub fn with_tool_timeout(text: &str, name: &str, seconds: u64) -> Option<String> {
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let header = format!("[mcp_servers.{name}]");
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let start = lines.iter().position(|line| line.trim() == header)?;
    let end = lines.iter().skip(start + 1).position(|line| line.trim_start().starts_with('[')).map_or(lines.len(), |offset| start + 1 + offset);
    if lines[start + 1..end].iter().any(|line| line.trim_start().starts_with("tool_timeout_sec")) {
        return None;
    }
    let mut out = String::with_capacity(text.len() + 32);
    for (index, line) in lines.iter().enumerate() {
        out.push_str(line);
        if index == start {
            if !line.ends_with('\n') {
                out.push_str(newline);
            }
            out.push_str(&format!("tool_timeout_sec = {seconds}{newline}"));
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Launch {
        Launch { program: r"C:\Users\A B\AppData\Local\Programs\RainyAgent\RainyAgent.exe".into(), args: vec![SWITCH.into()], env: Vec::new() }
    }

    #[test]
    fn each_client_gets_its_own_add_command() {
        let launch = sample();
        let claude = add_arguments(Client::ClaudeCode, &launch);
        assert_eq!(claude[..6], ["mcp", "add", "--scope", "user", "rainy", "--"]);
        assert_eq!(&claude[6..], [launch.program.as_str(), SWITCH]);
        assert_eq!(add_arguments(Client::Codex, &launch)[..4], ["mcp", "add", "rainy", "--"]);
        assert_eq!(add_arguments(Client::Antigravity, &launch)[..4], ["mcp", "add", "rainy", "--"]);
        let with_env = Launch { env: vec![("RAINY_DEV_RESOURCES".into(), r"C:\dev".into())], ..sample() };
        // Flags go before the name: agy rejects them after it.
        assert_eq!(add_arguments(Client::Antigravity, &with_env)[2..5], ["--env", r"RAINY_DEV_RESOURCES=C:\dev", "rainy"]);
        assert_eq!(add_arguments(Client::ClaudeCode, &with_env)[4..6], ["-e", r"RAINY_DEV_RESOURCES=C:\dev"]);
        assert_eq!(
            display_command(Client::Codex, &launch),
            r#"codex mcp add rainy -- "C:\Users\A B\AppData\Local\Programs\RainyAgent\RainyAgent.exe" --rainy-mcp"#
        );
    }

    #[test]
    fn a_named_profile_is_passed_on() {
        let launch = launch(Path::new(r"D:\profiles\rainy-test"));
        assert_eq!(launch.args, [SWITCH, "--user-data-dir", r"D:\profiles\rainy-test"]);
    }

    #[test]
    fn codex_gets_a_tool_timeout_in_rainys_table_only() {
        let text = "model = \"gpt-5\"\n\n[mcp_servers.other]\ncommand = \"x\"\n\n[mcp_servers.rainy]\ncommand = 'C:\\R\\RainyAgent.exe'\nargs = [\"--rainy-mcp\"]\n\n[profiles.fast]\nmodel = \"o4\"\n";
        let changed = with_tool_timeout(text, "rainy", 600).unwrap();
        assert_eq!(changed, text.replace("[mcp_servers.rainy]\n", "[mcp_servers.rainy]\ntool_timeout_sec = 600\n"));
        assert_eq!(with_tool_timeout(&changed, "rainy", 600), None);
        assert_eq!(with_tool_timeout("[mcp_servers.other]\n", "rainy", 600), None);
        let crlf = "[mcp_servers.rainy]\r\ncommand = \"r\"\r\n";
        assert_eq!(with_tool_timeout(crlf, "rainy", 600).unwrap(), "[mcp_servers.rainy]\r\ntool_timeout_sec = 600\r\ncommand = \"r\"\r\n");
        assert_eq!(with_tool_timeout("[mcp_servers.rainy]", "rainy", 600).unwrap(), "[mcp_servers.rainy]\ntool_timeout_sec = 600\n");
    }
}
