//! OpenAI Responses (`POST {base}/responses`) without server-side state (`store: false`): reasoning comes back as
//! encrypted items the next request replays.

use std::collections::{HashMap, HashSet};

use rainy_protocol::chat::{AssistantBlock, AssistantMessage, ResultContent};
use serde_json::{Map, Value, json};

use super::json::parse_arguments;
use super::{Control, Event, HttpRequest, Message, Model, Part, Reader, Request, UserContent, Wire, preview_arguments, replay, usage};

/// Providers whose tool call ids carry the Responses item id (`call|item`).
const ITEM_ID_PROVIDERS: &[&str] = &["openai", "openai-codex", "opencode"];

fn clean_part(part: &str) -> String {
    let clean: String = part.chars().map(|char| if char.is_ascii_alphanumeric() || char == '_' || char == '-' { char } else { '_' }).take(64).collect();
    clean.trim_end_matches('_').to_owned()
}

fn short_hash(text: &str) -> String {
    crate::text::sha256_hex(text)[..16].to_owned()
}

/// A tool call id from another model in the form this provider accepts.
fn normalize_id(id: &str, model: &Model, source: &AssistantMessage) -> String {
    if !ITEM_ID_PROVIDERS.contains(&model.provider.as_str()) || !id.contains('|') {
        return clean_part(id);
    }
    let (call, item) = id.split_once('|').unwrap_or((id, ""));
    let foreign = source.provider != model.provider || source.api != model.api.as_str();
    let mut item = if foreign { format!("fc_{}", short_hash(item)) } else { clean_part(item) };
    if !item.starts_with("fc_") {
        item = clean_part(&format!("fc_{item}"));
    }
    format!("{}|{item}", clean_part(call))
}

/// `{"v":1,"id":…,"phase":…}` written on a text block, or a plain id from older replies.
fn text_signature(signature: Option<&str>) -> (Option<String>, Option<String>) {
    let Some(signature) = signature else { return (None, None) };
    if signature.starts_with('{')
        && let Ok(parsed) = serde_json::from_str::<Value>(signature)
        && parsed["v"] == 1
        && let Some(id) = parsed["id"].as_str()
    {
        let phase = parsed["phase"].as_str().filter(|phase| *phase == "commentary" || *phase == "final_answer").map(str::to_owned);
        return (Some(id.to_owned()), phase);
    }
    (Some(signature.to_owned()), None)
}

fn tool_output(model: &Model, content: &[ResultContent]) -> Value {
    let text = super::text_parts(content);
    let images: Vec<(&String, &String)> = content.iter().filter_map(|part| if let ResultContent::Image { data, mime_type } = part { Some((data, mime_type)) } else { None }).collect();
    if images.is_empty() || !model.images {
        return Value::String(if !text.is_empty() {
            text
        } else if !images.is_empty() {
            "(see attached image)".into()
        } else {
            "(no tool output)".to_owned()
        });
    }
    let mut output = Vec::new();
    if !text.is_empty() {
        output.push(json!({ "type": "input_text", "text": text }));
    }
    for (data, mime_type) in images {
        output.push(json!({ "type": "input_image", "detail": "auto", "image_url": format!("data:{mime_type};base64,{data}") }));
    }
    Value::Array(output)
}

/// Whether this Responses endpoint is DeepSeek, which rejects active-turn assistant tool calls lacking a reasoning
/// item when thinking mode is enabled (`400 The 'reasoning_text' in the thinking mode must be passed back`).
fn is_deepseek_responses(model: &Model) -> bool {
    model.provider.to_ascii_lowercase().contains("deepseek") || model.base_url.to_ascii_lowercase().contains("deepseek.com")
}

/// Marker written into compacted `thinkingSignature` JSON when the single `reasoning_text` content entry was omitted
/// to avoid storing a verbatim duplicate of `AssistantBlock::Thinking.thinking`.
const COMPACT_REASONING_TEXT_KEY: &str = "_rainy_reasoning_text";

/// Compact a finished Responses `reasoning` item for storage in `thinkingSignature`: when `summary` is empty and
/// `content` is a single `{"type":"reasoning_text","text":...}` element matching `thinking` verbatim, omit `content`
/// and mark `_rainy_reasoning_text: true` (keeping `id`, `status`, `summary`, `encrypted_content`, etc. untouched).
fn compact_reasoning_signature(item: &Value, thinking: &str) -> String {
    let Some(obj) = item.as_object() else { return item.to_string() };
    let empty_summary = obj.get("summary").is_none_or(|s| s.as_array().is_some_and(Vec::is_empty));
    let single_matching_text = obj
        .get("content")
        .and_then(Value::as_array)
        .filter(|parts| parts.len() == 1)
        .and_then(|parts| parts[0].as_object())
        .is_some_and(|part| {
            part.len() == 2
                && part.get("type").and_then(Value::as_str) == Some("reasoning_text")
                && part.get("text").and_then(Value::as_str) == Some(thinking)
        });
    if empty_summary && single_matching_text {
        let mut compact = obj.clone();
        compact.remove("content");
        compact.insert(COMPACT_REASONING_TEXT_KEY.into(), json!(true));
        Value::Object(compact).to_string()
    } else {
        item.to_string()
    }
}

/// Reconstruct a Responses `reasoning` item from `thinking_signature` and `thinking`, supporting both compacted
/// signatures (`_rainy_reasoning_text: true`) and legacy full-JSON signatures verbatim.
fn expand_reasoning_signature(thinking: &str, signature: &str) -> Option<Value> {
    let mut item = serde_json::from_str::<Value>(signature).ok()?;
    if let Some(obj) = item.as_object_mut()
        && obj.remove(COMPACT_REASONING_TEXT_KEY).and_then(|v| v.as_bool()) == Some(true)
    {
        obj.insert("content".into(), json!([{ "type": "reasoning_text", "text": thinking }]));
    }
    Some(item)
}

