//! A standalone editor tab grants access to the selected file only. The directory used
//! to resolve the filename is private to this module and never registered with Projects.

use std::path::Path;

use rainy_protocol::SingleFileHandle;
use serde_json::{Value, json};

use super::{Files, HostError, HostResult, Info, Kind, Workspace, gone, ifs, l, relative_path};
use crate::paths::fully_qualified;

pub(super) const PREFIX: &str = "file:";

pub(super) fn outside() -> HostError {
    HostError::new("outside-workspace", l("单文件模式只允许访问已打开的文件。", "This operation is outside the opened file."))
}

fn invalid() -> HostError {
    HostError::invalid(l("单文件请求无效。", "Invalid single-file request."))
}

fn check_entry(info: &Info, reparse: bool) -> HostResult<()> {
    if reparse || info.kind == Kind::Symlink {
        return Err(outside());
    }
    if info.kind != Kind::File {
        return Err(ifs::not_file());
    }
    Ok(())
}

/// Even a link to another file inside the same directory is outside this grant.
pub(super) fn checked_target(path: &Path, info: &Info, reparse: bool) -> HostResult<std::path::PathBuf> {
    check_entry(info, reparse)?;
    let resolved = dunce::canonicalize(path)?;
    if resolved != path {
        return Err(outside());
    }
    Ok(resolved)
}

