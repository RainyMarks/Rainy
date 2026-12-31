//! The files a chat's write, edit and apply_patch calls changed, for review, keep and undo (3.x `session.ts` and
//! `shared/line-diff.ts`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use rainy_protocol::chat::TranscriptEntry;

/// Above this many differing lines the texts count as replaced rather than compared exactly.
const MAX_EDITS: usize = 4000;

fn lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    text.strip_suffix('\n').unwrap_or(text).split('\n').collect()
}

/// Lines a change added and removed (Myers' diff on lines); very different texts count as wholly replaced. Both texts
/// have LF line ends.
pub fn line_counts(before: &str, after: &str) -> (u64, u64) {
    let (a, b) = (lines(before), lines(after));
    let head = a.iter().zip(&b).take_while(|(left, right)| left == right).count();
    let tail = a[head..].iter().rev().zip(b[head..].iter().rev()).take_while(|(left, right)| left == right).count();
    let (a, b) = (&a[head..a.len() - tail], &b[head..b.len() - tail]);
    let (n, m) = (a.len() as i64, b.len() as i64);
    if n == 0 || m == 0 {
        return (m as u64, n as u64);
    }
    let max = (n + m).min(MAX_EDITS as i64);
    let offset = max + 1;
    let mut v = vec![0i64; (2 * max + 3) as usize];
    for d in 0..=max {
        let mut k = -d;
        while k <= d {
            let at = |k: i64| (offset + k) as usize;
            let mut x = if k == -d || (k != d && v[at(k - 1)] < v[at(k + 1)]) { v[at(k + 1)] } else { v[at(k - 1)] + 1 };
            let mut y = x - k;
            while x < n && y < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[at(k)] = x;
            if x >= n && y >= m {
                return (((d - n + m) / 2) as u64, ((d + n - m) / 2) as u64);
            }
            k += 2;
        }
    }
    (m as u64, n as u64)
}

/// Text of a changed file for comparison, read in its own encoding (UTF-8, UTF-16 with a byte-order mark or
/// GB18030, as the edit tools write it): no byte-order mark, LF line ends; `None` for binary or huge files.
pub fn change_text(bytes: &[u8]) -> Option<String> {
    let utf16 = bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]);
    if bytes.len() > 4 * 1024 * 1024 || (!utf16 && bytes[..bytes.len().min(8192)].contains(&0)) {
        return None;
    }
    // Read as UTF-8, a GB18030 file's Chinese would all become the same replacement characters.
    let text = crate::agent::tools::encoding::decode(bytes).map_or_else(|| String::from_utf8_lossy(bytes).into_owned(), |decoded| decoded.text);
    Some(text.strip_prefix('\u{feff}').unwrap_or(&text).replace("\r\n", "\n"))
}

/// How the platform's file system compares a path.
pub fn path_key(path: &str) -> String {
    if cfg!(windows) { path.to_lowercase() } else { path.to_owned() }
}

/// A path as the model knows it: relative to the working directory when inside it.
pub fn path_for_model(cwd: &str, path: &str) -> String {
    match crate::paths::relative_to(Path::new(cwd), Path::new(path)) {
        Some(inside) if !inside.is_empty() => inside,
        _ => path.to_owned(),
    }
}

/// One call that changed a file.
#[derive(Clone)]
pub struct Call {
    pub id: String,
    pub created: bool,
    pub undoable: bool,
}

/// The calls that changed one file, oldest first.
pub struct Group {
    pub path: String,
    pub calls: Vec<Call>,
}

/// One file a tool call changed: the id its undo goes by, the path as the call reported it, and how.
pub struct FileChange<'a> {
    pub id: String,
    pub path: &'a str,
    pub created: bool,
    pub undoable: bool,
}

/// The tools that change files.
pub const CHANGE_TOOLS: &[&str] = &["write", "edit", crate::agent::tools::patch::NAME];

