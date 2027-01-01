//! Chats: transcript entries, the streaming reply, run state and approvals.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::models::ModelSelection;

/// Applies only when neither the chat nor the user has chosen a permission mode.
pub const DEFAULT_PERMISSION_MODE: &str = "auto";

/// Fresh standalone chats require an explicit choice to run in full auto.
pub fn standalone_permission(default: &str) -> &'static str {
    if default == "read-only" { "read-only" } else { "ask" }
}

/// Parameters for `sessions.create`. Existing clients omit `standalone` and retain their original cwd semantics.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionCreateRequest {
    pub workspace_id: Option<String>,
    pub cwd: Option<String>,
    pub permission: Option<String>,
    /// Use a new persistent directory without a workspace, explicit cwd or Git worktree.
    pub standalone: bool,
    pub worktree: bool,
    pub external_backend: Option<ExternalBackendRef>,
    pub model: Option<ModelSelection>,
}

/// One block of an assistant message (pi-ai `TextContent | ThinkingContent | ToolCall`).
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(tag = "type")]
pub enum AssistantBlock {
    #[serde(rename = "text")]
    Text {
        #[serde(default)]
        text: String,
        /// Replay data of the OpenAI Responses API (`{"v":1,"id":…}`).
        #[serde(default, rename = "textSignature", skip_serializing_if = "Option::is_none")]
        text_signature: Option<String>,
        #[serde(flatten)]
        rest: Map<String, Value>,
    },
    #[serde(rename = "thinking")]
    Thinking {
        #[serde(default)]
        thinking: String,
        /// Anthropic's signature, the Responses API's reasoning item, or the Chat Completions field the text came in.
        #[serde(default, rename = "thinkingSignature", skip_serializing_if = "Option::is_none")]
        thinking_signature: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        redacted: Option<bool>,
        #[serde(flatten)]
        rest: Map<String, Value>,
    },
    #[serde(rename = "toolCall")]
    ToolCall {
        #[serde(default)]
        id: String,
        #[serde(default)]
        name: String,
        #[serde(default)]
        arguments: Map<String, Value>,
        #[serde(flatten)]
        rest: Map<String, Value>,
    },
}

impl AssistantBlock {
    /// Streamed text of a text or thinking block.
    pub fn streamed(&self) -> Option<&str> {
        match self {
            Self::Text { text, .. } => Some(text),
            Self::Thinking { thinking, .. } => Some(thinking),
            Self::ToolCall { .. } => None,
        }
    }

    pub(crate) fn streamed_mut(&mut self) -> Option<&mut String> {
        match self {
            Self::Text { text, .. } => Some(text),
            Self::Thinking { thinking, .. } => Some(thinking),
            Self::ToolCall { .. } => None,
        }
    }

    /// Append streamed characters; `at` is the length in UTF-16 code units the sender saw, as JavaScript counts.
    pub(crate) fn append(&mut self, at: usize, text: &str) -> bool {
        let Some(current) = self.streamed_mut() else { return false };
        if !utf16_len_eq(current, at) {
            return false;
        }
        current.push_str(text);
        true
    }
}

/// Length of a string as JavaScript's `String.length` counts it.
pub fn utf16_len(text: &str) -> usize {
    let mut units = 0usize;
    let (chunks, remainder) = text.as_bytes().as_chunks::<8>();
    for chunk in chunks {
        let word = u64::from_ne_bytes(*chunk);
        if (word & 0x8080_8080_8080_8080) == 0 {
            units += 8;
        } else {
            // In valid UTF-8, every non-continuation byte (`(b & 0xC0) != 0x80`) starts a scalar value (1 UTF-16
            // code unit), and every 4-byte lead (`(b & 0xF0) == 0xF0`) adds 1 extra unit for its surrogate pair.
            let b7 = word & 0x8080_8080_8080_8080;
            let b6 = (word & 0x4040_4040_4040_4040) << 1;
            let cont = b7 & !b6;
            let hi2 = word & (word << 1);
            let lead4 = hi2 & (hi2 << 2) & 0x8080_8080_8080_8080;
            units += 8 - cont.count_ones() as usize + lead4.count_ones() as usize;
        }
    }
    for &byte in remainder {
        if (byte & 0xC0) != 0x80 {
            units += 1 + usize::from(byte >= 0xF0);
        }
    }
    units
}

