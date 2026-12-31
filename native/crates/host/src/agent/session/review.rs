//! File-change review, keep, side-by-side base lookup, and undo revert for [`Session`].

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::io::Read as _;
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use rainy_protocol::chat::{ChatChange, RevertFailure, RevertResult, TranscriptEntry};
use serde_json::json;

use super::super::changes::{self, change_text, line_counts, path_for_model, path_key};
use super::super::util;
use super::{CachedFileChange, Session, busy, is_busy};
use crate::error::{HostError, HostResult};
use crate::locale::l;
use crate::text::now_ms;

const MAX_REVIEW_FILE_BYTES: u64 = 4 * 1024 * 1024;

struct ExternalReview {
    kept: HashSet<String>,
    cwd: String,
    workspace_id: Option<String>,
    diff: Option<String>,
}

impl Session {
    /// This chat and the chats it was forked from, nearest first; a fork can undo changes made before it.
    pub(super) fn lineage(&self) -> Vec<String> {
        let mut ids = vec![self.id.clone()];
        let mut parent = self.chat().parent;
        while let Some(next) = parent.filter(|next| ids.len() < 16 && !ids.contains(&next.session_id)) {
            parent = self.services.store.get(&next.session_id).and_then(|chat| chat.parent);
            ids.push(next.session_id);
        }
        ids
    }

    /// Resolve a scrubbed child environment including the workspace runtime PATH (so bundled MinGit is found on Windows).
    fn git_env(&self, cwd: &Path, workspace_id: Option<&str>) -> Option<BTreeMap<OsString, OsString>> {
        let resolved = workspace_id
            .and_then(|id| self.services.runtime.resolve_workspace(id).ok())
            .or_else(|| self.services.runtime.resolve(cwd).ok())?;
        Some(util::scrubbed_child_env(&resolved.environment))
    }

    /// Copy only review metadata. Git and filesystem work stays outside the session lock.
    fn review_snapshot(&self) -> (Vec<changes::Group>, Option<ExternalReview>) {
        let inner = self.inner.lock().unwrap();
        let groups = inner.review_index.pending(&inner.kept, &inner.chat.cwd);
        let external = inner.chat.external_backend.as_ref().map(|_| ExternalReview {
            kept: inner.kept.clone(),
            cwd: inner.chat.cwd.clone(),
            workspace_id: inner.chat.workspace_id.clone(),
            diff: inner.external_diff.clone(),
        });
        (groups, external)
    }

    /// Async pending-change listing: keeps `self.inner` unlocked and moves external Git subprocesses onto blocking threads.
    pub(super) async fn pending_changes(&self) -> Vec<changes::Group> {
        let (groups, external) = self.review_snapshot();
        let Some(ExternalReview { kept, cwd, workspace_id, diff }) = external else { return groups };
        let env = self.git_env(Path::new(&cwd), workspace_id.as_deref());
        tokio::task::spawn_blocking(move || changes::pending_external(groups, &kept, &cwd, diff.as_deref(), env.as_ref()))
            .await
            .unwrap_or_default()
    }

