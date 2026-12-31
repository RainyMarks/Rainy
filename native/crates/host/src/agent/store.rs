//! Chats on disk (3.x `store.ts`): `chats/<id>.jsonl` — a header line, then entry, metadata and review lines — and
//! `chats/index.json`. A 3.x or 4.0 Host reads what this one writes and the other way round.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead as _, BufReader, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use rainy_protocol::chat::{ExternalBackendRef, SwarmLink, TranscriptEntry, Worktree};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::{HostError, HostResult};
use crate::locale::l;
use crate::settings::ModelSelection;
use crate::store::{create_private_dir, read_json, write_atomic, write_json};

mod pages;
pub(super) use pages::{SparseIndex, history_around, history_start, missing_anchor, search_entries_slice};

#[derive(Clone, Copy, PartialEq)]
enum ReadMode {
    Metadata,
    Review,
    Full,
}

/// Format version of chat files.
pub const CHAT_FORMAT_VERSION: u64 = 1;

/// The entry a fork started from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Parent {
    pub session_id: String,
    pub entry_id: String,
}

/// The persisted summary of one chat; the run status is added by the session.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredChat {
    pub id: String,
    pub workspace_id: Option<String>,
    pub cwd: String,
    pub title: String,
    pub created_at: f64,
    pub updated_at: f64,
    pub archived: bool,
    pub pinned: bool,
    pub model: Option<ModelSelection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<Parent>,
    /// The chat's own permission mode; absent means the default from Settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<String>,
    /// When the user last saw the chat; see [`SessionSummary::read_at`](rainy_protocol::SessionSummary).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<Worktree>,
    /// Its place in a swarm (`/swarm`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swarm: Option<SwarmLink>,
    /// Orchestration's executor: the chat's model plans and this one carries the plan out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrate: Option<ModelSelection>,
    /// Persisted orchestration phase (`"plan"` or `"execute"`), optional for 3.x/4.x forward compatibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrate_phase: Option<String>,
    /// Persisted note explaining why the executor handed back to the planner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrate_note: Option<String>,
    /// External CLI agent backend owning this chat (`codex`, `antigravity`, `acp`), absent for native chats.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_backend: Option<ExternalBackendRef>,
    /// External backend's persisted thread/session id for resuming across turns and Host restarts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_thread_id: Option<String>,
}

/// Metadata changes, recorded as `meta` lines; later lines win.
#[derive(Clone, Debug, Default, Serialize)]
pub struct MetaPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
    /// `Some(None)` clears the chat's own model.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<Option<ModelSelection>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission: Option<String>,
    #[serde(rename = "readAt", skip_serializing_if = "Option::is_none")]
    pub read_at: Option<f64>,
    /// The working folder, when the chat moves between its worktree and the project's checkout.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// `Some(None)` ends the chat's worktree.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<Option<Worktree>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub swarm: Option<Option<SwarmLink>>,
    /// `Some(None)` ends orchestration.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub orchestrate: Option<Option<ModelSelection>>,
    #[serde(rename = "orchestratePhase", skip_serializing_if = "Option::is_none")]
    pub orchestrate_phase: Option<Option<String>>,
    #[serde(rename = "orchestrateNote", skip_serializing_if = "Option::is_none")]
    pub orchestrate_note: Option<Option<String>>,
    #[serde(rename = "externalBackend", skip_serializing_if = "Option::is_none")]
    pub external_backend: Option<Option<ExternalBackendRef>>,
    #[serde(rename = "externalThreadId", skip_serializing_if = "Option::is_none")]
    pub external_thread_id: Option<Option<String>>,
}

impl MetaPatch {
    fn apply(&self, chat: &mut StoredChat) {
        if let Some(title) = &self.title {
            chat.title = title.clone();
        }
        if let Some(archived) = self.archived {
            chat.archived = archived;
        }
        if let Some(pinned) = self.pinned {
            chat.pinned = pinned;
        }
        if let Some(model) = &self.model {
            chat.model = model.clone();
        }
        if let Some(permission) = &self.permission {
            chat.permission = Some(permission.clone());
        }
        if let Some(read_at) = self.read_at {
            chat.read_at = Some(read_at);
        }
        if let Some(cwd) = &self.cwd {
            chat.cwd = cwd.clone();
        }
        if let Some(worktree) = &self.worktree {
            chat.worktree = worktree.clone();
        }
        if let Some(swarm) = &self.swarm {
            chat.swarm = swarm.clone();
        }
        if let Some(orchestrate) = &self.orchestrate {
            chat.orchestrate = orchestrate.clone();
        }
        if let Some(phase) = &self.orchestrate_phase {
            chat.orchestrate_phase = phase.clone();
        }
        if let Some(note) = &self.orchestrate_note {
            chat.orchestrate_note = note.clone();
        }
        if let Some(backend) = &self.external_backend {
            chat.external_backend = backend.clone();
        }
        if let Some(thread_id) = &self.external_thread_id {
            chat.external_thread_id = thread_id.clone();
        }
    }
}

/// A chat file's content.
pub struct ChatFile {
    pub chat: StoredChat,
    pub entries: Vec<TranscriptEntry>,
    /// Write and edit calls whose changes the user reviewed and kept.
    pub kept: Vec<String>,
}

/// What a new chat starts with.
#[derive(Default)]
pub struct NewChat {
    pub workspace_id: Option<String>,
    pub cwd: String,
    pub parent: Option<Parent>,
    pub entries: Vec<TranscriptEntry>,
    pub title: String,
    pub model: Option<ModelSelection>,
    pub permission: Option<String>,
    pub worktree: Option<Worktree>,
    pub swarm: Option<SwarmLink>,
    pub external_backend: Option<ExternalBackendRef>,
}

pub(crate) fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn not_found() -> HostError {
    HostError::new("not-found", l("对话不存在。", "This chat does not exist."))
}

/// A chat file this version cannot read; it is left as it is.
fn unreadable(id: &str, detail: &str) -> HostError {
    HostError::other(l(&format!("无法读取对话文件 {id}.jsonl：{detail}"), &format!("The chat file {id}.jsonl cannot be read: {detail}")))
}

struct State {
    chats: HashMap<String, StoredChat>,
    /// Chats whose file this process has checked to end with a complete line.
    line_ended: HashSet<String>,
    index_pending: bool,
}

/// Reads and writes chat files; one per Host.
pub struct ChatStore {
    dir: PathBuf,
    /// Captured runtime handle so synchronous callers (even on plain threads) never panic in `schedule_index`.
    runtime: Option<tokio::runtime::Handle>,
    state: Mutex<State>,
    /// One writer per chat file at a time.
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    index_lock: Mutex<()>,
    /// Sparse disposable byte-offset index per chat (every ~100 entries plus recent anchors). Appends never shift earlier lines.
    page_offsets: Mutex<HashMap<String, SparseIndex>>,
    /// What searches read of the chat files, kept so the next search reads only what was appended since.
    searched: Mutex<SearchCache>,
    /// What usage counts read of each chat file (`usage.rs`).
    pub(super) tallied: Mutex<super::usage::TallyCache>,
}

/// How much memory searches keep the chats' message texts in. When the history holds more, the newest chats keep theirs
/// and each search that gets further reads the older ones from disk again: a fixed share rather than the least recently
/// used, because every search walks the chats in the same order and would evict just the texts the next one needs first.
const SEARCH_CACHE_BYTES: usize = 48 << 20;
/// The kept texts are dropped this long after the last search, so the Host gives the memory back between searches.
const SEARCH_CACHE_IDLE: Duration = Duration::from_secs(5 * 60);

