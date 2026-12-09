//! The import index of a project (3.x `map/index.ts`): its files, the imports between them and the packages they use,
//! scanned on request and kept for a few minutes. It answers the file relations of the editor (`map.relations`) and
//! the agent's `module_deps` tool.

pub mod imports;
pub mod languages;
pub mod scan;
pub mod stack;
pub mod symbols;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::FutureExt as _;
use futures::future::{BoxFuture, Shared};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::{HostError, HostResult};
use crate::locale::l;
use crate::projects::Projects;

#[allow(unused_imports)]
pub use symbols::{FileSymbols, SymbolEntry, symbol_outline};

/// Import dependencies of one file or directory prefix, exposed to the Agent's `module_deps` tool.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ModuleDeps {
    pub target: String,
    pub found: bool,
    pub language: String,
    pub lines: u64,
    pub imports: Vec<String>,
    pub imported_by: Vec<String>,
    pub external_packages: Vec<String>,
}

/// One file of the project.
#[derive(Clone, Debug, Serialize)]
pub struct MapFile {
    /// Path under the project's primary directory, with `/` separators.
    pub path: String,
    /// Language id such as `typescript` or `python`; empty when unknown.
    pub language: String,
    pub kind: String,
    /// Lines of text; an estimate for large files and 0 for binary ones.
    pub lines: u64,
    pub bytes: u64,
}

/// An external package and the files (indexes) that import it.
#[derive(Clone, Debug, Serialize)]
pub struct MapPackage {
    pub name: String,
    pub files: Vec<usize>,
}

/// A language, framework, library or tool the project uses.
#[derive(Clone, Debug, Serialize)]
pub struct StackItem {
    pub name: String,
    pub kind: String,
}

/// A scanned project.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectMap {
    pub workspace_id: String,
    pub title: String,
    pub generated_at: u64,
    pub truncated: bool,
    pub files: Vec<MapFile>,
    /// Imports between project files as index pairs into `files`: `[from, to, from, to, …]`.
    pub imports: Vec<usize>,
    pub packages: Vec<MapPackage>,
    pub stack: Vec<StackItem>,
}

/// A scan this young serves the file relations, which follow the editor from file to file.
const RELATIONS_CACHE: Duration = Duration::from_secs(180);
/// Maximum number of scanned project maps kept in memory at once.
const MAX_CACHED_MAPS: usize = 8;
fn insert_cached_map(cache: &Mutex<HashMap<String, (Arc<ProjectMap>, Instant)>>, key: String, map: Arc<ProjectMap>) {
    let mut guard = cache.lock().unwrap();
    if !guard.contains_key(&key) && guard.len() >= MAX_CACHED_MAPS && let Some(oldest) = guard.iter().min_by_key(|(_, (_, at))| *at).map(|(k, _)| k.clone()) {
        guard.remove(&oldest);
    }
    guard.insert(key, (map, Instant::now()));
}

type Scan = Shared<BoxFuture<'static, Result<Arc<ProjectMap>, HostError>>>;

/// Scans projects and keeps the scans for a while.
pub struct ProjectMaps {
    projects: Arc<Projects>,
    cache: Arc<Mutex<HashMap<String, (Arc<ProjectMap>, Instant)>>>,
    scanning: Arc<Mutex<HashMap<String, Scan>>>,
    cancelled: Arc<AtomicBool>,
}

impl ProjectMaps {
    pub fn new(projects: Arc<Projects>) -> Self {
        Self { projects, cache: Arc::default(), scanning: Arc::default(), cancelled: Arc::default() }
    }

    pub(crate) fn project(&self, workspace_id: &str) -> HostResult<crate::projects::Project> {
        self.projects.get(workspace_id).ok_or_else(|| HostError::new("workspace-not-found", l("工作区不存在。", "This workspace does not exist.")))
    }

    /// What one file imports and is imported by and the external packages it uses. A scan of the last minutes is
    /// reused, as this follows the file open in the editor.
    pub async fn relations(&self, workspace_id: &str, path: &str) -> HostResult<Value> {
        let cached = self.cache.lock().unwrap().get(workspace_id).filter(|(_, at)| at.elapsed() < RELATIONS_CACHE).map(|(map, _)| map.clone());
        let map = match cached {
            Some(map) => map,
            None => self.scan(workspace_id)?.await?,
        };
        let Some(index) = map.files.iter().position(|file| file.path == path) else {
            return Ok(json!({ "path": path, "known": false }));
        };
        let file = |index: usize| json!({ "path": map.files[index].path, "lines": map.files[index].lines, "kind": map.files[index].kind });
        let mut imports: Vec<usize> = map.imports.as_chunks::<2>().0.iter().filter(|pair| pair[0] == index).map(|pair| pair[1]).collect();
        let mut imported_by: Vec<usize> = map.imports.as_chunks::<2>().0.iter().filter(|pair| pair[1] == index).map(|pair| pair[0]).collect();
        for list in [&mut imports, &mut imported_by] {
            list.sort_by(|left, right| map.files[*left].path.cmp(&map.files[*right].path));
            list.dedup();
        }
        let packages: Vec<&str> = map.packages.iter().filter(|package| package.files.contains(&index)).map(|package| package.name.as_str()).collect();
        Ok(json!({
            "path": path,
            "known": true,
            "lines": map.files[index].lines,
            "language": map.files[index].language,
            "imports": imports.into_iter().map(file).collect::<Vec<_>>(),
            "importedBy": imported_by.into_iter().map(file).collect::<Vec<_>>(),
            "packages": packages,
        }))
    }

