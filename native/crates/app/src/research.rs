//! autosci, the research pipeline (`autosci/` in the repository, downloaded as the optional module `autosci`): the
//! Python that runs it, its runs started as processes of their own that outlive Rainy, and what a run writes into its
//! folder. The protocol is `autosci/docs/rainy-integration.md` (§2 how Rainy starts it, §4 the run folder). Nothing
//! here blocks for long except `capture`; call everything from a background thread.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Where the panel keeps the task folders it knows and its choices, in the user data folder.
const SAVED_FILE: &str = "research.json";
/// The run folders of a task.
pub const RUNS: &str = "runs";
/// What the process prints, in its run folder: the lines of `run.log` and, when it fails, Python's traceback.
pub const CONSOLE: &str = "console.log";
/// Tasks the panel remembers.
const RECENT_TASKS: usize = 8;
/// The oldest Python autosci runs on (`tomllib`).
const MINIMUM_PYTHON: (u32, u32) = (3, 11);
/// The end of a log file read for the panel.
const TAIL_BYTES: u64 = 64 * 1024;
/// The last lines of run.log the panel shows; more would push the newest out of a laptop screen.
const LOG_LINES: usize = 20;
/// The last lines of console.log shown after an interrupted run (a traceback's end).
const CONSOLE_LINES: usize = 12;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
#[cfg(windows)]
const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

/// What the panel remembers between starts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Saved {
    /// Task folders, the latest first.
    pub tasks: Vec<String>,
    /// The task folder shown.
    pub task: Option<String>,
    /// The run shown, by name.
    pub run: Option<String>,
    /// The model passed as `--model`; none runs with the task's own `[models]`.
    pub model: Option<String>,
}

impl Saved {
    pub fn load(user_data: &Path) -> Self {
        fs::read(user_data.join(SAVED_FILE)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
    }

    pub fn save(&self, user_data: &Path) {
        let Ok(text) = serde_json::to_vec_pretty(self) else { return };
        let path = user_data.join(SAVED_FILE);
        let partial = path.with_extension("json.tmp");
        if let Err(error) = fs::write(&partial, text).and_then(|_| fs::rename(&partial, &path)) {
            log::warn!("The research panel's choices were not saved: {error}");
        }
    }

    /// Show this task, first in the list.
    pub fn choose_task(&mut self, task: &str) {
        let same = |known: &String| if cfg!(windows) { known.eq_ignore_ascii_case(task) } else { known == task };
        self.tasks.retain(|known| !same(known));
        self.tasks.insert(0, task.to_owned());
        self.tasks.truncate(RECENT_TASKS);
        if self.task.as_deref() != Some(task) {
            self.task = Some(task.to_owned());
            self.run = None;
        }
    }
}

/// Why autosci could not be started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResearchError {
    /// No Python at all.
    NoPython,
    /// Only Pythons older than 3.11: the newest one found.
    OldPython(String),
    /// The folder holds no `task.toml`.
    NoTask,
    /// Starting the process or preparing its folder failed: why.
    Io(String),
}

impl std::fmt::Display for ResearchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoPython => f.write_str("no Python"),
            Self::OldPython(version) => write!(f, "Python {version} is older than 3.11"),
            Self::NoTask => f.write_str("no task.toml"),
            Self::Io(error) => f.write_str(error),
        }
    }
}

/// How autosci is started: the Python, the module folder that goes on `PYTHONPATH`, this Rainy for its headless calls
/// (`RAINY_AGENT_EXE`), and the profile they use when it is not the default one.
#[derive(Debug, Clone)]
pub struct Launcher {
    pub python: PathBuf,
    pub version: String,
    module: PathBuf,
    exe: PathBuf,
    profile: Option<PathBuf>,
}

impl Launcher {
    /// Find a Python for the installed module in `<user_data>\modules\autosci`.
    pub fn find(user_data: &Path) -> Result<Self, ResearchError> {
        let (python, version) = find_python(&python_candidates(user_data))?;
        let exe = std::env::current_exe().map_err(|error| ResearchError::Io(error.to_string()))?;
        let default = std::env::var_os("APPDATA").map(|appdata| PathBuf::from(appdata).join("RainyAgent"));
        let profile = (default.as_deref() != Some(user_data)).then(|| user_data.to_path_buf());
        Ok(Self { python, version, module: module_folder(user_data), exe, profile })
    }