/// The message texts searches keep, per chat, within `limit` bytes in all.
struct SearchCache {
    chats: HashMap<String, Searched>,
    /// The sum of [`Searched::bytes`] over `chats`.
    bytes: usize,
    limit: usize,
    idle: Duration,
    last_search: Option<Instant>,
    /// A task waits to drop the texts once searches stop.
    releasing: bool,
}

impl Default for SearchCache {
    fn default() -> Self {
        Self { chats: HashMap::new(), bytes: 0, limit: SEARCH_CACHE_BYTES, idle: SEARCH_CACHE_IDLE, last_search: None, releasing: false }
    }
}

impl SearchCache {
    /// Take a chat's texts out, or fresh ones that have read nothing yet.
    fn take(&mut self, id: &str) -> Searched {
        match self.chats.remove(id) {
            Some(entry) => {
                self.bytes -= entry.bytes();
                entry
            }
            None => Searched::default(),
        }
    }

    fn put(&mut self, id: String, entry: Searched) {
        self.bytes += entry.bytes();
        if let Some(old) = self.chats.insert(id, entry) {
            self.bytes -= old.bytes();
        }
    }

    fn clear(&mut self) {
        self.chats = HashMap::new();
        self.bytes = 0;
    }
}

/// The message texts read from a chat file for search, and how far it was read.
#[derive(Default)]
struct Searched {
    /// Bytes read, up to the end of the last complete line.
    read: u64,
    tail: super::util::JsonlTail,
    texts: Vec<SearchedText>,
    /// The file's size and modification time in the chat folder's listing taken before the texts were last brought up
    /// to date; while the listing still shows them, the file is not opened again.
    listed: Option<(u64, Option<SystemTime>)>,
}

/// A message text in lower case, for matching; a snippet reads it as written from its line in the file, so the texts
/// are kept once rather than twice.
struct SearchedText {
    lower: String,
    /// Where the text's line starts in the file, and which of that line's texts it is.
    line: u64,
    block: usize,
}

#[cfg(test)]
thread_local! {
    /// How many times this thread brought a chat's search texts up to date, so tests can see files are not opened
    /// needlessly.
    static SEARCH_UPDATES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Searched {
    /// Bring the texts up to date with the file at `path`, streaming lines incrementally via `JsonlTail::scan`.
    fn update(&mut self, path: &Path) -> std::io::Result<()> {
        #[cfg(test)]
        SEARCH_UPDATES.with(|count| count.set(count.get() + 1));
        let texts = &mut self.texts;
        let scan = self.tail.scan(path, |event| match event {
            super::util::TailEvent::Reset => texts.clear(),
            super::util::TailEvent::Line { offset, text } => {
                for (block, piece) in line_message_texts(text) {
                    texts.push(SearchedText { lower: piece.to_lowercase(), line: offset, block });
                }
            }
        })?;
        self.read = scan.offset;
        Ok(())
    }

    /// About the memory these texts take: the texts and their list, plus the entry, its key and the reader's small
    /// buffers.
    fn bytes(&self) -> usize {
        let text: usize = self.texts.iter().map(|text| text.lower.capacity()).sum();
        text + self.texts.capacity() * std::mem::size_of::<SearchedText>() + std::mem::size_of::<Self>() + 256
    }
}

/// The user's message and assistant text blocks of one JSONL line, with their index within that line.
fn line_message_texts(line: &str) -> Vec<(usize, String)> {
    // Cheap filter before parsing: images make lines large, and most lines are not messages.
    if !line.contains("\"entry\"")
        || !(line.contains("\"kind\":\"user\"")
            || line.contains("\"kind\":\"assistant\"")
            || line.contains("\"kind\": \"user\"")
            || line.contains("\"kind\": \"assistant\""))
    {
        return Vec::new();
    }
    let Ok(record) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    let entry = &record["entry"];
    let found: Vec<&str> = match entry["kind"].as_str() {
        Some("user") => entry["text"].as_str().into_iter().collect(),
        Some("assistant") => entry["message"]["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .collect(),
        _ => Vec::new(),
    };
    found.into_iter().enumerate().map(|(block, text)| (block, text.to_owned())).collect()
}

/// The message text `text` stands for, read as written from its line in the chat file at `path`; `None` when the line
/// no longer holds it (the file was rewritten since).
fn written_text(path: &Path, text: &SearchedText) -> Option<String> {
    let mut file = BufReader::new(std::fs::File::open(path).ok()?);
    file.seek(SeekFrom::Start(text.line)).ok()?;
    let mut line = String::new();
    file.read_line(&mut line).ok()?;
    let (_, written) = line_message_texts(line.trim_end_matches(['\r', '\n'])).into_iter().nth(text.block)?;
    (written.to_lowercase() == text.lower).then_some(written)
}

/// Typed JSONL serializer keeping `"type"` first (even without `serde_json/preserve_order`) and avoiding `Value` DOM allocation.
#[derive(Serialize)]
struct EntryRecord<'a> {
    #[serde(rename = "type")]
    record_type: &'static str,
    entry: &'a TranscriptEntry,
}

/// Typed JSONL serializer for `"review"` lines with `"type"` first.
#[derive(Serialize)]
struct ReviewRecord<'a> {
    #[serde(rename = "type")]
    record_type: &'static str,
    kept: &'a [String],
}

/// Fast typed wrapper for `"type":"entry"` JSONL lines (supports both 3.x `"type"`-first and 4.x `BTreeMap` `"type"`-last orders).
#[derive(Deserialize)]
pub(super) struct EntryLineFast {
    #[serde(rename = "type")]
    pub(super) record_type: String,
    pub(super) entry: TranscriptEntry,
}

pub(super) fn is_fast_entry_candidate(line: &str) -> bool {
    line.starts_with("{\"type\":\"entry\",") || line.ends_with(",\"type\":\"entry\"}")
}

fn serialize_entry_line(entry: &TranscriptEntry) -> HostResult<String> {
    serde_json::to_string(&EntryRecord { record_type: "entry", entry }).map_err(|error| HostError::other(error.to_string()))
}

/// An entry as stored. 3.x wrote what pi-ai held, which a provider could leave in shapes entries do not take: a
/// tool call's arguments as `null` or another JSON value, and counts the provider did not send as `null` (NaN in
/// JavaScript). Such an entry is brought into shape rather than skipped, so no history is lost; `None` when it is
/// still no entry.
fn parse_entry_owned(mut entry: Value) -> Option<TranscriptEntry> {
    if let Ok(parsed) = TranscriptEntry::deserialize(&entry) {
        return Some(parsed);
    }
    repair_entry(&mut entry);
    serde_json::from_value(entry).ok()
}

#[cfg(test)]
fn parse_entry(entry: &Value) -> Option<TranscriptEntry> {
    parse_entry_owned(entry.clone())
}

/// Parse an optional `meta` patch field: explicit `null` clears (`Some(None)`), valid value sets (`Some(Some(v))`),
/// and an unparseable future variant is ignored (`None`) rather than silently wiping existing metadata.
fn parse_meta_opt<T: serde::de::DeserializeOwned>(value: Option<&Value>) -> Option<Option<T>> {
    match value? {
        Value::Null => Some(None),
        other => serde_json::from_value::<T>(other.clone()).ok().map(Some),
    }
}