    /// Undo file changes of this chat by their change ids, newest first; a file that changed after the call is left alone.
    pub async fn revert(&self, tool_call_ids: &[String]) -> HostResult<RevertResult> {
        let (ids, cwd) = {
            let inner = self.inner.lock().unwrap();
            if is_busy(&inner) {
                return Err(busy("请等待当前任务结束后再撤销修改。", "Wait for the current task to finish before undoing changes."));
            }
            (inner.review_index.undo_order(tool_call_ids), inner.chat.cwd.clone())
        };
        let lineage = self.lineage();
        let snapshots = self.services.snapshots.clone();
        let cwd_for_blocking = cwd.clone();
        let (result, paths) = tokio::task::spawn_blocking(move || {
            let mut result = RevertResult { reverted: Vec::new(), failed: Vec::new() };
            let mut paths: Vec<String> = Vec::new();
            for id in ids {
                match snapshots.revert(&lineage, &id) {
                    Ok(path) => {
                        let shown = path_for_model(&cwd_for_blocking, &path);
                        if !paths.contains(&shown) {
                            paths.push(shown);
                        }
                        result.reverted.push(json!({ "toolCallId": id, "path": path }));
                    }
                    Err(failure) => result.failed.push(RevertFailure { tool_call_id: id, path: failure.path, reason: failure.reason.into(), message: failure.message }),
                }
            }
            (result, paths)
        })
        .await
        .map_err(|error| HostError::other(error.to_string()))?;
        if !result.reverted.is_empty() {
            self.inner.lock().unwrap().change_cache.clear();
            let reverted: Vec<String> = result.reverted.iter().filter_map(|item| item["toolCallId"].as_str().map(str::to_owned)).collect();
            let text = format!(
                "The user undid {} of your file changes. These files are back to their content before those changes; read them again before changing them:\n{}",
                reverted.len(),
                paths.iter().map(|path| format!("- {path}")).collect::<Vec<_>>().join("\n")
            );
            self.append(TranscriptEntry::Context { id: uuid::Uuid::new_v4().to_string(), ts: now_ms() as f64, label: "notice".into(), text, reverted: Some(reverted) }).await;
            self.services.rpc.emit("session.changes", json!({ "sessionId": self.id }));
        }
        Ok(result)
    }

    /// Files the agent changed in this chat whose changes the user has neither kept nor undone; a file back to its
    /// content before the changes is left out. Files are read and compared off the async threads.
    pub async fn changes(self: &Arc<Self>) -> Vec<ChatChange> {
        let session = self.clone();
        tokio::task::spawn_blocking(move || session.read_changes()).await.unwrap_or_default()
    }