/// Check whether `utf16_len(text) == expected` using O(1) UTF-8 byte-length bounds before scanning.
pub(crate) fn utf16_len_eq(text: &str, expected: usize) -> bool {
    let bytes = text.len();
    // Every valid UTF-8 character satisfies 1 <= utf8_bytes <= 3 * utf16_units and utf16_units <= utf8_bytes,
    // with utf16_units == utf8_bytes if and only if the string is pure ASCII.
    if expected > bytes || bytes > expected.saturating_mul(3) {
        return false;
    }
    if expected == bytes {
        return text.is_ascii();
    }
    utf16_len(text) == expected
}

/// Token counts of a request.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    #[serde(default)]
    pub input: f64,
    #[serde(default)]
    pub output: f64,
    #[serde(default)]
    pub cache_read: f64,
    #[serde(default)]
    pub cache_write: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<f64>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

/// pi-ai `AssistantMessage`.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AssistantMessage {
    #[serde(default)]
    pub content: Vec<AssistantBlock>,
    /// The protocol the reply came through: `openai-completions`, `openai-responses` or `anthropic-messages`.
    #[serde(default)]
    pub api: String,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub usage: Usage,
    #[serde(default)]
    pub stop_reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    #[serde(default)]
    pub timestamp: f64,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

/// Text or image content of a tool result.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(tag = "type")]
pub enum ResultContent {
    #[serde(rename = "text")]
    Text {
        #[serde(default)]
        text: String,
    },
    #[serde(rename = "image")]
    Image {
        data: String,
        #[serde(rename = "mimeType")]
        mime_type: String,
    },
}

/// An image the user attached.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct ImageContent {
    #[serde(rename = "type")]
    pub kind: String,
    pub data: String,
    #[serde(rename = "mimeType")]
    pub mime_type: String,
}

/// Token usage of one model request or a whole turn.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct UsageSummary {
    #[serde(default)]
    pub input: f64,
    #[serde(default)]
    pub output: f64,
    #[serde(default)]
    pub cache_read: f64,
    #[serde(default)]
    pub cache_write: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<f64>,
}

/// A transcript entry as persisted and as shown. The variants differ a lot in size (an assistant's message is the
/// largest); they stay inline because entries live in vectors that are read far more often than they are moved.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum TranscriptEntry {
    #[serde(rename_all = "camelCase")]
    User {
        id: String,
        #[serde(default)]
        ts: f64,
        #[serde(default)]
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        images: Option<Vec<ImageContent>>,
    },
    #[serde(rename_all = "camelCase")]
    Assistant {
        id: String,
        #[serde(default)]
        ts: f64,
        message: AssistantMessage,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<f64>,
        /// How long each thinking block streamed, by content index (JSON object keys are strings).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thinking_ms: Option<Map<String, Value>>,
    },
    #[serde(rename_all = "camelCase")]
    ToolResult {
        id: String,
        #[serde(default)]
        ts: f64,
        tool_call_id: String,
        tool_name: String,
        #[serde(default)]
        content: Vec<ResultContent>,
        #[serde(default)]
        is_error: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        details: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<f64>,
    },
    #[serde(rename_all = "camelCase")]
    Context {
        id: String,
        #[serde(default)]
        ts: f64,
        #[serde(default)]
        label: String,
        #[serde(default)]
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reverted: Option<Vec<String>>,
    },
    #[serde(rename_all = "camelCase")]
    Compaction {
        id: String,
        #[serde(default)]
        ts: f64,
        #[serde(default)]
        first_id: String,
        #[serde(default)]
        last_id: String,
        #[serde(default)]
        summary: String,
        #[serde(default)]
        tokens_before: f64,
        #[serde(default)]
        trigger: String,
        /// How the checkpoint was made (`{ mode, usage }`): `mode` is `shared` or `separate` for a summary the model
        /// wrote, `recall` for an index the Host built, whose `summary` points the model to `recall`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request: Option<Value>,
    },
    /// Tool outputs taken out of what the model sees to free context. The entries stay in the file: the model reads a
    /// placeholder in their place and `recall` returns them. Versions before 4.6 skip this kind and see the outputs.
    #[serde(rename_all = "camelCase")]
    Cleared {
        id: String,
        #[serde(default)]
        ts: f64,
        /// The tool result entries the model no longer sees.
        #[serde(default)]
        entry_ids: Vec<String>,
        #[serde(default)]
        tokens_before: f64,
        #[serde(default)]
        tokens_after: f64,
        #[serde(default)]
        trigger: String,
    },
    #[serde(rename_all = "camelCase")]
    Notice {
        id: String,
        #[serde(default)]
        ts: f64,
        #[serde(default)]
        level: String,
        #[serde(default)]
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Turn {
        id: String,
        #[serde(default)]
        ts: f64,
        #[serde(default)]
        duration_ms: f64,
        #[serde(default)]
        usage: UsageSummary,
        #[serde(default)]
        provider: String,
        #[serde(default)]
        model: String,
        #[serde(default)]
        requests: f64,
    },
}