    fn command(&self, args: &[OsString], cwd: &Path) -> Command {
        let mut command = Command::new(&self.python);
        command.args(["-X", "utf8", "-m", "autosci"]).args(args).current_dir(cwd).stdin(Stdio::null());
        let mut path = vec![self.module.clone()];
        path.extend(std::env::var_os("PYTHONPATH").map(|known| std::env::split_paths(&known).collect::<Vec<_>>()).unwrap_or_default());
        command.env("PYTHONPATH", std::env::join_paths(path).unwrap_or_else(|_| self.module.clone().into_os_string()));
        command.env("PYTHONUTF8", "1").env("PYTHONIOENCODING", "utf-8").env("PYTHONDONTWRITEBYTECODE", "1");
        command.env("RAINY_AGENT_EXE", &self.exe);
        match &self.profile {
            Some(profile) => command.env(crate::agent_server::RUN_USER_DATA_ENV, profile),
            None => command.env_remove(crate::agent_server::RUN_USER_DATA_ENV),
        };
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        command
    }

    /// Run `init`, `doctor` or another short command and return what it printed.
    pub fn capture(&self, args: &[&str], cwd: &Path) -> Result<(bool, String), ResearchError> {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        let output = self.command(&args, cwd).output().map_err(|error| ResearchError::Io(error.to_string()))?;
        let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
        let errors = String::from_utf8_lossy(&output.stderr);
        if !errors.trim().is_empty() {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&errors);
        }
        Ok((output.status.success(), text))
    }

    /// Start or continue a run, as a process of its own that keeps running when Rainy quits; its output goes to
    /// `console.log` in the run folder. Returns the process id.
    pub fn start(&self, task: &Path, run: &str, model: Option<&str>) -> Result<u32, ResearchError> {
        if !task.join("task.toml").is_file() {
            return Err(ResearchError::NoTask);
        }
        let folder = task.join(RUNS).join(run);
        let io = |error: std::io::Error| ResearchError::Io(error.to_string());
        fs::create_dir_all(&folder).map_err(io)?;
        let mut console = OpenOptions::new().create(true).append(true).open(folder.join(CONSOLE)).map_err(io)?;
        let mut args: Vec<OsString> = vec!["run".into(), task.as_os_str().to_owned(), "--run".into(), run.into(), "--backend".into(), "rainy".into()];
        if let Some(model) = model {
            args.extend(["--model".into(), model.into()]);
        }
        let stamp = chrono::Local::now().format("%m-%d %H:%M:%S");
        let shown: Vec<String> = args.iter().map(|arg| arg.to_string_lossy().into_owned()).collect();
        let _ = writeln!(console, "[{stamp}] Rainy: {} -X utf8 -m autosci {}", self.python.display(), shown.join(" "));
        let spawn = |breakaway: bool| -> std::io::Result<std::process::Child> {
            let mut command = self.command(&args, task);
            command.stdout(Stdio::from(console.try_clone()?)).stderr(Stdio::from(console.try_clone()?));
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt as _;
                // Out of any job Rainy runs in, so closing Rainy does not end the run; a job that forbids it keeps it.
                let flags = CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP | if breakaway { CREATE_BREAKAWAY_FROM_JOB } else { 0 };
                command.creation_flags(flags);
            }
            #[cfg(not(windows))]
            let _ = breakaway;
            command.spawn()
        };
        let child = spawn(true).or_else(|_| spawn(false)).map_err(io)?;
        Ok(child.id())
    }
}

/// `<user_data>\modules\autosci`.
pub fn module_folder(user_data: &Path) -> PathBuf {
    user_data.join("modules").join(crate::store::modules::AUTOSCI)
}

