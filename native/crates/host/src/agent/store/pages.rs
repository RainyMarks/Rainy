//! Read the tail of an idle transcript without constructing a model session. The cursor is an entry
//! id, never a file offset supplied by the client. A missing offset hint only costs a backward scan.

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::sync::Arc;

use rainy_protocol::{HistoryPage, TranscriptEntry};
use serde_json::Value;

use super::{CHAT_FORMAT_VERSION, ChatStore, not_found, parse_entry_owned, unreadable, valid_id};
use crate::error::{HostError, HostResult};
use crate::locale::l;

/// One oversized entry must still be readable. Only explicitly paged requests have a byte cap.
const PAGE_BYTES: usize = 8 << 20;

struct PageBudget {
    remaining: usize,
    used: usize,
}

impl PageBudget {
    fn take(&mut self, entry: &TranscriptEntry) -> bool {
        if self.remaining == 0 {
            return false;
        }
        let total = self.used.saturating_add(entry.estimated_bytes());
        if self.used != 0 && total > PAGE_BYTES {
            return false;
        }
        self.remaining -= 1;
        self.used = total;
        true
    }
}

/// The anchor itself never needs to fit: it is already on the client. Only acknowledge
/// it when every newer entry fits, even when it is just past the last accepted entry.
pub(in crate::agent) fn history_start(entries: &[TranscriptEntry], limit: Option<usize>, after: Option<&str>) -> (usize, Option<String>) {
    if limit.is_none() && after.is_none() {
        return (0, None);
    }
    let mut budget = limit.map(|remaining| PageBudget { remaining, used: 0 });
    for (index, entry) in entries.iter().enumerate().rev() {
        if after == Some(entry.id()) {
            return (index + 1, Some(entry.id().to_owned()));
        }
        if budget.as_mut().is_some_and(|budget| !budget.take(entry)) {
            return (index + 1, None);
        }
    }
    (0, None)
}

pub(in crate::agent) fn missing_anchor() -> HostError {
    HostError::new("history-changed", l("历史记录已变化，请重新打开对话。", "History changed. Reopen the chat."))
}

fn entry(line: &[u8]) -> Result<Option<TranscriptEntry>, ()> {
    if line.is_empty() {
        return Ok(None);
    }
    // Match read_file's recovery of otherwise valid entries with damaged UTF-8.
    let mut record: Value = serde_json::from_str(&String::from_utf8_lossy(line)).map_err(|_| ())?;
    if record["type"] != "entry" {
        return Ok(None);
    }
    parse_entry_owned(record.get_mut("entry").ok_or(())?.take()).map(Some).ok_or(())
}

impl ChatStore {
    pub async fn page(self: &Arc<Self>, id: &str, before: Option<String>, limit: usize) -> HostResult<HistoryPage> {
        Ok(self.read_window(id, before, limit, None).await?.0)
    }

    pub async fn read_window(self: &Arc<Self>, id: &str, before: Option<String>, limit: usize, after: Option<String>) -> HostResult<(HistoryPage, Option<String>)> {
        if !valid_id(id) {
            return Err(not_found());
        }
        let lock = self.lock(id);
        let _guard = lock.lock().await;
        self.require(id)?;
        let (store, id) = (self.clone(), id.to_owned());
        tokio::task::spawn_blocking(move || store.read_page(&id, before.as_deref(), limit, after.as_deref())).await.map_err(|e| HostError::other(e.to_string()))?
    }

