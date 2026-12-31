//! Data types for rendered chat turns, tool cards, diffs, and presentation options.

use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::*;
use rainy_protocol::UsageSummary;

use crate::i18n::Locale;

/// At most this many lines of a tool's output or a change are shown.
pub(super) const OUTPUT_LINES: usize = 60;
/// A longer line of a change is cut.
pub(super) const LINE_CHARS: usize = 400;
/// Unchanged lines shown around a change.
pub(super) const DIFF_CONTEXT: usize = 2;
/// A diff taking longer is approximated, including when counting a visible card's changes.
pub(super) const DIFF_TIMEOUT: Duration = Duration::from_millis(30);
/// Maximum blocks placed in a single virtualized `TurnRow` chunk so long autonomous turns
/// (50-200+ tool calls) only lay out the visible window inside `ListState`.
pub const TURN_CHUNK_BLOCKS: usize = 12;

/// What a tool call is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolState {
    Running,
    Waiting,
    Done,
    Failed,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolRow {
    /// Transcript entry id of the assistant message that issued this tool call.
    pub entry_id: SharedString,
    pub call_id: SharedString,
    pub name: SharedString,
    pub title: SharedString,
    pub command: Option<SharedString>,
    pub state: ToolState,
    pub output: Option<SharedString>,
    /// Pre-clipped live or small output. Large completed results stay in the chat until viewed.
    pub clipped_output: Option<(SharedString, usize)>,
    /// The file the call names, as the model wrote it and as a Host path, to open it in the editor.
    pub file: Option<(SharedString, SharedString)>,
    pub result: Option<Arc<ResultView>>,
    /// The user undid the change.
    pub reverted: bool,
    /// A `task` call: what its sub-agent did.
    pub subagent: Option<Arc<SubagentView>>,
}

/// What a `task` call's sub-agent did, from its progress while it runs and from its result once it reported.
#[derive(Debug, Default, PartialEq)]
pub struct SubagentView {
    /// Its latest tool calls: what each did and how it went.
    pub steps: Vec<(SharedString, ToolState)>,
    /// Calls made before those listed.
    pub earlier: usize,
    /// Calls made in all.
    pub calls: usize,
    /// The configured model the call chose for it.
    pub model: Option<SharedString>,
    /// The limit that ended it: `steps`, `time` or `budget`.
    pub stopped: Option<SharedString>,
}

/// Why the call did not run (`details.refused`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    User,
    Mode,
}

/// How a command ended.
#[derive(Debug, Clone, PartialEq)]
pub enum Exit {
    Code(i64),
    Signal(SharedString),
    Background,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Context,
    Added,
    Removed,
    /// Unchanged lines left out between two changes.
    Gap,
    /// The file the following lines belong to, in a change of several files.
    File,
}

/// A change's lines around what changed, at most `OUTPUT_LINES` of them, each with its `+`/`-` mark.
#[derive(Debug, Clone, PartialEq)]
pub struct Diff {
    pub added: usize,
    pub removed: usize,
    pub lines: Vec<(LineKind, SharedString)>,
    pub hidden: usize,
    /// True when the Host already truncated `previewLines` before sending it.
    pub truncated: bool,
}

