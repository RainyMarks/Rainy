//! Request budgets and token estimates (3.x `shared/budget.ts`): how a model's window is split between input, output
//! and a margin, and a conservative count of what a request costs.

use std::collections::{HashMap, VecDeque};
use std::hash::{Hash as _, Hasher as _};
use std::sync::{LazyLock, Mutex};

use rainy_protocol::chat::{AssistantBlock, ResultContent};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::llm::{Level, Message, Model, Part, ToolSpec, UserContent, Wire};
use crate::error::{HostError, HostResult};
use crate::locale::l;

/// Maximum output tokens reserved against the input budget when a model exposes a very large output ceiling
/// (e.g. DeepSeek Flash's 393,216 `max_tokens`). The API request still receives the full `output_tokens` cap
/// (clamped dynamically to remaining context by `llm::max_tokens`), while keeping the usable input window intact.
pub const MAX_OUTPUT_RESERVATION: u64 = 32_768;

/// How a model's context window is spent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    pub context_window: u64,
    /// Per-request API output cap (`max_tokens` / `max_output_tokens`).
    pub output_tokens: u64,
    /// Output headroom reserved against `input_limit`, capped at [`MAX_OUTPUT_RESERVATION`].
    pub reserved_output_tokens: u64,
    pub margin_tokens: u64,
    pub input_limit: u64,
    pub compact_at: u64,
    pub keep_recent_tokens: u64,
    pub summary_tokens: u64,
    pub tool_tokens: u64,
}

/// Split a window; an explicit output limit is never lowered silently on API requests, while budget reservation is
/// capped at [`MAX_OUTPUT_RESERVATION`] so huge output ceilings do not halve the usable input context.
pub fn resolve_budget(context_window: u64, max_output: Option<u64>) -> HostResult<Budget> {
    if !(4096..=(1 << 53)).contains(&context_window) {
        return Err(HostError::invalid(l("上下文长度必须是至少 4096 的整数。", "The context length must be a whole number of at least 4096.")));
    }
    let output_tokens = max_output.unwrap_or_else(|| 16_000.min(context_window * 16 / 100));
    if output_tokens < 1 {
        return Err(HostError::invalid(l("输出上限必须是正整数。", "The output limit must be a positive whole number.")));
    }
    let margin_tokens = 512.max(context_window * 8 / 100);
    // Use checked unsigned arithmetic so `max_output > i64::MAX` can never wrap negative and bypass the check,
    // and reject explicit output limits that cannot fit alongside the safety margin and minimum input space.
    let raw_limit = context_window.checked_sub(output_tokens).and_then(|rem| rem.checked_sub(margin_tokens));
    if raw_limit.is_none_or(|limit| limit < 1024) {
        return Err(HostError::invalid(l(
            &format!("输出预留 {output_tokens} 过大，上下文 {context_window} 没有足够的输入空间。请调小“最大输出 tokens”，或留空自动分配。"),
            &format!("The {output_tokens}-token output reservation is too large for a {context_window}-token context. Lower the maximum output tokens, or leave it empty to allocate it automatically."),
        )));
    }
    let reserved_output_tokens = output_tokens.min(MAX_OUTPUT_RESERVATION);
    let input_limit = context_window.saturating_sub(reserved_output_tokens).saturating_sub(margin_tokens);
    Ok(Budget {
        context_window,
        output_tokens,
        reserved_output_tokens,
        margin_tokens,
        input_limit,
        compact_at: (context_window * 7 / 10).min(input_limit),
        keep_recent_tokens: (context_window / 5).min(input_limit * 2 / 5),
        summary_tokens: 4000.min(context_window * 4 / 100),
        tool_tokens: 4000.min(context_window * 4 / 100),
    })
}

/// ASCII characters, and half-tokens of all other characters.
#[derive(Clone, Copy, Default)]
pub(crate) struct TextCost {
    ascii: u64,
    halves: u64,
}

impl TextCost {
    pub(crate) fn of(text: &str) -> Self {
        let mut cost = TextCost::default();
        cost.add_str(text);
        cost
    }

    pub(crate) fn add_str(&mut self, text: &str) {
        // Every byte of a non-ASCII UTF-8 scalar contributes one half-token.
        let ascii = if text.is_ascii() { text.len() } else { text.bytes().filter(u8::is_ascii).count() };
        self.ascii += ascii as u64;
        self.halves += (text.len() - ascii) as u64;
    }