/// Pythons to try, best first: the managed CPython of the basic environment component (Settings → Runtime), then
/// the ones on `PATH` (not the Microsoft Store's placeholder), then the python.org installations of this user.
fn python_candidates(user_data: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let components = user_data.join("env");
    if let Ok(text) = fs::read_to_string(components.join("active.json"))
        && let Ok(active) = serde_json::from_str::<BTreeMap<String, String>>(&text)
        && let Some(spelling) = active.get("windows-basic")
        && spelling.split('/').all(|part| !part.is_empty() && part != "..")
    {
        found.push(spelling.split('/').fold(components.clone(), |path, part| path.join(part)).join("python").join("python.exe"));
    }
    let name = if cfg!(windows) { "python.exe" } else { "python3" };
    if let Some(path) = std::env::var_os("PATH") {
        for folder in std::env::split_paths(&path) {
            if folder.to_string_lossy().to_ascii_lowercase().contains("windowsapps") {
                continue;
            }
            found.push(folder.join(name));
        }
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let mut installed: Vec<PathBuf> = fs::read_dir(PathBuf::from(local).join("Programs").join("Python"))
            .map(|entries| entries.flatten().map(|entry| entry.path().join("python.exe")).collect())
            .unwrap_or_default();
        installed.sort();
        found.extend(installed.into_iter().rev());
    }
    let mut unique = Vec::new();
    for path in found {
        let key = path.to_string_lossy().to_lowercase();
        if path.is_file() && !unique.iter().any(|(known, _): &(String, PathBuf)| *known == key) {
            unique.push((key, path));
        }
    }
    unique.into_iter().map(|(_, path)| path).collect()
}

/// The first Python of at least 3.11 among the candidates, with its version.
fn find_python(candidates: &[PathBuf]) -> Result<(PathBuf, String), ResearchError> {
    let mut newest_old: Option<((u32, u32), String)> = None;
    for python in candidates {
        let Some(version) = python_version(python) else { continue };
        let text = format!("{}.{}", version.0, version.1);
        if version >= MINIMUM_PYTHON {
            return Ok((python.clone(), text));
        }
        if newest_old.as_ref().is_none_or(|(known, _)| version > *known) {
            newest_old = Some((version, text));
        }
    }
    Err(newest_old.map_or(ResearchError::NoPython, |(_, text)| ResearchError::OldPython(text)))
}

fn python_version(python: &Path) -> Option<(u32, u32)> {
    let mut command = Command::new(python);
    command.args(["-I", "-c", "import sys; print(sys.version_info[0], sys.version_info[1])"]).stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let output = command.output().ok().filter(|output| output.status.success())?;
    let text = String::from_utf8_lossy(&output.stdout);
    let mut parts = text.split_whitespace().map(|part| part.parse::<u32>().ok());
    Some((parts.next()??, parts.next()??))
}

/// Whether the folder is a task: it has a `task.toml`.
pub fn is_task(task: &Path) -> bool {
    task.join("task.toml").is_file()
}

/// Whether the task chooses its own models (a `[models]` table in `task.toml`).
pub fn task_has_models(task: &Path) -> bool {
    fs::read_to_string(task.join("task.toml")).is_ok_and(|text| text.lines().any(|line| line.trim() == "[models]"))
}

/// The runs of a task, the latest first.
pub fn runs(task: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(task.join(RUNS)) else { return Vec::new() };
    let mut runs: Vec<(std::time::SystemTime, String)> = entries
        .flatten()
        .filter(|entry| entry.path().join("state.json").is_file() || entry.path().join(CONSOLE).is_file())
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let changed = fs::metadata(entry.path().join("state.json")).or_else(|_| entry.metadata()).and_then(|meta| meta.modified()).ok()?;
            Some((changed, name))
        })
        .collect();
    runs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    runs.into_iter().map(|(_, name)| name).collect()
}

/// A name for a new run: `run-<month><day>-<hour><minute>`, unused in the task.
pub fn new_run_name(task: &Path) -> String {
    let base = format!("run-{}", chrono::Local::now().format("%m%d-%H%M"));
    let taken = |name: &str| task.join(RUNS).join(name).exists();
    if !taken(&base) {
        return base;
    }
    (2..).map(|index| format!("{base}-{index}")).find(|name| !taken(name)).unwrap_or(base)
}

/// Ask the run to pause before its next agent call or evaluation (`control.json`).
pub fn request_pause(run: &Path) -> Result<(), ResearchError> {
    let path = run.join("control.json");
    let partial = run.join("control.json.tmp");
    fs::write(&partial, b"{\"pause\": true}").and_then(|_| fs::rename(&partial, &path)).map_err(|error| ResearchError::Io(error.to_string()))
}

