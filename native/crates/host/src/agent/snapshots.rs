//! What a file held before the agent's write or edit changed it, kept so the user can undo the change (3.x
//! `snapshots.ts`): `<home>/snapshots/<chat>/<hash of call id>.json` referencing content-addressed blobs under
//! `<home>/snapshots/_blobs/<sha256>.bin` (with transparent fallback to legacy `<chat>/<hash>.bin` files).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

/// Subdirectory holding SHA-256 content-addressed snapshot blobs shared across calls and chats.
const BLOBS_DIR: &str = "_blobs";

/// Why a change could not be undone: `changed`, `unavailable` or `failed`.
#[derive(Debug)]
pub struct RevertFailure {
    pub reason: &'static str,
    pub message: String,
    pub path: String,
}

#[derive(Serialize, Deserialize)]
struct Record {
    version: u8,
    path: String,
    /// Hash of the content before the change; `None` when the change created the file.
    before: Option<String>,
    /// Hash of the content after the change; `None` when the change deleted the file.
    after: Option<String>,
}

fn digest(bytes: &[u8]) -> String {
    crate::text::sha256_hex(bytes)
}

fn is_sha256_hex(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// Tool call ids come from providers; their hash makes a safe file name.
fn stem(call_id: &str) -> String {
    digest(call_id.as_bytes())[..40].to_owned()
}

pub struct Snapshots {
    root: PathBuf,
    /// Coordinates concurrent snapshot recording (read lock) with blob GC / discard / sweep (write lock)
    /// so a newly written blob is never pruned before its metadata `.json` is committed.
    io_lock: RwLock<()>,
}

impl Snapshots {
    pub fn new(root: PathBuf) -> Self {
        Self { root, io_lock: RwLock::new(()) }
    }

    fn blobs_dir(&self) -> PathBuf {
        self.root.join(BLOBS_DIR)
    }

    fn blob_path(&self, hash: &str) -> Option<PathBuf> {
        is_sha256_hex(hash).then(|| self.blobs_dir().join(format!("{hash}.bin")))
    }

    /// Read original bytes from legacy `<session>/<stem>.bin` first, then from content-addressed `_blobs/<hash>.bin`.
    fn read_before(&self, directory: &Path, stem: &str, hash: &str) -> std::io::Result<Vec<u8>> {
        let legacy = directory.join(format!("{stem}.bin"));
        match std::fs::read(&legacy) {
            Ok(bytes) => Ok(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let path = self
                    .blob_path(hash)
                    .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid snapshot hash"))?;
                std::fs::read(path)
            }
            Err(error) => Err(error),
        }
    }

    /// Record a change after it was written; `before` is `None` when the file did not exist, `after` when the change
    /// deleted it. Identical `before` contents are deduplicated by SHA-256 under `_blobs/`.
    pub fn record(&self, session: &str, call_id: &str, path: &Path, before: Option<&[u8]>, after: Option<&[u8]>) -> std::io::Result<()> {
        let _guard = self.io_lock.read().unwrap();
        let directory = self.root.join(session);
        crate::store::create_private_dir(&directory)?;
        let stem = stem(call_id);
        let before_hash = before.map(digest);
        if let (Some(bytes), Some(hash)) = (before, &before_hash)
            && let Some(blob) = self.blob_path(hash)
            && !blob.exists()
        {
            crate::store::create_private_dir(&self.blobs_dir())?;
            crate::store::write_atomic(&blob, bytes)?;
        }
        let record = Record { version: 1, path: path.to_string_lossy().into_owned(), before: before_hash, after: after.map(digest) };
        crate::store::write_atomic(&directory.join(format!("{stem}.json")), serde_json::to_string(&record)?.as_bytes())
    }

    /// Refresh only the recorded `after` hash of an existing snapshot (for example after a `PostEdit` formatter
    /// rewrites the file on disk), keeping the original `before` snapshot so Undo still restores pre-edit bytes.
    pub fn update_after(&self, session: &str, call_id: &str, after: Option<&[u8]>) -> std::io::Result<bool> {
        let _guard = self.io_lock.read().unwrap();
        let directory = self.root.join(session);
        let stem = stem(call_id);
        let meta_path = directory.join(format!("{stem}.json"));
        let Ok(raw) = std::fs::read(&meta_path) else { return Ok(false) };
        let Ok(mut record) = serde_json::from_slice::<Record>(&raw) else { return Ok(false) };
        if record.version != 1 {
            return Ok(false);
        }
        record.after = after.map(digest);
        crate::store::write_atomic(&meta_path, serde_json::to_string(&record)?.as_bytes())?;
        Ok(true)
    }

    fn find(&self, sessions: &[String], call_id: &str) -> Option<(PathBuf, Record)> {
        let stem = stem(call_id);
        sessions.iter().find_map(|session| {
            let directory = self.root.join(session);
            let text = std::fs::read(directory.join(format!("{stem}.json"))).ok()?;
            let record: Record = serde_json::from_slice(&text).ok().filter(|record: &Record| record.version == 1)?;
            Some((directory, record))
        })
    }

    /// What a file held before one change: bytes, `Some(None)` when the change created it, `None` when not kept.
    /// `sessions` are the chat and the chats it was forked from, nearest first.
    pub fn original(&self, sessions: &[String], call_id: &str) -> Option<Option<Vec<u8>>> {
        let _guard = self.io_lock.read().unwrap();
        let (directory, record) = self.find(sessions, call_id)?;
        let Some(before) = record.before else { return Some(None) };
        let bytes = self.read_before(&directory, &stem(call_id), &before).ok()?;
        (digest(&bytes) == before).then_some(Some(bytes))
    }

    /// Put a file back to its content before one change, if it still holds what that change wrote.
    pub fn revert(&self, sessions: &[String], call_id: &str) -> Result<String, RevertFailure> {
        let stem = stem(call_id);
        let removed_hash = {
            let _guard = self.io_lock.read().unwrap();
            let (directory, record) = self.find(sessions, call_id).ok_or(RevertFailure { reason: "unavailable", path: String::new(), message: "The original content is no longer kept.".into() })?;
            let path = record.path.clone();
            let changed = |message: &str| RevertFailure { reason: "changed", path: path.clone(), message: message.into() };
            match &record.after {
                Some(after) => {
                    let current = std::fs::read(&record.path).map_err(|_| changed("The file was moved or deleted after the change."))?;
                    if digest(&current) != *after {
                        return Err(changed("The file changed after the change was made."));
                    }
                }
                None if Path::new(&record.path).exists() => return Err(changed("A file was created again where the change deleted one.")),
                None => {}
            }
            let failed = |error: std::io::Error| RevertFailure { reason: "failed", path: path.clone(), message: error.to_string() };
            match &record.before {
                None => std::fs::remove_file(&record.path).map_err(failed)?,
                Some(before) => {
                    let original = self.read_before(&directory, &stem, before).map_err(failed)?;
                    if digest(&original) != *before {
                        return Err(RevertFailure { reason: "unavailable", path, message: "The saved original content is damaged.".into() });
                    }
                    if let Some(parent) = Path::new(&record.path).parent() {
                        std::fs::create_dir_all(parent).map_err(failed)?;
                    }
                    std::fs::write(&record.path, original).map_err(failed)?;
                }
            }
            let _ = std::fs::remove_file(directory.join(format!("{stem}.json")));
            let _ = std::fs::remove_file(directory.join(format!("{stem}.bin")));
            let _ = std::fs::remove_dir(&directory);
            (record.path, record.before)
        };
        if let Some(hash) = removed_hash.1 {
            let _guard = self.io_lock.write().unwrap();
            let mut candidates = HashSet::new();
            candidates.insert(hash);
            self.prune_unreferenced_blobs_locked(Some(&candidates));
        }
        Ok(removed_hash.0)
    }

    /// Delete kept snapshots for `call_ids` in `session` and prune any content-addressed blobs no longer referenced.
    pub fn discard(&self, session: &str, call_ids: &[String]) {
        if call_ids.is_empty() {
            return;
        }
        let _guard = self.io_lock.write().unwrap();
        let directory = self.root.join(session);
        let mut candidates = HashSet::new();
        for call_id in call_ids {
            let stem = stem(call_id);
            let meta_path = directory.join(format!("{stem}.json"));
            if let Ok(raw) = std::fs::read(&meta_path)
                && let Ok(record) = serde_json::from_slice::<Record>(&raw)
                && let Some(hash) = record.before
            {
                candidates.insert(hash);
            }
            let _ = std::fs::remove_file(&meta_path);
            let _ = std::fs::remove_file(directory.join(format!("{stem}.bin")));
        }
        let _ = std::fs::remove_dir(&directory);
        if !candidates.is_empty() {
            self.prune_unreferenced_blobs_locked(Some(&candidates));
        }
    }

    /// A chat's snapshots go away with it, along with any blobs left unreferenced.
    pub fn remove(&self, session: &str) {
        let _guard = self.io_lock.write().unwrap();
        let _ = std::fs::remove_dir_all(self.root.join(session));
        self.prune_unreferenced_blobs_locked(None);
    }

    /// Delete snapshots older than `retention` and garbage-collect unreferenced blobs.
    pub fn sweep(&self, retention: Duration) {
        let _guard = self.io_lock.write().unwrap();
        sweep(&self.root, retention);
        self.prune_unreferenced_blobs_locked(None);
    }

    /// Collect all `before` SHA-256 digests referenced by surviving snapshot records across all chats.
    /// Returns `None` on any non-`NotFound` I/O error so transient read failures (e.g. Windows AV locks) never
    /// cause live blobs to be pruned.
    fn referenced_blobs_locked(&self) -> Option<HashSet<String>> {
        let mut referenced = HashSet::new();
        let sessions = match std::fs::read_dir(&self.root) {
            Ok(sessions) => sessions,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Some(referenced),
            Err(error) => {
                log::warn!("[snapshots] skipping blob GC after read_dir failure: {error}");
                return None;
            }
        };
        for session in sessions {
            let Ok(session) = session else {
                log::warn!("[snapshots] skipping blob GC after directory entry read error");
                return None;
            };
            if session.file_name() == BLOBS_DIR {
                continue;
            }
            match session.file_type() {
                Ok(kind) if kind.is_dir() => {}
                Ok(_) => continue,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    log::warn!("[snapshots] skipping blob GC after file_type failure: {error}");
                    return None;
                }
            }
            let files = match std::fs::read_dir(session.path()) {
                Ok(files) => files,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    log::warn!("[snapshots] skipping blob GC after session read_dir failure: {error}");
                    return None;
                }
            };
            for file in files {
                let Ok(file) = file else {
                    log::warn!("[snapshots] skipping blob GC after session file entry read error");
                    return None;
                };
                let path = file.path();
                if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                    continue;
                }
                let raw = match std::fs::read(&path) {
                    Ok(raw) => raw,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(error) => {
                        log::warn!("[snapshots] skipping blob GC after metadata read failure on {}: {error}", path.display());
                        return None;
                    }
                };
                if let Ok(record) = serde_json::from_slice::<Record>(&raw)
                    && let Some(hash) = record.before
                    && is_sha256_hex(&hash)
                {
                    referenced.insert(hash);
                }
            }
        }
        Some(referenced)
    }

    fn prune_unreferenced_blobs_locked(&self, candidates: Option<&HashSet<String>>) {
        let blobs_dir = self.blobs_dir();
        if !blobs_dir.is_dir() {
            return;
        }
        let Some(referenced) = self.referenced_blobs_locked() else {
            return;
        };
        match candidates {
            Some(candidates) => {
                for hash in candidates {
                    if !referenced.contains(hash)
                        && let Some(path) = self.blob_path(hash)
                    {
                        let _ = std::fs::remove_file(path);
                    }
                }
            }
            None => {
                for entry in std::fs::read_dir(&blobs_dir).into_iter().flatten().flatten() {
                    let path = entry.path();
                    let name = entry.file_name();
                    let Some(hash) = name.to_str().and_then(|name| name.strip_suffix(".bin")) else { continue };
                    if !referenced.contains(hash) {
                        let _ = std::fs::remove_file(path);
                    }
                }
            }
        }
    }
}