    /// Cost of `text` serialized as a JSON string literal (including quotes and escape overhead), with zero allocation.
    fn add_json_str(&mut self, text: &str) {
        self.ascii += 2; // opening and closing quotes
        for byte in text.bytes() {
            match byte {
                b'"' | b'\\' | b'\n' | b'\r' | b'\t' | b'\x08' | b'\x0c' => self.ascii += 2,
                0..=0x1f => self.ascii += 6, // \u00XX
                0x20..=0x7f => self.ascii += 1,
                _ => self.halves += 1,
            }
        }
    }

    /// Cost of a `serde_json::Value` serialized as compact JSON, walking in place with zero allocations.
    fn add_json_value(&mut self, value: &Value) {
        match value {
            Value::Null => self.ascii += 4,
            Value::Bool(true) => self.ascii += 4,
            Value::Bool(false) => self.ascii += 5,
            Value::Number(num) => {
                use std::fmt::Write as _;
                let _ = write!(self, "{num}");
            }
            Value::String(text) => self.add_json_str(text),
            Value::Array(items) => {
                self.ascii += 2; // []
                for (idx, item) in items.iter().enumerate() {
                    if idx > 0 {
                        self.ascii += 1;
                    }
                    self.add_json_value(item);
                }
            }
            Value::Object(map) => self.add_json_map(map),
        }
    }

    fn add_json_map(&mut self, map: &serde_json::Map<String, Value>) {
        self.ascii += 2; // {}
        for (idx, (key, val)) in map.iter().enumerate() {
            if idx > 0 {
                self.ascii += 1;
            }
            self.add_json_str(key);
            self.ascii += 1; // :
            self.add_json_value(val);
        }
    }

    pub(crate) fn add(&mut self, other: TextCost) {
        self.ascii += other.ascii;
        self.halves += other.halves;
    }

    pub(crate) fn tokens(self) -> u64 {
        self.ascii.div_ceil(3) + self.halves.div_ceil(2)
    }
}

impl std::fmt::Write for TextCost {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.add_str(s);
        Ok(())
    }
}

/// A conservative multilingual count: an ASCII token per three characters, a token and a half per CJK character
/// (current tokenizers of Claude, GPT, DeepSeek and Qwen take about one, or less).
pub fn estimate_text(text: &str) -> u64 {
    TextCost::of(text).tokens()
}

/// What an image of unknown size costs: about what Anthropic charges for the largest image it keeps.
pub const UNKNOWN_IMAGE_TOKENS: u64 = 1600;

/// Width and height from the header of a PNG, JPEG, GIF, WebP or BMP file.
fn image_size(bytes: &[u8]) -> Option<(u64, u64)> {
    let be16 = |at: usize| Some(u16::from_be_bytes(bytes.get(at..at + 2)?.try_into().ok()?) as u64);
    let le16 = |at: usize| Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?) as u64);
    let le24 = |at: usize| Some(bytes.get(at..at + 3)?.iter().rev().fold(0u64, |value, byte| value << 8 | *byte as u64));
    let byte = |at: usize| bytes.get(at).map(|byte| *byte as u64);
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let width = u32::from_be_bytes(bytes.get(16..20)?.try_into().ok()?);
        let height = u32::from_be_bytes(bytes.get(20..24)?.try_into().ok()?);
        return Some((width as u64, height as u64));
    }
    if bytes.starts_with(b"GIF8") {
        return Some((le16(6)?, le16(8)?));
    }
    if bytes.starts_with(b"BM") {
        let width = i32::from_le_bytes(bytes.get(18..22)?.try_into().ok()?);
        let height = i32::from_le_bytes(bytes.get(22..26)?.try_into().ok()?);
        return Some((width.unsigned_abs() as u64, height.unsigned_abs() as u64));
    }
    if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        return match bytes.get(12..16)? {
            b"VP8 " => Some((le16(26)? & 0x3fff, le16(28)? & 0x3fff)),
            b"VP8L" => {
                let (b1, b2, b3, b4) = (byte(21)?, byte(22)?, byte(23)?, byte(24)?);
                Some((1 + (((b2 & 0x3f) << 8) | b1), 1 + (((b4 & 0x0f) << 10) | (b3 << 2) | ((b2 & 0xc0) >> 6))))
            }
            b"VP8X" => Some((1 + le24(24)?, 1 + le24(27)?)),
            _ => None,
        };
    }
    if bytes.starts_with(&[0xff, 0xd8]) {
        let mut at = 2;
        while at + 9 < bytes.len() {
            if bytes[at] != 0xff {
                return None;
            }
            let marker = bytes[at + 1];
            if marker == 0xff {
                at += 1;
                continue;
            }
            // Start-of-frame markers carry the size; C4 (Huffman tables), C8 and CC (arithmetic coding) do not.
            if (0xc0..=0xcf).contains(&marker) && ![0xc4, 0xc8, 0xcc].contains(&marker) {
                return Some((be16(at + 7)?, be16(at + 5)?));
            }
            at += 2 + be16(at + 2)? as usize;
        }
    }
    None
}