/// The conversation as Responses input items.
fn input(model: &Model, request: &Request<'_>) -> Vec<Value> {
    // Tools offered freeform, and the calls replayed as freeform ones, whose outputs must be of the same kind.
    let freeform: HashSet<&str> = request.tools.iter().filter(|tool| tool.freeform.is_some()).map(|tool| tool.name.as_str()).collect();
    let mut custom_calls: HashSet<String> = HashSet::new();
    let mut items = Vec::new();
    let step = model.reasoning.control == Control::StepResponses;
    if !request.system.is_empty() {
        let role = if model.reasoning.reasons() && !step { "developer" } else { "system" };
        items.push(json!({ "role": role, "content": request.system }));
    }
    let replayed = replay(request.messages, model, &|id, source| normalize_id(id, model, source));
    let thinking_on = model.level(request.reasoning).is_some_and(|(_, wire)| wire != Wire::Off);
    let guard_deepseek_reasoning = is_deepseek_responses(model) && thinking_on;
    let last_user_idx = replayed.iter().rposition(|message| matches!(message.as_ref(), Message::User { .. }));
    for (index, message) in replayed.iter().map(AsRef::as_ref).enumerate() {
        match message {
            Message::User { content: UserContent::Text(text), .. } => items.push(json!({ "role": "user", "content": [{ "type": "input_text", "text": text }] })),
            Message::User { content: UserContent::Parts(parts), .. } => {
                let content: Vec<Value> = parts
                    .iter()
                    .map(|part| match part {
                        Part::Text(text) => json!({ "type": "input_text", "text": text }),
                        Part::Image { data, mime_type } => json!({ "type": "input_image", "detail": "auto", "image_url": format!("data:{mime_type};base64,{data}") }),
                    })
                    .collect();
                if !content.is_empty() {
                    items.push(json!({ "role": "user", "content": content }));
                }
            }
            Message::Assistant(reply) => {
                let same_api = reply.provider == model.provider && reply.api == model.api.as_str();
                let other_model = same_api && reply.model != model.id;
                let mut text_index = 0;
                let start_len = items.len();
                let mut emitted_reasoning = false;
                for block in &reply.content {
                    match block {
                        AssistantBlock::Thinking { thinking, thinking_signature: Some(signature), .. } if !step && !signature.is_empty() => {
                            if let Some(item) = expand_reasoning_signature(thinking, signature) {
                                items.push(item);
                                emitted_reasoning = true;
                            }
                        }
                        AssistantBlock::Thinking { .. } => {}
                        AssistantBlock::Text { text, .. } if step => {
                            items.push(json!({ "role": "assistant", "content": text }));
                        }
                        AssistantBlock::Text { text, text_signature: signature, .. } => {
                            let (id, phase) = text_signature(signature.as_deref());
                            let fallback = if text_index == 0 { format!("msg_pi_{index}") } else { format!("msg_pi_{index}_{text_index}") };
                            text_index += 1;
                            let id = match id {
                                None => fallback,
                                Some(id) if id.len() > 64 => format!("msg_{}", short_hash(&id)),
                                Some(id) => id,
                            };
                            let mut item = json!({ "type": "message", "role": "assistant", "content": [{ "type": "output_text", "text": text, "annotations": [] }], "status": "completed", "id": id });
                            if let Some(phase) = phase {
                                item["phase"] = json!(phase);
                            }
                            items.push(item);
                        }
                        AssistantBlock::ToolCall { id, name, arguments, rest } => {
                            let (call, item) = id.split_once('|').map_or((id.as_str(), None), |(call, item)| (call, Some(item)));
                            // A freeform call goes back as one while the tool is still offered freeform.
                            let custom = rest.get("custom").and_then(Value::as_bool) == Some(true) && freeform.contains(name.as_str());
                            // An item id from another model, or not naming a call of this kind, would fail pairing checks.
                            let item = item.filter(|item| !other_model && item.starts_with(if custom { "ctc_" } else { "fc_" }));
                            let mut entry = if custom {
                                custom_calls.insert(call.to_owned());
                                json!({ "type": "custom_tool_call", "call_id": call, "name": name, "input": arguments.get("input").and_then(Value::as_str).unwrap_or_default() })
                            } else {
                                json!({ "type": "function_call", "call_id": call, "name": name, "arguments": serde_json::to_string(arguments).unwrap_or_default() })
                            };
                            if let Some(item) = item {
                                entry["id"] = json!(item);
                            }
                            items.push(entry);
                        }
                    }
                }
                // Mirror completions.rs DeepSeek guard: if an active-turn assistant message lacks reasoning (e.g.
                // after an off->on toggle or retry), prepend an empty reasoning_text item so DeepSeek accepts it.
                if guard_deepseek_reasoning && !emitted_reasoning && items.len() > start_len && last_user_idx.is_none_or(|u| index > u) {
                    items.insert(
                        start_len,
                        json!({
                            "type": "reasoning",
                            "id": format!("rs_pi_{index}"),
                            "status": "completed",
                            "content": [{ "type": "reasoning_text", "text": "" }],
                            "summary": []
                        }),
                    );
                }
            }
            Message::ToolResult(result) => {
                let call = result.tool_call_id.split('|').next().unwrap_or_default();
                let kind = if custom_calls.contains(call) { "custom_tool_call_output" } else { "function_call_output" };
                let mut entry = json!({ "type": kind, "call_id": call });
                entry["output"] = tool_output(model, &result.content);
                items.push(entry);
            }
        }
    }
    items
}

fn input_arguments(input: &str) -> Map<String, Value> {
    let mut arguments = Map::new();
    arguments.insert("input".into(), json!(input));
    arguments
}