/// One idea of a run.
#[derive(Debug, Clone, PartialEq)]
pub struct Idea {
    pub id: String,
    pub title: String,
    /// pending / good / bad / violation / duplicate.
    pub status: String,
    pub novelty: Option<f64>,
    /// The primary metric on the full benchmark, else on the subset.
    pub score: Option<f64>,
    pub full: bool,
}

/// How a run ended, from `state.json`'s `result`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// done / stopped / paused_budget / paused_error / paused_user.
    pub status: String,
    pub reason: String,
}

/// What the panel shows of a run.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub stage: String,
    pub outcome: Option<Outcome>,
    pub pid: Option<u32>,
    /// `state.json`'s `pid` is a Python that runs.
    pub alive: bool,
    /// A pause was asked for and the run has not stopped yet.
    pub pause_asked: bool,
    pub ideas: Vec<Idea>,
    pub metric: Option<String>,
    pub higher_is_better: bool,
    pub baseline: Option<f64>,
    pub best: Option<String>,
    pub cost_usd: f64,
    /// Some call had no price, so `cost_usd` leaves it out.
    pub unpriced: bool,
    pub tokens: f64,
    pub calls: usize,
    /// The last lines of `run.log`.
    pub log: Vec<String>,
    /// The last lines of `console.log`, for a run that ended without a result.
    pub console: Vec<String>,
    /// `final/summary.md`, once written.
    pub summary: Option<PathBuf>,
}

/// Where a run stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    /// The process has not written `state.json` yet.
    Starting,
    Running,
    Pausing,
    Done,
    /// Ended by a rule, a budget, an error or the user; continuing runs it again.
    Paused,
    /// No process and no result: it was closed or crashed.
    Interrupted,
}

impl Snapshot {
    pub fn standing(&self, launched_alive: bool) -> Standing {
        match (&self.outcome, self.alive || launched_alive) {
            (_, true) if self.pause_asked => Standing::Pausing,
            (_, true) => Standing::Running,
            (Some(outcome), false) if outcome.status == "done" => Standing::Done,
            (Some(_), false) => Standing::Paused,
            (None, false) => Standing::Interrupted,
        }
    }
}