    /// Query structured import dependencies for a file or directory prefix inside a registered workspace (reusing the
    /// cached ProjectMap scan).
    pub async fn module_deps(&self, workspace_id: &str, path: &str) -> HostResult<ModuleDeps> {
        let cached = self.cache.lock().unwrap().get(workspace_id).filter(|(_, at)| at.elapsed() < RELATIONS_CACHE).map(|(map, _)| map.clone());
        let map = match cached {
            Some(map) => map,
            None => self.scan(workspace_id)?.await?,
        };
        Ok(extract_module_deps(&map, path))
    }

    /// Query import dependencies for a file or directory under an arbitrary project directory `root` (reuses the
    /// workspace cache when `workspace_id` matches `root`, otherwise caches a bounded scan keyed by canonical root).
    pub async fn module_deps_in_dir(&self, root: &std::path::Path, path: &str, workspace_id: Option<&str>) -> HostResult<ModuleDeps> {
        let canonical_root = crate::paths::realpath(root)?;
        if let Some(id) = workspace_id
            && let Ok(project) = self.project(id)
            && crate::paths::realpath(std::path::Path::new(&project.path)).ok().as_deref() == Some(canonical_root.as_path())
        {
            return self.module_deps(id, path).await;
        }
        let cache_key = format!("dir:{}", canonical_root.to_string_lossy());
        let cached = self.cache.lock().unwrap().get(&cache_key).filter(|(_, at)| at.elapsed() < RELATIONS_CACHE).map(|(map, _)| map.clone());
        let map = match cached {
            Some(map) => map,
            None => self.scan_dir(cache_key, canonical_root).await?,
        };
        Ok(extract_module_deps(&map, path))
    }

    fn scan_dir(&self, cache_key: String, scan_root: PathBuf) -> Scan {
        let mut scanning = self.scanning.lock().unwrap();
        if let Some(pending) = scanning.get(&cache_key) {
            return pending.clone();
        }
        let (key, cancelled, cache, all) = (cache_key.clone(), self.cancelled.clone(), self.cache.clone(), self.scanning.clone());
        let pending: Scan = async move {
            let task = tokio::task::spawn_blocking(move || {
                let result = scan::scan_project(&scan_root, scan::ScanLimits::default(), &cancelled);
                ProjectMap {
                    workspace_id: String::new(),
                    title: scan_root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                    generated_at: crate::text::now_ms(),
                    truncated: result.truncated,
                    files: result.files,
                    imports: result.imports,
                    packages: result.packages,
                    stack: result.stack,
                }
            });
            let result = task.await.map(Arc::new).map_err(|error| HostError::other(error.to_string()));
            if let Ok(map) = &result {
                insert_cached_map(&cache, key.clone(), map.clone());
            }
            all.lock().unwrap().remove(&key);
            result
        }
        .boxed()
        .shared();
        scanning.insert(cache_key, pending.clone());
        pending
    }