/// The request and its reply reader.
pub(crate) fn request(model: &Model, request: &Request<'_>, api_key: Option<&str>, _user_agent: &str) -> (HttpRequest, Box<dyn Reader>) {
    let mut body = Map::new();
    body.insert("model".into(), json!(model.id));
    body.insert("input".into(), Value::Array(input(model, request)));
    body.insert("stream".into(), json!(true));
    let step = model.reasoning.control == Control::StepResponses;
    if let Some(session) = request.session_id.filter(|_| !request.no_cache && !step) {
        body.insert("prompt_cache_key".into(), json!(session.chars().take(64).collect::<String>()));
    }
    body.insert("store".into(), json!(false));
    body.insert("max_output_tokens".into(), json!(super::max_tokens(model, request).max(16)));
    if !request.tools.is_empty() {
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|tool| match &tool.freeform {
                Some(grammar) => json!({ "type": "custom", "name": tool.name, "description": tool.description, "format": { "type": "grammar", "syntax": "lark", "definition": grammar } }),
                None => json!({ "type": "function", "name": tool.name, "description": tool.description, "parameters": tool.parameters }),
            })
            .collect();
        body.insert("tools".into(), Value::Array(tools));
        if request.no_tool_calls {
            body.insert("tool_choice".into(), json!("none"));
        }
    }
    match model.level(request.reasoning).map(|(_, wire)| wire) {
        Some(Wire::Off) if model.reasoning.off_unsent => {}
        Some(Wire::Off) => {
            body.insert("reasoning".into(), json!({ "effort": "none" }));
        }
        Some(wire) if step || model.reasoning.control == Control::ResponsesEffort => {
            // No summary or encrypted_content include on these endpoints.
            let effort = if let Wire::Effort(value) = wire { value } else { "high" };
            body.insert("reasoning".into(), json!({ "effort": effort }));
        }
        Some(wire) => {
            // A level without a grade (a budget the API has no field for, or plain on) leaves the server's own amount.
            let mut reasoning = json!({ "summary": "auto" });
            if let Wire::Effort(name) = wire {
                reasoning["effort"] = json!(name);
            }
            body.insert("reasoning".into(), reasoning);
            body.insert("include".into(), json!(["reasoning.encrypted_content"]));
        }
        None => {}
    }
    let mut headers = Vec::new();
    if let Some(key) = api_key.filter(|key| !key.is_empty()) {
        headers.push(("authorization".to_owned(), format!("Bearer {key}")));
    }
    if let Some(session) = request.session_id {
        if model.provider == "openrouter" || model.base_url.contains("openrouter.ai") {
            headers.push(("x-session-id".to_owned(), session.to_owned()));
        } else {
            headers.push(("session_id".to_owned(), session.to_owned()));
            headers.push(("x-client-request-id".to_owned(), session.to_owned()));
        }
    }
    let url = format!("{}/responses", model.base_url.trim_end_matches('/'));
    (HttpRequest { url, headers, body: Value::Object(body) }, Box::new(ResponsesReader::default()))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    Thinking(usize),
    Text(usize),
    Call(usize),
}

#[derive(Default)]
struct ResponsesReader {
    slots: HashMap<u64, Slot>,
    /// Arguments of unfinished tool calls, by content index.
    arguments: HashMap<usize, String>,
    reasoning: HashMap<String, usize>,
    terminal: bool,
}

impl ResponsesReader {
    fn slot(&mut self, at: u64, item: &Value, output: &mut AssistantMessage, emit: &mut dyn FnMut(Event, &AssistantMessage)) -> Option<Slot> {
        if let Some(slot) = self.slots.get(&at) {
            return Some(*slot);
        }
        let slot = match item["type"].as_str()? {
            "reasoning" => {
                output.content.push(AssistantBlock::Thinking { thinking: String::new(), thinking_signature: None, redacted: None, rest: Map::new() });
                Slot::Thinking(output.content.len() - 1)
            }
            "message" => {
                if item["phase"] == "final_answer" {
                    output.stop_reason = "stop".into();
                }
                output.content.push(AssistantBlock::Text { text: String::new(), text_signature: None, rest: Map::new() });
                Slot::Text(output.content.len() - 1)
            }
            "function_call" => {
                let id = format!("{}|{}", item["call_id"].as_str().unwrap_or_default(), item["id"].as_str().unwrap_or_default());
                output.content.push(AssistantBlock::ToolCall { id, name: item["name"].as_str().unwrap_or_default().into(), arguments: Map::new(), rest: Map::new() });
                let index = output.content.len() - 1;
                self.arguments.insert(index, item["arguments"].as_str().unwrap_or_default().into());
                Slot::Call(index)
            }
            // A freeform tool's raw input is given to the tool as `{"input": text}`.
            "custom_tool_call" => {
                let id = format!("{}|{}", item["call_id"].as_str().unwrap_or_default(), item["id"].as_str().unwrap_or_default());
                let input = item["input"].as_str().unwrap_or_default();
                let mut rest = Map::new();
                rest.insert("custom".into(), json!(true));
                output.content.push(AssistantBlock::ToolCall { id, name: item["name"].as_str().unwrap_or_default().into(), arguments: input_arguments(input), rest });
                let index = output.content.len() - 1;
                self.arguments.insert(index, input.into());
                Slot::Call(index)
            }
            _ => return None,
        };
        self.slots.insert(at, slot);
        let index = match slot {
            Slot::Thinking(index) | Slot::Text(index) | Slot::Call(index) => index,
        };
        emit(Event::BlockStarted(index), output);
        Some(slot)
    }

