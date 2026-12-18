//! Project discussion over independent Rainy and external CLI chats. Only the Host chooses session IDs and commands.

use serde::{Deserialize, Serialize};

use crate::ModelSelection;

pub const MAX_COLLAB_MEMBERS: usize = 8;

/// Board conversations have stable history IDs distinct from chat file names.
pub fn team_id(workspace: &str, topic: u64) -> String {
    format!("team:{workspace}:{topic}")
}

pub fn team_key(id: &str) -> Option<(&str, u64)> {
    let (workspace, number) = id.strip_prefix("team:")?.split_once(':')?;
    let topic = number.parse::<u64>().ok()?;
    (topic != 0 && !workspace.is_empty() && number == topic.to_string()).then_some((workspace, topic))
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Collaborator {
    pub name: String,
    pub model: ModelSelection,
    #[serde(default)]
    pub role: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CollabProject {
    pub workspace_id: String,
    /// Zero is an unsent draft. Older clients omit this to see the whole board.
    #[serde(default)]
    pub topic: Option<u64>,
    #[serde(default)]
    pub before: Option<usize>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CollabConfig {
    pub workspace_id: String,
    pub revision: u64,
    pub members: Vec<Collaborator>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CollabSend {
    pub workspace_id: String,
    #[serde(default)]
    pub topic: Option<u64>,
    pub revision: u64,
    pub text: String,
    #[serde(default)]
    pub new_topic: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CollabPost {
    pub topic: u64,
    pub ts: u64,
    /// Empty for the user. A notice is never sent to a peer.
    pub from: String,
    /// Keep the original identity even after a different model takes the same name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default)]
    pub notice: bool,
    pub to: Vec<String>,
    pub text: String,
    pub session_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CollabSpeaker {
    pub name: String,
    pub session_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CollabView {
    pub workspace_id: String,
    pub revision: u64,
    pub topic: u64,
    pub members: Vec<Collaborator>,
    pub posts: Vec<CollabPost>,
    pub offset: usize,
    pub running: bool,
    #[serde(default)]
    pub archived: bool,
    pub active: Vec<CollabSpeaker>,
}