    fn read_changes(&self) -> Vec<ChatChange> {
        let lineage = self.lineage();
        let (groups, external) = self.review_snapshot();
        let is_external = external.is_some();
        let (cwd, groups, env, git_top, head_oid) = if let Some(ExternalReview { kept, cwd, workspace_id, diff }) = external {
            let env = self.git_env(Path::new(&cwd), workspace_id.as_deref());
            let (groups, top) = changes::pending_external_with_top(groups, &kept, &cwd, diff.as_deref(), env.as_ref());
            let head_oid = top.as_deref().and_then(|root| changes::git_head_oid(root, env.as_ref())).unwrap_or_default();
            (cwd, groups, env, top, head_oid)
        } else {
            (self.chat().cwd, groups, None, None, String::new())
        };

        // Stat every pending path once and check the per-file diff cache before reading files or spawning Git.
        struct Prepared {
            cache_key: String,
            snapshot_key: String,
            file_sig: Option<(u64, u128)>,
            cached: Option<CachedFileChange>,
            snapshot_before: Option<Option<Vec<u8>>>,
            repo_rel: Option<String>,
        }
        let mut prepared: Vec<Prepared> = Vec::with_capacity(groups.len());
        let mut active_keys: HashSet<String> = HashSet::with_capacity(groups.len());
        {
            let inner = self.inner.lock().unwrap();
            for group in &groups {
                let first = &group.calls[0];
                let cache_key = path_key(&group.path);
                active_keys.insert(cache_key.clone());
                let snapshot_key = if is_external {
                    format!("ext:{}:{}:{head_oid}", first.id, first.created)
                } else {
                    format!("nat:{}:{}", first.id, first.created)
                };
                let file_sig = file_signature(Path::new(&group.path));
                let cached = inner
                    .change_cache
                    .get(&cache_key)
                    .filter(|entry| entry.snapshot_key == snapshot_key && entry.file_sig == file_sig)
                    .cloned();
                prepared.push(Prepared { cache_key, snapshot_key, file_sig, cached, snapshot_before: None, repo_rel: None });
            }
        }

        // For external cache misses that need `HEAD:<rel>`, batch all missing paths into one `git cat-file --batch`.
        let mut missing_rels: Vec<String> = Vec::new();
        for (group, item) in groups.iter().zip(prepared.iter_mut()) {
            if item.cached.is_some() {
                continue;
            }
            let first = &group.calls[0];
            if first.created {
                item.snapshot_before = Some(None);
                continue;
            }
            if let Some(orig) = self.services.snapshots.original(&lineage, &first.id) {
                item.snapshot_before = Some(orig);
                continue;
            }
            if is_external
                && let Some(ref top) = git_top
                && let Some(rel) = crate::paths::relative_to(top, Path::new(&group.path))
            {
                let norm = rel.replace('\\', "/");
                missing_rels.push(norm.clone());
                item.repo_rel = Some(norm);
            }
        }
        let mut head_blobs: HashMap<String, Vec<u8>> = match (&git_top, missing_rels.is_empty()) {
            (Some(top), false) => changes::git_head_batch(top, &missing_rels, env.as_ref()),
            _ => HashMap::new(),
        };

        let mut result = Vec::new();
        let mut updated_cache: Vec<(String, CachedFileChange)> = Vec::new();
        for (group, item) in groups.into_iter().zip(prepared) {
            let first = &group.calls[0];
            let entry = if let Some(hit) = item.cached {
                hit
            } else {
                let before = item
                    .snapshot_before
                    .or_else(|| item.repo_rel.as_deref().and_then(|rel| head_blobs.remove(rel)).map(Some));
                // A file larger than the compared text is read only far enough to tell.
                let current = read_limited_bytes(Path::new(&group.path), MAX_REVIEW_FILE_BYTES + 1);
                let base = match &before {
                    None => None,
                    Some(None) => Some(String::new()),
                    Some(Some(bytes)) => change_text(bytes),
                };
                let now = match &current {
                    None => Some(String::new()),
                    Some(bytes) => change_text(bytes),
                };
                let comparable = base.is_some() && now.is_some();
                let unchanged = comparable && base == now;
                let (added, removed) = if unchanged {
                    (0, 0)
                } else {
                    match (&base, &now) {
                        (Some(base), Some(now)) => line_counts(base, now),
                        _ => (0, 0),
                    }
                };
                let computed = CachedFileChange {
                    snapshot_key: item.snapshot_key,
                    file_sig: item.file_sig,
                    unchanged,
                    added,
                    removed,
                    comparable,
                    deleted: current.is_none(),
                };
                updated_cache.push((item.cache_key, computed.clone()));
                computed
            };
            if entry.unchanged {
                continue;
            }
            result.push(ChatChange {
                display: path_for_model(&cwd, &group.path),
                tool_call_ids: group.calls.iter().map(|call| call.id.clone()).collect(),
                created: first.created,
                deleted: entry.deleted,
                added: entry.added,
                removed: entry.removed,
                comparable: entry.comparable,
                undoable: group.calls.iter().all(|call| call.undoable),
                path: group.path,
            });
        }
        {
            let mut inner = self.inner.lock().unwrap();
            inner.change_cache.retain(|key, _| active_keys.contains(key));
            for (key, value) in updated_cache {
                inner.change_cache.insert(key, value);
            }
        }
        result
    }

    /// A changed file's text before the agent's changes and now (`None` when gone), for a side-by-side review.
    pub async fn change_base(&self, path: &str) -> HostResult<(String, Option<String>)> {
        let key = path_key(path);
        let group = self
            .pending_changes()
            .await
            .into_iter()
            .find(|group| path_key(&group.path) == key)
            .ok_or_else(|| HostError::new("not-found", l("这个文件没有待审查的改动。", "This file has no changes to review.")))?;
        let first_id = group.calls[0].id.clone();
        let first_created = group.calls[0].created;
        let group_path = group.path;
        let chat = self.chat();
        let is_external = chat.external_backend.is_some();
        let lineage = self.lineage();
        let snapshots = self.services.snapshots.clone();
        let env = is_external.then(|| self.git_env(Path::new(&chat.cwd), chat.workspace_id.as_deref())).flatten();
        tokio::task::spawn_blocking(move || {
            let base = if first_created {
                Some(String::new())
            } else {
                snapshots
                    .original(&lineage, &first_id)
                    .or_else(|| {
                        if is_external {
                            changes::git_head_content_with_env(Path::new(&chat.cwd), Path::new(&group_path), env.as_ref()).map(Some)
                        } else {
                            None
                        }
                    })
                    .and_then(|before| before.map_or(Some(String::new()), |bytes| change_text(&bytes)))
            };
            let base = base.ok_or_else(|| HostError::new("unavailable", l("改动前的内容没有保留，无法对比。", "The content before the change is not kept, so it cannot be compared.")))?;
            let current = read_limited_bytes(Path::new(&group_path), MAX_REVIEW_FILE_BYTES + 1).and_then(|bytes| change_text(&bytes));
            Ok((base, current))
        })
        .await
        .map_err(|error| HostError::other(error.to_string()))?
    }