fn repair_entry(entry: &mut Value) {
    /// Fields that must be numbers or strings: `null` (or another JSON value) becomes the field's empty value.
    fn fill(object: Option<&mut Value>, numbers: &[&str], strings: &[&str]) {
        let Some(Value::Object(object)) = object else { return };
        for key in numbers {
            if object.get(*key).is_some_and(|value| !value.is_number()) {
                object.insert((*key).into(), json!(0));
            }
        }
        for key in strings {
            if object.get(*key).is_some_and(|value| !value.is_string()) {
                object.insert((*key).into(), json!(""));
            }
        }
    }
    fill(Some(entry), &["ts", "tokensBefore", "requests"], &[]);
    if entry["kind"] == "turn" {
        fill(Some(entry), &["durationMs"], &["provider", "model"]);
    }
    fill(entry.pointer_mut("/usage"), &["input", "output", "cacheRead", "cacheWrite"], &[]);
    fill(entry.pointer_mut("/message"), &["timestamp"], &["api", "provider", "model", "stopReason"]);
    fill(entry.pointer_mut("/message/usage"), &["input", "output", "cacheRead", "cacheWrite"], &[]);
    for block in entry.pointer_mut("/message/content").and_then(Value::as_array_mut).into_iter().flatten() {
        match block["type"].as_str() {
            Some("text") => fill(Some(block), &[], &["text"]),
            Some("thinking") => fill(Some(block), &[], &["thinking"]),
            Some("toolCall") => {
                fill(Some(block), &[], &["id", "name"]);
                // Arguments sent as a JSON text are read; anything else that is no object becomes no arguments.
                let arguments = match &block["arguments"] {
                    Value::Object(_) => None,
                    Value::String(text) => Some(serde_json::from_str::<Value>(text).ok().filter(Value::is_object).unwrap_or_else(|| json!({}))),
                    _ => Some(json!({})),
                };
                if let (Some(arguments), Some(block)) = (arguments, block.as_object_mut()) {
                    block.insert("arguments".into(), arguments);
                }
            }
            _ => {}
        }
    }
    for part in entry.pointer_mut("/content").and_then(Value::as_array_mut).into_iter().flatten() {
        if part["type"] == "text" {
            fill(Some(part), &[], &["text"]);
        }
    }
    if entry["kind"] == "toolResult" && !entry["isError"].is_boolean() {
        entry["isError"] = json!(false);
    }
}

fn modified_ms(path: &Path) -> f64 {
    std::fs::metadata(path).and_then(|info| info.modified()).ok().and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0.0, |elapsed| elapsed.as_millis() as f64)
}

impl ChatStore {
    /// Load the index, rebuilding it from the chat files when it is missing or unreadable.
    pub fn load(dir: PathBuf) -> HostResult<Arc<Self>> {
        create_private_dir(&dir)?;
        let store = Arc::new(Self {
            dir,
            runtime: tokio::runtime::Handle::try_current().ok(),
            state: Mutex::new(State {
                chats: HashMap::new(),
                line_ended: HashSet::new(),
                index_pending: false,
            }),
            locks: Mutex::default(),
            index_lock: Mutex::new(()),
            page_offsets: Mutex::default(),
            searched: Mutex::default(),
            tallied: Mutex::default(),
        });
        let index = read_json::<Value>(&store.dir.join("index.json"));
        let parsed = match index {
            Ok(Some(raw)) if raw["version"] == 1 => serde_json::from_value::<Vec<StoredChat>>(raw["chats"].clone()).ok(),
            Ok(None) => None,
            _ => {
                log::warn!("chat index unreadable, rebuilding");
                None
            }
        };
        match parsed {
            Some(chats) => store.state.lock().unwrap().chats = chats.into_iter().map(|chat| (chat.id.clone(), chat)).collect(),
            None => store.rebuild_index()?,
        }
        Ok(store)
    }