/// Immutable card metadata. Large values stay in the chat's toolResult entry.
#[derive(Debug, PartialEq)]
pub struct ResultView {
    /// The `toolResult` entry.
    pub entry: SharedString,
    pub text: Option<SharedString>,
    pub has_diff: bool,
    /// Precomputed `(+added, -removed)` line counts from Host `details` (avoids diffing collapsed cards).
    pub precomputed_counts: Option<(usize, usize)>,
    /// True when Host `details` carries precomputed `previewLines` (zero Myers diffing on expand).
    pub has_precomputed_diff: bool,
    pub has_images: bool,
    pub exit: Option<Exit>,
    pub refused: Option<Refusal>,
    /// The Host kept what the change replaced (`details.undoable`).
    pub undoable: bool,
    /// Every file change the call made, by the id its undo goes by: the call's own id for `write` and `edit`, one
    /// per file for `apply_patch`; `undo` those that can be undone.
    pub changes: Vec<SharedString>,
    pub undo: Vec<SharedString>,
    /// A plan tool's checklist: each item and its status.
    pub plan: Option<Vec<(SharedString, SharedString)>>,
    pub failed: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Thinking {
        key: SharedString,
        /// Transcript entry id of the owning assistant message (or `"stream"` while streaming).
        entry_id: SharedString,
        text: SharedString,
        /// Pre-normalized Markdown for pointer-identical `TextView` caching.
        prepared: SharedString,
        redacted: bool,
        live: bool,
        duration_ms: Option<f64>,
        /// Live start instant so elapsed seconds tick on repaint without rebuilding the row list.
        started_at: Option<Instant>,
    },
    Text {
        key: SharedString,
        text: SharedString,
        /// Pre-normalized Markdown for pointer-identical `TextView` caching.
        prepared: SharedString,
    },
    Tool(ToolRow),
    Notice { entry_id: SharedString, level: SharedString, text: SharedString },
    Muted { entry_id: SharedString, text: SharedString },
    /// A compaction checkpoint dividing archived earlier context from the active context window.
    Compaction {
        key: SharedString,
        label: SharedString,
        summary: SharedString,
        /// Pre-normalized Markdown for `summary` when expanded.
        prepared: SharedString,
        is_recall: bool,
        /// True for the newest compaction checkpoint in the transcript ("active context starts here").
        is_latest: bool,
    },
    /// Older tool outputs cleared from model context while kept verbatim on disk.
    Cleared { entry_id: SharedString, text: SharedString },
    Error { entry_id: SharedString, text: SharedString },
    /// Verbatim context delivered by the board, shown only inside a folded swarm run.
    SwarmPost { key: SharedString, text: SharedString },
    /// Finished swarm calls and board deliveries with the thinking between them, on one expandable line.
    Swarm(SwarmRun),
}