    /// Record that the user reviewed and kept the changes of some calls; ids that are not pending changes are ignored.
    pub async fn keep(&self, tool_call_ids: &[String]) -> HostResult<()> {
        let pending: HashSet<String> = self.pending_changes().await.into_iter().flat_map(|group| group.calls.into_iter().map(|call| call.id)).collect();
        let mut ids: Vec<String> = Vec::new();
        for id in tool_call_ids {
            if pending.contains(id) && !ids.contains(id) {
                ids.push(id.clone());
            }
        }
        if ids.is_empty() {
            return Ok(());
        }
        self.services.store.keep(&self.id, &ids).await?;
        self.inner.lock().unwrap().kept.extend(ids);
        self.services.rpc.emit("session.changes", json!({ "sessionId": self.id }));
        Ok(())
    }
}

fn file_signature(path: &Path) -> Option<(u64, u128)> {
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_nanos();
    Some((meta.len(), modified))
}

fn read_limited_bytes(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(limit).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn read_changes_caches_diff_counts_and_invalidates_on_edit() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("demo.txt");
        std::fs::write(&file, "line1\nline2\nline3\n").unwrap();

        let services = super::super::tests::test_services(dir.path());
        let chat = services
            .store
            .create(super::super::super::store::NewChat { cwd: dir.path().to_string_lossy().into_owned(), ..Default::default() })
            .unwrap();
        let session = Session::open(services.clone(), &chat.id).await.unwrap();
        services.snapshots.record(&chat.id, "call-1", &file, Some(b"line1\n"), Some(b"line1\nline2\nline3\n")).unwrap();
        session
            .append(TranscriptEntry::ToolResult {
                id: "tr-1".into(),
                ts: now_ms() as f64,
                tool_call_id: "call-1".into(),
                tool_name: "edit".into(),
                content: vec![rainy_protocol::chat::ResultContent::Text { text: "ok".into() }],
                is_error: false,
                details: Some(json!({ "path": "demo.txt", "operation": "edit", "undoable": true })),
                duration_ms: None,
            })
            .await;

        let first = session.changes().await;
        assert_eq!(first.len(), 1);
        assert_eq!((first[0].added, first[0].removed), (2, 0));
        let key = path_key(&first[0].path);
        assert!(session.inner.lock().unwrap().change_cache.contains_key(&key));

        // Poison the cached count to prove a repeat call with unchanged file stat serves from cache without re-diffing.
        session.inner.lock().unwrap().change_cache.get_mut(&key).unwrap().added = 999;
        let cached = session.changes().await;
        assert_eq!(cached[0].added, 999);

        // Editing the file changes its length/mtime, invalidating the cache and recomputing the true diff.
        std::fs::write(&file, "line1\nline2\nline3\nline4\n").unwrap();
        let refreshed = session.changes().await;
        assert_eq!((refreshed[0].added, refreshed[0].removed), (3, 0));

        // Keeping the change prunes it from `change_cache` on the next refresh.
        session.keep(&["call-1".into()]).await.unwrap();
        assert!(session.changes().await.is_empty());
        assert!(session.inner.lock().unwrap().change_cache.is_empty());
    }
}