/// The files one successful call changed: a `write` or `edit` changes one file under its call id, an `apply_patch`
/// call each file of its `details.files` under the file's own change id.
pub fn file_changes<'a>(tool_name: &str, tool_call_id: &str, details: &'a serde_json::Value) -> Vec<FileChange<'a>> {
    let one = |id: String, details: &'a serde_json::Value| {
        let path = details.get("path").and_then(|value| value.as_str())?;
        Some(FileChange {
            id,
            path,
            created: details.get("operation").and_then(|value| value.as_str()) == Some("create"),
            undoable: details.get("undoable").and_then(|value| value.as_bool()) == Some(true),
        })
    };
    match tool_name {
        "write" | "edit" => one(tool_call_id.to_owned(), details).into_iter().collect(),
        crate::agent::tools::patch::NAME => details
            .get("files")
            .and_then(|files| files.as_array())
            .into_iter()
            .flatten()
            .filter_map(|file| one(file.get("changeId")?.as_str()?.to_owned(), file))
            .collect(),
        _ => Vec::new(),
    }
}

/// Only the parts of a transcript used to review files. Keep original paths: a worktree
/// handoff can change the directory relative paths resolve against.
#[derive(Default)]
pub struct ReviewIndex {
    edits: Vec<(String, Call, bool)>,
    reverted: HashSet<String>,
}

impl ReviewIndex {
    pub fn new(entries: &[TranscriptEntry]) -> Self {
        let mut index = Self::default();
        for entry in entries {
            index.record(entry);
        }
        index
    }

    pub fn record(&mut self, entry: &TranscriptEntry) {
        match entry {
            // A partially failed call may still have an undo snapshot but is never a pending review.
            TranscriptEntry::ToolResult { tool_call_id, tool_name, is_error, details: Some(details), .. } => {
                for change in file_changes(tool_name, tool_call_id, details) {
                    self.edits.push((change.path.to_owned(), Call { id: change.id, created: change.created, undoable: change.undoable }, *is_error));
                }
            }
            TranscriptEntry::Context { reverted: Some(ids), .. } => self.reverted.extend(ids.iter().cloned()),
            _ => {}
        }
    }

    /// File changes neither kept nor undone, grouped in the order of each file's first pending change.
    pub fn pending(&self, kept: &HashSet<String>, cwd: &str) -> Vec<Group> {
        let mut groups: Vec<Group> = Vec::new();
        let mut index: HashMap<String, usize> = HashMap::new();
        for (path, call, failed) in &self.edits {
            if *failed || self.reverted.contains(&call.id) || kept.contains(&call.id) {
                continue;
            }
            let path = if Path::new(path).is_absolute() { PathBuf::from(path) } else { crate::paths::normalize(&Path::new(cwd).join(path)) };
            let path = path.to_string_lossy().into_owned();
            let at = *index.entry(path_key(&path)).or_insert_with(|| {
                groups.push(Group { path: path.clone(), calls: Vec::new() });
                groups.len() - 1
            });
            groups[at].calls.push(call.clone());
        }
        groups
    }

    pub fn undo_order(&self, ids: &[String]) -> Vec<String> {
        let mut wanted: HashSet<&str> = ids.iter().map(String::as_str).collect();
        self.edits.iter().rev()
            .filter(|(_, call, _)| wanted.remove(call.id.as_str()) && !self.reverted.contains(&call.id))
            .map(|(_, call, _)| call.id.clone())
            .collect()
    }
}

/// Extract file paths mentioned in a unified diff (e.g. Codex `turn/diff/updated`).
pub fn diff_paths(unified_diff: &str) -> Vec<String> {
    let mut paths = Vec::new();
    for line in unified_diff.lines() {
        let candidate = line
            .strip_prefix("+++ b/")
            .or_else(|| line.strip_prefix("+++ ").filter(|p| *p != "/dev/null"));
        if let Some(raw) = candidate {
            let trimmed = raw.split('\t').next().unwrap_or(raw).trim();
            if !trimmed.is_empty() && trimmed != "/dev/null" && !paths.iter().any(|p| p == trimmed) {
                paths.push(trimmed.to_owned());
            }
        }
    }
    paths
}