    fn read_page(&self, id: &str, mut before: Option<&str>, limit: usize, after: Option<&str>) -> HostResult<(HistoryPage, Option<String>)> {
        let mut reader = BufReader::new(File::open(self.path(id))?);
        let mut line = Vec::new();
        let head = reader.read_until(b'\n', &mut line)? as u64;
        let header: Value = serde_json::from_str(&String::from_utf8_lossy(&line)).map_err(|err| unreadable(id, &err.to_string()))?;
        if header["type"] != "header" || header["version"] != CHAT_FORMAT_VERSION || header["id"] != id {
            return Err(unreadable(id, &l("文件头的格式未知。", "Unknown file header.")));
        }
        let mut cursor = reader.get_ref().metadata()?.len();
        let hint = self.page_offsets.lock().unwrap().get(id).cloned();
        if let (Some(anchor), Some((known, offset))) = (before, hint)
            && anchor == known && offset >= head && offset < cursor
        {
            reader.seek(SeekFrom::Start(offset))?;
            line.clear();
            reader.read_until(b'\n', &mut line)?;
            if matches!(entry(&line), Ok(Some(item)) if item.id() == anchor) {
                before = None;
                cursor = offset;
            }
        }
        let mut file = reader.into_inner();
        let mut block = vec![0u8; 64 * 1024];
        let mut items = Vec::new();
        let mut oldest = cursor;
        let mut damaged = 0;
        let mut has_earlier = false;
        let mut resumed_after = None;
        let mut budget = PageBudget { remaining: limit, used: 0 };
        line.clear();
        // Assemble split lines backwards so a multi-megabyte image is copied only linearly.
        'blocks: while cursor > head {
            let size = (cursor - head).min(block.len() as u64) as usize;
            cursor -= size as u64;
            file.seek(SeekFrom::Start(cursor))?;
            file.read_exact(&mut block[..size])?;
            let mut end = size;
            loop {
                let newline = block[..end].iter().rposition(|&b| b == b'\n');
                let start = newline.map_or(0, |pos| pos + 1);
                line.extend(block[start..end].iter().rev().copied());
                if newline.is_none() && cursor > head {
                    break;
                }
                line.reverse();
                match entry(&line) {
                    Ok(Some(item)) if before.is_some() => {
                        if before == Some(item.id()) {
                            before = None;
                        }
                    }
                    Ok(Some(item)) if after == Some(item.id()) => {
                        resumed_after = Some(item.id().to_owned());
                        has_earlier = true;
                        break 'blocks;
                    }
                    Ok(Some(item)) if !budget.take(&item) => {
                        has_earlier = true;
                        break 'blocks;
                    }
                    Ok(Some(item)) => {
                        oldest = cursor + start as u64;
                        items.push(item);
                    }
                    Ok(None) => {}
                    Err(()) => damaged += 1,
                }
                line.clear();
                let Some(pos) = newline else { break };
                end = pos;
            }
        }
        if damaged > 0 {
            log::warn!("chat {id}: skipped {damaged} damaged line(s) while reading history");
        }
        if before.is_some() {
            return Err(missing_anchor());
        }
        if has_earlier && let Some(first) = items.last() {
            self.page_offsets.lock().unwrap().insert(id.to_owned(), (first.id().to_owned(), oldest));
        }
        items.reverse();
        Ok((HistoryPage { entries: items, has_earlier }, resumed_after))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::store::NewChat;

    #[test]
    fn damaged_text_keeps_its_history_entry() {
        let line = b"{\"type\":\"entry\",\"entry\":{\"kind\":\"user\",\"id\":\"a\",\"text\":\"before\xffafter\"}}";
        assert!(matches!(entry(line), Ok(Some(TranscriptEntry::User { text, .. })) if text == "before�after"));
    }