    fn append(output: &mut AssistantMessage, slot: Option<Slot>, delta: &str, emit: &mut dyn FnMut(Event, &AssistantMessage)) {
        if delta.is_empty() {
            return;
        }
        let index = match (slot, delta) {
            (Some(Slot::Thinking(index)), delta) => {
                if let AssistantBlock::Thinking { thinking, .. } = &mut output.content[index] {
                    thinking.push_str(delta);
                }
                index
            }
            (Some(Slot::Text(index)), delta) => {
                if let AssistantBlock::Text { text, .. } = &mut output.content[index] {
                    text.push_str(delta);
                }
                index
            }
            _ => return,
        };
        emit(Event::Updated(index), output);
    }

    fn finalize(&mut self, response: &Value, output: &mut AssistantMessage) {
        self.terminal = true;
        // Some servers send the encrypted reasoning only with the finished response.
        for item in response["output"].as_array().into_iter().flatten() {
            let (Some("reasoning"), Some(encrypted), Some(id)) = (item["type"].as_str(), item["encrypted_content"].as_str(), item["id"].as_str()) else { continue };
            let Some(&index) = self.reasoning.get(id) else { continue };
            if let AssistantBlock::Thinking { thinking_signature: Some(signature), .. } = &mut output.content[index]
                && let Ok(mut stored) = serde_json::from_str::<Value>(signature)
                && stored.get("encrypted_content").is_none_or(Value::is_null)
            {
                stored["encrypted_content"] = json!(encrypted);
                *signature = stored.to_string();
            }
        }
        if let Some(id) = response["id"].as_str() {
            output.rest.insert("responseId".into(), json!(id));
        }
        if let Some(raw) = response.get("usage").filter(|usage| usage.is_object()) {
            let number = |pointer: &str| raw.pointer(pointer).and_then(Value::as_u64).unwrap_or(0);
            let (read, write) = (number("/input_tokens_details/cached_tokens"), number("/input_tokens_details/cache_write_tokens"));
            output.usage = usage(number("/input_tokens").saturating_sub(read + write), number("/output_tokens"), read, write, Some(number("/output_tokens_details/reasoning_tokens")));
        }
        let status = response["status"].as_str().unwrap_or_default();
        let reason = response.pointer("/incomplete_details/reason").and_then(Value::as_str);
        output.rest.insert("rawStopReason".into(), json!(reason.map_or_else(|| status.to_owned(), |reason| format!("{status}.{reason}"))));
        output.error_message = None;
        output.stop_reason = match (status, reason) {
            ("incomplete", Some("max_output_tokens")) => "length".into(),
            ("incomplete", reason) => {
                output.error_message = Some(reason.map_or_else(|| "Response incomplete without a provider reason".into(), |reason| format!("Response incomplete: {reason}")));
                "error".into()
            }
            ("failed" | "cancelled", _) => "error".into(),
            _ => "stop".into(),
        };
        if output.stop_reason == "stop" && output.content.iter().any(|block| matches!(block, AssistantBlock::ToolCall { .. })) {
            output.stop_reason = "toolUse".into();
        }
        // A stalled server can finalize with status="completed" after emitting only a 1-token thinking fragment and
        // zero text/tool calls; treat it as a retryable incomplete stream rather than silently ending the turn.
        if output.stop_reason == "stop" && output.usage.output <= 1.0 {
            let has_text = output.content.iter().any(|block| matches!(block, AssistantBlock::Text { text, .. } if !text.trim().is_empty()));
            let has_thinking = output.content.iter().any(|block| matches!(block, AssistantBlock::Thinking { .. }));
            if !has_text && has_thinking {
                output.error_message = Some("OpenAI Responses stream ended without text or tool output (thinking only)".into());
                output.stop_reason = "error".into();
            }
        }
    }
}