const MAX_GIT_BLOB_BYTES: usize = 4 * 1024 * 1024;

fn spawn_git(cwd: &Path, args: &[&str], env: Option<&BTreeMap<OsString, OsString>>, piped_stdin: bool) -> Option<std::process::Child> {
    let owned_env;
    let env = match env {
        Some(env) => env,
        None => {
            owned_env = crate::process::scrubbed_env();
            &owned_env
        }
    };
    let program = crate::process::resolve_executable("git", Some(env)).unwrap_or_else(|| PathBuf::from("git"));
    let mut cmd = std::process::Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .env_clear()
        .envs(env)
        .stdin(if piped_stdin { std::process::Stdio::piped() } else { std::process::Stdio::null() })
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.spawn().ok()
}

fn wait_git_with_timeout(child: &mut std::process::Child, timeout: std::time::Duration) -> Option<std::process::ExitStatus> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

fn git_cmd(cwd: &Path, args: &[&str], env: Option<&BTreeMap<OsString, OsString>>) -> Option<std::process::Output> {
    let mut child = spawn_git(cwd, args, env, false)?;
    let stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        use std::io::Read as _;
        let mut buf = Vec::new();
        let _ = stdout.take(MAX_GIT_BLOB_BYTES as u64 + 1).read_to_end(&mut buf);
        buf
    });
    let Some(status) = wait_git_with_timeout(&mut child, std::time::Duration::from_secs(3)) else {
        let _ = reader.join();
        return None;
    };
    let out = reader.join().ok()?;
    status.success().then_some(std::process::Output { status, stdout: out, stderr: Vec::new() })
}

/// Resolve the Git repository top-level directory once so callers can reuse it across status and `cat-file` calls.
pub fn git_toplevel(cwd: &Path, env: Option<&BTreeMap<OsString, OsString>>) -> Option<PathBuf> {
    let out = git_cmd(cwd, &["rev-parse", "--show-toplevel"], env)?;
    let text = String::from_utf8_lossy(&out.stdout);
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
}

/// Resolve the current `HEAD` commit object id (for cache invalidation on external Git repositories).
pub fn git_head_oid(top: &Path, env: Option<&BTreeMap<OsString, OsString>>) -> Option<String> {
    let out = git_cmd(top, &["rev-parse", "--verify", "HEAD"], env)?;
    let text = String::from_utf8_lossy(&out.stdout);
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Parse a `git cat-file --batch` / `--batch-check` object header (`<hex-oid> <type> <size>`).
/// Missing/ambiguous lines begin with the spec (`HEAD:...`) rather than a 40+ hex-char object id.
fn parse_cat_file_header(line: &str) -> Option<(&str, usize)> {
    let mut parts = line.split(' ');
    let oid = parts.next()?;
    let kind = parts.next()?;
    let size = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    if oid.len() < 40 || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let size = size.parse::<usize>().ok()?;
    Some((kind, size))
}

/// Check which repo-relative paths exist as blobs in `HEAD` using a single `git cat-file --batch-check` process.
/// Keys in the returned set use forward slashes (`/`).
pub fn git_head_exists_batch(top: &Path, rel_paths: &[String], env: Option<&BTreeMap<OsString, OsString>>) -> HashSet<String> {
    let mut unique: Vec<String> = Vec::with_capacity(rel_paths.len());
    let mut seen = HashSet::with_capacity(rel_paths.len());
    for rel in rel_paths {
        let norm = rel.replace('\\', "/");
        if !norm.is_empty() && !norm.contains(['\n', '\r']) && seen.insert(norm.clone()) {
            unique.push(norm);
        }
    }
    if unique.is_empty() {
        return HashSet::new();
    }
    let Some(mut child) = spawn_git(top, &["cat-file", "--batch-check"], env, true) else {
        return HashSet::new();
    };
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill();
        let _ = child.wait();
        return HashSet::new();
    };
    let input_specs: Vec<String> = unique.iter().map(|rel| format!("HEAD:{rel}\n")).collect();
    let writer = std::thread::spawn(move || {
        use std::io::Write as _;
        for spec in input_specs {
            if stdin.write_all(spec.as_bytes()).is_err() {
                break;
            }
        }
        // Drop `stdin` so git sees EOF and finishes cleanly.
    });
    let expected = unique;
    let reader = std::thread::spawn(move || {
        use std::io::{BufRead as _, BufReader};
        let mut reader = BufReader::new(stdout);
        let mut present = HashSet::new();
        let mut line = String::new();
        for rel in expected {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let trimmed = line.trim_end_matches(['\r', '\n']);
                    if let Some((kind, _)) = parse_cat_file_header(trimmed)
                        && kind == "blob"
                    {
                        present.insert(rel);
                    }
                }
            }
        }
        present
    });
    let timeout = std::time::Duration::from_secs(3 + (seen.len() as u64 / 50).min(7));
    let ok = wait_git_with_timeout(&mut child, timeout).is_some_and(|status| status.success());
    let _ = writer.join();
    let present = reader.join().unwrap_or_default();
    if ok { present } else { HashSet::new() }
}

