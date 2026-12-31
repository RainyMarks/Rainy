//! `usage.stats`: how much the chats were used, counted from the chat files. Each file is read once and then only
//! from where the last count stopped, as searches read them, so asking again costs the lines appended since.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::SystemTime;

use rainy_protocol::{ACTIVITY_DAYS, ModelUsage, UsageStats, UsageStatsParams};
use serde::Deserialize;

use super::store::ChatStore;
use super::util::{JsonlTail, TailEvent};

const DAY_MS: f64 = 86_400_000.0;
/// Memory cap for cached per-chat usage tallies; least-recently-used chats are evicted past this cap.
const TALLY_CACHE_BYTES: usize = 16 << 20;
/// Maximum number of per-chat tallies retained simultaneously.
const MAX_TALLIED_CHATS: usize = 512;

/// One message of a chat file: when, and for a reply its model and tokens.
#[derive(Clone, Debug, PartialEq)]
struct Message {
    ts: f64,
    /// Index into [`Tally::models`]; `None` for the user's messages.
    model: Option<usize>,
    tokens: [f64; 4],
}

/// Non-message token usage recorded in compaction or `task` sub-agent entries (counted in tokens, not message count).
#[derive(Clone, Debug, PartialEq)]
struct ExtraUsage {
    ts: f64,
    model: Option<usize>,
    tokens: [f64; 4],
}

/// What was counted of one chat file, and how far it was read.
#[derive(Default)]
pub struct Tally {
    pub(crate) read: u64,
    tail: JsonlTail,
    /// File `(len, mtime)` from the chat directory listing when last synced; avoids opening unchanged files.
    listed: Option<(u64, Option<SystemTime>)>,
    /// Monotonic touch sequence for LRU eviction.
    last_used: u64,
    /// `(provider, model)` of the replies, each once.
    models: Vec<(String, String)>,
    messages: Vec<Message>,
    extra: Vec<ExtraUsage>,
}

/// Bounded LRU cache of per-chat usage tallies.
pub struct TallyCache {
    chats: HashMap<String, Tally>,
    bytes: usize,
    limit_bytes: usize,
    limit_chats: usize,
    clock: u64,
}

impl Default for TallyCache {
    fn default() -> Self {
        Self {
            chats: HashMap::new(),
            bytes: 0,
            limit_bytes: TALLY_CACHE_BYTES,
            limit_chats: MAX_TALLIED_CHATS,
            clock: 0,
        }
    }
}

impl TallyCache {
    pub fn remove(&mut self, id: &str) {
        if let Some(old) = self.chats.remove(id) {
            self.bytes = self.bytes.saturating_sub(old.bytes());
        }
    }

    fn take(&mut self, id: &str) -> Tally {
        match self.chats.remove(id) {
            Some(tally) => {
                self.bytes = self.bytes.saturating_sub(tally.bytes());
                tally
            }
            None => Tally::default(),
        }
    }

    fn put(&mut self, id: String, mut tally: Tally) {
        self.clock = self.clock.saturating_add(1);
        tally.last_used = self.clock;
        let size = tally.bytes();
        if size > self.limit_bytes || self.limit_chats == 0 {
            return;
        }
        while (self.bytes + size > self.limit_bytes || self.chats.len() >= self.limit_chats) && !self.chats.is_empty() {
            let Some(victim) = self.chats.iter().min_by_key(|(_, item)| item.last_used).map(|(key, _)| key.clone()) else {
                break;
            };
            self.remove(&victim);
        }
        if self.bytes + size <= self.limit_bytes && self.chats.len() < self.limit_chats {
            self.bytes += size;
            if let Some(old) = self.chats.insert(id, tally) {
                self.bytes = self.bytes.saturating_sub(old.bytes());
            }
        }
    }

    fn retain_ids(&mut self, alive: &HashSet<&str>) {
        let gone: Vec<String> = self.chats.keys().filter(|id| !alive.contains(id.as_str())).cloned().collect();
        for id in gone {
            self.remove(&id);
        }
    }
}