/// Bounded cache for decoded image token counts so repeated budget passes never re-decode 96 KiB base64 headers.
const IMAGE_CACHE_CAP: usize = 256;

#[derive(Default)]
struct ImageTokenCache {
    map: HashMap<(usize, u64), u64>,
    order: VecDeque<(usize, u64)>,
}

static IMAGE_TOKEN_CACHE: LazyLock<Mutex<ImageTokenCache>> = LazyLock::new(Mutex::default);

fn image_cache_key(data: &str) -> (usize, u64) {
    let bytes = data.as_bytes();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.len().hash(&mut hasher);
    // Hash head (covers data URI + PNG/GIF/BMP/WebP/most JPEG headers) plus tail.
    bytes[..bytes.len().min(8192)].hash(&mut hasher);
    if bytes.len() > 8192 {
        let mid_end = bytes.len().min(96 * 1024);
        bytes[mid_end.saturating_sub(512)..mid_end].hash(&mut hasher);
        bytes[bytes.len().saturating_sub(512)..].hash(&mut hasher);
    }
    (bytes.len(), hasher.finish())
}

/// What an image costs as input: about one token per 750 pixels once its long edge fits 2048, the most a supported
/// vendor keeps (Anthropic scales to about 1.15 megapixels, OpenAI's high detail to 2048 × 768 tiles). Counting its
/// base64 text instead would price a screenshot at a hundred times its cost.
pub fn image_tokens(data: &str) -> u64 {
    let key = image_cache_key(data);
    if let Ok(cache) = IMAGE_TOKEN_CACHE.lock()
        && let Some(&tokens) = cache.map.get(&key)
    {
        return tokens;
    }
    let tokens = compute_image_tokens(data);
    if let Ok(mut cache) = IMAGE_TOKEN_CACHE.lock()
        && !cache.map.contains_key(&key)
    {
        if cache.order.len() >= IMAGE_CACHE_CAP
            && let Some(old) = cache.order.pop_front()
        {
            cache.map.remove(&old);
        }
        cache.order.push_back(key);
        cache.map.insert(key, tokens);
    }
    tokens
}

fn compute_image_tokens(data: &str) -> u64 {
    use base64::Engine as _;
    let data = data.split_once(',').filter(|(head, _)| head.starts_with("data:")).map_or(data, |(_, body)| body);
    // The header is near the start; a JPEG's may follow tens of kilobytes of metadata.
    let mut prefix: String = data.chars().filter(|c| !c.is_ascii_whitespace()).take(96 * 1024).collect();
    prefix.truncate(prefix.len() / 4 * 4);
    let size = base64::engine::general_purpose::STANDARD.decode(&prefix).ok().and_then(|bytes| image_size(&bytes));
    let Some((width, height)) = size.filter(|(width, height)| *width > 0 && *height > 0) else {
        return UNKNOWN_IMAGE_TOKENS;
    };
    let scale = (2048.0 / width.max(height) as f64).min(1.0);
    let pixels = (width as f64 * scale) * (height as f64 * scale);
    ((pixels / 750.0).ceil() as u64).clamp(85, 6000)
}