/// Read `HEAD:<rel>` blob contents for multiple repo-relative paths using a single `git cat-file --batch` process.
/// Keys in the returned map use forward slashes (`/`). Blobs larger than 4 MiB are skipped without losing alignment.
pub fn git_head_batch(top: &Path, rel_paths: &[String], env: Option<&BTreeMap<OsString, OsString>>) -> HashMap<String, Vec<u8>> {
    let mut unique: Vec<String> = Vec::with_capacity(rel_paths.len());
    let mut seen = HashSet::with_capacity(rel_paths.len());
    for rel in rel_paths {
        let norm = rel.replace('\\', "/");
        if !norm.is_empty() && !norm.contains(['\n', '\r']) && seen.insert(norm.clone()) {
            unique.push(norm);
        }
    }
    if unique.is_empty() {
        return HashMap::new();
    }
    let Some(mut child) = spawn_git(top, &["cat-file", "--batch"], env, true) else {
        return HashMap::new();
    };
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill();
        let _ = child.wait();
        return HashMap::new();
    };
    let input_specs: Vec<String> = unique.iter().map(|rel| format!("HEAD:{rel}\n")).collect();
    let writer = std::thread::spawn(move || {
        use std::io::Write as _;
        for spec in input_specs {
            if stdin.write_all(spec.as_bytes()).is_err() {
                break;
            }
        }
    });
    let expected = unique;
    let reader = std::thread::spawn(move || {
        use std::io::{BufRead as _, BufReader, Read as _};
        let mut reader = BufReader::new(stdout);
        let mut blobs = HashMap::new();
        let mut header = String::new();
        for rel in expected {
            header.clear();
            match reader.read_line(&mut header) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let trimmed = header.trim_end_matches(['\r', '\n']);
                    let Some((kind, size)) = parse_cat_file_header(trimmed) else {
                        continue;
                    };
                    if kind == "blob" && size <= MAX_GIT_BLOB_BYTES {
                        let mut buf = vec![0u8; size];
                        if reader.read_exact(&mut buf).is_err() {
                            break;
                        }
                        let mut nl = [0u8; 1];
                        if reader.read_exact(&mut nl).is_err() {
                            break;
                        }
                        blobs.insert(rel, buf);
                    } else {
                        // Drain oversized or non-blob payload + trailing LF to stay aligned for remaining paths.
                        let to_skip = (size as u64).saturating_add(1);
                        if std::io::copy(&mut reader.by_ref().take(to_skip), &mut std::io::sink()).is_err() {
                            break;
                        }
                    }
                }
            }
        }
        blobs
    });
    let timeout = std::time::Duration::from_secs(3 + (seen.len() as u64 / 25).min(12));
    let ok = wait_git_with_timeout(&mut child, timeout).is_some_and(|status| status.success());
    let _ = writer.join();
    let blobs = reader.join().unwrap_or_default();
    if ok { blobs } else { HashMap::new() }
}