#[derive(Deserialize)]
struct Line {
    entry: Entry,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    kind: String,
    #[serde(default, deserialize_with = "number")]
    ts: f64,
    #[serde(default)]
    message: Option<Reply>,
    #[serde(default)]
    request: Option<CompactionRequest>,
    #[serde(default)]
    tool_name: Option<String>,
    #[serde(default)]
    details: Option<TaskDetails>,
}

#[derive(Deserialize)]
struct CompactionRequest {
    #[serde(default)]
    usage: Option<Tokens>,
}

#[derive(Deserialize)]
struct TaskDetails {
    #[serde(default)]
    provider: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    usage: Option<Tokens>,
}

#[derive(Deserialize)]
struct Reply {
    #[serde(default)]
    provider: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    usage: Tokens,
    #[serde(default, deserialize_with = "number")]
    timestamp: f64,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Tokens {
    #[serde(default, deserialize_with = "number")]
    input: f64,
    #[serde(default, deserialize_with = "number")]
    output: f64,
    #[serde(default, deserialize_with = "number")]
    cache_read: f64,
    #[serde(default, deserialize_with = "number")]
    cache_write: f64,
}

/// A count 3.x may have written as `null`.
fn number<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
    Ok(Option::<f64>::deserialize(deserializer)?.filter(|value| value.is_finite() && *value >= 0.0).unwrap_or(0.0))
}

/// Tight prefilter rejecting regular tool results (even when their text mentions `"user"` or `"assistant"`),
/// while still accepting compact and spaced JSON lines for usage-bearing entry kinds.
fn has_usage_kind(line: &str) -> bool {
    if !line.contains("\"entry\"") {
        return false;
    }
    if line.contains("\"kind\":\"user\"")
        || line.contains("\"kind\":\"assistant\"")
        || line.contains("\"kind\":\"compaction\"")
        || (line.contains("\"kind\":\"toolResult\"") && line.contains("\"toolName\":\"task\"") && line.contains("\"usage\""))
    {
        return true;
    }
    line.contains("\"kind\": ")
        && (line.contains("\"kind\": \"user\"")
            || line.contains("\"kind\": \"assistant\"")
            || line.contains("\"kind\": \"compaction\"")
            || (line.contains("\"kind\": \"toolResult\"") && line.contains("\"task\"") && line.contains("\"usage\"")))
}