    /// Scan every chat file and rewrite the index.
    fn rebuild_index(&self) -> HostResult<()> {
        let mut chats = HashMap::new();
        for entry in std::fs::read_dir(&self.dir)?.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(id) = name.strip_suffix(".jsonl") else { continue };
            match self.read_file(id, ReadMode::Metadata) {
                Ok(Some(file)) => {
                    chats.insert(file.chat.id.clone(), file.chat);
                }
                Ok(None) => {}
                Err(error) => log::warn!("skipping chat {name}: {}", error.message),
            }
        }
        self.state.lock().unwrap().chats = chats;
        self.write_index()
    }

    pub(super) fn chat_path(&self, id: &str) -> PathBuf {
        self.path(id)
    }

    /// Snapshot `(len, modified)` for every `<id>.jsonl` in the chat directory in one `read_dir` call.
    pub(super) fn list_chat_files(&self) -> HashMap<String, (u64, Option<SystemTime>)> {
        std::fs::read_dir(&self.dir)
            .map(|dir| {
                dir.flatten()
                    .filter_map(|entry| {
                        let id = entry.file_name().into_string().ok()?.strip_suffix(".jsonl")?.to_owned();
                        let metadata = entry.metadata().ok()?;
                        Some((id, (metadata.len(), metadata.modified().ok())))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.jsonl"))
    }

    fn lock(&self, id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.locks.lock().unwrap().entry(id.to_owned()).or_default().clone()
    }

    /// Every chat, newest activity first.
    pub fn list(&self) -> Vec<StoredChat> {
        let mut chats: Vec<StoredChat> = self.state.lock().unwrap().chats.values().cloned().collect();
        chats.sort_by(|left, right| right.updated_at.total_cmp(&left.updated_at));
        chats
    }

    pub fn get(&self, id: &str) -> Option<StoredChat> {
        self.state.lock().unwrap().chats.get(id).cloned()
    }

    /// Create a chat, possibly with entries copied from another (a fork).
    pub fn create(self: &Arc<Self>, new: NewChat) -> HostResult<StoredChat> {
        let now = crate::text::now_ms() as f64;
        let chat = StoredChat {
            id: uuid::Uuid::new_v4().to_string(),
            workspace_id: new.workspace_id,
            cwd: new.cwd,
            title: new.title,
            created_at: now,
            updated_at: now,
            archived: false,
            pinned: false,
            model: new.model,
            parent: new.parent,
            permission: new.permission,
            read_at: Some(now),
            worktree: new.worktree,
            swarm: new.swarm,
            orchestrate: None,
            orchestrate_phase: None,
            orchestrate_note: None,
            external_backend: new.external_backend,
            external_thread_id: None,
        };
        let mut header = json!({ "type": "header", "version": CHAT_FORMAT_VERSION, "id": chat.id, "workspaceId": chat.workspace_id, "cwd": chat.cwd, "createdAt": now });
        if let Some(parent) = &chat.parent {
            header["parent"] = json!(parent);
        }
        let mut lines = vec![header.to_string()];
        for entry in &new.entries {
            lines.push(serialize_entry_line(entry)?);
        }
        let meta = MetaPatch {
            title: (!chat.title.is_empty()).then(|| chat.title.clone()),
            model: chat.model.clone().map(Some),
            permission: chat.permission.clone(),
            read_at: chat.read_at,
            worktree: chat.worktree.clone().map(Some),
            swarm: chat.swarm.clone().map(Some),
            external_backend: chat.external_backend.clone().map(Some),
            ..MetaPatch::default()
        };
        let meta = serde_json::to_value(&meta).unwrap_or_default();
        if meta.as_object().is_some_and(|fields| !fields.is_empty()) {
            let mut line = json!({ "type": "meta" });
            line.as_object_mut().unwrap().extend(meta.as_object().unwrap().clone());
            lines.push(line.to_string());
        }
        write_atomic(&self.path(&chat.id), format!("{}\n", lines.join("\n")).as_bytes())?;
        let mut state = self.state.lock().unwrap();
        state.line_ended.insert(chat.id.clone());
        state.chats.insert(chat.id.clone(), chat.clone());
        drop(state);
        self.schedule_index();
        Ok(chat)
    }

    /// A chat's entries in order. The file, which images can make large, is read and parsed off the async threads.
    pub async fn read(self: &Arc<Self>, id: &str) -> HostResult<ChatFile> {
        self.read_mode(id, ReadMode::Full).await
    }

    pub async fn read_review(self: &Arc<Self>, id: &str) -> HostResult<ChatFile> {
        self.require(id)?;
        self.read_mode(id, ReadMode::Review).await
    }

    async fn read_mode(self: &Arc<Self>, id: &str, mode: ReadMode) -> HostResult<ChatFile> {
        let lock = self.lock(id);
        let _guard = lock.lock().await;
        let (store, owned) = (self.clone(), id.to_owned());
        let file = tokio::task::spawn_blocking(move || store.read_file(&owned, mode)).await.map_err(|error| HostError::other(error.to_string()))??;
        file.ok_or_else(not_found)
    }

    fn read_file(&self, id: &str, mode: ReadMode) -> HostResult<Option<ChatFile>> {
        if !valid_id(id) {
            return Ok(None);
        }
        let path = self.path(id);
        let file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let mut reader = BufReader::with_capacity(64 * 1024, file);
        let mut raw_line = Vec::new();
        reader.read_until(b'\n', &mut raw_line)?;
        let header_text = String::from_utf8_lossy(&raw_line);
        let header: Value = serde_json::from_str(header_text.trim_end_matches(['\r', '\n'])).map_err(|error| unreadable(id, &error.to_string()))?;
        if header["type"] != "header" || header["version"] != CHAT_FORMAT_VERSION || !header["id"].is_string() {
            return Err(unreadable(id, &l("文件头的格式未知。", "its header has an unknown format.")));
        }
        let mut chat = StoredChat {
            id: header["id"].as_str().unwrap_or(id).to_owned(),
            workspace_id: header["workspaceId"].as_str().map(str::to_owned),
            cwd: header["cwd"].as_str().unwrap_or_default().to_owned(),
            title: String::new(),
            created_at: header["createdAt"].as_f64().unwrap_or(0.0),
            updated_at: modified_ms(&path),
            archived: false,
            pinned: false,
            model: None,
            parent: serde_json::from_value(header["parent"].clone()).ok(),
            permission: None,
            read_at: None,
            worktree: None,
            swarm: None,
            orchestrate: None,
            orchestrate_phase: None,
            orchestrate_note: None,
            external_backend: None,
            external_thread_id: None,
        };
        let (mut entries, mut kept, mut damaged) = (Vec::new(), Vec::new(), 0);
        loop {
            raw_line.clear();
            let read = reader.read_until(b'\n', &mut raw_line)?;
            if read == 0 {
                break;
            }
            let line = String::from_utf8_lossy(&raw_line);
            let line = line.trim_end_matches(['\r', '\n']);
            if line.is_empty() {
                continue;
            }
            // Most bytes in large chats are text or images. A native review only uses change
            // metadata, undo markers and kept call ids.
            if mode == ReadMode::Metadata && !line.contains("\"meta\"") {
                continue;
            }
            if mode == ReadMode::Review && !line.contains("\"meta\"") && !line.contains("\"review\"")
                && !line.contains("\"reverted\"") && !line.contains("\"toolName\"")
            {
                continue;
            }
            // Fast path for full reads: deserialize `"type":"entry"` directly into `TranscriptEntry` without
            // allocating an intermediate `serde_json::Value` DOM (matches both `"type"`-first and `BTreeMap` `"type"`-last orders);
            // fall back to `Value` + `repair_entry` only on error.
            if mode == ReadMode::Full
                && is_fast_entry_candidate(line)
                && let Ok(EntryLineFast { record_type, entry }) = serde_json::from_str::<EntryLineFast>(line)
                && record_type == "entry"
            {
                entries.push(entry);
                continue;
            }
            // A crash can leave a partial line; records appended later start on the next one.
            let Ok(mut record) = serde_json::from_str::<Value>(line) else {
                damaged += 1;
                continue;
            };
            match record["type"].as_str() {
                Some("meta") => {
                    let patch = MetaPatch {
                        title: record["title"].as_str().map(str::to_owned),
                        archived: record["archived"].as_bool(),
                        pinned: record["pinned"].as_bool(),
                        model: parse_meta_opt(record.get("model")),
                        permission: record["permission"].as_str().filter(|mode| ["read-only", "ask", "auto"].contains(mode)).map(str::to_owned),
                        read_at: record["readAt"].as_f64(),
                        cwd: record["cwd"].as_str().filter(|cwd| !cwd.is_empty()).map(str::to_owned),
                        worktree: parse_meta_opt(record.get("worktree")),
                        swarm: parse_meta_opt(record.get("swarm")),
                        orchestrate: parse_meta_opt(record.get("orchestrate")),
                        orchestrate_phase: match record.get("orchestratePhase") {
                            Some(Value::Null) => Some(None),
                            Some(phase) => phase.as_str().filter(|p| matches!(*p, "plan" | "execute")).map(|p| Some(p.to_owned())),
                            None => None,
                        },
                        orchestrate_note: match record.get("orchestrateNote") {
                            Some(Value::Null) => Some(None),
                            Some(note) => note.as_str().map(|n| Some(n.to_owned())),
                            None => None,
                        },
                        external_backend: parse_meta_opt(record.get("externalBackend")),
                        external_thread_id: match record.get("externalThreadId") {
                            Some(Value::Null) => Some(None),
                            Some(id) => id.as_str().map(|s| Some(s.to_owned())),
                            None => None,
                        },
                    };
                    patch.apply(&mut chat);
                }
                Some("entry") if mode != ReadMode::Metadata => {
                    let mut raw = record.get_mut("entry").map(Value::take).unwrap_or(Value::Null);
                    if mode == ReadMode::Review {
                        match raw["kind"].as_str() {
                            Some("toolResult") if raw["toolName"].as_str().is_some_and(|name| super::changes::CHANGE_TOOLS.contains(&name)) => {
                                raw["content"] = json!([]);
                            }
                            Some("context") if raw["reverted"].is_array() => {}
                            _ => continue,
                        }
                    }
                    match parse_entry_owned(raw) {
                        Some(entry) => entries.push(entry),
                        None => damaged += 1,
                    }
                }
                Some("review") if mode != ReadMode::Metadata => kept.extend(record["kept"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned)),
                _ => {}
            }
        }
        if damaged > 0 {
            log::warn!("chat {id}: skipped {damaged} damaged line(s)");
        }
        // `mark_read` keeps `read_at` in `index.json` without appending repetitive `.jsonl` meta lines;
        // merge the newest in-memory timestamp so opening a session never regresses `read_at`.
        if let Some(indexed_read) = self.state.lock().unwrap().chats.get(id).and_then(|stored| stored.read_at) {
            chat.read_at = Some(chat.read_at.map_or(indexed_read, |disk| disk.max(indexed_read)));
        }
        Ok(Some(ChatFile { chat, entries, kept }))
    }

    /// Append whole lines, starting on a new line when a crash left the last one partial.
    /// Called with the chat's lock held; a chat deleted while the caller waited for it is not written again.
    fn append_lines(&self, id: &str, text: &str) -> HostResult<()> {
        self.require(id)?;
        let path = self.path(id);
        let checked = self.state.lock().unwrap().line_ended.contains(id);
        let mut file = std::fs::OpenOptions::new().append(true).read(true).create(true).open(&path)?;
        let mut text = text.to_owned();
        if !checked {
            let size = file.metadata()?.len();
            if size > 0 {
                let mut last = [0u8];
                file.seek(SeekFrom::Start(size - 1))?;
                file.read_exact(&mut last)?;
                if last[0] != b'\n' {
                    text.insert(0, '\n');
                }
            }
            self.state.lock().unwrap().line_ended.insert(id.to_owned());
        }
        file.write_all(text.as_bytes())?;
        Ok(())
    }

    async fn append_lines_locked(
        self: &Arc<Self>,
        id: &str,
        guard: tokio::sync::OwnedMutexGuard<()>,
        text: String,
    ) -> HostResult<()> {
        let store = self.clone();
        let owned = id.to_owned();
        // Move the owned per-chat lock into the blocking task so write ordering survives async future cancellation.
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            store.append_lines(&owned, &text)
        })
        .await
        .map_err(|error| HostError::other(error.to_string()))?
    }

    fn require(&self, id: &str) -> HostResult<()> {
        if self.state.lock().unwrap().chats.contains_key(id) { Ok(()) } else { Err(not_found()) }
    }

    /// Append entries off the async threads.
    pub async fn append(self: &Arc<Self>, id: &str, entries: &[TranscriptEntry]) -> HostResult<()> {
        if entries.is_empty() {
            return Ok(());
        }
        self.require(id)?;
        let mut lines = String::new();
        for entry in entries {
            lines.push_str(&serialize_entry_line(entry)?);
            lines.push('\n');
        }
        let guard = self.lock(id).lock_owned().await;
        self.append_lines_locked(id, guard, lines).await?;
        if let Some(chat) = self.state.lock().unwrap().chats.get_mut(id) {
            chat.updated_at = crate::text::now_ms() as f64;
        }
        self.schedule_index();
        Ok(())
    }

    /// Record that the user reviewed and kept the changes of some write and edit calls.
    pub async fn keep(self: &Arc<Self>, id: &str, tool_call_ids: &[String]) -> HostResult<()> {
        if tool_call_ids.is_empty() {
            return Ok(());
        }
        self.require(id)?;
        let mut line = serde_json::to_string(&ReviewRecord { record_type: "review", kept: tool_call_ids })
            .map_err(|error| HostError::other(error.to_string()))?;
        line.push('\n');
        let guard = self.lock(id).lock_owned().await;
        self.append_lines_locked(id, guard, line).await
    }

    /// Update `read_at` in memory and schedule a coalesced `index.json` write without appending `.jsonl` churn.
    pub fn mark_read(self: &Arc<Self>, id: &str, read_at: f64) -> HostResult<StoredChat> {
        let chat = {
            let mut state = self.state.lock().unwrap();
            let chat = state.chats.get_mut(id).ok_or_else(not_found)?;
            if chat.read_at.is_some_and(|existing| existing >= read_at) {
                return Ok(chat.clone());
            }
            chat.read_at = Some(read_at);
            chat.clone()
        };
        self.schedule_index();
        Ok(chat)
    }

    /// Record metadata changes; returns the updated summary.
    pub async fn set_meta(self: &Arc<Self>, id: &str, patch: MetaPatch) -> HostResult<StoredChat> {
        self.require(id)?;
        let mut line = json!({ "type": "meta" });
        if let Value::Object(fields) = serde_json::to_value(&patch).unwrap_or_default() {
            line.as_object_mut().unwrap().extend(fields);
        }
        let encoded = format!("{line}\n");
        let guard = self.lock(id).lock_owned().await;
        let store = self.clone();
        let owned = id.to_owned();
        let chat = tokio::task::spawn_blocking(move || {
            let _guard = guard;
            store.append_lines(&owned, &encoded)?;
            let mut state = store.state.lock().unwrap();
            let chat = state.chats.get_mut(&owned).ok_or_else(not_found)?;
            patch.apply(chat);
            Ok::<StoredChat, HostError>(chat.clone())
        })
        .await
        .map_err(|error| HostError::other(error.to_string()))??;
        self.schedule_index();
        Ok(chat)
    }

    /// Give an untitled chat the title derived from its first message; a title the user set first is kept.
    pub async fn set_default_title(self: &Arc<Self>, id: &str, title: &str) -> HostResult<StoredChat> {
        self.require(id)?;
        let guard = self.lock(id).lock_owned().await;
        let store = self.clone();
        let owned = id.to_owned();
        let title = title.to_owned();
        let (chat, changed) = tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let untitled = store.get(&owned).is_some_and(|chat| chat.title.is_empty());
            if untitled {
                let encoded = format!("{}\n", json!({ "type": "meta", "title": title }));
                store.append_lines(&owned, &encoded)?;
                if let Some(chat) = store.state.lock().unwrap().chats.get_mut(&owned) {
                    chat.title = title;
                }
            }
            let chat = store.get(&owned).ok_or_else(not_found)?;
            Ok::<(StoredChat, bool), HostError>((chat, untitled))
        })
        .await
        .map_err(|error| HostError::other(error.to_string()))??;
        if changed {
            self.schedule_index();
        }
        Ok(chat)
    }

    /// Delete a chat file off the async threads.
    pub async fn delete(self: &Arc<Self>, id: &str) -> HostResult<()> {
        if !valid_id(id) {
            return Err(not_found());
        }
        let guard = self.lock(id).lock_owned().await;
        let store = self.clone();
        let owned = id.to_owned();
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let path = store.path(&owned);
            match std::fs::remove_file(path) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(HostError::from(error)),
                _ => {}
            }
            // Still holding the owned per-chat lock, so a write waiting for it finds the chat gone.
            let mut state = store.state.lock().unwrap();
            state.chats.remove(&owned);
            state.line_ended.remove(&owned);
            Ok(())
        })
        .await
        .map_err(|error| HostError::other(error.to_string()))??;
        self.locks.lock().unwrap().remove(id);
        self.page_offsets.lock().unwrap().remove(id);
        self.searched.lock().unwrap().take(id);
        self.tallied.lock().unwrap().remove(id);
        self.schedule_index();
        Ok(())
    }

    fn schedule_index(self: &Arc<Self>) {
        {
            let mut state = self.state.lock().unwrap();
            if state.index_pending {
                return;
            }
            state.index_pending = true;
        }
        let handle = self.runtime.clone().or_else(|| tokio::runtime::Handle::try_current().ok());
        let Some(handle) = handle else {
            // Plain thread without a Tokio runtime: write synchronously instead of panicking under `panic = "abort"`.
            self.state.lock().unwrap().index_pending = false;
            if let Err(error) = self.write_index() {
                log::warn!("chat index write failed: {}", error.message);
            }
            return;
        };
        let store = self.clone();
        handle.spawn(async move {
            tokio::time::sleep(Duration::from_millis(500)).await;
            store.state.lock().unwrap().index_pending = false;
            let writer = store.clone();
            match tokio::task::spawn_blocking(move || writer.write_index()).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => log::warn!("chat index write failed: {}", error.message),
                Err(error) => log::warn!("chat index writer task failed: {error}"),
            }
        });
    }

    fn write_index(&self) -> HostResult<()> {
        let _guard = self.index_lock.lock().unwrap();
        let chats: Vec<StoredChat> = self.state.lock().unwrap().chats.values().cloned().collect();
        write_json(&self.dir.join("index.json"), &json!({ "version": 1, "chats": chats }))?;
        Ok(())
    }

    /// Chats whose title or messages (the user's and the replies' text) hold every word of `words` (lower case),
    /// newest first, at most `limit`, each with a line around its first match. Reads the files: call it off the async
    /// threads.
    pub fn search(self: &Arc<Self>, words: &[String], limit: usize) -> Vec<(String, String)> {
        if words.is_empty() {
            return Vec::new();
        }
        let chats = self.list();
        // One listing of the chat folder gives every file's size and modification time; on Windows it opens no file,
        // where checking each file by opening it costs about a tenth of a millisecond with real-time protection on.
        let files = self.list_chat_files();
        let mut cache = self.searched.lock().unwrap();
        let listed: HashSet<&str> = chats.iter().map(|chat| chat.id.as_str()).collect();
        let gone: Vec<String> = cache.chats.keys().filter(|id| !listed.contains(id.as_str())).cloned().collect();
        for id in gone {
            cache.take(&id);
        }
        let mut found = Vec::new();
        // `chats[unkept..]` keep no texts: theirs were dropped, oldest first, to make room for newer chats' texts.
        let mut unkept = chats.len();
        for (at, chat) in chats.iter().enumerate() {
            if found.len() >= limit {
                break;
            }
            let mut read = cache.take(&chat.id);
            let path = self.path(&chat.id);
            // A file the listing shows as before is not opened; a changed or missing one is checked in full (the reader
            // also notices truncation, rewriting and replacement).
            let file = files.get(chat.id.as_str()).copied();
            if file.is_none() || read.listed != file {
                if read.update(&path).is_err() {
                    continue;
                }
                read.listed = file;
            }
            let title = chat.title.to_lowercase();
            if words.iter().all(|word| title.contains(word.as_str()) || read.texts.iter().any(|text| text.lower.contains(word.as_str()))) {
                let snippet = read
                    .texts
                    .iter()
                    .find(|text| text.lower.contains(words[0].as_str()))
                    .map(|text| snippet(written_text(&path, text).as_deref().unwrap_or(&text.lower), &words[0]))
                    .unwrap_or_default();
                found.push((chat.id.clone(), snippet));
            }
            // Keep these texts if they fit, dropping those of the oldest chats this search has not reached yet; texts
            // bigger than the whole limit are read each time and push nothing out.
            let size = read.bytes();
            if size <= cache.limit {
                while cache.bytes + size > cache.limit && unkept > at + 1 {
                    unkept -= 1;
                    cache.take(&chats[unkept].id);
                }
                if cache.bytes + size <= cache.limit {
                    cache.put(chat.id.clone(), read);
                }
            }
        }
        cache.last_search = Some(Instant::now());
        let idle = cache.idle;
        let release = !std::mem::replace(&mut cache.releasing, true);
        drop(cache);
        if release {
            self.release_search_cache_when_idle(idle);
        }
        found
    }

    /// Drop the texts searches keep once none has run for `idle`.
    fn release_search_cache_when_idle(self: &Arc<Self>, idle: Duration) {
        let Some(handle) = self.runtime.clone().or_else(|| tokio::runtime::Handle::try_current().ok()) else {
            // A plain thread without a runtime: the texts stay within their limit, and the next search tries again.
            self.searched.lock().unwrap().releasing = false;
            return;
        };
        let store = Arc::downgrade(self);
        handle.spawn(async move {
            let mut wait = idle;
            loop {
                tokio::time::sleep(wait).await;
                let Some(store) = store.upgrade() else { return };
                match store.release_search_cache_if_idle() {
                    Some(next) => wait = next,
                    None => return,
                }
            }
        });
    }

    /// Drop the texts searches keep if none has run for their idle time; otherwise how long until it may have.
    fn release_search_cache_if_idle(&self) -> Option<Duration> {
        // A search holds the lock: look again when it is likely done.
        let Ok(mut cache) = self.searched.try_lock() else { return Some(Duration::from_secs(1)) };
        let idle = cache.last_search.map_or(cache.idle, |at| at.elapsed());
        if idle < cache.idle {
            return Some(cache.idle - idle);
        }
        cache.clear();
        cache.releasing = false;
        None
    }

    /// Write any pending index change now.
    pub fn flush(&self) -> HostResult<()> {
        self.state.lock().unwrap().index_pending = false;
        self.write_index()
    }
}