impl TranscriptEntry {
    /// Approximate retained payload for the two history caches. Count large text, images and tool JSON
    /// without serializing entries or allocating a second copy.
    pub fn estimated_bytes(&self) -> usize {
        fn value_bytes(value: &Value) -> usize {
            match value {
                Value::String(text) => text.len(),
                Value::Array(items) => items.iter().map(value_bytes).sum(),
                Value::Object(map) => map_bytes(map),
                _ => 0,
            }
        }
        fn map_bytes(map: &Map<String, Value>) -> usize {
            map.iter().map(|(key, value)| key.len() + value_bytes(value)).sum()
        }
        let payload = match self {
            Self::User { text, images, .. } => text.len() + images.iter().flatten().map(|image| image.data.len()).sum::<usize>(),
            Self::Assistant { message, .. } => map_bytes(&message.rest) + message.content.iter().map(|block| match block {
                AssistantBlock::Text { text, text_signature, rest } => text.len() + text_signature.as_ref().map_or(0, String::len) + map_bytes(rest),
                AssistantBlock::Thinking { thinking, thinking_signature, rest, .. } => thinking.len() + thinking_signature.as_ref().map_or(0, String::len) + map_bytes(rest),
                AssistantBlock::ToolCall { arguments, rest, .. } => map_bytes(arguments) + map_bytes(rest),
            }).sum::<usize>(),
            Self::ToolResult { content, details, .. } => details.as_ref().map_or(0, value_bytes) + content.iter().map(|part| match part {
                ResultContent::Text { text } => text.len(),
                ResultContent::Image { data, .. } => data.len(),
            }).sum::<usize>(),
            Self::Context { text, .. } | Self::Notice { text, .. } => text.len(),
            Self::Compaction { summary, .. } => summary.len(),
            Self::Cleared { entry_ids, .. } => entry_ids.iter().map(String::len).sum(),
            Self::Turn { .. } => 0,
        };
        std::mem::size_of::<Self>() + self.id().len() + payload
    }

    pub fn id(&self) -> &str {
        match self {
            Self::User { id, .. }
            | Self::Assistant { id, .. }
            | Self::ToolResult { id, .. }
            | Self::Context { id, .. }
            | Self::Compaction { id, .. }
            | Self::Cleared { id, .. }
            | Self::Notice { id, .. }
            | Self::Turn { id, .. } => id,
        }
    }
}

/// `idle`, `running`, `compacting` or `error`.
pub type SessionRunStatus = String;

/// History-list row.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SessionSummary {
    pub id: String,
    /// Present only on a project conversation. Member chats remain addressable for tools and approvals.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collaboration: Option<Vec<crate::CollabSpeaker>>,
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub created_at: f64,
    #[serde(default)]
    pub updated_at: f64,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub status: SessionRunStatus,
    #[serde(default)]
    pub awaiting_approval: Option<bool>,
    /// When the user last saw the chat (epoch ms); a later `updated_at` of an idle chat is a reply they have not seen.
    /// None for chats of 4.8 and earlier until they are opened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_at: Option<f64>,
    /// The Git worktree the chat works in, away from the project's own checkout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<Worktree>,
    /// The swarm the chat belongs to: its coordinator, or one of its workers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swarm: Option<SwarmLink>,
    /// Orchestration: the chat's model plans and this model carries the plan out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrate: Option<crate::models::ModelSelection>,
    /// External CLI agent backend driving this chat (`codex`, `antigravity` or `acp`), when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_backend: Option<ExternalBackendRef>,
    /// External thread or session identifier (`threadId` / ACP `sessionId`) used to resume across restarts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_thread_id: Option<String>,
}

fn default_true() -> bool {
    true
}