/// Add the JSON-equivalent cost of a single message directly without building `serde_json::Value` DOMs or `String`s.
/// Signatures and replay data are opaque to tokenizers and left out; what they stand for shows in provider usage.
fn add_message_cost(message: &Message, total: &mut TextCost, images: &mut u64, include_thinking: bool) {
    let role = match message {
        Message::User { .. } => "user",
        Message::Assistant(_) => "assistant",
        Message::ToolResult(_) => "toolResult",
    };
    // `{"role":"<role>","content":[` ... `]}`
    total.ascii += 22 + role.len() as u64 + 2;
    match message {
        Message::User { content: UserContent::Text(text), .. } => {
            total.ascii += 23; // {"type":"text","text":}
            total.add_json_str(text);
        }
        Message::User { content: UserContent::Parts(parts), .. } => {
            for (idx, part) in parts.iter().enumerate() {
                if idx > 0 {
                    total.ascii += 1;
                }
                match part {
                    Part::Text(text) => {
                        total.ascii += 23;
                        total.add_json_str(text);
                    }
                    Part::Image { data, mime_type } => {
                        *images += image_tokens(data);
                        total.ascii += 28; // {"type":"image","mimeType":}
                        total.add_json_str(mime_type);
                    }
                }
            }
        }
        Message::Assistant(reply) => {
            let mut written = 0usize;
            for block in &reply.content {
                if !include_thinking && matches!(block, AssistantBlock::Thinking { .. }) {
                    continue;
                }
                if written > 0 {
                    total.ascii += 1;
                }
                written += 1;
                match block {
                    AssistantBlock::Text { text, .. } => {
                        total.ascii += 23;
                        total.add_json_str(text);
                    }
                    AssistantBlock::Thinking { thinking, .. } => {
                        total.ascii += 31; // {"type":"thinking","thinking":}
                        total.add_json_str(thinking);
                    }
                    AssistantBlock::ToolCall { id, name, arguments, .. } => {
                        total.ascii += 46; // {"type":"toolCall","id":,"name":,"arguments":}
                        total.add_json_str(id);
                        total.add_json_str(name);
                        total.add_json_map(arguments);
                    }
                }
            }
        }
        Message::ToolResult(result) => {
            for (idx, part) in result.content.iter().enumerate() {
                if idx > 0 {
                    total.ascii += 1;
                }
                match part {
                    ResultContent::Text { text } => {
                        total.ascii += 23;
                        total.add_json_str(text);
                    }
                    ResultContent::Image { data, mime_type } => {
                        *images += image_tokens(data);
                        total.ascii += 28;
                        total.add_json_str(mime_type);
                    }
                }
            }
        }
    }
}

fn add_tool_cost(tool: &ToolSpec, total: &mut TextCost) {
    // {"name":,"description":,"parameters":}
    total.ascii += 38;
    total.add_json_str(&tool.name);
    total.add_json_str(&tool.description);
    total.add_json_value(&tool.parameters);
}

/// The estimated tokens of messages, without the request around them.
fn messages_cost(messages: &[Message]) -> (TextCost, u64) {
    let mut total = TextCost::default();
    let mut images = 0;
    for message in messages {
        add_message_cost(message, &mut total, &mut images, true);
    }
    total.ascii += messages.len() as u64;
    (total, images + 16 * messages.len() as u64)
}

/// Estimated token cost of a single message, with zero intermediate allocations.
pub fn estimate_message(message: &Message) -> u64 {
    let mut total = TextCost::default();
    let mut images = 0;
    add_message_cost(message, &mut total, &mut images, true);
    total.ascii += 1;
    total.tokens() + images + 16
}

/// Estimated token cost of a single message excluding `Thinking` blocks (for post-compaction tail sizing).
pub fn estimate_message_without_thinking(message: &Message) -> u64 {
    let mut total = TextCost::default();
    let mut images = 0;
    add_message_cost(message, &mut total, &mut images, false);
    total.ascii += 1;
    total.tokens() + images + 16
}

/// Estimated input tokens of a request: its serialized system prompt, tools and messages, plus chat framing.
pub fn estimate_messages(system: &str, tools: &[ToolSpec], messages: &[Message]) -> u64 {
    let mut total = TextCost::default();
    // {"system":,"messages":[]}
    total.ascii += 25;
    total.add_json_str(system);
    // ,"tools":[ ... ]
    total.ascii += 11;
    for (idx, tool) in tools.iter().enumerate() {
        if idx > 0 {
            total.ascii += 1;
        }
        add_tool_cost(tool, &mut total);
    }
    let (cost, fixed) = messages_cost(messages);
    total.add(cost);
    total.tokens() + fixed + 16
}

/// Estimated tokens that messages add to a request.
pub fn estimate_added(messages: &[Message]) -> u64 {
    let (cost, fixed) = messages_cost(messages);
    cost.tokens() + fixed
}

/// Cached local estimate of a request prefix so subsequent steps only estimate newly appended messages (O(delta)).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EstimatePrefix {
    pub tokens: u64,
    pub covered: usize,
    pub last_timestamp: f64,
    pub system_len: usize,
    pub tools: usize,
}

impl EstimatePrefix {
    pub fn covers(&self, system: &str, tools: &[ToolSpec], messages: &[Message]) -> bool {
        self.covered > 0
            && self.covered <= messages.len()
            && messages[self.covered - 1].timestamp() == self.last_timestamp
            && self.system_len == system.len()
            && self.tools == tools.len()
    }
}