impl Files {
    pub(super) fn open_single(&self, path: &str) -> HostResult<Value> {
        if !fully_qualified(path) {
            return Err(invalid());
        }
        let path = Path::new(path);
        #[cfg(windows)]
        {
            use std::path::{Component, Prefix};
            if !matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(
                p.kind(), Prefix::Disk(_) | Prefix::UNC(_, _) | Prefix::VerbatimDisk(_) | Prefix::VerbatimUNC(_, _)
            )) {
                return Err(invalid());
            }
        }
        let leaf = path.file_name().and_then(|name| name.to_str()).ok_or_else(invalid)?;
        relative_path(leaf, false)?;
        let (entry, reparse) = ifs::lstat_with_reparse(path)?.ok_or_else(gone)?;
        check_entry(&entry, reparse)?;
        let absolute = dunce::canonicalize(path)?;
        let name = absolute.file_name().and_then(|name| name.to_str()).ok_or_else(invalid)?;
        relative_path(name, false)?;
        let file = SingleFileHandle {
            workspace_id: format!("{PREFIX}{}", uuid::Uuid::new_v4()),
            path: name.to_owned(),
            absolute_path: absolute.to_str().ok_or_else(invalid)?.to_owned(),
        };
        self.single_files.lock().unwrap().insert(file.workspace_id.clone(), absolute);
        Ok(serde_json::to_value(file)?)
    }

    /// Only the explicitly allowed editor/streaming entry points can obtain this view.
    /// Language servers, running programs, Git and uploads still require a real project.
    pub(super) fn single_workspace(&self, id: &str) -> HostResult<Workspace> {
        let files = self.single_files.lock().unwrap();
        let file = files.get(id).ok_or_else(gone)?;
        Ok(Workspace {
            workspace_id: id.to_owned(),
            root: file.parent().ok_or_else(invalid)?.to_path_buf(),
            root_id: String::new(),
            single_name: Some(file.file_name().and_then(|n| n.to_str()).ok_or_else(invalid)?.to_owned()),
        })
    }

    pub(super) fn handle_single(&self, id: &str, op: &str, request: &Value) -> HostResult<Value> {
        if !request["rootId"].is_null() {
            return Err(outside());
        }
        if op == "files.closeSingle" {
            let closed = self.single_files.lock().unwrap().remove(id).is_some();
            return Ok(json!({ "closed": closed }));
        }
        let workspace = self.single_workspace(id)?;
        let name = workspace.single_name.as_deref().ok_or_else(invalid)?;
        if op == "files.changes" {
            let paths = request["paths"].as_array().ok_or_else(invalid)?;
            if paths.len() != 1 || paths[0] != name {
                return Err(outside());
            }
            return self.changes(&workspace, &[name.to_owned()]);
        }
        if request["path"] != name {
            return Err(outside());
        }
        match op {
            "files.read" => self.read(&workspace, name),
            "files.tail" => self.tail(&workspace, name, request["offset"].as_u64(), request["maxBytes"].as_u64()),
            "files.save" => {
                let content = request["content"].as_str().ok_or_else(invalid)?;
                let version = request["expectedVersion"].as_str().ok_or_else(invalid)?;
                self.save(&workspace, name, content, version)
            }
            _ => Err(outside()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::io::Read as _;
    use std::sync::Arc;

    use super::*;
    use crate::projects::Projects;

    fn service(dir: &Path) -> Files {
        let projects = Arc::new(Projects::load(dir.join("projects.json")).unwrap());
        Files::new(projects, |_, _, _| panic!("a single file must not watch its parent"), |_| BTreeMap::new())
    }

    fn open(files: &Files, path: &Path) -> SingleFileHandle {
        let reply = files.handle(&json!({ "op": "files.openSingle", "path": path })).unwrap();
        serde_json::from_value(reply).unwrap()
    }

    #[test]
    fn single_file_reads_saves_polls_and_releases_without_registering_parent() {
        let temp = tempfile::tempdir().unwrap();
        let files = service(temp.path());
        let path = temp.path().join("会议 纪要.md");
        fs::write(&path, b"\xef\xbb\xbfnotes\r\n").unwrap();
        let handle = open(&files, &path);
        let again = open(&files, &path);
        let id = &handle.workspace_id;
        let name = &handle.path;
        assert!(id.starts_with(PREFIX));
        assert_ne!(*id, again.workspace_id);
        assert_eq!(handle.absolute_path, dunce::canonicalize(&path).unwrap().to_str().unwrap());
        assert_eq!(name, "会议 纪要.md");
        let request = |op: &str| json!({ "op": op, "workspaceId": id, "path": name });
        let first = files.handle(&request("files.read")).unwrap();
        assert_eq!(first["workspaceId"], *id);
        assert_eq!(first["content"], "notes\r\n");
        let save = json!({ "op": "files.save", "workspaceId": id, "path": name, "expectedVersion": first["version"], "content": "updated\n" });
        let saved = files.handle(&save).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"\xef\xbb\xbfupdated\r\n");
        assert_eq!(files.handle(&save).unwrap_err().code, "version-conflict");
        let poll = json!({ "op": "files.changes", "workspaceId": id, "paths": [name] });
        assert_eq!(files.handle(&poll).unwrap()[0]["version"], saved["version"]);
        assert!(files.handle(&request("files.tail")).is_ok());
        let close = json!({ "op": "files.closeSingle", "workspaceId": id });
        assert_eq!(files.handle(&close).unwrap()["closed"], true);
        assert_eq!(files.handle(&close).unwrap()["closed"], false);
        assert!(files.handle(&request("files.read")).is_err());
        assert!(files.open_bytes(id, None, name).is_err());
        assert!(files.open_bytes(&again.workspace_id, None, name).is_ok());
        assert!(files.projects.list().is_empty());
        assert!(!temp.path().join("projects.json").exists());
    }

    #[test]
    fn single_file_streams_only_the_chosen_file_and_denies_project_operations() {
        let temp = tempfile::tempdir().unwrap();
        let files = service(temp.path());
        let path = temp.path().join("slides.pdf");
        fs::write(&path, b"%PDF-1.7").unwrap();
        fs::write(temp.path().join("other.pdf"), b"private").unwrap();
        let handle = open(&files, &path);
        let id = &handle.workspace_id;
        let name = &handle.path;
        let mut bytes = Vec::new();
        let (mut stream, _, _) = files.open_bytes(id, None, name).unwrap();
        stream.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"%PDF-1.7");
        assert!(files.open_bytes(id, Some("primary"), name).is_err());
        assert!(files.resolve_workspace(id, None).is_err());
        assert!(files.prepare_upload(id, None, name, true).is_err());
        for bad in ["", ".", "other.pdf", "../slides.pdf", "sub/slides.pdf", "./slides.pdf", "slides.pdf:stream"] {
            assert!(files.open_bytes(id, None, bad).is_err(), "{bad}");
            assert!(files.handle(&json!({ "op": "files.read", "workspaceId": id, "path": bad })).is_err(), "{bad}");
        }
        for op in ["files.list", "files.search", "files.create", "files.createBinary", "files.mkdir", "files.deletePreview",
            "files.delete", "files.rename", "files.diff", "directories.list", "workspaces.open", "workspaces.attach"] {
            assert!(files.handle(&json!({ "op": op, "workspaceId": id, "path": name })).is_err(), "{op}");
        }
        assert!(files.handle(&json!({ "op": "files.changes", "workspaceId": id, "paths": [name, "other.pdf"] })).is_err());
        assert!(files.handle(&json!({ "op": "files.read", "workspaceId": id, "rootId": "primary", "path": name })).is_err());
        let read = files.handle(&json!({ "op": "files.read", "workspaceId": id, "path": name })).unwrap();
        assert_eq!(read["readOnlyReason"], "media");
        let save = json!({ "op": "files.save", "workspaceId": id, "path": name, "expectedVersion": read["version"], "content": "replaced" });
        assert_eq!(files.handle(&save).unwrap_err().code, "read-only");
        assert!(files.open_single("relative.md").is_err());
        assert!(files.open_single(temp.path().to_str().unwrap()).is_err());
        assert!(files.open_single(temp.path().join("missing").to_str().unwrap()).is_err());
    }

    #[test]
    fn single_file_preserves_project_registry_and_observes_external_edits() {
        let temp = tempfile::tempdir().unwrap();
        let files = service(temp.path());
        let project = temp.path().join("project");
        fs::create_dir(&project).unwrap();
        let old = files.projects.open(project.to_str().unwrap(), None).unwrap();
        let snapshot = fs::read(temp.path().join("projects.json")).unwrap();
        let item = temp.path().join("draft.txt");
        fs::write(&item, b"before").unwrap();
        let handle = open(&files, &item);
        let id = &handle.workspace_id;
        let mut request = json!({ "op": "files.read", "workspaceId": id, "path": "draft.txt" });
        let initial = files.handle(&request).unwrap();
        fs::write(&item, b"external change").unwrap();
        request["op"] = json!("files.save");
        request["expectedVersion"] = initial["version"].clone();
        request["content"] = json!("stale text");
        assert_eq!(files.handle(&request).unwrap_err().code, "version-conflict");
        assert_eq!(fs::read(&item).unwrap(), b"external change");
        let fresh_host = service(temp.path());
        assert!(fresh_host.open_bytes(id, None, "draft.txt").is_err());
        assert!(fresh_host.resolve_workspace(&old.id, None).is_ok());
        assert_eq!(fs::read(temp.path().join("projects.json")).unwrap(), snapshot);
    }

    #[cfg(windows)]
    #[test]
    fn single_file_denies_a_parent_replaced_by_a_junction() {
        let temp = tempfile::tempdir().unwrap();
        let files = service(temp.path());
        let parent = temp.path().join("original");
        let sibling = temp.path().join("sibling");
        fs::create_dir(&parent).unwrap();
        fs::create_dir(&sibling).unwrap();
        let path = parent.join("item.txt");
        fs::write(&path, b"original").unwrap();
        fs::write(sibling.join("item.txt"), b"unrelated").unwrap();
        let file = open(&files, &path);
        fs::rename(&parent, temp.path().join("moved")).unwrap();
        let result = std::process::Command::new("cmd").current_dir(temp.path()).args(["/C", "mklink", "/J", "original", "sibling"]).status().unwrap();
        assert!(result.success());
        assert!(files.open_bytes(&file.workspace_id, None, &file.path).is_err());
        assert!(files.handle(&json!({ "op": "files.read", "workspaceId": file.workspace_id, "path": file.path })).is_err());
    }

    #[test]
    fn single_file_never_follows_a_replacement_link() {
        let temp = tempfile::tempdir().unwrap();
        let files = service(temp.path());
        let path = temp.path().join("opened.txt");
        let other = temp.path().join("other.txt");
        fs::write(&path, b"old").unwrap();
        fs::write(&other, b"private").unwrap();
        let handle = open(&files, &path);
        let id = &handle.workspace_id;
        fs::remove_file(&path).unwrap();
        let poll = json!({ "op": "files.changes", "workspaceId": id, "paths": ["opened.txt"] });
        assert_eq!(files.handle(&poll).unwrap()[0]["kind"], "missing");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&other, &path).unwrap();
        #[cfg(windows)]
        if let Err(error) = std::os::windows::fs::symlink_file(&other, &path) {
            if error.raw_os_error() == Some(1314) { return; }
            panic!("could not create a test symlink: {error}");
        }
        assert!(files.open_single(path.to_str().unwrap()).is_err());
        assert!(files.handle(&poll).is_err());
        assert!(files.open_bytes(id, None, "opened.txt").is_err());
        assert!(files.handle(&json!({ "op": "files.read", "workspaceId": id, "path": "opened.txt" })).is_err());
        assert_eq!(fs::read(&other).unwrap(), b"private");
    }
}