/// External CLI agent backend attached to a chat (`codex`, `antigravity` or generic `acp`).
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExternalBackendRef {
    /// `codex`, `antigravity` or `acp`.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// One model exposed by an external agent CLI (`external.status` / `external.probe`).
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExternalModelInfo {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasoning_efforts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_default: Option<bool>,
}

impl ExternalModelInfo {
    /// Keep the spelling offered by this agent. The UI uses one Off label for both
    /// `none` (Codex) and `off` (some ACP implementations).
    pub fn supported_effort(&self, requested: &str) -> Option<&str> {
        let requested = requested.trim();
        let offers = || self.reasoning_efforts.iter().map(|s| s.trim()).filter(|s| !s.is_empty());
        offers().find(|s| s.eq_ignore_ascii_case(requested)).or_else(|| {
            let off = |s: &str| s.eq_ignore_ascii_case("off") || s.eq_ignore_ascii_case("none");
            if off(requested) { offers().find(|s| off(s)) } else { None }
        })
    }

    /// A configured preference wins only when the destination model can apply it.
    pub fn preferred_effort(&self, preference: Option<&str>) -> Option<&str> {
        preference.and_then(|s| self.supported_effort(s))
            .or_else(|| self.default_effort.as_deref().and_then(|s| self.supported_effort(s)))
    }
}

/// User configuration for one external CLI agent stored in `settings.json` (`external.configure`).
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExternalAgentConfig {
    /// `codex`, `antigravity` or `acp`.
    pub kind: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_thinking: Option<String>,
    /// Whether the user explicitly authorized this agent in Rainy (required for interactive OAuth CLIs such as
    /// Antigravity so startup and background tasks never launch sign-in windows unprompted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorized: Option<bool>,
}

/// A slash command an external agent offers (ACP `available_commands_update`), sent to it as `/name text`.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExternalCommand {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// What to write after it, when it takes text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// Detection and configuration snapshot of one external agent (`external.status` / `external.probe`).
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExternalAgentStatus {
    pub kind: String,
    pub label: String,
    pub enabled: bool,
    pub installed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<ExternalModelInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_thinking: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The slash commands the agent last listed in this Host (Antigravity's `/swarm`, `/teamwork`…).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<ExternalCommand>,
    /// The account's usage limits as the agent last reported them (`external.quota`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota: Option<ExternalQuota>,
    /// Whether this agent requires explicit user authorization in Rainy before running account/network commands.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auth_required: bool,
    /// Whether the user has explicitly authorized this agent in Rainy (`true` when `!auth_required`).
    #[serde(default)]
    pub authorized: bool,
    /// Whether an explicit authorization flow is currently in progress for this agent.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub authorizing: bool,
}

impl ExternalAgentStatus {
    /// Whether this agent is waiting for explicit user authorization before Rainy will contact it.
    pub fn needs_authorization(&self) -> bool {
        self.auth_required && !self.authorized
    }
}

/// An external agent account's usage limits: Codex's five-hour and weekly windows, Antigravity's per model group.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExternalQuota {
    /// Unix milliseconds when Rainy read them.
    pub fetched_at: i64,
    /// The account's plan ("plus"), when the agent tells it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<QuotaWindow>,
    /// Why the limits could not be read, when they could not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl ExternalQuota {
    /// Which of the account's model groups `model` counts toward: for Antigravity "Gemini Models" for `gemini-*`, the
    /// group naming Claude or GPT for those; `None` when the windows name no group or none fits.
    pub fn group_of(&self, model: &str) -> Option<&str> {
        let model = model.to_ascii_lowercase();
        let family = ["gemini", "claude", "gpt"].into_iter().find(|family| model.starts_with(family))?;
        self.windows.iter().filter_map(|window| window.group.as_deref()).find(|group| group.to_ascii_lowercase().contains(family))
    }

    /// The windows that count `model`, shortest first: those of its group, or all of them when no group fits.
    pub fn windows_for(&self, model: Option<&str>) -> Vec<&QuotaWindow> {
        let group = model.and_then(|model| self.group_of(model));
        let mut windows: Vec<&QuotaWindow> = self.windows.iter().filter(|window| group.is_none() || window.group.as_deref() == group).collect();
        windows.sort_by_key(|window| window.minutes.unwrap_or(u32::MAX));
        windows
    }
}

/// One usage window of an external agent account.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct QuotaWindow {
    /// The models the window counts, as the agent names them ("Gemini Models"); `None` for all of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// The window's length in minutes: 300 is five hours, 10080 a week.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minutes: Option<u32>,
    /// Percent of the window still available, 0–100.
    pub remaining: u8,
    /// Unix seconds when the window starts over.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<i64>,
}

/// Response of `external.status`, `external.probe`, `external.configure` and payload of `external.changed`.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExternalStatusResponse {
    #[serde(default)]
    pub agents: Vec<ExternalAgentStatus>,
}

/// The team an external agent runs for a chat (`external.team`): an Antigravity swarm or teamwork, or Codex
/// sub-agents. Members form a tree under the chat's own agent; the board holds the posts they exchange.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ExternalTeam {
    pub session_id: String,
    /// `antigravity` or `codex`.
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    /// The chat's own agent first, then every member depth first.
    #[serde(default)]
    pub members: Vec<TeamMember>,
    /// Board posts newer than the `after` the caller gave (all of them without one), oldest first.
    #[serde(default)]
    pub posts: Vec<TeamPost>,
    /// Number of the newest post on the board.
    #[serde(default)]
    pub last_post: u64,
    /// The plan's groups of tasks (Antigravity swarms).
    #[serde(default)]
    pub threads: Vec<TeamThread>,
    /// Changes whenever anything above does.
    #[serde(default)]
    pub revision: u64,
}