/// Read `HEAD:<rel>` bytes of a file in a Git repository for external-agent side-by-side Diff review.
#[allow(dead_code)]
pub fn git_head_content(cwd: &Path, path: &Path) -> Option<Vec<u8>> {
    git_head_content_with_env(cwd, path, None)
}

/// Read `HEAD:<rel>` bytes using an explicit child environment (e.g. `Runtime::resolve` with bundled MinGit).
pub fn git_head_content_with_env(cwd: &Path, path: &Path, env: Option<&BTreeMap<OsString, OsString>>) -> Option<Vec<u8>> {
    let top = git_toplevel(cwd, env)?;
    let rel = crate::paths::relative_to(&top, path)?;
    let spec = format!("HEAD:{}", rel.replace('\\', "/"));
    let out = git_cmd(&top, &["show", &spec], env)?;
    (out.stdout.len() <= MAX_GIT_BLOB_BYTES).then_some(out.stdout)
}

/// Merge dirty Git files and unified-diff paths into an external chat's pending review groups (`undoable: false`),
/// returning the resolved Git repository root so callers can reuse it without spawning `rev-parse` again.
pub fn pending_external_with_top(
    mut groups: Vec<Group>,
    kept: &HashSet<String>,
    cwd: &str,
    external_diff: Option<&str>,
    env: Option<&BTreeMap<OsString, OsString>>,
) -> (Vec<Group>, Option<PathBuf>) {
    let mut seen: HashSet<String> = groups.iter().map(|g| path_key(&g.path)).collect();
    let cwd_path = Path::new(cwd);
    let top = git_toplevel(cwd_path, env);

    // 1) Paths explicitly reported in the backend's unified diff, checked in one batched `git cat-file --batch-check`.
    if let Some(diff) = external_diff {
        let mut pending: Vec<(String, String, Option<String>)> = Vec::new();
        let mut rels_to_check: Vec<String> = Vec::new();
        for rel in diff_paths(diff) {
            let abs = if Path::new(&rel).is_absolute() { PathBuf::from(&rel) } else { crate::paths::normalize(&cwd_path.join(&rel)) };
            let abs_str = abs.to_string_lossy().into_owned();
            let id = format!("ext-diff:{rel}");
            if kept.contains(&id) || !seen.insert(path_key(&abs_str)) {
                continue;
            }
            let repo_rel = top.as_deref().and_then(|root| crate::paths::relative_to(root, &abs)).map(|r| r.replace('\\', "/"));
            if let Some(r) = &repo_rel {
                rels_to_check.push(r.clone());
            }
            pending.push((abs_str, id, repo_rel));
        }
        let existing = match (&top, rels_to_check.is_empty()) {
            (Some(root), false) => git_head_exists_batch(root, &rels_to_check, env),
            _ => HashSet::new(),
        };
        for (abs_str, id, repo_rel) in pending {
            let created = repo_rel.as_deref().is_none_or(|r| !existing.contains(r));
            groups.push(Group { path: abs_str, calls: vec![Call { id, created, undoable: false }] });
        }
    }

    // 2) Git workspace dirty files (catches edits made via shell commands or ACP tools without fileChange events).
    if let Some(ref top) = top
        && let Some(out) = git_cmd(cwd_path, &["status", "--porcelain=v2", "-z", "--untracked-files=all", "--", "."], env)
    {
        let text = String::from_utf8_lossy(&out.stdout);
        let fields: Vec<&str> = text.split('\0').collect();
        let mut idx = 0;
        while idx < fields.len() {
            let field = fields[idx];
            let (rel, created) = if field.starts_with("1 ") {
                let parts: Vec<&str> = field.split(' ').collect();
                let rel = parts.get(8..).map(|s| s.join(" ")).unwrap_or_default();
                let xy = parts.get(1).copied().unwrap_or("..");
                (rel, xy.starts_with('A'))
            } else if field.starts_with("2 ") {
                let parts: Vec<&str> = field.split(' ').collect();
                let rel = parts.get(9..).map(|s| s.join(" ")).unwrap_or_default();
                idx += 1;
                (rel, false)
            } else if let Some(rel) = field.strip_prefix("? ") {
                (rel.to_owned(), true)
            } else {
                idx += 1;
                continue;
            };
            idx += 1;
            if rel.is_empty() {
                continue;
            }
            let abs = crate::paths::normalize(&top.join(&rel));
            let abs_str = abs.to_string_lossy().into_owned();
            let id = format!("ext-git:{rel}");
            if kept.contains(&id) || !seen.insert(path_key(&abs_str)) {
                continue;
            }
            groups.push(Group { path: abs_str, calls: vec![Call { id, created, undoable: false }] });
        }
    }

    (groups, top)
}