/// Read a run folder; `None` until the run wrote `state.json`.
pub fn read_run(run: &Path) -> Option<Snapshot> {
    let state: Value = serde_json::from_slice(&fs::read(run.join("state.json")).ok()?).ok()?;
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let info = &state["info"];
    let contract = &info["contract"];
    let metric = contract["primary_metric"].as_str().filter(|metric| !metric.is_empty()).map(str::to_owned);
    let value_of = |metrics: &Value| metric.as_deref().and_then(|metric| metrics.get(metric)).and_then(Value::as_f64);
    let mut ideas: Vec<Idea> = state["ideas"]
        .as_object()
        .map(|ideas| {
            ideas
                .values()
                .map(|idea| {
                    let full = value_of(&idea["full"]);
                    Idea {
                        id: text(&idea["id"]),
                        title: text(&idea["idea"]["title"]),
                        status: text(&idea["status"]),
                        novelty: idea["novelty"]["novelty_score"].as_f64(),
                        score: full.or_else(|| value_of(&idea["subset"])),
                        full: full.is_some(),
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    ideas.sort_by(|a, b| a.id.cmp(&b.id));
    let pid = state["pid"].as_u64().and_then(|pid| u32::try_from(pid).ok());
    let outcome = state["result"].as_object().map(|result| Outcome {
        status: result.get("status").map(text).unwrap_or_default(),
        reason: result.get("reason").map(text).unwrap_or_default(),
    });
    let alive = pid.is_some_and(python_runs);
    let pause_asked = fs::read(run.join("control.json")).ok().and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok()).is_some_and(|control| control["pause"] == true);
    let (mut cost_usd, mut unpriced, mut tokens, mut calls) = (0.0, false, 0.0, 0);
    if let Ok(ledger) = fs::read_to_string(run.join("ledger.jsonl")) {
        for entry in ledger.lines().filter_map(|line| serde_json::from_str::<Value>(line).ok()) {
            calls += 1;
            match entry["cost_usd"].as_f64() {
                Some(cost) => cost_usd += cost,
                None => unpriced = true,
            }
            let usage = &entry["usage"];
            let part = |name: &str| usage[name].as_f64().unwrap_or(0.0);
            tokens += part("input") + part("cache_write") + part("output") + 0.1 * part("cache_read");
        }
    }
    let summary = run.join("final").join("summary.md");
    Some(Snapshot {
        stage: text(&state["stage"]),
        outcome,
        pid,
        alive,
        pause_asked,
        baseline: value_of(&info["baseline"]["full"]).or_else(|| value_of(&info["baseline"]["subset"])),
        best: info["best"]["id"].as_str().map(str::to_owned),
        higher_is_better: contract["higher_is_better"].as_bool().unwrap_or(true),
        metric,
        ideas,
        cost_usd,
        unpriced,
        tokens,
        calls,
        log: tail_lines(&run.join("run.log"), LOG_LINES),
        console: tail_lines(&run.join(CONSOLE), CONSOLE_LINES),
        summary: summary.is_file().then_some(summary),
    })
}

/// The last `count` lines of a text file.
pub fn tail_lines(path: &Path, count: usize) -> Vec<String> {
    let Ok(mut file) = File::open(path) else { return Vec::new() };
    let length = file.metadata().map(|meta| meta.len()).unwrap_or(0);
    let start = length.saturating_sub(TAIL_BYTES);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut bytes = Vec::new();
    if file.read_to_end(&mut bytes).is_err() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<&str> = text.lines().collect();
    // A read that starts mid-file starts mid-line.
    if start > 0 && !lines.is_empty() {
        lines.remove(0);
    }
    let skip = lines.len().saturating_sub(count);
    lines[skip..].iter().map(|line| line.trim_end().to_owned()).collect()
}

/// Whether a process with this id runs and is a Python.
#[cfg(windows)]
pub fn python_runs(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
    if pid == 0 {
        return false;
    }
    // SAFETY: the handle is checked before use and closed once; the buffer outlives the call that fills it.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return false;
        }
        let mut code = 0u32;
        let running = GetExitCodeProcess(handle, &mut code) != 0 && code == STILL_ACTIVE as u32;
        let mut buffer = [0u16; 1024];
        let mut size = buffer.len() as u32;
        let named = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, buffer.as_mut_ptr(), &mut size) != 0;
        CloseHandle(handle);
        let image = String::from_utf16_lossy(&buffer[..size as usize]);
        let name = Path::new(&image).file_name().map(|name| name.to_string_lossy().to_lowercase()).unwrap_or_default();
        running && named && name.starts_with("python")
    }
}

#[cfg(not(windows))]
pub fn python_runs(_pid: u32) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use ::core::prelude::v1::test;

    use super::*;

    #[test]
    fn reads_a_run_folder() {
        let folder = tempfile::tempdir().unwrap();
        let run = folder.path();
        assert_eq!(read_run(run), None);
        let state = serde_json::json!({
            "schema": 1, "stage": "想法实验与进化", "pid": 0, "created": 1.0, "updated": 2.0,
            "info": {
                "contract": {"primary_metric": "mean_acc", "higher_is_better": true},
                "baseline": {"subset": {"mean_acc": 0.8}, "full": {"mean_acc": 0.81}},
                "best": {"id": "S0_2", "metrics": {"mean_acc": 0.9}},
            },
            "ideas": {
                "S0_2": {"id": "S0_2", "origin": "seed", "idea": {"title": "Second"}, "novelty": {"novelty_score": 7}, "status": "good",
                         "subset": {"mean_acc": 0.88}, "full": {"mean_acc": 0.9}},
                "S0_1": {"id": "S0_1", "origin": "seed", "idea": {"title": "First"}, "status": "pending", "subset": {"mean_acc": 0.85}},
            },
            "steps": {},
        });
        fs::write(run.join("state.json"), serde_json::to_vec(&state).unwrap()).unwrap();
        fs::write(
            run.join("ledger.jsonl"),
            "{\"cost_usd\": 0.5, \"usage\": {\"input\": 1000, \"output\": 100, \"cache_read\": 1000, \"cache_write\": 0}}\n{\"cost_usd\": null, \"usage\": {\"input\": 10}}\nbroken\n",
        )
        .unwrap();
        fs::write(run.join("run.log"), (1..=50).map(|line| format!("[12-08 10:00:{line:02}] line {line}\n")).collect::<String>()).unwrap();
        let snapshot = read_run(run).unwrap();
        assert_eq!(snapshot.stage, "想法实验与进化");
        assert_eq!(snapshot.outcome, None);
        assert!(!snapshot.alive && !snapshot.pause_asked);
        assert_eq!(snapshot.standing(false), Standing::Interrupted);
        assert_eq!(snapshot.standing(true), Standing::Running);
        assert_eq!(snapshot.ideas.iter().map(|idea| idea.id.as_str()).collect::<Vec<_>>(), ["S0_1", "S0_2"]);
        assert_eq!((snapshot.ideas[0].score, snapshot.ideas[0].full), (Some(0.85), false));
        assert_eq!((snapshot.ideas[1].score, snapshot.ideas[1].full, snapshot.ideas[1].novelty), (Some(0.9), true, Some(7.0)));
        assert_eq!((snapshot.baseline, snapshot.best.as_deref(), snapshot.metric.as_deref()), (Some(0.81), Some("S0_2"), Some("mean_acc")));
        assert_eq!((snapshot.cost_usd, snapshot.unpriced, snapshot.calls), (0.5, true, 2));
        assert!((snapshot.tokens - 1210.0).abs() < 1e-9);
        assert_eq!(snapshot.log.len(), LOG_LINES);
        assert_eq!(snapshot.log.last().map(String::as_str), Some("[12-08 10:00:50] line 50"));
        request_pause(run).unwrap();
        assert!(read_run(run).unwrap().pause_asked);
        assert_eq!(read_run(run).unwrap().standing(true), Standing::Pausing);
        let mut done = state.clone();
        done["result"] = serde_json::json!({"status": "done", "reason": ""});
        fs::write(run.join("state.json"), serde_json::to_vec(&done).unwrap()).unwrap();
        assert_eq!(read_run(run).unwrap().standing(false), Standing::Done);
        done["result"]["status"] = "paused_budget".into();
        fs::write(run.join("state.json"), serde_json::to_vec(&done).unwrap()).unwrap();
        assert_eq!(read_run(run).unwrap().standing(false), Standing::Paused);
    }

    #[test]
    fn lists_runs_and_names_new_ones() {
        let folder = tempfile::tempdir().unwrap();
        let task = folder.path();
        assert!(runs(task).is_empty());
        for name in ["a", "b"] {
            fs::create_dir_all(task.join(RUNS).join(name)).unwrap();
            fs::write(task.join(RUNS).join(name).join(CONSOLE), "x").unwrap();
        }
        fs::create_dir_all(task.join(RUNS).join("empty")).unwrap();
        let mut listed = runs(task);
        listed.sort();
        assert_eq!(listed, ["a", "b"]);
        let name = new_run_name(task);
        assert!(name.starts_with("run-"));
        fs::create_dir_all(task.join(RUNS).join(&name)).unwrap();
        assert_eq!(new_run_name(task), format!("{name}-2"));
        assert!(!is_task(task) && !task_has_models(task));
        fs::write(task.join("task.toml"), "[task]\nname = \"x\"\n\n[models]\ntext = \"a/b\"\n").unwrap();
        assert!(is_task(task) && task_has_models(task));
    }

    #[test]
    fn remembers_recent_tasks() {
        let mut saved = Saved { run: Some("old".into()), ..Saved::default() };
        for index in 0..10 {
            saved.choose_task(&format!("D:\\task{index}"));
        }
        saved.choose_task("D:\\task3");
        assert_eq!(saved.tasks.len(), RECENT_TASKS);
        assert_eq!(saved.tasks[0], "D:\\task3");
        assert_eq!(saved.task.as_deref(), Some("D:\\task3"));
        assert_eq!(saved.run, None);
        let folder = tempfile::tempdir().unwrap();
        saved.save(folder.path());
        assert_eq!(Saved::load(folder.path()), saved);
    }

    #[test]
    fn tails_lines_across_the_read_window() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("big.log");
        let line = "中".repeat(100);
        fs::write(&path, (0..2000).map(|index| format!("{index} {line}\n")).collect::<String>()).unwrap();
        let lines = tail_lines(&path, 3);
        assert_eq!(lines, [format!("1997 {line}"), format!("1998 {line}"), format!("1999 {line}")]);
        assert!(tail_lines(&folder.path().join("missing"), 3).is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn knows_whether_a_python_runs() {
        assert!(!python_runs(0));
        // This test binary runs but is not a Python.
        assert!(!python_runs(std::process::id()));
    }
}