/// One agent of an external team.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TeamMember {
    /// The external agent's own id of it (conversation or thread id).
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Its handle without `@` (`parser`, `verifier`), or a role name.
    pub name: String,
    /// `lead`, `worker`, `verifier`, `monitor`, `teamwork`, `orchestrator`, `explorer`, `challenger`, `interviewer`,
    /// `auditor`, `browser` or `subagent`.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Its assignment from the plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// `running`, `waiting` (asleep until mentioned), `idle`, `done`, `error` or `killed`.
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// What it said it focuses on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<String>,
    /// Its latest action, one line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity: Option<String>,
    /// When it last did something, Unix milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_at: Option<f64>,
    /// Its own checklist.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<TeamStep>,
    #[serde(default)]
    pub depth: u32,
}

/// One item of a member's checklist.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TeamStep {
    pub title: String,
    /// `pending`, `in_progress` or `completed`.
    pub status: String,
}

/// A post on an external team's board.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TeamPost {
    pub seq: u64,
    /// The member's name, or `lead` for the chat's own agent.
    pub from: String,
    /// The names it mentions, `all` for everyone.
    #[serde(default)]
    pub to: Vec<String>,
    pub text: String,
    /// Unix milliseconds, 0 when only `time` is known.
    #[serde(default)]
    pub ts: f64,
    /// Local time as the external agent wrote it (`2026-11-23 10:46:31`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time: Option<String>,
}

/// A group of tasks in an external team's plan.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TeamThread {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    /// Member names.
    #[serde(default)]
    pub members: Vec<String>,
}

/// One recent step of a team member (`external.teamMember`).
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TeamActivity {
    /// Unix milliseconds.
    pub ts: f64,
    /// `tool`, `reply`, `thinking`, `message` (a message it received) or `error`.
    pub kind: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// A chat's place in a swarm (`/swarm`): the coordinator splits a task among worker chats, which talk over one board.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SwarmLink {
    /// The coordinator's chat id; the coordinator's own link names itself.
    pub coordinator: String,
    /// `coordinator`, or the worker's name without the `@`.
    pub name: String,
}

impl SessionSummary {
    /// A reply came after the user last saw the chat and nothing runs any more.
    pub fn unread(&self) -> bool {
        self.status == "idle" && self.read_at.is_some_and(|read| self.updated_at > read + 1000.0)
    }
}

/// A chat's own Git worktree (the Codex app's "Worktree" mode): a detached checkout of the project's repository in the
/// Host's `worktrees` folder, which the chat can turn into a branch or hand off to the project's checkout.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Worktree {
    /// The worktree's folder, the chat's working folder.
    pub path: String,
    /// The project's checkout it was made from.
    pub repository: String,
    /// The commit it started at.
    pub base: String,
    /// The branch made from it, once one is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

/// A tool call waiting for the user.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PendingApproval {
    pub tool_call_id: String,
    pub tool_name: String,
    /// `command`, `outside-write`, `outside-read`, `outside-workdir`, `mcp` or `web`.
    pub reason: String,
    #[serde(default)]
    pub rule: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workdir: Option<String>,
    /// The member of an external agent's team that asks (`@alpha`), when it is not the chat's own agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

/// Token breakdown by context category for `session.contextBreakdown`.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ContextBreakdownSegments {
    #[serde(default)]
    pub system: u64,
    #[serde(default)]
    pub instructions: u64,
    #[serde(default)]
    pub mcp_tools: u64,
    #[serde(default)]
    pub core_tools: u64,
    #[serde(default)]
    pub history: u64,
    #[serde(default)]
    pub recall: u64,
}

/// Detailed context-window breakdown for one chat (`session.contextBreakdown`).
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ContextBreakdown {
    pub session_id: String,
    pub context_window: u64,
    pub input_limit: u64,
    pub compact_at: u64,
    pub output_tokens: u64,
    pub total: u64,
    pub calibrated_total: u64,
    pub calibration_factor: f64,
    pub kind: String,
    pub segments: ContextBreakdownSegments,
}

/// A message waiting for the current run to reach a step boundary (steer) or to finish (queue).
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct QueuedMessage {
    pub id: String,
    pub text: String,
    pub mode: String,
    pub image_count: u32,
}