/// Merge dirty Git files and unified-diff paths into an external chat's pending review groups (`undoable: false`).
pub fn pending_external(
    groups: Vec<Group>,
    kept: &HashSet<String>,
    cwd: &str,
    external_diff: Option<&str>,
    env: Option<&BTreeMap<OsString, OsString>>,
) -> Vec<Group> {
    pending_external_with_top(groups, kept, cwd, external_diff, env).0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_changed_lines() {
        assert_eq!(line_counts("a\nb\nc\n", "a\nx\nc\n"), (1, 1));
        assert_eq!(line_counts("", "a\nb"), (2, 0));
        assert_eq!(line_counts("a\nb\nc", "a\nc"), (0, 1));
        assert_eq!(line_counts("same", "same"), (0, 0));
        assert_eq!(change_text(b"\xef\xbb\xbfa\r\nb").as_deref(), Some("a\nb"));
        assert_eq!(change_text(b"a\0b"), None);
        let gbk = |text: &str| crate::agent::tools::encoding::encode(crate::agent::tools::encoding::Encoding::Gb18030, false, text).unwrap();
        assert_eq!(change_text(&gbk("旧文字\n")).as_deref(), Some("旧文字\n"));
        assert_ne!(change_text(&gbk("旧\n")), change_text(&gbk("新\n")));
    }

    #[test]
    fn lists_each_file_of_a_patch() {
        let result = |id: &str, name: &str, details: serde_json::Value| TranscriptEntry::ToolResult {
            id: format!("e-{id}"),
            ts: 0.0,
            tool_call_id: id.into(),
            tool_name: name.into(),
            content: Vec::new(),
            is_error: false,
            details: Some(details),
            duration_ms: None,
        };
        let entries = [
            result("w", "write", serde_json::json!({ "path": "a.txt", "operation": "create", "undoable": true })),
            result("p", "apply_patch", serde_json::json!({ "files": [
                { "changeId": "p#0", "path": "a.txt", "operation": "update", "undoable": true },
                { "changeId": "p#1", "path": "b.txt", "operation": "delete" },
            ] })),
        ];
        let index = ReviewIndex::new(&entries);
        let groups = index.pending(&HashSet::from(["p#1".to_owned()]), "/w");
        assert_eq!(groups.len(), 1);
        let ids: Vec<&str> = groups[0].calls.iter().map(|call| call.id.as_str()).collect();
        assert_eq!(ids, ["w", "p#0"]);
        assert!(groups[0].calls[0].created && groups[0].calls[1].undoable);
    }

    #[test]
    fn review_index_replays_keep_revert_and_failed_calls_in_order() {
        let mut index = ReviewIndex::default();
        let mut entries = Vec::new();
        for (id, error) in [("a", false), ("b", true), ("c", false), ("d", false)] {
            let entry = serde_json::from_value(serde_json::json!({
                "id": id, "kind": "toolResult", "toolCallId": id, "toolName": "edit", "isError": error,
                "details": {"path": "folder/a.txt", "undoable": true}
            })).unwrap();
            index.record(&entry);
            entries.push(entry);
        }
        let revert = serde_json::from_value(serde_json::json!({"id": "r", "kind": "context", "reverted": ["c"]})).unwrap();
        index.record(&revert);
        entries.push(revert);
        for index in [index, ReviewIndex::new(&entries)] {
            let pending = index.pending(&HashSet::from(["a".to_owned()]), "/project");
            assert_eq!(pending.len(), 1);
            assert_eq!(pending[0].calls.len(), 1);
            assert_eq!(pending[0].calls[0].id, "d");
            assert_eq!(index.undo_order(&["d", "a", "a", "b", "c", "unknown"].map(str::to_owned)), ["d", "b", "a"]);
        }
    }

    #[test]
    fn extracts_paths_from_unified_diff() {
        let diff = "--- /dev/null\n+++ b/src/new.rs\t2026-11-23\n@@ -0,0 +1 @@\n+fn a() {}\n--- a/README.md\n+++ b/README.md\n@@ -1 +1 @@\n-old\n+new\n--- a/removed.txt\n+++ /dev/null\n";
        assert_eq!(diff_paths(diff), vec!["src/new.rs", "README.md"]);
    }

    #[test]
    fn batched_git_helpers_read_blobs_and_detect_created_files() {
        let dir = tempfile::tempdir().unwrap();
        if git_cmd(dir.path(), &["init"], None).is_none() {
            return;
        }
        assert!(git_cmd(dir.path(), &["config", "user.name", "Rainy Test"], None).is_some());
        assert!(git_cmd(dir.path(), &["config", "user.email", "test@example.com"], None).is_some());
        std::fs::create_dir_all(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("a.txt"), "hello\nworld\n").unwrap();
        std::fs::write(dir.path().join("sub/b file.txt"), "line1\nline2\n").unwrap();
        assert!(git_cmd(dir.path(), &["add", "."], None).is_some());
        assert!(git_cmd(dir.path(), &["commit", "-m", "init"], None).is_some());

        let top = git_toplevel(dir.path(), None).unwrap();
        let oid = git_head_oid(&top, None).unwrap();
        assert!(oid.len() >= 40);

        let query = vec!["a.txt".into(), "sub/b file.txt".into(), "missing.txt".into(), "a.txt".into()];
        let exists = git_head_exists_batch(&top, &query, None);
        assert!(exists.contains("a.txt"));
        assert!(exists.contains("sub/b file.txt"));
        assert!(!exists.contains("missing.txt"));

        let blobs = git_head_batch(&top, &query, None);
        assert_eq!(blobs.get("a.txt").map(Vec::as_slice), Some(&b"hello\nworld\n"[..]));
        assert_eq!(blobs.get("sub/b file.txt").map(Vec::as_slice), Some(&b"line1\nline2\n"[..]));
        assert!(!blobs.contains_key("missing.txt"));

        // Modify a tracked file and add an untracked file; verify `pending_external_with_top` batches diff & status.
        std::fs::write(dir.path().join("a.txt"), "hello\nchanged\n").unwrap();
        std::fs::write(dir.path().join("new.txt"), "brand new\n").unwrap();
        let diff = "--- a/a.txt\n+++ b/a.txt\n@@ -1,2 +1,2 @@\n hello\n-world\n+changed\n--- /dev/null\n+++ b/new.txt\n@@ -0,0 +1 @@\n+brand new\n";
        let (groups, resolved_top) = pending_external_with_top(Vec::new(), &HashSet::new(), &dir.path().to_string_lossy(), Some(diff), None);
        assert!(resolved_top.is_some());
        let by_name: HashMap<String, bool> = groups
            .iter()
            .map(|g| (Path::new(&g.path).file_name().unwrap().to_string_lossy().into_owned(), g.calls[0].created))
            .collect();
        assert_eq!(by_name.get("a.txt"), Some(&false));
        assert_eq!(by_name.get("new.txt"), Some(&true));
    }
}
