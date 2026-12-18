//! Projects registered in this Host and the folders attached to each (3.x `projects.ts`), in `<home>/projects.json`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{HostError, HostResult};
use crate::locale::l;
use crate::paths::{contains, realpath, same_path};
use crate::store::{read_json, write_json};
use crate::text::{backup_damaged, now_ms};

/// The root id of each project's primary folder.
pub const PRIMARY: &str = "primary";
/// Folders per project, the primary one included.
pub const MAX_ROOTS: usize = 16;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Attached {
    #[serde(default)]
    pub root_id: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub title: String,
    #[serde(default, flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    #[serde(default)]
    pub id: String,
    /// The canonical primary folder; chats started in the project use it as their working folder.
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub attached: Vec<Attached>,
    #[serde(default)]
    pub created_at: f64,
    #[serde(default)]
    pub opened_at: f64,
    /// Kept at the top of the sidebar.
    #[serde(default)]
    pub pinned: bool,
    #[serde(default, flatten)]
    pub extra: BTreeMap<String, Value>,
}

/// One folder of a project, as the page sees it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Root {
    pub root_id: String,
    pub path: String,
    pub title: String,
    pub primary: bool,
}

impl Project {
    /// The primary folder, then the attached ones.
    pub fn roots(&self) -> Vec<Root> {
        let mut roots = vec![Root { root_id: PRIMARY.into(), path: self.path.clone(), title: self.title.clone(), primary: true }];
        roots.extend(self.attached.iter().map(|root| Root { root_id: root.root_id.clone(), path: root.path.clone(), title: root.title.clone(), primary: false }));
        roots
    }

    /// The `workspaces.*` shape.
    pub fn view(&self) -> serde_json::Value {
        serde_json::json!({ "workspaceId": self.id, "path": self.path, "title": self.title, "roots": self.roots(), "pinned": self.pinned, "archived":self.archived() })
    }

    pub fn archived(&self) -> bool {
        self.extra.get("archived").and_then(Value::as_bool).unwrap_or(false)
    }
}

fn default_file_version() -> u8 {
    1
}

#[derive(Serialize, Deserialize)]
struct File {
    #[serde(default = "default_file_version")]
    version: u8,
    #[serde(default)]
    projects: Vec<Project>,
    #[serde(default, flatten)]
    extra: BTreeMap<String, Value>,
}

fn folder_name(path: &Path) -> String {
    path.file_name().map(|name| name.to_string_lossy().into_owned()).filter(|name| !name.is_empty()).unwrap_or_else(|| path.display().to_string())
}

/// The canonical form of a folder the user chose.
pub fn canonical_directory(path: &str) -> HostResult<PathBuf> {
    if !crate::paths::fully_qualified(path) {
        return Err(HostError::new("invalid-path", l("请选择一个绝对路径的文件夹。", "Choose an absolute directory path.")));
    }
    let not_directory = || HostError::new("not-directory", l("请选择一个已存在的文件夹。", "Choose an existing directory."));
    let canonical = realpath(Path::new(path)).map_err(|_| not_directory())?;
    if !canonical.is_dir() {
        return Err(not_directory());
    }
    Ok(canonical)
}

pub struct Projects {
    file: PathBuf,
    projects: Mutex<Vec<Project>>,
    extra: Mutex<BTreeMap<String, Value>>,
}