    /// Stop scans, for shutdown.
    pub fn close(&self) {
        self.cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    fn scan(&self, workspace_id: &str) -> HostResult<Scan> {
        let mut scanning = self.scanning.lock().unwrap();
        if let Some(pending) = scanning.get(workspace_id) {
            return Ok(pending.clone());
        }
        let project = self.project(workspace_id)?;
        let (id, cancelled, cache, all) = (workspace_id.to_owned(), self.cancelled.clone(), self.cache.clone(), self.scanning.clone());
        let pending: Scan = async move {
            let key = id.clone();
            let task = tokio::task::spawn_blocking(move || {
                let result = scan::scan_project(std::path::Path::new(&project.path), scan::ScanLimits::default(), &cancelled);
                ProjectMap {
                    workspace_id: id,
                    title: project.title,
                    generated_at: crate::text::now_ms(),
                    truncated: result.truncated,
                    files: result.files,
                    imports: result.imports,
                    packages: result.packages,
                    stack: result.stack,
                }
            });
            let result = task.await.map(Arc::new).map_err(|error| HostError::other(error.to_string()));
            if let Ok(map) = &result {
                insert_cached_map(&cache, key.clone(), map.clone());
            }
            all.lock().unwrap().remove(&key);
            result
        }
        .boxed()
        .shared();
        scanning.insert(workspace_id.to_owned(), pending.clone());
        Ok(pending)
    }
}

fn extract_module_deps(map: &ProjectMap, raw_path: &str) -> ModuleDeps {
    let target = raw_path.trim().trim_start_matches("./").trim_end_matches('/').replace('\\', "/");
    if target.is_empty() {
        return ModuleDeps { target, found: false, language: String::new(), lines: 0, imports: Vec::new(), imported_by: Vec::new(), external_packages: Vec::new() };
    }
    // Exact file match first, then unique suffix match, then directory prefix aggregation.
    let exact = map.files.iter().position(|file| file.path == target).or_else(|| {
        let suffix = format!("/{target}");
        let mut matches = map.files.iter().enumerate().filter(|(_, file)| file.path.ends_with(&suffix)).map(|(idx, _)| idx);
        match (matches.next(), matches.next()) {
            (Some(only), None) => Some(only),
            _ => None,
        }
    });
    if let Some(index) = exact {
        let mut imports: Vec<String> = map.imports.as_chunks::<2>().0.iter().filter(|pair| pair[0] == index).map(|pair| map.files[pair[1]].path.clone()).collect();
        let mut imported_by: Vec<String> = map.imports.as_chunks::<2>().0.iter().filter(|pair| pair[1] == index).map(|pair| map.files[pair[0]].path.clone()).collect();
        let mut external_packages: Vec<String> = map.packages.iter().filter(|pkg| pkg.files.contains(&index)).map(|pkg| pkg.name.clone()).collect();
        for list in [&mut imports, &mut imported_by, &mut external_packages] {
            list.sort();
            list.dedup();
        }
        return ModuleDeps {
            target: map.files[index].path.clone(),
            found: true,
            language: map.files[index].language.clone(),
            lines: map.files[index].lines,
            imports,
            imported_by,
            external_packages,
        };
    }

    let prefix = format!("{target}/");
    let members: std::collections::HashSet<usize> = map.files.iter().enumerate().filter(|(_, file)| file.path.starts_with(&prefix)).map(|(idx, _)| idx).collect();
    if members.is_empty() {
        return ModuleDeps { target, found: false, language: String::new(), lines: 0, imports: Vec::new(), imported_by: Vec::new(), external_packages: Vec::new() };
    }
    let lines: u64 = members.iter().map(|&idx| map.files[idx].lines).sum();
    let mut imports = Vec::new();
    let mut imported_by = Vec::new();
    for pair in map.imports.as_chunks::<2>().0 {
        let from_in = members.contains(&pair[0]);
        let to_in = members.contains(&pair[1]);
        if from_in && !to_in {
            imports.push(map.files[pair[1]].path.clone());
        } else if !from_in && to_in {
            imported_by.push(map.files[pair[0]].path.clone());
        }
    }
    let mut external_packages: Vec<String> = map.packages.iter().filter(|pkg| pkg.files.iter().any(|idx| members.contains(idx))).map(|pkg| pkg.name.clone()).collect();
    for list in [&mut imports, &mut imported_by, &mut external_packages] {
        list.sort();
        list.dedup();
    }
    ModuleDeps { target, found: true, language: "directory".into(), lines, imports, imported_by, external_packages }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_symbol_outline_and_module_deps() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/lib.rs"),
            "pub struct Engine {}\npub async fn start() {\n}\nimpl Engine {\n    pub fn run(&self) {}\n}\n",
        )
        .unwrap();
        let outline = symbol_outline(dir.path(), std::path::Path::new("src/lib.rs"), 50).unwrap();
        assert_eq!(outline.path, "src/lib.rs");
        assert_eq!(outline.language, "rust");
        assert!(!outline.truncated);
        assert_eq!(outline.symbols.len(), 4);
        assert_eq!((outline.symbols[0].line, outline.symbols[0].kind.as_str()), (1, "struct"));
        assert_eq!((outline.symbols[1].line, outline.symbols[1].kind.as_str()), (2, "fn"));
        assert_eq!((outline.symbols[2].line, outline.symbols[2].kind.as_str()), (4, "impl"));
        assert_eq!((outline.symbols[3].line, outline.symbols[3].kind.as_str()), (5, "fn"));

        let map = ProjectMap {
            workspace_id: "w".into(),
            title: "t".into(),
            generated_at: 0,
            truncated: false,
            files: vec![
                MapFile { path: "src/a.ts".into(), language: "typescript".into(), kind: "code".into(), lines: 20, bytes: 200 },
                MapFile { path: "src/b.ts".into(), language: "typescript".into(), kind: "code".into(), lines: 10, bytes: 100 },
                MapFile { path: "app/main.ts".into(), language: "typescript".into(), kind: "code".into(), lines: 30, bytes: 300 },
            ],
            imports: vec![2, 0, 0, 1],
            packages: vec![MapPackage { name: "react".into(), files: vec![0, 2] }],
            stack: vec![],
        };
        let file_deps = extract_module_deps(&map, "src/a.ts");
        assert!(file_deps.found);
        assert_eq!(file_deps.imports, vec!["src/b.ts"]);
        assert_eq!(file_deps.imported_by, vec!["app/main.ts"]);
        assert_eq!(file_deps.external_packages, vec!["react"]);

        let dir_deps = extract_module_deps(&map, "src");
        assert!(dir_deps.found);
        assert!(dir_deps.imports.is_empty());
        assert_eq!(dir_deps.imported_by, vec!["app/main.ts"]);
        assert_eq!(dir_deps.external_packages, vec!["react"]);
    }
}