    #[tokio::test]
    async fn byte_limited_pages_keep_large_entries_and_acknowledge_only_contiguous_tails() {
        let dir = tempfile::tempdir().unwrap();
        let store = ChatStore::load(dir.path().to_owned()).unwrap();
        let make = |id: &str, text: String| TranscriptEntry::User { id: id.into(), ts: 1., text, images: None };
        let entries = vec![make("a", "first".into()), make("b", "x".repeat(PAGE_BYTES + 1)), make("c", "last".into())];
        assert_eq!(history_start(&entries, None, None), (0, None));
        assert_eq!(history_start(&entries, Some(400), Some("a")), (2, None));
        assert_eq!(history_start(&entries, Some(1), Some("b")), (2, Some("b".into())));
        assert_eq!(history_start(&entries[..2], Some(400), None), (1, None));
        let id = store.create(NewChat { entries, ..Default::default() }).unwrap().id;
        let (tail, after) = store.read_window(&id, None, 400, Some("a".into())).await.unwrap();
        assert!(after.is_none() && tail.has_earlier);
        assert_eq!(tail.entries.len(), 1);
        assert_eq!(tail.entries[0].id(), "c");
        let (again, after) = store.read_window(&id, None, 1, Some("b".into())).await.unwrap();
        assert_eq!(after.as_deref(), Some("b"));
        assert_eq!(again.entries, tail.entries);
        let large = store.page(&id, Some("c".into()), 400).await.unwrap();
        assert!(large.has_earlier);
        assert!(matches!(&large.entries[..], [TranscriptEntry::User { text, .. }] if text.len() == PAGE_BYTES + 1));
        let first = store.page(&id, Some("b".into()), 400).await.unwrap();
        assert!(!first.has_earlier);
        assert_eq!(first.entries[0].id(), "a");
    }

    #[tokio::test]
    #[ignore = "performance comparison on a synthetic transcript"]
    async fn history_performance() {
        use std::time::Instant;
        let dir = tempfile::tempdir().unwrap();
        let store = ChatStore::load(dir.path().to_owned()).unwrap();
        let entries = (0..10_000).map(|i| TranscriptEntry::User {
            id: i.to_string(), ts: i as f64, text: "中文历史记录 🌧 Rainy ".repeat(64), images: None,
        }).collect();
        let id = store.create(NewChat { entries, ..Default::default() }).unwrap().id;
        let mut full_times = Vec::new();
        let mut page_times = Vec::new();
        for pass in 0..6 {
            let mut full = Vec::new();
            let mut tail = Vec::new();
            for full_first in [pass % 2 == 0, pass % 2 != 0] {
                let start = Instant::now();
                if full_first {
                    full = store.read(&id).await.unwrap().entries;
                    full_times.push(start.elapsed().as_micros());
                } else {
                    tail = store.page(&id, None, 400).await.unwrap().entries;
                    page_times.push(start.elapsed().as_micros());
                }
            }
            assert_eq!(tail, full[9600..]);
        }
        println!("10k entries, last 400 identical, full_us={full_times:?}, page_us={page_times:?}");
    }

    #[tokio::test]
    async fn reverse_pages_survive_appends_missing_hints_and_large_lines() {
        let dir = tempfile::tempdir().unwrap();
        let store = ChatStore::load(dir.path().to_owned()).unwrap();
        let entries: Vec<_> = (0..6).map(|i| TranscriptEntry::User {
            id: i.to_string(), ts: i as f64, text: if i == 2 { "你好🌧".repeat(24000) } else { format!("item {i}") }, images: None,
        }).collect();
        let id = store.create(NewChat { entries: entries.clone(), title: "page".into(), ..Default::default() }).unwrap().id;
        store.append_lines(&id, "{\"type\":\"entry\"").unwrap();
        let tail = store.page(&id, None, 2).await.unwrap();
        assert_eq!(tail.entries, entries[4..]);
        assert!(tail.has_earlier);
        store.append_lines(&id, "\n").unwrap();
        store.keep(&id, &["change".into()]).await.unwrap();
        let middle = store.page(&id, Some("4".into()), 2).await.unwrap();
        assert_eq!(middle.entries, entries[2..4]);
        store.page_offsets.lock().unwrap().clear();
        let first = store.page(&id, Some("2".into()), 2).await.unwrap();
        assert_eq!(first.entries, entries[..2]);
        assert!(!first.has_earlier);
        assert!(store.page(&id, Some("gone".into()), 4).await.is_err());
        let review = store.read_review(&id).await.unwrap();
        assert!(review.entries.is_empty());
        assert_eq!(review.kept, ["change"]);
    }
}