/// Context-window accounting for the next request.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ContextUsage {
    pub tokens: f64,
    pub context_window: f64,
    pub input_limit: f64,
    pub output_tokens: f64,
    pub compact_at: f64,
    pub kind: String,
}

/// A command the agent started in the background.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BackgroundCommand {
    pub id: String,
    pub command: String,
    pub description: String,
    pub cwd: String,
    pub started_at: f64,
    pub state: String,
    pub exit_code: Option<i64>,
    pub signal: Option<String>,
    pub pending: f64,
}

/// A run waiting before it retries a request that failed for a passing reason.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RetryWait {
    pub attempt: u32,
    pub max: u32,
    pub at: f64,
    pub reason: String,
}

/// Earlier entries in chronological order (before an anchor) or a window centered around an entry.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HistoryRequest {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub around: Option<String>,
    pub limit: usize,
}

/// A slice of an existing chat, in chronological order.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HistoryPage {
    pub entries: Vec<TranscriptEntry>,
    pub has_earlier: bool,
    /// Exact number of entries strictly before this page, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub earlier_count: Option<usize>,
}

/// Request parameters for `sessions.searchEntries`: find matching entries across a chat's full history.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SessionSearchEntriesRequest {
    pub session_id: String,
    pub query: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

/// One matching transcript entry returned by `sessions.searchEntries`.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SessionEntryMatch {
    pub entry_id: String,
    pub index: usize,
    pub kind: String,
    pub snippet: String,
    pub timestamp: u64,
}

/// Response of `sessions.searchEntries`.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SessionSearchEntriesResponse {
    #[serde(default)]
    pub matches: Vec<SessionEntryMatch>,
    #[serde(default)]
    pub truncated: bool,
}

/// Everything needed to show one chat.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SessionSnapshot {
    pub summary: SessionSummary,
    /// Absent on older Hosts which only supported a count limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_earlier: Option<bool>,
    /// Exact number of entries strictly before this window, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub earlier_count: Option<usize>,
    /// Present when all entries after this id fit in a reconnect response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed_after: Option<String>,
    #[serde(default)]
    pub entries: Vec<TranscriptEntry>,
    #[serde(default)]
    pub model: Option<ModelSelection>,
    #[serde(default)]
    pub queue: Vec<QueuedMessage>,
    #[serde(default)]
    pub context: Option<ContextUsage>,
    #[serde(default)]
    pub streaming: Option<AssistantMessage>,
    #[serde(default)]
    pub running_tools: Vec<String>,
    #[serde(default)]
    pub permission: String,
    #[serde(default)]
    pub approvals: Vec<PendingApproval>,
    #[serde(default)]
    pub background: Vec<BackgroundCommand>,
    #[serde(default)]
    pub retry: Option<RetryWait>,
    #[serde(default)]
    pub error: Option<String>,
}

/// `session.state`: run status, queue, model or approvals changed.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SessionStateEvent {
    pub session_id: String,
    #[serde(default)]
    pub status: SessionRunStatus,
    #[serde(default)]
    pub queue: Vec<QueuedMessage>,
    #[serde(default)]
    pub model: Option<ModelSelection>,
    #[serde(default)]
    pub context: Option<ContextUsage>,
    #[serde(default)]
    pub permission: String,
    #[serde(default)]
    pub approvals: Vec<PendingApproval>,
    #[serde(default)]
    pub background: Vec<BackgroundCommand>,
    #[serde(default)]
    pub retry: Option<RetryWait>,
    #[serde(default)]
    pub error: Option<String>,
}

/// `session.entry`: a transcript entry was appended.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SessionEntryEvent {
    pub session_id: String,
    pub entry: TranscriptEntry,
}

/// `session.tool`: partial output of a running tool.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SessionToolEvent {
    pub session_id: String,
    pub tool_call_id: String,
    pub tool_name: String,
    pub phase: String,
    #[serde(default)]
    pub args: Option<Value>,
    #[serde(default)]
    pub partial: Option<String>,
    /// What the tool reports besides its output so far: a sub-agent's steps (`task`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

/// A file the agent changed in a chat that the user has neither kept nor undone (`chat.changes`).
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ChatChange {
    /// Absolute path on the Host.
    pub path: String,
    /// The path as the chat shows it.
    pub display: String,
    pub tool_call_ids: Vec<String>,
    pub created: bool,
    pub deleted: bool,
    pub added: u64,
    pub removed: u64,
    /// The text before the changes is kept, so they can be reviewed.
    pub comparable: bool,
    /// Every call kept what it replaced, so the change can be undone.
    pub undoable: bool,
}