impl Block {
    /// Stable block key used for scroll-anchor restoration across split chunks of a long turn.
    pub(crate) fn anchor_key(&self) -> Option<SharedString> {
        match self {
            Block::Thinking { key, .. }
            | Block::Text { key, .. }
            | Block::Compaction { key, .. }
            | Block::SwarmPost { key, .. } => Some(key.clone()),
            Block::Tool(tool) => Some(tool.call_id.clone()),
            Block::Swarm(run) => Some(run.key.clone()),
            Block::Notice { .. } | Block::Muted { .. } | Block::Cleared { .. } | Block::Error { .. } => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SwarmRun {
    /// `swarm:` and the first call or delivery id.
    pub key: SharedString,
    pub blocks: Arc<[Block]>,
    pub added: usize,
    pub posted: usize,
    pub received: usize,
    pub waited: usize,
    pub other: usize,
    pub failed: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Footer {
    /// The `turn` entry, where a fork starts.
    pub id: SharedString,
    pub duration_ms: f64,
    pub usage: UsageSummary,
    pub requests: f64,
}

/// What a row was built from, so a later build can tell whether it would come out the same.
#[derive(Debug, Clone, PartialEq)]
pub struct RowSource {
    pub(super) chat: SharedString,
    pub(super) locale: Locale,
    /// Ids of the turn's entries in order. An entry never changes once written (the Host appends to the chat file,
    /// `ChatView` only appends, a reload brings the same records), so the same ids are the same entries.
    pub(in crate::ui) entries: Arc<[SharedString]>,
    /// Built with the live reply or the stream in it, so the next build makes it again.
    pub(super) live: bool,
}

/// One user message and everything the agent did for it (or one virtualized chunk of a long turn).
/// Cloning one is cheap: its parts are shared.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnRow {
    pub key: SharedString,
    /// Base key of the turn shared by every chunk when a long turn is split across virtualized rows.
    pub turn_key: SharedString,
    /// Zero-based chunk index inside a split turn (`0` for unsplit turns).
    pub chunk_index: usize,
    /// Total chunks belonging to this turn (`1` for unsplit turns).
    pub chunk_count: usize,
    /// Index of `blocks[0]` within the full turn's block sequence (for compact step folding).
    pub block_offset: usize,
    pub user: Option<(SharedString, usize)>,
    /// Pre-escaped `<pre>` HTML for `user`, preserving `SharedString` pointer identity across frames.
    pub user_html: Option<SharedString>,
    pub blocks: Arc<[Block]>,
    pub live: bool,
    pub footer: Option<Footer>,
    /// Turn duration carried on chunk 0 so the compact fold header shows "Worked for X" even when the footer
    /// sits on the final chunk of a split turn.
    pub fold_duration_ms: Option<f64>,
    pub copy: Option<SharedString>,
    /// Blocks before this index (in full-turn coordinates) are the steps the reply took; the rest is its answer.
    pub answer_from: usize,
    /// Model requests and tool results among the steps.
    pub work_steps: usize,
    /// What the steps did: files read, searches, changes, commands.
    pub summary: SharedString,
    /// The live turn waits for the agent with nothing to show (it starts, or thinks between steps): for how many
    /// milliseconds.
    pub waiting: Option<f64>,
    /// Start instant for `waiting` so elapsed seconds update on cheap repaint without full `rebuild_rows`.
    pub waiting_since: Option<Instant>,
    /// The chat compacts its earlier conversation while this turn is the last.
    pub compacting: bool,
    pub source: RowSource,
}

/// Expanded tool cards and thinking blocks, by key.
pub type Expanded = Rc<HashSet<SharedString>>;

/// Whether a live fold (thinking or a running tool) is open: the person's last click while it runs wins, else the
/// default. The default may change during the run (a command starts printing), so the click is kept as the state it
/// chose, not as "the opposite of the default".
pub fn live_open(expanded: &Expanded, key: &str, default: bool) -> bool {
    if expanded.contains(format!("{key}#open").as_str()) {
        true
    } else if expanded.contains(format!("{key}#shut").as_str()) {
        false
    } else {
        default
    }
}

/// What a click on a live fold records: the state it asks for. [`Toggle`] drops the opposite one.
pub fn live_click(key: &str, open: bool) -> SharedString {
    format!("{key}#{}", if open { "shut" } else { "open" }).into()
}

/// Called with a key when a fold is clicked, and the row index to measure again.
pub type Toggle = Rc<dyn Fn(SharedString, usize, &mut Window, &mut App)>;

/// Start a new chat from a turn's `turn` entry.
pub type Fork = Rc<dyn Fn(SharedString, &mut Window, &mut App)>;

/// How a turn is drawn: the interface language and the chat preferences that shape it.
pub struct TurnStyle {
    pub locale: Locale,
    pub show_usage: bool,
    /// Whether live thinking and running tool output open by themselves.
    pub live_details: bool,
    /// Fade new text only while following the live output in the active window.
    pub animate_stream: bool,
    /// `compact` folds a finished turn's steps; `detailed` opens tool cards.
    pub step_detail: SharedString,
    /// The chat shown, for actions on one tool call.
    pub session: Option<SharedString>,
    /// Whether the active chat is currently running/compacting (avoids per-card linear scans of `Store.summaries`).
    pub chat_busy: bool,
    /// Who a live turn waits for: the external agent or the model.
    pub waiting_for: SharedString,
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings GPUI's own `test` macro; use Rust's.
    use ::core::prelude::v1::test;

    fn set(keys: &[&str]) -> Expanded {
        Rc::new(keys.iter().map(|key| SharedString::from(*key)).collect())
    }

    #[test]
    fn a_click_on_a_live_fold_holds_when_the_default_changes() {
        // Folded by a click before the command printed anything: still folded once output opens it by default.
        let folded = set(&["tool-live:c1#shut"]);
        assert!(!live_open(&folded, "tool-live:c1", false));
        assert!(!live_open(&folded, "tool-live:c1", true));
        // Opened by a click with auto-open off: stays open whatever the default.
        let opened = set(&["live:t1#open"]);
        assert!(live_open(&opened, "live:t1", false));
        assert!(live_open(&opened, "live:t1", true));
        // No click: the default.
        assert!(live_open(&set(&[]), "live:t1", true));
        assert!(!live_open(&set(&[]), "live:t1", false));
    }

    #[test]
    fn a_live_click_asks_for_the_other_state() {
        assert_eq!(live_click("live:t1", true).as_ref(), "live:t1#shut");
        assert_eq!(live_click("live:t1", false).as_ref(), "live:t1#open");
    }
}
