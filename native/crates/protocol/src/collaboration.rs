//! Project discussion over independent Rainy and external CLI chats. Only the Host chooses session IDs and commands.

use serde::{Deserialize, Serialize};

use crate::ModelSelection;

pub const MAX_COLLAB_MEMBERS: usize = 8;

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

#[derive(Clone, Debug, Serialize, Deserialize)]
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
    pub active: Vec<CollabSpeaker>,
}