impl Reader for ResponsesReader {
    fn event(&mut self, name: &str, data: &str, output: &mut AssistantMessage, emit: &mut dyn FnMut(Event, &AssistantMessage)) -> Result<(), String> {
        let Ok(event) = serde_json::from_str::<Value>(data) else { return Ok(()) };
        let kind = event["type"].as_str().unwrap_or(name);
        let at = event["output_index"].as_u64().unwrap_or(0);
        let delta = event["delta"].as_str().unwrap_or_default();
        match kind {
            "response.created" => {
                if let Some(id) = event.pointer("/response/id").and_then(Value::as_str) {
                    output.rest.insert("responseId".into(), json!(id));
                }
            }
            "response.output_item.added" => {
                self.slot(at, &event["item"], output, emit);
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                let slot = self.slots.get(&at).copied().filter(|slot| matches!(slot, Slot::Thinking(_)));
                Self::append(output, slot, delta, emit);
            }
            "response.reasoning_summary_part.done" => {
                let slot = self.slots.get(&at).copied().filter(|slot| matches!(slot, Slot::Thinking(_)));
                Self::append(output, slot, "\n\n", emit);
            }
            "response.output_text.delta" | "response.refusal.delta" => {
                let slot = self.slots.get(&at).copied().filter(|slot| matches!(slot, Slot::Text(_)));
                Self::append(output, slot, delta, emit);
            }
            "response.custom_tool_call_input.delta" | "response.custom_tool_call_input.done" => {
                let Some(Slot::Call(index)) = self.slots.get(&at).copied() else { return Ok(()) };
                let partial = self.arguments.entry(index).or_default();
                if kind.ends_with(".done") {
                    *partial = event["input"].as_str().unwrap_or_default().to_owned();
                } else {
                    partial.push_str(delta);
                }
                if let AssistantBlock::ToolCall { arguments, .. } = &mut output.content[index] {
                    *arguments = input_arguments(partial);
                }
                emit(Event::Updated(index), output);
            }
            "response.function_call_arguments.delta" | "response.function_call_arguments.done" => {
                let Some(Slot::Call(index)) = self.slots.get(&at).copied() else { return Ok(()) };
                let partial = self.arguments.entry(index).or_default();
                if kind.ends_with(".done") {
                    *partial = event["arguments"].as_str().unwrap_or_default().to_owned();
                } else {
                    partial.push_str(delta);
                }
                if let AssistantBlock::ToolCall { arguments, .. } = &mut output.content[index] {
                    *arguments = preview_arguments(partial);
                }
                emit(Event::Updated(index), output);
            }
            "response.output_item.done" => {
                let item = &event["item"];
                if item["type"] == "message" && item["phase"] == "final_answer" {
                    output.stop_reason = "stop".into();
                }
                match self.slot(at, item, output, emit) {
                    Some(Slot::Thinking(index)) if item["type"] == "reasoning" => {
                        let join = |field: &str| item[field].as_array().map(|parts| parts.iter().filter_map(|part| part["text"].as_str()).collect::<Vec<_>>().join("\n\n")).unwrap_or_default();
                        let (summary, content) = (join("summary"), join("content"));
                        if let AssistantBlock::Thinking { thinking, thinking_signature, .. } = &mut output.content[index] {
                            if !summary.is_empty() {
                                *thinking = summary;
                            } else if !content.is_empty() {
                                *thinking = content;
                            }
                            *thinking_signature = Some(compact_reasoning_signature(item, thinking));
                        }
                        if let Some(id) = item["id"].as_str() {
                            self.reasoning.insert(id.to_owned(), index);
                        }
                        self.slots.remove(&at);
                        emit(Event::BlockEnded(index), output);
                    }
                    Some(Slot::Text(index)) if item["type"] == "message" => {
                        let text: String = item["content"].as_array().into_iter().flatten().filter_map(|part| part["text"].as_str().or_else(|| part["refusal"].as_str())).collect();
                        let mut signature = json!({ "v": 1, "id": item["id"].as_str().unwrap_or_default() });
                        if let Some(phase) = item["phase"].as_str() {
                            signature["phase"] = json!(phase);
                        }
                        if let AssistantBlock::Text { text: held, text_signature, .. } = &mut output.content[index] {
                            *held = text;
                            *text_signature = Some(signature.to_string());
                        }
                        self.slots.remove(&at);
                        emit(Event::BlockEnded(index), output);
                    }
                    Some(Slot::Call(index)) if item["type"] == "custom_tool_call" => {
                        let written = self.arguments.remove(&index).unwrap_or_default();
                        let input = item["input"].as_str().filter(|text| !text.is_empty()).map_or(written, str::to_owned);
                        if let AssistantBlock::ToolCall { id, name, arguments, .. } = &mut output.content[index] {
                            let done_id = format!("{}|{}", item["call_id"].as_str().unwrap_or_default(), item["id"].as_str().unwrap_or_default());
                            if (id.is_empty() || id == "|") && done_id != "|" {
                                *id = done_id;
                            }
                            if name.is_empty()
                                && let Some(done_name) = item["name"].as_str().filter(|n| !n.is_empty())
                            {
                                *name = done_name.to_owned();
                            }
                            *arguments = input_arguments(&input);
                        }
                        self.slots.remove(&at);
                        emit(Event::BlockEnded(index), output);
                    }
                    Some(Slot::Call(index)) if item["type"] == "function_call" => {
                        let written = self.arguments.remove(&index).unwrap_or_default();
                        let text = item["arguments"].as_str().filter(|text| !text.is_empty()).map_or(written, str::to_owned);
                        if let AssistantBlock::ToolCall { id, name, arguments, .. } = &mut output.content[index] {
                            let done_id = format!("{}|{}", item["call_id"].as_str().unwrap_or_default(), item["id"].as_str().unwrap_or_default());
                            if (id.is_empty() || id == "|") && done_id != "|" {
                                *id = done_id;
                            }
                            if name.is_empty()
                                && let Some(done_name) = item["name"].as_str().filter(|n| !n.is_empty())
                            {
                                *name = done_name.to_owned();
                            }
                            *arguments = parse_arguments(if text.is_empty() { "{}" } else { &text });
                        }
                        self.slots.remove(&at);
                        emit(Event::BlockEnded(index), output);
                    }
                    _ => {}
                }
            }
            "response.completed" | "response.incomplete" => self.finalize(&event["response"], output),
            "error" => {
                return Err(format!("Error Code {}: {}", event["code"].as_str().unwrap_or("unknown"), event["message"].as_str().unwrap_or("Unknown error")));
            }
            "response.failed" => {
                self.terminal = true;
                let response = &event["response"];
                return Err(if let Some(error) = response.get("error").filter(|error| !error.is_null()) {
                    format!("{}: {}", error["code"].as_str().unwrap_or("unknown"), error["message"].as_str().unwrap_or("no message"))
                } else if let Some(reason) = response.pointer("/incomplete_details/reason").and_then(Value::as_str) {
                    format!("incomplete: {reason}")
                } else {
                    "Unknown error (no error details in response)".into()
                });
            }
            _ => {}
        }
        Ok(())
    }

    fn finish(&mut self, output: &mut AssistantMessage, _emit: &mut dyn FnMut(Event, &AssistantMessage)) -> Result<(), String> {
        if !self.terminal {
            return Err("OpenAI Responses stream ended before a terminal response event".into());
        }
        if output.stop_reason == "pending" {
            return Err("OpenAI Responses stream ended without a stop reason".into());
        }
        if output.stop_reason == "error" {
            return Err(output.error_message.clone().unwrap_or_else(|| "An unknown error occurred".into()));
        }
        // Every call in a reply is run; one whose item never finished may carry cut or mixed-up arguments.
        if output.stop_reason == "toolUse"
            && let Some(AssistantBlock::ToolCall { name, id, .. }) = self.arguments.keys().next().and_then(|index| output.content.get(*index))
        {
            return Err(format!("OpenAI Responses stream completed with an unfinished tool call: {name} ({id})"));
        }
        unique_call_ids(&mut output.content);
        Ok(())
    }
}