/// About 90 characters of `text` around the first place `word` (lower case) is, on one line.
pub(super) fn snippet(text: &str, word: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let lower: Vec<char> = text.to_lowercase().chars().collect();
    let target: Vec<char> = word.chars().collect();
    let at = if lower.len() == chars.len() { lower.windows(target.len().max(1)).position(|window| window == target.as_slice()).unwrap_or(0) } else { 0 };
    let start = at.saturating_sub(30);
    let end = (start + 90).min(chars.len());
    let mut out: String = chars[start..end].iter().map(|c| if c.is_whitespace() { ' ' } else { *c }).collect();
    out = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if start > 0 {
        out.insert(0, '…');
    }
    if end < chars.len() {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_write_waiting_on_a_delete_does_not_bring_the_chat_back() {
        let dir = std::env::temp_dir().join(format!("rainy-chats-{}", uuid::Uuid::new_v4()));
        let store = ChatStore::load(dir.clone()).unwrap();
        let chat = store.create(NewChat { cwd: "/w".into(), ..NewChat::default() }).unwrap();
        let held = store.lock(&chat.id);
        let guard = held.lock().await;
        // The delete waits first, then a write that found the chat still there.
        let deleting = tokio::spawn({
            let (store, id) = (store.clone(), chat.id.clone());
            async move { store.delete(&id).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let writing = tokio::spawn({
            let (store, id) = (store.clone(), chat.id.clone());
            async move {
                let entry: TranscriptEntry = serde_json::from_value(json!({ "kind": "notice", "id": "e1", "ts": 1, "level": "info", "text": "late" })).unwrap();
                store.append(&id, &[entry]).await
            }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        drop(guard);
        deleting.await.unwrap().unwrap();
        assert!(writing.await.unwrap().is_err());
        assert!(!store.path(&chat.id).exists(), "the deleted chat's file came back without its first line");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn writes_and_reads_3x_files() {
        let dir = std::env::temp_dir().join(format!("rainy-chats-{}", uuid::Uuid::new_v4()));
        let store = ChatStore::load(dir.clone()).unwrap();
        let chat = store.create(NewChat { cwd: "/w".into(), permission: Some("ask".into()), ..NewChat::default() }).unwrap();
        let entry: TranscriptEntry = serde_json::from_value(json!({ "kind": "user", "id": "e1", "ts": 1, "text": "找到 needle 了" })).unwrap();
        store.append(&chat.id, &[entry]).await.unwrap();
        store.set_meta(&chat.id, MetaPatch { title: Some("T".into()), ..MetaPatch::default() }).await.unwrap();
        store.keep(&chat.id, &["c1".into()]).await.unwrap();
        // A partial line from a crash is skipped and later records start on a new line.
        std::fs::OpenOptions::new().append(true).open(store.path(&chat.id)).unwrap().write_all(b"{\"type\":\"entry\",\"en").unwrap();
        store.flush().unwrap();
        let fresh = ChatStore::load(dir.clone()).unwrap();
        fresh.append(&chat.id, &[serde_json::from_value(json!({ "kind": "notice", "id": "e2", "ts": 2, "level": "info", "text": "x" })).unwrap()]).await.unwrap();
        let file = fresh.read(&chat.id).await.unwrap();
        assert_eq!(file.entries.len(), 2);
        assert_eq!((file.chat.title.as_str(), file.chat.permission.as_deref(), file.kept.as_slice()), ("T", Some("ask"), &["c1".to_owned()][..]));
        fresh.delete(&chat.id).await.unwrap();
        assert!(fresh.get(&chat.id).is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn remembers_what_was_read_and_the_worktree_and_finds_messages() {
        let dir = std::env::temp_dir().join(format!("rainy-chats-{}", uuid::Uuid::new_v4()));
        let store = ChatStore::load(dir.clone()).unwrap();
        let worktree = Worktree { path: "/h/worktrees/p-1".into(), repository: "/p".into(), base: "abc".into(), branch: None };
        let chat = store.create(NewChat { cwd: "/h/worktrees/p-1".into(), worktree: Some(worktree.clone()), ..NewChat::default() }).unwrap();
        assert!(chat.read_at.is_some());
        let user: TranscriptEntry = serde_json::from_value(json!({ "kind": "user", "id": "e1", "ts": 1, "text": "请修复 Login 页面的样式" })).unwrap();
        let reply: TranscriptEntry = serde_json::from_value(json!({ "kind": "assistant", "id": "e2", "ts": 2, "message": { "content": [{ "type": "text", "text": "已经把按钮改成圆角。" }] } })).unwrap();
        store.append(&chat.id, &[user, reply]).await.unwrap();
        let other = store.create(NewChat { cwd: "/p".into(), title: "无关".into(), ..NewChat::default() }).unwrap();
        let words = |query: &str| query.split_whitespace().map(str::to_lowercase).collect::<Vec<_>>();
        let found = store.search(&words("login 圆角"), 10);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0, chat.id);
        assert!(found[0].1.contains("Login"), "{}", found[0].1);
        assert_eq!(store.search(&words("无关"), 10)[0].0, other.id);
        assert!(store.search(&words("login 不存在的词"), 10).is_empty());
        // A later search reads only what was appended, and still finds it.
        let read = store.searched.lock().unwrap().chats[&chat.id].read;
        let later: TranscriptEntry = serde_json::from_value(
            json!({ "kind": "user", "id": "e3", "ts": 3, "text": "再加一个暗色主题" }),
        )
        .unwrap();
        store.append(&chat.id, &[later]).await.unwrap();
        assert_eq!(store.search(&words("暗色"), 10)[0].0, chat.id);
        {
            let searched = store.searched.lock().unwrap();
            assert!(searched.chats[&chat.id].read > read);
            assert_eq!(searched.chats[&chat.id].texts.len(), 3);
        }
        // A file written anew is read again from its start.
        let path = store.path(&chat.id);
        let original = std::fs::read_to_string(&path).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        write_atomic(&path, original.replace("请修复", "请检查").as_bytes()).unwrap();
        assert!(store.search(&words("请修复"), 10).is_empty());
        assert_eq!(store.search(&words("请检查"), 10)[0].0, chat.id);
        assert_eq!(store.searched.lock().unwrap().chats[&chat.id].texts.len(), 3);
        // Handing off: the chat moves to the checkout and ends its worktree; both survive a restart.
        store.set_meta(&chat.id, MetaPatch { read_at: Some(5e12), cwd: Some("/p".into()), worktree: Some(None), ..MetaPatch::default() }).await.unwrap();
        let file = ChatStore::load(dir.clone()).unwrap().read(&chat.id).await.unwrap();
        assert_eq!((file.chat.read_at, file.chat.cwd.as_str(), file.chat.worktree), (Some(5e12), "/p", None));
        store.set_meta(&chat.id, MetaPatch { worktree: Some(Some(Worktree { branch: Some("b".into()), ..worktree })), ..MetaPatch::default() }).await.unwrap();
        let file = ChatStore::load(dir.clone()).unwrap().read(&chat.id).await.unwrap();
        assert_eq!(file.chat.worktree.and_then(|worktree| worktree.branch).as_deref(), Some("b"));
        // External backend & thread id persist across index rebuilds and chat reloads.
        let ext = ExternalBackendRef { kind: "codex".into(), binary: Some("/bin/codex".into()), args: Vec::new(), label: None };
        let ext_chat = store.create(NewChat { cwd: "/p".into(), external_backend: Some(ext.clone()), ..NewChat::default() }).unwrap();
        store.set_meta(&ext_chat.id, MetaPatch { external_thread_id: Some(Some("thread-99".into())), ..MetaPatch::default() }).await.unwrap();
        store.flush().unwrap();
        let _ = std::fs::remove_file(dir.join("index.json"));
        let rebuilt = ChatStore::load(dir.clone()).unwrap();
        let loaded = rebuilt.read(&ext_chat.id).await.unwrap();
        assert_eq!(loaded.chat.external_backend, Some(ext));
        assert_eq!(loaded.chat.external_thread_id.as_deref(), Some("thread-99"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn keeps_entries_pi_ai_left_in_odd_shapes() {
        let reply = json!({
            "kind": "assistant", "id": "a1", "ts": 1,
            "message": {
                "role": "assistant", "api": "openai-completions", "provider": "p", "model": "m", "stopReason": "toolUse", "timestamp": 1,
                "usage": { "input": null, "output": 5, "cacheRead": null, "cacheWrite": 0, "totalTokens": null },
                "content": [
                    { "type": "text", "text": "x" },
                    { "type": "toolCall", "id": "c1", "name": "read", "arguments": null },
                    { "type": "toolCall", "id": "c2", "name": "read", "arguments": "{\"path\":\"a\"}" },
                    { "type": "toolCall", "id": "c3", "name": "read", "arguments": [1] },
                ],
            },
        });
        let Some(TranscriptEntry::Assistant { message, .. }) = parse_entry(&reply) else { panic!("the reply was dropped") };
        assert_eq!((message.usage.input, message.usage.output), (0.0, 5.0));
        let arguments: Vec<Value> = message.content.iter().filter_map(|block| if let rainy_protocol::chat::AssistantBlock::ToolCall { arguments, .. } = block { Some(Value::Object(arguments.clone())) } else { None }).collect();
        assert_eq!(arguments, [json!({}), json!({ "path": "a" }), json!({})]);
        let turn = json!({ "kind": "turn", "id": "t1", "ts": 2, "durationMs": null, "usage": { "input": 1, "output": null, "cacheRead": 0, "cacheWrite": 0 }, "provider": "p", "model": "m", "requests": 1 });
        assert!(matches!(parse_entry(&turn), Some(TranscriptEntry::Turn { .. })));
        let result = json!({ "kind": "toolResult", "id": "r1", "ts": 3, "toolCallId": "c1", "toolName": "read", "content": [{ "type": "text", "text": null }], "isError": null });
        assert!(matches!(parse_entry(&result), Some(TranscriptEntry::ToolResult { is_error: false, .. })));
        assert!(parse_entry(&json!({ "kind": "unknown", "id": "x" })).is_none());
    }

    /// A chat whose one message is `text`, made a little after the previous one so the newest-first order is fixed.
    fn chat_saying(store: &Arc<ChatStore>, text: &str) -> String {
        std::thread::sleep(Duration::from_millis(5));
        let entry: TranscriptEntry = serde_json::from_value(json!({ "kind": "user", "id": "e1", "ts": 1, "text": text })).unwrap();
        store.create(NewChat { cwd: "/w".into(), entries: vec![entry], ..NewChat::default() }).unwrap().id
    }

    /// The chats whose texts searches keep, sorted, after checking the bookkeeping.
    fn kept(store: &ChatStore) -> Vec<String> {
        let cache = store.searched.lock().unwrap();
        assert!(cache.bytes <= cache.limit, "{} bytes kept over a limit of {}", cache.bytes, cache.limit);
        assert_eq!(cache.bytes, cache.chats.values().map(Searched::bytes).sum::<usize>());
        let mut ids: Vec<String> = cache.chats.keys().cloned().collect();
        ids.sort();
        ids
    }

    fn sorted(ids: &[&String]) -> Vec<String> {
        let mut ids: Vec<String> = ids.iter().map(|id| (*id).clone()).collect();
        ids.sort();
        ids
    }

    #[tokio::test]
    async fn searches_keep_the_newest_chats_texts_within_their_limit() {
        let dir = std::env::temp_dir().join(format!("rainy-chats-{}", uuid::Uuid::new_v4()));
        let store = ChatStore::load(dir.clone()).unwrap();
        let ids: Vec<String> = (0..6).map(|n| chat_saying(&store, &format!("message {n} {}", "x".repeat(4000)))).collect();
        let words = |query: &str| query.split_whitespace().map(str::to_lowercase).collect::<Vec<_>>();
        // Under the default limit one search keeps every chat's texts.
        assert!(store.search(&words("nowhere"), 40).is_empty());
        assert_eq!(kept(&store), sorted(&ids.iter().collect::<Vec<_>>()));
        let one = store.searched.lock().unwrap().chats[&ids[0]].bytes();
        // Room for three: the three newest keep theirs, and the next full search keeps the same three instead of
        // evicting them for the ones it read last.
        store.searched.lock().unwrap().limit = 3 * one + one / 2;
        for _ in 0..2 {
            assert!(store.search(&words("nowhere"), 40).is_empty());
            assert_eq!(kept(&store), sorted(&[&ids[3], &ids[4], &ids[5]]));
        }
        // Kept or read again, every chat is still found.
        assert_eq!(store.search(&words("message"), 40).len(), 6);
        // A new chat is the newest: it gets in and the oldest of the kept ones goes.
        let newer = chat_saying(&store, &format!("message 6 {}", "x".repeat(4000)));
        assert!(store.search(&words("nowhere"), 40).is_empty());
        assert_eq!(kept(&store), sorted(&[&ids[4], &ids[5], &newer]));
        // Texts bigger than the whole limit are searched but not kept, and push nothing out.
        let big = chat_saying(&store, &format!("needle {}", "y".repeat(10 * one)));
        let found = store.search(&words("needle"), 40);
        assert_eq!(found.iter().map(|(id, _)| id).collect::<Vec<_>>(), [&big]);
        assert_eq!(kept(&store), sorted(&[&ids[4], &ids[5], &newer]));
        // A deleted chat's texts go with it.
        store.delete(&ids[5]).await.unwrap();
        assert_eq!(kept(&store), sorted(&[&ids[4], &newer]));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn snippets_show_the_text_as_written() {
        let dir = std::env::temp_dir().join(format!("rainy-chats-{}", uuid::Uuid::new_v4()));
        let store = ChatStore::load(dir.clone()).unwrap();
        let user: TranscriptEntry = serde_json::from_value(json!({ "kind": "user", "id": "e1", "ts": 1, "text": "Which CI do we use?" })).unwrap();
        let reply: TranscriptEntry = serde_json::from_value(json!({ "kind": "assistant", "id": "e2", "ts": 2, "message": { "content": [
            { "type": "text", "text": "Let me look." },
            { "type": "toolCall", "id": "c1", "name": "read", "arguments": { "path": ".github" } },
            { "type": "text", "text": "The workflows run on GitHub Actions." },
        ] } }))
        .unwrap();
        let chat = store.create(NewChat { cwd: "/w".into(), entries: vec![user, reply], ..NewChat::default() }).unwrap();
        let found = store.search(&["github".to_owned(), "workflows".to_owned()], 10);
        assert_eq!((found[0].0.as_str(), found[0].1.as_str()), (chat.id.as_str(), "The workflows run on GitHub Actions."));
        assert_eq!(store.search(&["which".to_owned()], 10)[0].1, "Which CI do we use?");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn searches_open_only_the_files_the_listing_shows_changed() {
        let dir = std::env::temp_dir().join(format!("rainy-chats-{}", uuid::Uuid::new_v4()));
        let store = ChatStore::load(dir.clone()).unwrap();
        let id = chat_saying(&store, "alpha beta");
        let alpha = ["alpha".to_owned()];
        assert_eq!(store.search(&alpha, 10).len(), 1);
        // Unchanged: the next search does not open the file at all.
        let updates = || SEARCH_UPDATES.with(|count| count.get());
        let before = updates();
        assert_eq!(store.search(&alpha, 10).len(), 1);
        assert_eq!(updates(), before, "an unchanged chat file was opened again");
        // Changed in place behind the store's back, keeping size and modification time: the listing shows the file as
        // before, so searches trust it and do not read it again.
        let path = store.path(&id);
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::fs::write(&path, std::fs::read_to_string(&path).unwrap().replace("alpha beta", "gamma beta")).unwrap();
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(modified).unwrap();
        assert_eq!(store.search(&alpha, 10).len(), 1);
        // Once the listing shows a change, the file is checked in full and read again.
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(modified + Duration::from_secs(2)).unwrap();
        assert_eq!(store.search(&["gamma".to_owned()], 10).len(), 1);
        assert!(store.search(&alpha, 10).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn searches_give_their_texts_back_once_idle() {
        let dir = std::env::temp_dir().join(format!("rainy-chats-{}", uuid::Uuid::new_v4()));
        let store = ChatStore::load(dir.clone()).unwrap();
        chat_saying(&store, "something to keep");
        store.searched.lock().unwrap().idle = Duration::from_millis(50);
        let nowhere = ["nowhere".to_owned()];
        assert!(store.search(&nowhere, 40).is_empty());
        assert_eq!(kept(&store).len(), 1);
        tokio::time::sleep(Duration::from_millis(400)).await;
        {
            let cache = store.searched.lock().unwrap();
            assert!(cache.chats.is_empty() && cache.bytes == 0 && !cache.releasing);
        }
        // The next search keeps texts again and sets up a new release.
        assert!(store.search(&nowhere, 40).is_empty());
        assert_eq!(kept(&store).len(), 1);
        assert!(store.searched.lock().unwrap().releasing);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn mark_read_avoids_jsonl_churn_and_external_read_review_skips_non_changes() {
        let dir = tempfile::tempdir().unwrap();
        let store = ChatStore::load(dir.path().to_owned()).unwrap();
        let ext = ExternalBackendRef { kind: "codex".into(), binary: None, args: Vec::new(), label: None };
        let chat = store.create(NewChat { cwd: "/w".into(), external_backend: Some(ext), ..NewChat::default() }).unwrap();
        let user: TranscriptEntry = serde_json::from_value(json!({ "kind": "user", "id": "u1", "ts": 1, "text": "hello" })).unwrap();
        let patch: TranscriptEntry = serde_json::from_value(json!({
            "kind": "toolResult", "id": "t1", "ts": 2, "toolCallId": "c1", "toolName": "apply_patch",
            "content": [{ "type": "text", "text": "huge output" }],
            "details": { "files": [{ "changeId": "c1#0", "path": "a.rs", "operation": "update" }] },
            "isError": false
        }))
        .unwrap();
        store.append(&chat.id, &[user, patch]).await.unwrap();

        let len_before = std::fs::metadata(store.path(&chat.id)).unwrap().len();
        let next_read = chat.updated_at + 10_000.0;
        let updated = store.mark_read(&chat.id, next_read).unwrap();
        assert_eq!(updated.read_at, Some(next_read));
        assert_eq!(std::fs::metadata(store.path(&chat.id)).unwrap().len(), len_before, "mark_read must not append jsonl meta lines");
        // Reading the chat from disk merges the newer in-memory read_at.
        let loaded = store.read(&chat.id).await.unwrap();
        assert_eq!(loaded.chat.read_at, Some(next_read));

        // Idle external chat read_review uses Review mode (skips user messages and strips toolResult content).
        let review = store.read_review(&chat.id).await.unwrap();
        assert_eq!(review.entries.len(), 1);
        match &review.entries[0] {
            TranscriptEntry::ToolResult { tool_name, content, .. } => {
                assert_eq!(tool_name, "apply_patch");
                assert!(content.is_empty());
            }
            other => panic!("unexpected review entry: {other:?}"),
        }

        // Typed serialization puts `"type"` first; fast-path reader accepts both `"type"`-first and `BTreeMap` `"type"`-last lines.
        let disk = std::fs::read_to_string(store.path(&chat.id)).unwrap();
        assert!(disk.lines().any(|l| l.starts_with("{\"type\":\"entry\",")));
        let btree_line = r#"{"entry":{"id":"u2","kind":"user","text":"from-4x","ts":3},"type":"entry"}"#;
        assert!(is_fast_entry_candidate(btree_line));
        let parsed: EntryLineFast = serde_json::from_str(btree_line).unwrap();
        assert_eq!(parsed.record_type, "entry");
        assert_eq!(parsed.entry.id(), "u2");
        store.append_lines(&chat.id, &format!("{btree_line}\n")).unwrap();
        let full = store.read(&chat.id).await.unwrap();
        assert_eq!(full.entries.last().unwrap().id(), "u2");
    }
}