/// One file `chat.revert` could not put back.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RevertFailure {
    pub tool_call_id: String,
    pub path: String,
    /// `changed`, `unavailable` or `failed`.
    pub reason: String,
    pub message: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct RevertResult {
    pub reverted: Vec<serde_json::Value>,
    pub failed: Vec<RevertFailure>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn standalone_creation_is_opt_in() {
        let legacy: SessionCreateRequest = serde_json::from_value(json!({"workspaceId": null})).unwrap();
        assert!(!legacy.standalone);
        let standalone: SessionCreateRequest = serde_json::from_value(json!({"standalone": true})).unwrap();
        assert!(standalone.standalone);
        assert!(standalone.workspace_id.is_none() && standalone.cwd.is_none() && !standalone.worktree);
        assert_eq!(standalone_permission("read-only"), "read-only");
        assert_eq!(standalone_permission("ask"), "ask");
        assert_eq!(standalone_permission("auto"), "ask");
    }

    #[test]
    fn session_summary_stays_compatible_with_older_chats_and_external_backends() {
        let legacy: SessionSummary = serde_json::from_value(json!({
            "id": "s1",
            "workspaceId": null,
            "cwd": "/proj",
            "title": "Old chat",
            "createdAt": 1.0,
            "updatedAt": 2.0,
            "archived": false,
            "pinned": false,
            "status": "idle"
        }))
        .unwrap();
        assert!(legacy.external_backend.is_none());
        assert!(legacy.external_thread_id.is_none());
        let encoded_legacy = serde_json::to_value(&legacy).unwrap();
        assert!(encoded_legacy.get("externalBackend").is_none());
        assert!(encoded_legacy.get("externalThreadId").is_none());

        let ext: SessionSummary = serde_json::from_value(json!({
            "id": "s2",
            "workspaceId": "w1",
            "cwd": "/proj",
            "title": "Codex chat",
            "createdAt": 1.0,
            "updatedAt": 2.0,
            "archived": false,
            "pinned": false,
            "status": "idle",
            "externalBackend": { "kind": "codex", "binary": "codex", "args": [] },
            "externalThreadId": "thr_123"
        }))
        .unwrap();
        assert_eq!(ext.external_backend.as_ref().map(|b| b.kind.as_str()), Some("codex"));
        assert_eq!(ext.external_thread_id.as_deref(), Some("thr_123"));

        let cfg: ExternalAgentConfig = serde_json::from_value(json!({ "kind": "antigravity" })).unwrap();
        assert!(cfg.enabled);
        assert_eq!(cfg.authorized, None);
        let status: ExternalStatusResponse = serde_json::from_value(json!({
            "agents": [{
                "kind": "codex",
                "label": "Codex",
                "enabled": true,
                "installed": true,
                "version": "0.170.0",
                "models": [{ "id": "gpt-5.3-codex", "reasoningEfforts": ["low", "high"], "isDefault": true }]
            }, {
                "kind": "antigravity",
                "label": "Antigravity",
                "enabled": true,
                "installed": true,
                "authRequired": true,
                "authorized": false
            }]
        }))
        .unwrap();
        assert_eq!(status.agents.len(), 2);
        assert_eq!(status.agents[0].models[0].id, "gpt-5.3-codex");
        assert!(!status.agents[0].needs_authorization());
        assert!(status.agents[1].needs_authorization());
        let mut authorized_agy = status.agents[1].clone();
        authorized_agy.authorized = true;
        assert!(!authorized_agy.needs_authorization());
    }

    #[test]
    fn utf16_len_matches_reference_across_ascii_cjk_emoji_and_chunk_boundaries() {
        let samples = [
            "",
            "a",
            "1234567",
            "12345678",
            "1234567890abcdef",
            "é",            // 2-byte UTF-8, 1 UTF-16 unit
            "你好",          // 3-byte UTF-8, 1 UTF-16 unit each
            "😀",            // 4-byte UTF-8, 2 UTF-16 units (surrogate pair)
            "你好😀！",
            "👨‍👩‍👧‍👦",      // ZWJ family emoji: 4 astral + 3 ZWJ = 11 UTF-16 units
            "0123456😀",     // 4-byte emoji starting at byte 7 (straddles 8-byte chunk boundary)
            "012345你好😀",  // 3-byte CJK straddling byte 8 boundary, followed by emoji
            "01234567éééé😀😀你好世界",
        ];
        for sample in samples {
            let expected: usize = sample.chars().map(char::len_utf16).sum();
            assert_eq!(utf16_len(sample), expected, "utf16_len mismatch for {sample:?}");
            assert!(utf16_len_eq(sample, expected), "utf16_len_eq false negative for {sample:?}");
            assert!(!utf16_len_eq(sample, expected + 1), "utf16_len_eq false positive (+1) for {sample:?}");
            if expected > 0 {
                assert!(!utf16_len_eq(sample, expected - 1), "utf16_len_eq false positive (-1) for {sample:?}");
            }
        }
        // Verify every alignment offset (0..8) for 2-byte, 3-byte and 4-byte characters crossing chunk borders.
        for pad in 0..16 {
            let prefix = "x".repeat(pad);
            for suffix in ["é", "汉", "😀", "汉😀é", "😀😀😀😀"] {
                let text = format!("{prefix}{suffix}{prefix}");
                let expected: usize = text.chars().map(char::len_utf16).sum();
                assert_eq!(utf16_len(&text), expected);
                assert!(utf16_len_eq(&text, expected));
            }
        }
    }

    #[test]
    fn deserializes_minimal_legacy_chat_types_with_defaults() {
        let msg: AssistantMessage = serde_json::from_str("{}").unwrap();
        assert!(msg.content.is_empty());
        let usage: UsageSummary = serde_json::from_str("{}").unwrap();
        assert_eq!(usage, UsageSummary::default());
        let snap: SessionSnapshot = serde_json::from_value(json!({ "summary": { "id": "s0" } })).unwrap();
        assert_eq!(snap.summary.id, "s0");
        assert!(snap.entries.is_empty());
        assert!(snap.queue.is_empty());
        let state: SessionStateEvent = serde_json::from_value(json!({ "sessionId": "s0" })).unwrap();
        assert_eq!(state.session_id, "s0");
        assert!(state.approvals.is_empty());

        let search_req: SessionSearchEntriesRequest =
            serde_json::from_value(json!({ "sessionId": "s1", "query": "panic" })).unwrap();
        assert_eq!(search_req.session_id, "s1");
        assert_eq!(search_req.query, "panic");
        assert_eq!(search_req.limit, None);
        let search_res = SessionSearchEntriesResponse {
            matches: vec![SessionEntryMatch {
                entry_id: "e42".into(),
                index: 41,
                kind: "assistant".into(),
                snippet: "found panic in host".into(),
                timestamp: 1_700_000_000_000,
            }],
            truncated: true,
        };
        let encoded = serde_json::to_value(&search_res).unwrap();
        assert_eq!(encoded["matches"][0]["entryId"], "e42");
        assert_eq!(encoded["matches"][0]["index"], 41);
        assert_eq!(encoded["truncated"], true);
        let decoded: SessionSearchEntriesResponse = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, search_res);

        // `earlierCount` and `around` stay optional and backward-compatible with older Hosts/clients.
        assert_eq!(snap.earlier_count, None);
        assert!(serde_json::to_value(&snap).unwrap().get("earlierCount").is_none());
        let snap_counted: SessionSnapshot = serde_json::from_value(json!({
            "summary": { "id": "s1" }, "hasEarlier": true, "earlierCount": 42
        }))
        .unwrap();
        assert_eq!(snap_counted.earlier_count, Some(42));
        assert_eq!(serde_json::to_value(&snap_counted).unwrap()["earlierCount"], 42);

        let legacy_page: HistoryPage = serde_json::from_value(json!({ "entries": [], "hasEarlier": false })).unwrap();
        assert_eq!(legacy_page.earlier_count, None);
        let counted_page = HistoryPage { entries: Vec::new(), has_earlier: true, earlier_count: Some(15) };
        let encoded_page = serde_json::to_value(&counted_page).unwrap();
        assert_eq!(encoded_page["earlierCount"], 15);
        assert_eq!(serde_json::from_value::<HistoryPage>(encoded_page).unwrap(), counted_page);

        let req_before = HistoryRequest { session_id: "s1".into(), before: Some("e10".into()), around: None, limit: 200 };
        let encoded_before = serde_json::to_value(&req_before).unwrap();
        assert_eq!(encoded_before["before"], "e10");
        assert!(encoded_before.get("around").is_none());
        assert_eq!(serde_json::from_value::<HistoryRequest>(encoded_before).unwrap(), req_before);

        let req_around = HistoryRequest { session_id: "s1".into(), before: None, around: Some("e5".into()), limit: 100 };
        let encoded_around = serde_json::to_value(&req_around).unwrap();
        assert_eq!(encoded_around["around"], "e5");
        assert!(encoded_around.get("before").is_none());
        assert_eq!(serde_json::from_value::<HistoryRequest>(encoded_around).unwrap(), req_around);
    }
}
