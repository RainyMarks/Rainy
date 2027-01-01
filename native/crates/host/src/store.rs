//! Files under the Host home, replaced atomically (3.x `files.ts`): a synced sibling file renamed over the old one, so a
//! crash leaves either version and never half of one.

use std::io::{self, Write as _};
use std::path::Path;
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::control::{self, ControlInput};
use crate::error::{HostError, HostResult};
use crate::locale::l;

/// Lock a stable sidecar, not a JSON inode which is replaced on every write. The OS
/// releases ownership even when an SSH connection drops or the process is killed.
async fn lock_file(path: &Path) -> HostResult<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(path)?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
            Err(std::fs::TryLockError::WouldBlock) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(std::fs::TryLockError::WouldBlock) => return Err(busy()),
        }
    }
}

fn busy() -> HostError {
    HostError::new("state-busy", l("另一个执行后端正在使用此数据目录，请稍后重试。", "Another Host is using this data directory. Try again shortly."))
}

/// Only full interactive Hosts own the chat index and project snapshot cache.
pub async fn own_home(home: &Path) -> HostResult<std::fs::File> {
    lock_file(&home.join(".rainy-writer.lock")).await
}

pub struct WriteGuard {
    lease: Option<String>,
    _file: Option<std::fs::File>,
}

impl Drop for WriteGuard {
    fn drop(&mut self) {
        if let Some(lease) = self.lease.take() {
            control::send(json!({ "type": "shared-release", "lease": lease }));
        }
    }
}

/// Windows and WSL share the desktop carrier even when their filesystems don't
/// propagate advisory locks. Older carriers and standalone Hosts use a native lock.
pub async fn shared_write(path: &Path, carrier: Option<&ControlInput>) -> HostResult<WriteGuard> {
    let Some(carrier) = carrier else {
        if let Some(parent) = path.parent() { create_private_dir(parent)?; }
        let file = lock_file(&path.with_extension("json.lock")).await?;
        return Ok(WriteGuard { lease: None, _file: Some(file) });
    };
    // Arm the release before the first await: cancellation while a grant is in
    // flight sends the matching release after the request on the same pipe.
    let lease = uuid::Uuid::new_v4().to_string();
    let guard = WriteGuard { lease: Some(lease.clone()), _file: None };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    loop {
        let request = control::request("shared-write", json!({ "lease": lease }));
        let reply = carrier.ask(request, Duration::from_secs(4)).await?;
        if reply.get("granted").and_then(serde_json::Value::as_bool) == Some(true) { return Ok(guard); }
        if tokio::time::Instant::now() >= deadline { return Err(busy()); }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

/// Read and parse a JSON file; `None` when it does not exist.
pub fn read_json<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, format!("{}: {error}", path.display()))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Store a value as indented JSON with a final newline, as 3.x wrote it.
pub fn write_json<T: Serialize + ?Sized>(path: &Path, value: &T) -> io::Result<()> {
    let mut text = serde_json::to_string_pretty(value).map_err(io::Error::other)?;
    text.push('\n');
    write_atomic(path, text.as_bytes())
}

/// Replace a file's content atomically; parent folders are created. New files are private to the user on Linux.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let folder = path.parent().ok_or_else(|| io::Error::other("The file has no folder."))?;
    create_private_dir(folder)?;
    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let temporary = folder.join(format!("{name}.{}.tmp", uuid::Uuid::new_v4()));
    let written = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        rename_retrying(&temporary, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

/// `rename`, retried a few times on Windows, where a scanner holding the destination open for a moment refuses it.
pub fn rename_retrying(from: &Path, to: &Path) -> io::Result<()> {
    let mut attempt = 1;
    loop {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(error) if cfg!(windows) && attempt < 6 && error.kind() == io::ErrorKind::PermissionDenied => {
                std::thread::sleep(Duration::from_millis(50 * attempt));
                attempt += 1;
            }
            Err(error) => return Err(error),
        }
    }
}

/// Create a folder and its parents; new folders are private to the user on Linux.
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(path)
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn interactive_home_ownership_is_scoped_and_released_on_drop() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let owner = own_home(first.path()).await.unwrap();
        let _independent = own_home(second.path()).await.unwrap();
        let contender = std::fs::OpenOptions::new().read(true).write(true).open(first.path().join(".rainy-writer.lock")).unwrap();
        assert!(matches!(contender.try_lock(), Err(std::fs::TryLockError::WouldBlock)));
        drop(owner);
        contender.try_lock().unwrap();
    }
}