/// Estimate the request's local token count incrementally when `prev` covers a valid prefix of `messages`.
pub fn estimate_messages_incremental(system: &str, tools: &[ToolSpec], messages: &[Message], prev: Option<&EstimatePrefix>) -> (u64, Option<EstimatePrefix>) {
    let tokens = match prev.filter(|p| p.covers(system, tools, messages)) {
        Some(p) if p.covered == messages.len() => p.tokens,
        Some(p) => p.tokens + estimate_added(&messages[p.covered..]),
        None => estimate_messages(system, tools, messages),
    };
    let next = messages.last().map(|last| EstimatePrefix {
        tokens,
        covered: messages.len(),
        last_timestamp: last.timestamp(),
        system_len: system.len(),
        tools: tools.len(),
    });
    (tokens, next)
}

/// What the provider reported for a run's latest request: its input and output tokens, and the messages they cover
/// (those the request sent and its reply), told apart from a rebuilt conversation by the last one's timestamp and
/// the request's system prompt and tools.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reported {
    pub tokens: u64,
    pub covered: usize,
    pub last_timestamp: f64,
    pub system_len: usize,
    pub tools: usize,
}

impl Reported {
    /// Whether these counts still describe the start of `messages` sent with this system prompt and tools.
    pub fn covers(&self, system: &str, tools: &[ToolSpec], messages: &[Message]) -> bool {
        self.covered > 0
            && self.covered <= messages.len()
            && messages[self.covered - 1].timestamp() == self.last_timestamp
            && self.system_len == system.len()
            && self.tools == tools.len()
    }
}

/// The input tokens of the next request: the provider's count for what it already saw, when that still holds, plus
/// the estimate of what came after it; otherwise the whole estimate. `ratio` scales local estimates.
#[cfg(test)]
pub fn expected_tokens(system: &str, tools: &[ToolSpec], messages: &[Message], reported: Option<&Reported>, ratio: f64) -> u64 {
    match reported.filter(|reported| reported.covers(system, tools, messages)) {
        Some(reported) => reported.tokens + (estimate_added(&messages[reported.covered..]) as f64 * ratio).ceil() as u64,
        None => (estimate_messages(system, tools, messages) as f64 * ratio).ceil() as u64,
    }
}

/// Estimated token share of each major prompt segment (for `session.contextBreakdown` / `usage_ring`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextSegments {
    pub system: u64,
    pub instructions: u64,
    pub mcp_tools: u64,
    pub core_tools: u64,
    pub history: u64,
    pub recall: u64,
}

impl ContextSegments {
    pub fn total(&self) -> u64 {
        self.system + self.instructions + self.mcp_tools + self.core_tools + self.history + self.recall
    }
}

/// Estimate tokens per segment from the assembled system prompt, tool specs, rebuilt context items and transcript entries.
#[cfg(test)]
pub fn estimate_breakdown(system: &str, tools: &[ToolSpec], items: &[super::context::Item], entries: &[rainy_protocol::chat::TranscriptEntry]) -> ContextSegments {
    use rainy_protocol::chat::TranscriptEntry;
    let mut labels: HashMap<&str, &str> = HashMap::new();
    for entry in entries {
        match entry {
            TranscriptEntry::Context { id, label, .. } => {
                labels.insert(id.as_str(), label.as_str());
            }
            TranscriptEntry::Compaction { id, .. } => {
                labels.insert(id.as_str(), "compaction");
            }
            _ => {}
        }
    }
    estimate_breakdown_with_labels(system, tools, items, &labels)
}