/// Delete files older than `retention` one level below `root` (excluding shared `_blobs`), and the folders left empty.
pub fn sweep(root: &Path, retention: Duration) {
    let cutoff = SystemTime::now() - retention;
    let Ok(sessions) = std::fs::read_dir(root) else { return };
    for session in sessions.flatten() {
        if session.file_name() == BLOBS_DIR {
            continue;
        }
        let directory = session.path();
        for file in std::fs::read_dir(&directory).into_iter().flatten().flatten() {
            if file.metadata().and_then(|info| info.modified()).is_ok_and(|modified| modified < cutoff) {
                let _ = std::fs::remove_file(file.path());
            }
        }
        let _ = std::fs::remove_dir(&directory);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reverts_only_unchanged_files() {
        let root = std::env::temp_dir().join(format!("rainy-snap-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("a.txt");
        std::fs::write(&file, "new").unwrap();
        let snapshots = Snapshots::new(root.join("snapshots"));
        snapshots.record("s1", "call|1", &file, Some(b"old"), Some(b"new")).unwrap();
        let fork = vec!["s2".to_owned(), "s1".to_owned()];
        assert_eq!(snapshots.original(&fork, "call|1"), Some(Some(b"old".to_vec())));
        std::fs::write(&file, "edited").unwrap();
        assert_eq!(snapshots.revert(&fork, "call|1").unwrap_err().reason, "changed");
        std::fs::write(&file, "new").unwrap();
        snapshots.revert(&fork, "call|1").unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "old");
        assert!(snapshots.original(&fork, "call|1").is_none());
        // A deleted file comes back, unless one was created there again.
        let gone = root.join("sub").join("gone.txt");
        snapshots.record("s1", "call|2", &gone, Some(b"was"), None).unwrap();
        std::fs::create_dir_all(gone.parent().unwrap()).unwrap();
        std::fs::write(&gone, "again").unwrap();
        assert_eq!(snapshots.revert(&fork, "call|2").unwrap_err().reason, "changed");
        std::fs::remove_dir_all(gone.parent().unwrap()).unwrap();
        snapshots.revert(&fork, "call|2").unwrap();
        assert_eq!(std::fs::read_to_string(&gone).unwrap(), "was");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn deduplicates_identical_blobs_reads_legacy_bin_and_gc_on_discard() {
        let root = tempfile::tempdir().unwrap();
        let snapshots = Snapshots::new(root.path().join("snapshots"));
        let file = root.path().join("doc.txt");
        let shared_before = b"identical original payload across edits";
        snapshots.record("s1", "c1", &file, Some(shared_before), Some(b"v2")).unwrap();
        snapshots.record("s1", "c2", &file, Some(shared_before), Some(b"v3")).unwrap();
        snapshots.record("s2", "c3", &file, Some(shared_before), Some(b"v4")).unwrap();

        let blobs: Vec<_> = std::fs::read_dir(snapshots.blobs_dir()).unwrap().flatten().collect();
        assert_eq!(blobs.len(), 1, "identical before content should be stored once");
        assert_eq!(snapshots.original(&["s1".into()], "c1"), Some(Some(shared_before.to_vec())));

        // Discarding s1's c1 and c2 keeps the blob alive because s2/c3 still references it.
        snapshots.discard("s1", &["c1".into(), "c2".into()]);
        assert!(snapshots.original(&["s1".into()], "c1").is_none());
        assert_eq!(snapshots.original(&["s2".into()], "c3"), Some(Some(shared_before.to_vec())));
        assert_eq!(std::fs::read_dir(snapshots.blobs_dir()).unwrap().flatten().count(), 1);

        // Discarding the last reference removes the shared blob.
        snapshots.discard("s2", &["c3".into()]);
        assert_eq!(std::fs::read_dir(snapshots.blobs_dir()).unwrap().flatten().count(), 0);

        // Legacy `<session>/<stem>.bin` layout still reads cleanly.
        let legacy_dir = root.path().join("snapshots").join("legacy");
        std::fs::create_dir_all(&legacy_dir).unwrap();
        let legacy_stem = stem("old-call");
        std::fs::write(legacy_dir.join(format!("{legacy_stem}.bin")), b"legacy-bytes").unwrap();
        let record = Record { version: 1, path: file.to_string_lossy().into_owned(), before: Some(digest(b"legacy-bytes")), after: None };
        std::fs::write(legacy_dir.join(format!("{legacy_stem}.json")), serde_json::to_string(&record).unwrap()).unwrap();
        assert_eq!(snapshots.original(&["legacy".into()], "old-call"), Some(Some(b"legacy-bytes".to_vec())));
    }

    #[test]
    fn blob_gc_aborts_cleanly_on_metadata_io_error_without_deleting_blobs() {
        let root = tempfile::tempdir().unwrap();
        let snapshots = Snapshots::new(root.path().join("snapshots"));
        let file = root.path().join("doc.txt");
        snapshots.record("s1", "c1", &file, Some(b"keep-me"), Some(b"v2")).unwrap();
        // Create an unreadable `.json` directory inside another session folder to trigger a non-NotFound read error.
        let blocked = root.path().join("snapshots").join("s2").join("unreadable.json");
        std::fs::create_dir_all(&blocked).unwrap();

        snapshots.discard("s1", &["c1".into()]);
        assert_eq!(
            std::fs::read_dir(snapshots.blobs_dir()).unwrap().flatten().count(),
            1,
            "blob must not be pruned when scanning snapshot metadata hits an I/O error"
        );
    }
}