/// Ensure every tool call in one response carries a unique non-empty id so results always pair back cleanly.
fn unique_call_ids(blocks: &mut [AssistantBlock]) {
    let mut seen = std::collections::HashSet::new();
    for (index, block) in blocks.iter_mut().enumerate() {
        let AssistantBlock::ToolCall { id, .. } = block else { continue };
        let base = if id.is_empty() || id == "|" { format!("call_{index}") } else { id.clone() };
        let mut candidate = base.clone();
        let mut suffix = 2usize;
        while !seen.insert(candidate.clone()) {
            candidate = format!("{base}_{suffix}");
            suffix += 1;
        }
        *id = candidate;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::llm::test_support::{body_for, reasoning_fields, setup};
    use crate::agent::llm::{Api, Level, ToolSpec};
    use crate::settings::ModelSetup;

    fn model() -> Model {
        let setup = ModelSetup { provider: "openai".into(), images: Some(true), ..setup(Api::Responses, "https://api.openai.com/v1", "gpt-5.5") };
        Model::from_setup(&setup, 32_000)
    }

    #[test]
    fn sends_the_effort_each_model_takes() {
        use Level::{High, Max, Off, XHigh};
        let fields = |base_url: &str, id: &str, level: Option<Level>| reasoning_fields(&body_for(&Model::from_setup(&setup(Api::Responses, base_url, id), 8000), level));
        let on = |effort: &str| json!({ "reasoning": { "effort": effort, "summary": "auto" }, "include": ["reasoning.encrypted_content"] });
        for (url, id, level, effort) in [
            ("https://api.minimax.io/v1", "MiniMax-M3", High, "high"),
            ("https://api.minimax.io/v1", "MiniMax-M3", Off, "none"),
            ("https://api.minimax.io/v1", "MiniMax-M4", XHigh, "xhigh"),
            ("https://api.stepfun.com/v1", "step-5", Max, "max"),
            ("https://api.moonshot.cn/v1", "kimi-k3.2-flash", XHigh, "xhigh"),
        ] {
            assert_eq!(fields(url, id, Some(level)), json!({ "reasoning": { "effort": effort } }), "{id}");
        }
        assert_eq!(fields("https://api.openai.com/v1", "gpt-5.5", Some(Off)), json!({ "reasoning": { "effort": "none" } }));
        assert_eq!(fields("https://api.openai.com/v1", "gpt-5.5", Some(Max)), on("xhigh"));
        assert_eq!(fields("https://api.openai.com/v1", "gpt-6.1-sol", Some(Max)), on("max"));
        // GPT-6 Astra cannot turn reasoning off: a request without reasoning thinks a little.
        assert_eq!(fields("https://api.openai.com/v1", "gpt-6-astra", None), on("low"));
        assert_eq!(fields("https://api.openai.com/v1", "gpt-5-pro", Some(Off)), on("high"));
        assert_eq!(fields("https://api.openai.com/v1", "gpt-4o", Some(High)), json!({}));
        assert_eq!(fields("https://api.deepseek.com", "deepseek-flash", Some(XHigh)), on("high"));
        assert_eq!(fields("https://api.deepseek.com", "deepseek-flash", Some(Off)), json!({ "reasoning": { "effort": "none" } }));
        assert_eq!(fields("https://api.x.ai/v1", "grok-4.3", Some(Off)), json!({ "reasoning": { "effort": "none" } }));
        assert_eq!(fields("https://api.moonshot.ai/v1", "kimi-k3", None), json!({ "reasoning": { "effort": "low" } }));
        // Qwen3.5 has no named grades and the Responses API no budget: on leaves DashScope's own amount.
        let dashscope = "https://dashscope.aliyuncs.com/compatible-mode/v1";
        assert_eq!(fields(dashscope, "qwen3.5-plus", Some(High)), json!({ "reasoning": { "summary": "auto" }, "include": ["reasoning.encrypted_content"] }));
        assert_eq!(fields(dashscope, "qwen3.8-max", Some(High)), on("xhigh"));
    }

    #[test]
    fn reads_a_stream_and_replays_it() {
        let model = model();
        let mut output = crate::agent::llm::empty_reply(&model);
        let mut reader = ResponsesReader::default();
        let mut emit = |_: Event, _: &AssistantMessage| {};
        for data in [
            r#"{"type":"response.output_item.added","output_index":0,"item":{"type":"reasoning","id":"rs_1"}}"#,
            r#"{"type":"response.reasoning_summary_text.delta","output_index":0,"delta":"Think"}"#,
            r#"{"type":"response.output_item.done","output_index":0,"item":{"type":"reasoning","id":"rs_1","summary":[{"type":"summary_text","text":"Think"}]}}"#,
            r#"{"type":"response.output_item.added","output_index":1,"item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"read","arguments":""}}"#,
            r#"{"type":"response.function_call_arguments.delta","output_index":1,"delta":"{\"path\":\"a\"}"}"#,
            r#"{"type":"response.output_item.done","output_index":1,"item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"read","arguments":"{\"path\":\"a\"}"}}"#,
            r#"{"type":"response.completed","response":{"id":"resp_1","status":"completed","output":[{"type":"reasoning","id":"rs_1","encrypted_content":"enc"}],"usage":{"input_tokens":50,"output_tokens":10,"input_tokens_details":{"cached_tokens":20}}}}"#,
        ] {
            reader.event("", data, &mut output, &mut emit).unwrap();
        }
        reader.finish(&mut output, &mut emit).unwrap();
        assert_eq!(output.stop_reason, "toolUse");
        assert_eq!((output.usage.input, output.usage.cache_read), (30.0, 20.0));
        let messages = vec![Message::user("hi"), Message::Assistant(output)];
        let request = Request { system: "sys", messages: &messages, tools: &[], reasoning: Some(Level::High), max_tokens: None, session_id: Some("s"), unmark_last_user: false, no_cache: false, no_tool_calls: false, thread: None };
        let (http, _) = super::request(&model, &request, Some("k"), "ua");
        let input = http.body["input"].as_array().unwrap();
        assert_eq!(input[0]["role"], "developer");
        assert_eq!(input[2]["encrypted_content"], "enc");
        assert_eq!(input[3], json!({ "type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "read", "arguments": r#"{"path":"a"}"# }));
        assert_eq!(input[4]["output"], "No result provided");
        assert_eq!(http.body["reasoning"], json!({ "effort": "high", "summary": "auto" }));
    }

    #[test]
    fn step_replays_text_and_tool_calls_without_openai_extensions() {
        let model = Model::from_setup(&setup(Api::Responses, "https://api.stepfun.com/v1", "step-5"), 8000);
        let mut reply = crate::agent::llm::empty_reply(&model);
        reply.content = serde_json::from_value(json!([
            { "type": "thinking", "thinking": "plan", "thinkingSignature": "{\"type\":\"reasoning\",\"id\":\"rs_1\"}" },
            { "type": "text", "text": "checking" },
            { "type": "toolCall", "id": "call_1", "name": "read", "arguments": {} }
        ])).unwrap();
        let messages = [Message::user("hi"), Message::Assistant(reply)];
        let request = Request { session_id: Some("s"), reasoning: Some(Level::Max), ..Request::new("sys", &messages, &[]) };
        let (http, _) = super::request(&model, &request, None, "ua");
        let input = &http.body["input"];
        assert_eq!(input[0]["role"], "system");
        assert_eq!(input[2], json!({ "role": "assistant", "content": "checking" }));
        assert_eq!(input[3]["type"], "function_call");
        assert_eq!(input[4]["call_id"], "call_1");
        assert!(http.body.get("prompt_cache_key").is_none());
        assert_eq!(reasoning_fields(&http.body), json!({ "reasoning": { "effort": "max" } }));
    }

    #[test]
    fn offers_and_replays_freeform_tools() {
        let model = model();
        let mut output = crate::agent::llm::empty_reply(&model);
        let mut reader = ResponsesReader::default();
        let mut emit = |_: Event, _: &AssistantMessage| {};
        for data in [
            r#"{"type":"response.output_item.added","output_index":0,"item":{"type":"custom_tool_call","id":"ctc_1","call_id":"call_1","name":"apply_patch","input":""}}"#,
            r#"{"type":"response.custom_tool_call_input.delta","output_index":0,"delta":"*** Begin Patch\n"}"#,
            r#"{"type":"response.output_item.done","output_index":0,"item":{"type":"custom_tool_call","id":"ctc_1","call_id":"call_1","name":"apply_patch","input":"*** Begin Patch\n*** End Patch"}}"#,
            r#"{"type":"response.completed","response":{"id":"resp_1","status":"completed","output":[]}}"#,
        ] {
            reader.event("", data, &mut output, &mut emit).unwrap();
        }
        reader.finish(&mut output, &mut emit).unwrap();
        assert_eq!(output.stop_reason, "toolUse");
        let AssistantBlock::ToolCall { arguments, .. } = &output.content[0] else { panic!("no call") };
        assert_eq!(arguments["input"], "*** Begin Patch\n*** End Patch");
        let result = super::super::ToolResult { tool_call_id: "call_1|ctc_1".into(), tool_name: "apply_patch".into(), content: vec![ResultContent::Text { text: "Success.".into() }], is_error: false, details: None, timestamp: 0.0 };
        let messages = vec![Message::user("hi"), Message::Assistant(output), Message::ToolResult(result)];
        let freeform = ToolSpec { name: "apply_patch".into(), description: "Patch".into(), parameters: json!({ "type": "object" }), freeform: Some("start: x".into()) };
        let request = Request::new("sys", &messages, std::slice::from_ref(&freeform));
        let (http, _) = super::request(&model, &request, Some("k"), "ua");
        assert_eq!(http.body["tools"][0], json!({ "type": "custom", "name": "apply_patch", "description": "Patch", "format": { "type": "grammar", "syntax": "lark", "definition": "start: x" } }));
        let input = http.body["input"].as_array().unwrap();
        assert_eq!(input[2], json!({ "type": "custom_tool_call", "id": "ctc_1", "call_id": "call_1", "name": "apply_patch", "input": "*** Begin Patch\n*** End Patch" }));
        assert_eq!(input[3]["type"], "custom_tool_call_output");
        // Once the tool is a JSON function again, the call goes back as a function call.
        let function = ToolSpec { freeform: None, ..freeform };
        let (http, _) = super::request(&model, &Request::new("sys", &messages, std::slice::from_ref(&function)), Some("k"), "ua");
        let input = http.body["input"].as_array().unwrap();
        assert_eq!((input[2]["type"].as_str(), input[3]["type"].as_str()), (Some("function_call"), Some("function_call_output")));
        assert!(input[2].get("id").is_none());
    }

    #[test]
    fn off_on_an_unknown_service_sends_no_reasoning() {
        let unknown = Model::from_setup(&setup(Api::Responses, "https://co.air-outer.com/v1", "unknown-model"), 8000);
        assert_eq!(reasoning_fields(&body_for(&unknown, Some(Level::Off))), json!({}));
        let openai = Model::from_setup(&setup(Api::Responses, "https://api.openai.com/v1", "gpt-5.5"), 8000);
        assert_eq!(reasoning_fields(&body_for(&openai, Some(Level::Off))), json!({ "reasoning": { "effort": "none" } }));
    }

    #[test]
    fn compacts_and_reconstructs_deepseek_reasoning_signature_and_keeps_legacy_compat() {
        let deepseek = Model::from_setup(
            &ModelSetup { provider: "rainy-deepseek".into(), ..setup(Api::Responses, "https://api.deepseek.com", "deepseek-flash") },
            8000,
        );
        let thought = "step by step analysis ".repeat(40);
        let mut output = crate::agent::llm::empty_reply(&deepseek);
        let mut reader = ResponsesReader::default();
        let mut emit = |_: Event, _: &AssistantMessage| {};
        let done_event = json!({
            "type": "response.output_item.done",
            "output_index": 0,
            "item": {
                "type": "reasoning",
                "id": "rs_ds_1",
                "status": "completed",
                "content": [{ "type": "reasoning_text", "text": thought }],
                "summary": []
            }
        })
        .to_string();
        let completed = json!({
            "type": "response.completed",
            "response": {
                "id": "resp_ds_1",
                "status": "completed",
                "output": [{ "type": "reasoning", "id": "rs_ds_1", "encrypted_content": "enc-uuid-123" }],
                "usage": { "input_tokens": 100, "output_tokens": 50 }
            }
        })
        .to_string();
        let text_done = json!({
            "type": "response.output_item.done",
            "output_index": 1,
            "item": { "type": "message", "id": "msg_1", "status": "completed", "content": [{ "type": "output_text", "text": "done" }] }
        })
        .to_string();
        for data in [done_event, text_done, completed] {
            reader.event("", &data, &mut output, &mut emit).unwrap();
        }
        reader.finish(&mut output, &mut emit).unwrap();
        let AssistantBlock::Thinking { thinking, thinking_signature: Some(sig), .. } = &output.content[0] else { panic!("no thinking") };
        assert_eq!(thinking, &thought);
        assert!(!sig.contains("step by step"), "plaintext thinking must not be duplicated inside thinkingSignature: {sig}");
        assert!(sig.contains("enc-uuid-123"), "encrypted_content must stay preserved in signature");

        // Replaying reconstructs the exact wire item with content: [{type: "reasoning_text", text: thought}].
        let messages = vec![Message::user("hi"), Message::Assistant(output)];
        let (http, _) = super::request(&deepseek, &Request { reasoning: Some(Level::Low), ..Request::new("sys", &messages, &[]) }, None, "ua");
        let replayed_item = &http.body["input"][2];
        assert_eq!(replayed_item["type"], "reasoning");
        assert_eq!(replayed_item["encrypted_content"], "enc-uuid-123");
        assert_eq!(replayed_item["content"][0]["type"], "reasoning_text");
        assert_eq!(replayed_item["content"][0]["text"], thought);
        assert!(replayed_item.get(COMPACT_REASONING_TEXT_KEY).is_none());

        // Legacy full-JSON signature (no marker) continues to replay identically.
        let legacy_sig = json!({ "type": "reasoning", "id": "rs_old", "status": "completed", "content": [{ "type": "reasoning_text", "text": "legacy" }], "summary": [] }).to_string();
        let expanded = expand_reasoning_signature("legacy", &legacy_sig).unwrap();
        assert_eq!(expanded["content"][0]["text"], "legacy");
    }

    #[test]
    fn deepseek_guard_injects_empty_reasoning_for_active_turn_tool_call_without_thinking() {
        let deepseek = Model::from_setup(
            &ModelSetup { provider: "rainy-deepseek".into(), ..setup(Api::Responses, "https://api.deepseek.com", "deepseek-flash") },
            8000,
        );
        let mut reply = crate::agent::llm::empty_reply(&deepseek);
        reply.stop_reason = "toolUse".into();
        reply.content = vec![AssistantBlock::ToolCall { id: "call_1|fc_1".into(), name: "pwsh".into(), arguments: Map::new(), rest: Map::new() }];
        let res = super::super::ToolResult {
            tool_call_id: "call_1|fc_1".into(),
            tool_name: "pwsh".into(),
            content: vec![ResultContent::Text { text: "ok".into() }],
            is_error: false,
            details: None,
            timestamp: 2.0,
        };
        let messages = vec![Message::user("run it"), Message::Assistant(reply), Message::ToolResult(res)];
        let (http, _) = super::request(&deepseek, &Request { reasoning: Some(Level::Low), ..Request::new("sys", &messages, &[]) }, None, "ua");
        let input = http.body["input"].as_array().unwrap();
        assert_eq!(input[2]["type"], "reasoning");
        assert_eq!(input[2]["content"][0]["type"], "reasoning_text");
        assert_eq!(input[2]["content"][0]["text"], "");
        assert_eq!(input[3]["type"], "function_call");
    }

    #[test]
    fn thinking_only_single_token_completed_reply_is_retryable_error() {
        let deepseek = Model::from_setup(
            &ModelSetup { provider: "rainy-deepseek".into(), ..setup(Api::Responses, "https://api.deepseek.com", "deepseek-flash") },
            8000,
        );
        let mut output = crate::agent::llm::empty_reply(&deepseek);
        let mut reader = ResponsesReader::default();
        let mut emit = |_: Event, _: &AssistantMessage| {};
        for data in [
            r#"{"type":"response.output_item.done","output_index":0,"item":{"type":"reasoning","id":"rs_1","status":"completed","content":[{"type":"reasoning_text","text":"Now"}],"summary":[]}}"#,
            r#"{"type":"response.completed","response":{"id":"resp_1","status":"completed","output":[],"usage":{"input_tokens":100,"output_tokens":1,"output_tokens_details":{"reasoning_tokens":1}}}}"#,
        ] {
            reader.event("", data, &mut output, &mut emit).unwrap();
        }
        assert!(reader.finish(&mut output, &mut emit).is_err());
        assert_eq!(output.stop_reason, "error");
        assert!(crate::agent::llm::retryable(&output));
    }
}