impl Projects {
    pub fn load(file: PathBuf) -> std::io::Result<Self> {
        let (projects, extra) = match read_json::<File>(&file) {
            Ok(Some(loaded)) => (loaded.projects, loaded.extra),
            Ok(None) => (Vec::new(), BTreeMap::new()),
            Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
                if let Some(backup) = backup_damaged(&file) {
                    log::warn!("projects.json is unreadable ({error}); backed up to {}", backup.display());
                } else {
                    log::warn!("projects.json is unreadable ({error}); starting with an empty project list");
                }
                (Vec::new(), BTreeMap::new())
            }
            Err(error) => return Err(error),
        };
        Ok(Self { file, projects: Mutex::new(projects), extra: Mutex::new(extra) })
    }

    /// Projects, most recently opened first.
    pub fn list(&self) -> Vec<Project> {
        let mut list = self.projects.lock().unwrap().clone();
        list.sort_by(|a, b| b.opened_at.total_cmp(&a.opened_at));
        list
    }

    pub fn get(&self, id: &str) -> Option<Project> {
        self.projects.lock().unwrap().iter().find(|project| project.id == id).cloned()
    }

    fn save(&self, projects: &[Project]) -> HostResult<()> {
        let extra = self.extra.lock().unwrap().clone();
        Ok(write_json(&self.file, &File { version: 1, projects: projects.to_vec(), extra })?)
    }

    /// Register a folder as a project, or mark the project that has it as primary folder as opened now.
    pub fn open(&self, path: &str, id: Option<String>) -> HostResult<Project> {
        let canonical = canonical_directory(path)?;
        let mut projects = self.projects.lock().unwrap();
        let mut next = projects.clone();
        let now = now_ms() as f64;
        let index = match next.iter().position(|project| same_path(Path::new(&project.path), &canonical)) {
            Some(index) => {
                next[index].opened_at = now;
                next[index].extra.remove("archived");
                index
            }
            None => {
                next.push(Project {
                    id: id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
                    path: canonical.display().to_string(),
                    title: folder_name(&canonical),
                    attached: Vec::new(),
                    created_at: now,
                    opened_at: now,
                    pinned: false,
                    extra: BTreeMap::new(),
                });
                next.len() - 1
            }
        };
        let project = next[index].clone();
        self.save(&next)?;
        *projects = next;
        Ok(project)
    }

    /// Attach another folder; one already attached keeps its root. `imported` keeps a root's identity across targets.
    pub fn attach(&self, id: &str, path: &str, imported: Option<(String, String)>) -> HostResult<Project> {
        let canonical = canonical_directory(path)?;
        let mut projects = self.projects.lock().unwrap();
        let mut next = projects.clone();
        let index = next.iter().position(|project| project.id == id).ok_or_else(missing)?;
        let roots = next[index].roots();
        if imported.as_ref().is_some_and(|(root, _)| root == PRIMARY) {
            return Err(HostError::invalid("The primary directory cannot be imported as an attachment."));
        }
        if let Some(existing) = roots.iter().find(|root| same_path(Path::new(&root.path), &canonical)) {
            if imported.as_ref().is_some_and(|(root, _)| *root != existing.root_id) {
                return Err(HostError::invalid("The imported directory already has another root identity."));
            }
            return Ok(next[index].clone());
        }
        if roots.iter().any(|root| contains(Path::new(&root.path), &canonical) || contains(&canonical, Path::new(&root.path))) {
            return Err(HostError::new("root-overlap", l("这个文件夹与项目中已有的文件夹重叠。", "The directory overlaps an existing project folder.")));
        }
        if roots.len() >= MAX_ROOTS {
            return Err(HostError::new("too-large", l("这个项目的文件夹数量已达上限。", "The project has reached its directory limit.")));
        }
        let (root_id, title) = imported.unwrap_or_else(|| (uuid::Uuid::new_v4().to_string(), folder_name(&canonical)));
        next[index].attached.push(Attached { root_id, path: canonical.display().to_string(), title, extra: BTreeMap::new() });
        let project = next[index].clone();
        self.save(&next)?;
        *projects = next;
        Ok(project)
    }

    /// Take an attached folder out of a project; its files and chats are untouched.
    pub fn detach(&self, id: &str, root_id: &str) -> HostResult<Project> {
        if root_id == PRIMARY {
            return Err(HostError::invalid(l("不能移除项目的主文件夹。", "The primary project directory cannot be removed.")));
        }
        let mut projects = self.projects.lock().unwrap();
        let mut next = projects.clone();
        let index = next.iter().position(|project| project.id == id).ok_or_else(missing)?;
        let before = next[index].attached.len();
        next[index].attached.retain(|root| root.root_id != root_id);
        let project = next[index].clone();
        if project.attached.len() != before {
            self.save(&next)?;
            *projects = next;
        }
        Ok(project)
    }

    pub fn rename(&self, id: &str, title: &str) -> HostResult<Project> {
        let trimmed = title.trim();
        if trimmed.is_empty() || trimmed.chars().count() > 200 {
            return Err(HostError::invalid(l("项目名称需为 1–200 个字符。", "Project titles must be 1–200 characters.")));
        }
        let mut projects = self.projects.lock().unwrap();
        let mut next = projects.clone();
        let index = next.iter().position(|project| project.id == id).ok_or_else(missing)?;
        next[index].title = trimmed.to_owned();
        let project = next[index].clone();
        self.save(&next)?;
        *projects = next;
        Ok(project)
    }

    /// Keep a project at the top of the sidebar, or not.
    pub fn pin(&self, id: &str, pinned: bool) -> HostResult<Project> {
        let mut projects = self.projects.lock().unwrap();
        let mut next = projects.clone();
        let index = next.iter().position(|project| project.id == id).ok_or_else(missing)?;
        next[index].pinned = pinned;
        let project = next[index].clone();
        self.save(&next)?;
        *projects = next;
        Ok(project)
    }

    /// Archive the project as a unit. Each chat keeps its pin and individual archive flag.
    pub fn archive(&self, id: &str, archived: bool) -> HostResult<Project> {
        let mut projects = self.projects.lock().unwrap();
        let mut next = projects.clone();
        let project = next.iter_mut().find(|p| p.id == id).ok_or_else(missing)?;
        if archived { project.extra.insert("archived".into(), Value::Bool(true)); }
        else { project.extra.remove("archived"); }
        let result = project.clone();
        self.save(&next)?;
        *projects = next;
        Ok(result)
    }

    /// Remove a project from the list; its folders and chats stay on disk.
    pub fn remove(&self, id: &str) -> HostResult<()> {
        let mut projects = self.projects.lock().unwrap();
        let mut next = projects.clone();
        next.retain(|project| project.id != id);
        self.save(&next)?;
        *projects = next;
        Ok(())
    }

    /// One folder of a project, checked to still resolve to itself right before a file or process operation.
    pub fn resolve_root(&self, id: &str, root_id: Option<&str>) -> HostResult<Root> {
        let project = self.get(id).ok_or_else(missing)?;
        let root_id = root_id.unwrap_or(PRIMARY);
        let root = project
            .roots()
            .into_iter()
            .find(|root| root.root_id == root_id)
            .ok_or_else(|| HostError::new("workspace-not-found", l("这个文件夹已不在项目中。", "This directory is no longer attached to the project.")))?;
        match realpath(Path::new(&root.path)) {
            Ok(canonical) if same_path(&canonical, Path::new(&root.path)) && canonical.is_dir() => Ok(root),
            Ok(_) => Err(HostError::new("workspace-unavailable", l("项目文件夹不可用，或已指向别的位置。", "The project directory is unavailable or now resolves to another location."))),
            Err(_) => Err(HostError::new("workspace-unavailable", l("项目文件夹不可用。", "The project directory is unavailable."))),
        }
    }
}

pub fn missing() -> HostError {
    HostError::new("workspace-not-found", l("所选项目已不在项目列表中。", "The selected project is no longer registered."))
}