/// Estimate tokens per segment without cloning messages or rescanning the full transcript.
pub fn estimate_breakdown_with_labels(system: &str, tools: &[ToolSpec], items: &[super::context::Item], labels: &HashMap<&str, &str>) -> ContextSegments {
    let mut sys_cost = TextCost::default();
    sys_cost.ascii += 25;
    sys_cost.add_json_str(system);
    let system_tokens = sys_cost.tokens() + 16;

    let mut mcp_cost = TextCost::default();
    let mut core_cost = TextCost::default();
    for tool in tools {
        if tool.name.starts_with("mcp__") {
            add_tool_cost(tool, &mut mcp_cost);
        } else {
            add_tool_cost(tool, &mut core_cost);
        }
    }
    let mcp_tools = mcp_cost.tokens();
    let core_tools = core_cost.tokens();

    let (mut instr_cost, mut instr_fixed) = (TextCost::default(), 0u64);
    let (mut recall_cost, mut recall_fixed) = (TextCost::default(), 0u64);
    let (mut history_cost, mut history_fixed) = (TextCost::default(), 0u64);
    for item in items {
        let label = labels.get(item.entry_id.as_str()).copied();
        let is_recall_tool = matches!(&item.message, Message::ToolResult(result) if result.tool_name == "recall");
        let (cost, fixed) = match label {
            Some("instructions") => (&mut instr_cost, &mut instr_fixed),
            Some("compaction" | "memory" | "reference") => (&mut recall_cost, &mut recall_fixed),
            _ if is_recall_tool => (&mut recall_cost, &mut recall_fixed),
            _ => (&mut history_cost, &mut history_fixed),
        };
        add_message_cost(&item.message, cost, fixed, true);
        cost.ascii += 1;
        *fixed += 16;
    }

    ContextSegments {
        system: system_tokens,
        instructions: instr_cost.tokens() + instr_fixed,
        mcp_tools,
        core_tools,
        history: history_cost.tokens() + history_fixed,
        recall: recall_cost.tokens() + recall_fixed,
    }
}

/// Calibration bucket key isolated by `(provider, model, thinking_enabled)` so toggling thinking on/off
/// (which changes whether historical reasoning is billed) never poisons the other mode's ratio.
pub fn calibration_key(model: &Model, reasoning: Option<Level>) -> String {
    let thinking = model.level(reasoning).is_some_and(|(_, wire)| wire != Wire::Off);
    format!("{}/{}/{}", model.provider, model.id, if thinking { "think" } else { "plain" })
}

/// Requests whose reported input tokens calibrate the local estimate.
const CALIBRATION_WINDOW: usize = 5;
/// Maximum distinct model keys tracked per chat calibration map.
const MAX_CALIBRATION_MODELS: usize = 16;
/// Clamp single-request ratio outliers (e.g. opaque reasoning signatures) so one spike does not poison subsequent turns.
const MAX_CALIBRATION_RATIO: f64 = 3.0;

/// Scales local estimates by what the provider reported for the latest requests, isolated per `(provider/model/thinking)`
/// key so switching models, running orchestrated pairs, or toggling thinking never cross-contaminates ratios.
#[derive(Default)]
pub struct Calibration {
    by_model: HashMap<String, Vec<f64>>,
}

impl Calibration {
    #[cfg(test)]
    pub fn observe(&mut self, estimated: u64, reported: u64) {
        self.observe_for("", estimated, reported);
    }

    pub fn observe_for(&mut self, model_key: &str, estimated: u64, reported: u64) {
        if estimated > 0 && reported > 0 {
            let ratio = (reported as f64 / estimated as f64).clamp(0.1, MAX_CALIBRATION_RATIO);
            if !self.by_model.contains_key(model_key) && self.by_model.len() >= MAX_CALIBRATION_MODELS && let Some(evict) = self.by_model.keys().next().cloned() {
                self.by_model.remove(&evict);
            }
            let ratios = self.by_model.entry(model_key.to_owned()).or_default();
            ratios.push(ratio);
            if ratios.len() > CALIBRATION_WINDOW {
                ratios.remove(0);
            }
        }
    }

    /// The factor applied to local estimates for the default bucket.
    #[cfg(test)]
    pub fn factor(&self) -> f64 {
        self.factor_for("")
    }