#[cfg(test)]
thread_local! {
    /// Counts actual file scans in `Tally::update` so tests can assert unchanged files are not opened.
    static USAGE_UPDATES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Tally {
    fn bytes(&self) -> usize {
        let models: usize = self.models.iter().map(|(p, m)| p.capacity() + m.capacity()).sum();
        models
            + self.models.capacity() * std::mem::size_of::<(String, String)>()
            + self.messages.capacity() * std::mem::size_of::<Message>()
            + self.extra.capacity() * std::mem::size_of::<ExtraUsage>()
            + std::mem::size_of::<Self>()
            + 256
    }

    /// Bring the count up to date with the file at `path`, streaming line by line without full-file buffering.
    fn update(&mut self, path: &Path) -> std::io::Result<()> {
        #[cfg(test)]
        USAGE_UPDATES.with(|count| count.set(count.get() + 1));
        let (models, messages, extra) = (&mut self.models, &mut self.messages, &mut self.extra);
        let scan = self.tail.scan(path, |event| match event {
            TailEvent::Reset => {
                models.clear();
                messages.clear();
                extra.clear();
            }
            TailEvent::Line { text, .. } => add_line_into(models, messages, extra, text),
        })?;
        self.read = scan.offset;
        Ok(())
    }

    #[cfg(test)]
    fn add_lines(&mut self, lines: &str) {
        for line in lines.split('\n') {
            add_line_into(&mut self.models, &mut self.messages, &mut self.extra, line);
        }
    }
}

fn intern_model_in(models: &mut Vec<(String, String)>, provider: String, model: String) -> usize {
    let key = (provider, model);
    match models.iter().position(|known| *known == key) {
        Some(index) => index,
        None => {
            models.push(key);
            models.len() - 1
        }
    }
}

fn add_line_into(models: &mut Vec<(String, String)>, messages: &mut Vec<Message>, extra: &mut Vec<ExtraUsage>, line: &str) {
    if !has_usage_kind(line) {
        return;
    }
    let Ok(Line { entry }) = serde_json::from_str::<Line>(line) else { return };
    match entry.kind.as_str() {
        "user" => messages.push(Message { ts: entry.ts, model: None, tokens: [0.0; 4] }),
        "assistant" => {
            let Some(reply) = entry.message else { return };
            let model = intern_model_in(models, reply.provider, reply.model);
            let usage = reply.usage;
            let ts = if entry.ts > 0.0 { entry.ts } else { reply.timestamp };
            messages.push(Message { ts, model: Some(model), tokens: [usage.input, usage.output, usage.cache_read, usage.cache_write] });
        }
        "compaction" => {
            if let Some(usage) = entry.request.and_then(|req| req.usage) {
                let total = usage.input + usage.output + usage.cache_read + usage.cache_write;
                if total > 0.0 {
                    extra.push(ExtraUsage { ts: entry.ts, model: None, tokens: [usage.input, usage.output, usage.cache_read, usage.cache_write] });
                }
            }
        }
        "toolResult" if entry.tool_name.as_deref() == Some("task") => {
            if let Some(details) = entry.details
                && let Some(usage) = details.usage
            {
                let total = usage.input + usage.output + usage.cache_read + usage.cache_write;
                if total > 0.0 {
                    let model = (!details.model.is_empty()).then(|| intern_model_in(models, details.provider, details.model));
                    extra.push(ExtraUsage { ts: entry.ts, model, tokens: [usage.input, usage.output, usage.cache_read, usage.cache_write] });
                }
            }
        }
        _ => {}
    }
}

/// The day `ts` falls on at the user's offset, counted from 1970-01-01.
fn day_of(ts: f64, offset_ms: f64) -> i64 {
    ((ts + offset_ms) / DAY_MS).floor() as i64
}

impl ChatStore {
    /// Count the chats `params` chooses. Reads the files: call it off the async threads.
    pub fn usage_stats(&self, params: &UsageStatsParams, now_ms: f64) -> UsageStats {
        let offset_ms = f64::from(params.tz_offset_minutes.clamp(-14 * 60, 14 * 60)) * 60_000.0;
        let today = day_of(now_ms, offset_ms);
        let first_day = (params.days > 0).then(|| today - i64::from(params.days) + 1);
        let first_mapped = today - ACTIVITY_DAYS as i64 + 1;
        let chats = self.list();
        // One directory listing gives every file's `(len, mtime)` without opening unchanged files.
        let files = self.list_chat_files();
        let alive: HashSet<&str> = chats.iter().map(|chat| chat.id.as_str()).collect();
        let mut tallied = self.tallied.lock().unwrap();
        tallied.retain_ids(&alive);
        let mut stats = UsageStats { activity: vec![0; ACTIVITY_DAYS], ..UsageStats::default() };
        let mut days = HashSet::new();
        let mut models: HashMap<(String, String), ModelUsage> = HashMap::new();
        // Iterate oldest-first so when total chats exceed `TallyCache` bounds, the newest active chats get the
        // highest `last_used` timestamps and remain resident instead of being evicted by older chats.
        for chat in chats.iter().rev().filter(|chat| params.workspace_id.is_none() || chat.workspace_id == params.workspace_id) {
            let mut tally = tallied.take(&chat.id);
            let file = files.get(chat.id.as_str()).copied();
            if file.is_none() || tally.listed != file {
                if tally.update(&self.chat_path(&chat.id)).is_err() {
                    continue;
                }
                tally.listed = file;
            }
            let mut counted = false;
            for message in &tally.messages {
                let day = day_of(message.ts, offset_ms);
                if day >= first_mapped && day <= today {
                    stats.activity[(day - first_mapped) as usize] += 1;
                }
                if first_day.is_some_and(|first| day < first) {
                    continue;
                }
                counted = true;
                stats.messages += 1;
                days.insert(day);
                let Some(model) = message.model else { continue };
                let [input, output, cache_read, cache_write] = message.tokens;
                stats.input += input;
                stats.output += output;
                stats.cache_read += cache_read;
                stats.cache_write += cache_write;
                let (provider, name) = &tally.models[model];
                if name.is_empty() {
                    continue;
                }
                let share = models.entry((provider.clone(), name.clone())).or_insert_with(|| ModelUsage { provider: provider.clone(), model: name.clone(), ..ModelUsage::default() });
                share.replies += 1;
                share.tokens += input + output + cache_read + cache_write;
            }
            for extra in &tally.extra {
                let day = day_of(extra.ts, offset_ms);
                if first_day.is_some_and(|first| day < first) {
                    continue;
                }
                let [input, output, cache_read, cache_write] = extra.tokens;
                stats.input += input;
                stats.output += output;
                stats.cache_read += cache_read;
                stats.cache_write += cache_write;
                if let Some(model) = extra.model {
                    let (provider, name) = &tally.models[model];
                    if !name.is_empty() {
                        let share = models.entry((provider.clone(), name.clone())).or_insert_with(|| ModelUsage { provider: provider.clone(), model: name.clone(), ..ModelUsage::default() });
                        share.tokens += input + output + cache_read + cache_write;
                    }
                }
            }
            stats.sessions += u64::from(counted);
            tallied.put(chat.id.clone(), tally);
        }
        stats.active_days = days.len() as u64;
        stats.models = models.into_values().collect();
        stats.models.sort_by(|left, right| right.tokens.total_cmp(&left.tokens).then_with(|| right.replies.cmp(&left.replies)).then_with(|| left.model.cmp(&right.model)));
        stats
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::store::NewChat;
    use rainy_protocol::TranscriptEntry;
    use serde_json::json;

    fn user(id: &str, ts: f64) -> TranscriptEntry {
        serde_json::from_value(json!({ "kind": "user", "id": id, "ts": ts, "text": "hi" })).unwrap()
    }

    fn reply(id: &str, ts: f64, model: &str, input: f64, cache_read: f64) -> TranscriptEntry {
        serde_json::from_value(json!({
            "kind": "assistant", "id": id, "ts": ts,
            "message": { "content": [{ "type": "text", "text": "ok" }], "provider": "p", "model": model,
                "usage": { "input": input, "output": 10, "cacheRead": cache_read, "cacheWrite": 0 } }
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn counts_messages_tokens_days_and_models_and_reads_only_what_was_appended() {
        let dir = std::env::temp_dir().join(format!("rainy-usage-{}", uuid::Uuid::new_v4()));
        let store = ChatStore::load(dir.clone()).unwrap();
        let now = 1_764_000_000_000.0; // 2025-11-24 16:00 UTC
        let day = DAY_MS;
        let a = store.create(NewChat { cwd: "/w".into(), workspace_id: Some("w1".into()), ..NewChat::default() }).unwrap();
        let b = store.create(NewChat { cwd: "/v".into(), workspace_id: Some("w2".into()), ..NewChat::default() }).unwrap();
        let _empty = store.create(NewChat { cwd: "/v".into(), ..NewChat::default() }).unwrap();
        store.append(&a.id, &[user("u1", now - 40.0 * day), reply("r1", now - 40.0 * day, "big", 100.0, 300.0)]).await.unwrap();
        store.append(&b.id, &[user("u2", now - day), reply("r2", now - day, "small", 50.0, 0.0), reply("r3", now, "small", 50.0, 0.0)]).await.unwrap();

        let all = store.usage_stats(&UsageStatsParams::default(), now);
        assert_eq!((all.sessions, all.messages, all.active_days), (2, 5, 3));
        assert_eq!(all.tokens(), 100.0 + 300.0 + 50.0 + 50.0 + 30.0);
        assert_eq!(all.cache_hit_rate(), Some(300.0 / 500.0));
        assert_eq!(all.models[0].model, "big");
        assert_eq!(all.models[1].replies, 2);
        assert_eq!(all.activity.iter().sum::<u32>(), 5);
        assert_eq!(*all.activity.last().unwrap(), 1);

        // Unchanged files are not opened again on the next call.
        let before_updates = USAGE_UPDATES.with(|count| count.get());
        let week = store.usage_stats(&UsageStatsParams { days: 7, ..UsageStatsParams::default() }, now);
        assert_eq!(USAGE_UPDATES.with(|count| count.get()), before_updates);
        assert_eq!((week.sessions, week.messages, week.models.len()), (1, 3, 1));
        // The activity map covers its whole span whatever the range.
        assert_eq!(week.activity.iter().sum::<u32>(), 5);
        let project = store.usage_stats(&UsageStatsParams { workspace_id: Some("w1".into()), ..UsageStatsParams::default() }, now);
        assert_eq!((project.sessions, project.messages), (1, 2));

        // Appended lines are added to what was counted, not counted twice.
        let read = store.tallied.lock().unwrap().chats[&b.id].read;
        store.append(&b.id, &[user("u3", now)]).await.unwrap();
        let again = store.usage_stats(&UsageStatsParams::default(), now);
        assert_eq!(again.messages, 6);
        assert!(store.tallied.lock().unwrap().chats[&b.id].read > read);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn reads_messages_however_the_json_is_spaced_and_prefilters_tool_results() {
        let mut tally = Tally::default();
        let tool_line = "{\"type\":\"entry\",\"entry\":{\"kind\":\"toolResult\",\"id\":\"t\",\"ts\":6,\"toolCallId\":\"c\",\"toolName\":\"read\",\"content\":[{\"type\":\"text\",\"text\":\"\\\"user\\\" and \\\"assistant\\\"\"}],\"isError\":false}}";
        assert!(!has_usage_kind(tool_line), "regular toolResult should be rejected by tight prefilter");
        tally.add_lines(&format!("{{\"type\": \"entry\", \"entry\": {{\"kind\": \"user\", \"id\": \"u\", \"ts\": 5, \"text\": \"hi\"}}}}\n{tool_line}"));
        assert_eq!(tally.messages, [Message { ts: 5.0, model: None, tokens: [0.0; 4] }]);
    }

    #[tokio::test]
    async fn tallied_cache_evicts_oldest_and_retains_newest_chats_under_limit() {
        let dir = tempfile::tempdir().unwrap();
        let store = ChatStore::load(dir.path().to_owned()).unwrap();
        store.tallied.lock().unwrap().limit_chats = 2;
        let now = 1_764_000_000_000.0;
        let mut ids = Vec::new();
        for idx in 0..4 {
            std::thread::sleep(std::time::Duration::from_millis(5));
            let chat = store.create(NewChat { cwd: "/w".into(), ..NewChat::default() }).unwrap();
            store.append(&chat.id, &[user(&format!("u{idx}"), now)]).await.unwrap();
            ids.push(chat.id);
        }
        let stats = store.usage_stats(&UsageStatsParams::default(), now);
        assert_eq!(stats.messages, 4);
        let cache = store.tallied.lock().unwrap();
        assert_eq!(cache.chats.len(), 2);
        assert!(cache.chats.contains_key(&ids[2]) && cache.chats.contains_key(&ids[3]), "newest chats must stay cached");
    }

    #[test]
    fn days_start_at_the_users_midnight_and_null_counts_are_zero() {
        // 2025-01-01 23:30 UTC is already 2 January at UTC+8.
        let ts = 1_735_774_200_000.0;
        assert_eq!(day_of(ts, 8.0 * 3_600_000.0) - day_of(ts, 0.0), 1);
        let mut tally = Tally::default();
        tally.add_lines(r#"{"type":"entry","entry":{"kind":"assistant","id":"r","ts":1,"message":{"content":[],"model":"m","usage":{"input":null,"output":5}}}}"#);
        assert_eq!(tally.messages[0].tokens, [0.0, 5.0, 0.0, 0.0]);
    }
}