    /// The factor applied to local estimates for one key: median of the recent window (immune to single-request
    /// spikes, unlike `max * 1.1`), clamped to `[0.5, MAX_CALIBRATION_RATIO]`; `1.0` before any report.
    pub fn factor_for(&self, model_key: &str) -> f64 {
        let Some(ratios) = self.by_model.get(model_key).filter(|r| !r.is_empty()) else {
            return 1.0;
        };
        let mut sorted = ratios.clone();
        sorted.sort_by(f64::total_cmp);
        let mid = sorted.len() / 2;
        let median = if sorted.len() % 2 == 1 { sorted[mid] } else { (sorted[mid - 1] + sorted[mid]) * 0.5 };
        median.clamp(0.5, MAX_CALIBRATION_RATIO)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn splits_windows_with_capped_output_reservation() {
        // Output reservation caps at MAX_OUTPUT_RESERVATION (32,768) while preserving API output_tokens.
        let budget = resolve_budget(200_000, Some(64_000)).unwrap();
        assert_eq!(budget.output_tokens, 64_000);
        assert_eq!(budget.reserved_output_tokens, MAX_OUTPUT_RESERVATION);
        assert_eq!((budget.margin_tokens, budget.input_limit, budget.compact_at, budget.summary_tokens), (16_000, 151_232, 140_000, 4000));
        // DeepSeek Flash 1M window with 393,216 max_tokens gets full 700K compact_at and 187K margin below input_limit.
        let deepseek = resolve_budget(1_000_000, Some(393_216)).unwrap();
        assert_eq!(deepseek.output_tokens, 393_216);
        assert_eq!(deepseek.reserved_output_tokens, MAX_OUTPUT_RESERVATION);
        assert_eq!(deepseek.input_limit, 1_000_000 - MAX_OUTPUT_RESERVATION - 80_000);
        assert_eq!(deepseek.compact_at, 700_000);
        assert!(deepseek.input_limit - deepseek.compact_at > 180_000);

        let small = resolve_budget(32_768, None).unwrap();
        assert_eq!(small.output_tokens, 5242);
        assert_eq!(small.reserved_output_tokens, 5242);
        assert!(resolve_budget(8192, Some(8000)).is_err());
        // Huge max_tokens (> i64::MAX) must never wrap negative and bypass budget checks.
        assert!(resolve_budget(200_000, Some(u64::MAX)).is_err());
        assert!(resolve_budget(200_000, Some((i64::MAX as u64) + 1)).is_err());
    }

    #[test]
    fn isolates_calibration_per_model_and_thinking_and_uses_median() {
        let mut cal = Calibration::default();
        cal.observe_for("p1/claude/think", 1000, 1500);
        cal.observe_for("p1/claude/plain", 1000, 600);
        assert!((cal.factor_for("p1/claude/think") - 1.5).abs() < 1e-9);
        assert!((cal.factor_for("p1/claude/plain") - 0.6).abs() < 1e-9);
        assert_eq!(cal.factor_for("p3/unseen"), 1.0);
        // Single outlier spike does not poison the median.
        cal.observe_for("p1/claude/plain", 1000, 600);
        cal.observe_for("p1/claude/plain", 1000, 3000);
        assert!((cal.factor_for("p1/claude/plain") - 0.6).abs() < 1e-9);

        use rainy_protocol::chat::TranscriptEntry;
        let entries: Vec<TranscriptEntry> = vec![
            serde_json::from_value(json!({ "kind": "context", "id": "c1", "ts": 1, "label": "instructions", "text": "follow rules" })).unwrap(),
            serde_json::from_value(json!({ "kind": "context", "id": "m1", "ts": 2, "label": "memory", "text": "remembered facts" })).unwrap(),
            serde_json::from_value(json!({ "kind": "user", "id": "u1", "ts": 3, "text": "hello world" })).unwrap(),
        ];
        let items = super::super::context::build_context(&entries);
        let tools = vec![
            ToolSpec { name: "read".into(), description: "read file".into(), parameters: json!({}), freeform: None },
            ToolSpec { name: "mcp__db__query".into(), description: "run sql".into(), parameters: json!({}), freeform: None },
        ];
        let seg = estimate_breakdown("You are Rainy.", &tools, &items, &entries);
        assert!(seg.system > 0);
        assert!(seg.instructions > 0);
        assert!(seg.mcp_tools > 0);
        assert!(seg.core_tools > 0);
        assert!(seg.history > 0);
        assert!(seg.recall > 0);
    }

    #[test]
    fn incremental_estimate_matches_full_and_caches_images() {
        let m1 = Message::User { content: UserContent::Text("hello world ".repeat(100)), timestamp: 1.0 };
        let m2 = Message::User { content: UserContent::Text("follow up ".repeat(50)), timestamp: 2.0 };
        let tools = vec![ToolSpec { name: "read".into(), description: "Read".into(), parameters: json!({ "type": "object" }), freeform: None }];
        let (t1, p1) = estimate_messages_incremental("sys", &tools, std::slice::from_ref(&m1), None);
        assert_eq!(t1, estimate_messages("sys", &tools, std::slice::from_ref(&m1)));
        let both = vec![m1, m2];
        let (t2, _) = estimate_messages_incremental("sys", &tools, &both, p1.as_ref());
        let full = estimate_messages("sys", &tools, &both);
        // Incremental matches full within rounding of 1-2 tokens from div_ceil splits.
        assert!(t2.abs_diff(full) <= 2, "incremental={t2} full={full}");
        // Image token cache returns identical values across repeated calls.
        let img = png(1000, 750, 1024);
        assert_eq!(image_tokens(&img), 1000);
        assert_eq!(image_tokens(&img), 1000);
    }

    #[test]
    fn byte_costs_match_scalar_counts_and_json_escaping() {
        let ascii: String = (0u8..=127).map(char::from).collect();
        let counts = |text: &str| {
            let ascii = text.chars().filter(char::is_ascii).count() as u64;
            let halves: u64 = text.chars().filter(|c| !c.is_ascii()).map(|c| c.len_utf8() as u64).sum();
            (ascii, halves)
        };
        for text in ["", &ascii, "é雨🌙", "引号 \"\\\n\t\r and 🦀"] {
            let raw = TextCost::of(text);
            assert_eq!((raw.ascii, raw.halves), counts(text));
            let mut json = TextCost::default();
            json.add_json_str(text);
            assert_eq!((json.ascii, json.halves), counts(&serde_json::to_string(text).unwrap()));
        }
    }

    #[test]
    fn estimates_text() {
        assert_eq!(estimate_text("abcdef"), 2);
        assert_eq!(estimate_text("雨天"), 3);
        assert_eq!(estimate_text("café"), 2);
        assert_eq!(estimate_messages("", &[], &[]), estimate_messages("", &[], &[]));
        assert!(estimate_messages("system", &[], &[Message::user("hello")]) > estimate_messages("system", &[], &[]));
    }

    fn png(width: u32, height: u32, padding: usize) -> String {
        use base64::Engine as _;
        let mut bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        bytes.extend(width.to_be_bytes());
        bytes.extend(height.to_be_bytes());
        bytes.extend(std::iter::repeat_n(7u8, padding));
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    #[test]
    fn prices_images_by_their_pixels() {
        use base64::Engine as _;
        assert_eq!(image_tokens(&png(1000, 750, 0)), 1000);
        // A 4K screenshot fits 2048 on its long edge first.
        assert_eq!(image_tokens(&png(3840, 2160, 0)), 3146);
        assert_eq!(image_tokens(&png(10, 10, 0)), 85);
        assert_eq!(image_tokens("not base64"), UNKNOWN_IMAGE_TOKENS);
        let jpeg = [0xff, 0xd8, 0xff, 0xe0, 0x00, 0x04, 0x00, 0x00, 0xff, 0xc0, 0x00, 0x11, 0x08, 0x02, 0xee, 0x03, 0xe8, 0x03];
        assert_eq!(image_tokens(&base64::engine::general_purpose::STANDARD.encode(jpeg)), 1000);
        let gif = b"GIF89a\xe8\x03\xee\x02";
        assert_eq!(image_tokens(&format!("data:image/gif;base64,{}", base64::engine::general_purpose::STANDARD.encode(gif))), 1000);
        // Half a megabyte of screenshot is about a thousand tokens, not the 170 000 its base64 text would count.
        let shot = Message::ToolResult(super::super::llm::ToolResult {
            tool_call_id: "c".into(),
            tool_name: "browser_screenshot".into(),
            content: vec![ResultContent::Image { data: png(1000, 750, 400_000), mime_type: "image/png".into() }],
            is_error: false,
            details: None,
            timestamp: 1.0,
        });
        assert!(estimate_added(&[shot]) < 1100);
    }

    #[test]
    fn counts_from_the_reported_usage() {
        let messages = vec![Message::user("a".repeat(3000)), Message::user("b".repeat(300))];
        let reported = Reported { tokens: 5000, covered: 1, last_timestamp: messages[0].timestamp(), system_len: 6, tools: 0 };
        let added = estimate_added(&messages[1..]);
        assert_eq!(expected_tokens("system", &[], &messages, Some(&reported), 1.0), 5000 + added);
        // Another system prompt, or a conversation rebuilt shorter, falls back to the whole estimate.
        assert_eq!(expected_tokens("other prompt", &[], &messages, Some(&reported), 1.0), estimate_messages("other prompt", &[], &messages));
        assert_eq!(expected_tokens("system", &[], &messages[..0], Some(&reported), 1.0), estimate_messages("system", &[], &[]));
        let mut calibration = Calibration::default();
        assert_eq!(calibration.factor(), 1.0);
        calibration.observe(1000, 600);
        assert!((calibration.factor() - 0.6).abs() < 1e-9);
        calibration.observe(1000, 100);
        assert!((calibration.factor() - 0.5).abs() < 1e-9);
        calibration.observe(1000, 1500);
        assert!((calibration.factor() - 0.6).abs() < 1e-9);
    }
}
