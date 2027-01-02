//! OpenAI Chat Completions (`POST {base}/chat/completions`), as pi-ai sends it to OpenAI-compatible servers: DeepSeek,
//! Qwen, local servers, and others.

use std::collections::HashMap;

use rainy_protocol::chat::{AssistantBlock, AssistantMessage, ResultContent};
use serde_json::{Map, Value, json};

use super::json::parse_arguments;
use super::{Control, Event, HttpRequest, Level, Message, Model, Part, Reader, Request, UserContent, Wire, preview_arguments, replay, usage};

/// What a server is, by its provider id and address (pi-ai `detectCompat`); where it takes the reasoning level is the
/// model's `reasoning.control`.
struct Compat {
    store: bool,
    /// DeepSeek wants `reasoning_content` on every assistant message of a reasoning model.
    reasoning_on_assistant: bool,
    openrouter: bool,
}

fn compat(model: &Model) -> Compat {
    let (provider, url) = (model.provider.as_str(), model.base_url.as_str());
    let lower = url.to_lowercase();
    let zai = provider == "zai" || provider == "zai-coding-cn" || url.contains("api.z.ai") || url.contains("open.bigmodel.cn");
    let together = provider == "together" || url.contains("api.together.ai") || url.contains("api.together.xyz");
    let moonshot = provider == "moonshotai" || provider == "moonshotai-cn" || lower.contains("api.moonshot.") || lower.contains("api.kimi.");
    let openrouter = provider == "openrouter" || url.contains("openrouter.ai");
    let cloudflare = provider == "cloudflare-workers-ai" || url.contains("api.cloudflare.com");
    let gateway = provider == "cloudflare-ai-gateway" || url.contains("gateway.ai.cloudflare.com");
    let nvidia = provider == "nvidia" || url.contains("integrate.api.nvidia.com");
    let ling = provider == "ant-ling" || url.contains("api.ant-ling.com");
    let cerebras = provider == "cerebras" || url.contains("cerebras.ai");
    let deepseek = provider == "deepseek" || lower.contains("deepseek.com");
    let grok = provider == "xai" || lower.contains("api.x.ai") || lower.contains("api.grok.com");
    let step = lower.contains("api.stepfun.");
    let minimax = lower.contains("minimax.") || lower.contains("minimaxi.com");
    let opencode = provider == "opencode" || url.contains("opencode.ai");
    let nonstandard = nvidia || cerebras || grok || together || url.contains("chutes.ai") || deepseek || zai || moonshot || opencode || cloudflare || gateway || ling || step || minimax;
    Compat { store: !nonstandard, reasoning_on_assistant: deepseek, openrouter }
}

/// A Responses API tool call id (`call|item`) in the form Chat Completions accepts.
fn normalize_id(id: &str, model: &Model) -> String {
    if let Some((call, item)) = id.split_once('|') {
        let clean = |text: &str| text.chars().map(|char| if char.is_ascii_alphanumeric() || char == '_' || char == '-' { char } else { '_' }).collect::<String>();
        let (call, item) = (clean(call), clean(item));
        let combined = if item.is_empty() { call.clone() } else { format!("{call}_{item}") };
        if combined.len() <= 40 {
            return combined;
        }
        // `call` is ASCII after cleaning and may be empty.
        let hash = &crate::text::sha256_hex(id)[..8];
        return format!("{}_{hash}", &call[..call.len().min(40 - hash.len() - 1)]);
    }
    if model.provider == "openai" { crate::text::truncate_chars(id, 40).to_owned() } else { id.to_owned() }
}

/// The conversation as Chat Completions messages.
fn messages(model: &Model, request: &Request<'_>, compat: &Compat) -> Vec<Value> {
    let mut params = Vec::new();
    if !request.system.is_empty() {
        params.push(json!({ "role": "system", "content": request.system }));
    }
    let replayed = replay(request.messages, model, &|id, _| normalize_id(id, model));
    let mut index = 0;
    while index < replayed.len() {
        match replayed[index].as_ref() {
            Message::User { content: UserContent::Text(text), .. } => params.push(json!({ "role": "user", "content": text })),
            Message::User { content: UserContent::Parts(parts), .. } => {
                let content: Vec<Value> = parts
                    .iter()
                    .filter(|part| !matches!(part, Part::Text(text) if text.is_empty()))
                    .map(|part| match part {
                        Part::Text(text) => json!({ "type": "text", "text": text }),
                        Part::Image { data, mime_type } => json!({ "type": "image_url", "image_url": { "url": format!("data:{mime_type};base64,{data}") } }),
                    })
                    .collect();
                if !content.is_empty() {
                    params.push(json!({ "role": "user", "content": content }));
                }
            }
            Message::Assistant(reply) => {
                if let Some(message) = assistant(model, reply, compat) {
                    params.push(message);
                }
            }
            Message::ToolResult(_) => {
                let mut images = Vec::new();
                while let Some(Message::ToolResult(result)) = replayed.get(index).map(AsRef::as_ref) {
                    let text = super::text_parts(&result.content);
                    let has_images = result.content.iter().any(|part| matches!(part, ResultContent::Image { .. }));
                    let content = if !text.is_empty() {
                        text
                    } else if has_images {
                        "(see attached image)".into()
                    } else {
                        "(no tool output)".into()
                    };
                    let mut entry = json!({ "role": "tool", "content": null, "tool_call_id": result.tool_call_id });
                    entry["content"] = Value::String(content);
                    params.push(entry);
                    if model.images {
                        for part in &result.content {
                            if let ResultContent::Image { data, mime_type } = part {
                                images.push(json!({ "type": "image_url", "image_url": { "url": format!("data:{mime_type};base64,{data}") } }));
                            }
                        }
                    }
                    index += 1;
                }
                if !images.is_empty() {
                    let mut content = vec![json!({ "type": "text", "text": "Attached image(s) from tool result:" })];
                    content.extend(images);
                    params.push(json!({ "role": "user", "content": content }));
                }
                continue;
            }
        }
        index += 1;
    }
    params
}

fn assistant(model: &Model, reply: &AssistantMessage, compat: &Compat) -> Option<Value> {
    let mut message = Map::new();
    message.insert("role".into(), json!("assistant"));
    message.insert("content".into(), Value::Null);
    let text: String = reply.content.iter().filter_map(|block| if let AssistantBlock::Text { text, .. } = block { (!text.trim().is_empty()).then_some(text.as_str()) } else { None }).collect();
    let has_text = !text.is_empty();
    if has_text {
        message.insert("content".into(), Value::String(text));
    }
    let thinking: Vec<(&str, Option<&str>)> = reply
        .content
        .iter()
        .filter_map(|block| if let AssistantBlock::Thinking { thinking, thinking_signature, .. } = block { (!thinking.trim().is_empty()).then_some((thinking.as_str(), thinking_signature.as_deref())) } else { None })
        .collect();
    // The reasoning goes back in the field it came in.
    if let Some((_, Some(field))) = thinking.first()
        && matches!(*field, "reasoning" | "reasoning_content" | "reasoning_text")
    {
        message.insert((*field).into(), json!(thinking.iter().map(|(text, _)| *text).collect::<Vec<_>>().join("\n")));
    }
    let calls: Vec<Value> = reply
        .content
        .iter()
        .filter_map(|block| match block {
            AssistantBlock::ToolCall { id, name, arguments, .. } => Some(json!({ "id": id, "type": "function", "function": { "name": name, "arguments": serde_json::to_string(arguments).unwrap_or_default() } })),
            _ => None,
        })
        .collect();
    let has_calls = !calls.is_empty();
    if has_calls {
        message.insert("tool_calls".into(), Value::Array(calls));
    }
    if compat.reasoning_on_assistant && model.reasoning.reasons() && !message.contains_key("reasoning_content") {
        message.insert("reasoning_content".into(), json!(""));
    }
    (has_text || has_calls).then_some(Value::Object(message))
}

fn tools(request: &Request<'_>) -> Vec<Value> {
    request.tools.iter().map(|tool| json!({ "type": "function", "function": { "name": tool.name, "description": tool.description, "parameters": tool.parameters } })).collect()
}

/// The request and its reply reader.
pub(crate) fn request(model: &Model, request: &Request<'_>, api_key: Option<&str>, _user_agent: &str) -> (HttpRequest, Box<dyn Reader>) {
    let compat = compat(model);
    let mut body = Map::new();
    body.insert("model".into(), json!(model.id));
    body.insert("messages".into(), Value::Array(messages(model, request, &compat)));
    body.insert("stream".into(), json!(true));
    if model.base_url.contains("api.openai.com")
        && !request.no_cache
        && let Some(session) = request.session_id
    {
        body.insert("prompt_cache_key".into(), json!(session.chars().take(64).collect::<String>()));
    }
    body.insert("stream_options".into(), json!({ "include_usage": true }));
    if compat.store {
        body.insert("store".into(), json!(false));
    }
    let field = model.max_tokens_field.clone().unwrap_or_else(|| "max_completion_tokens".into());
    body.insert(field, json!(super::max_tokens(model, request)));
    if !request.tools.is_empty() {
        body.insert("tools".into(), Value::Array(tools(request)));
    } else if request.messages.iter().any(|message| matches!(message, Message::ToolResult(_)) || matches!(message, Message::Assistant(reply) if reply.content.iter().any(|block| matches!(block, AssistantBlock::ToolCall { .. })))) {
        // Proxies in front of Anthropic want the field whenever the conversation used tools.
        body.insert("tools".into(), json!([]));
    }
    if request.no_tool_calls && !request.tools.is_empty() {
        body.insert("tool_choice".into(), json!("none"));
    }
    if let Some((_, wire)) = model.level(request.reasoning) {
        reasoning(model, wire, &mut body);
    }
    let mut headers = Vec::new();
    if let Some(key) = api_key.filter(|key| !key.is_empty()) {
        headers.push(("authorization".to_owned(), format!("Bearer {key}")));
    }
    if compat.openrouter
        && let Some(session) = request.session_id
    {
        headers.push(("x-session-id".to_owned(), session.to_owned()));
    }
    let url = format!("{}/chat/completions", model.base_url.trim_end_matches('/'));
    (HttpRequest { url, headers, body: Value::Object(body) }, Box::new(CompletionsReader::default()))
}

/// The reasoning parameters of one level, where the model's server takes them (`docs/reasoning-models.md`).
fn reasoning(model: &Model, wire: Wire, body: &mut Map<String, Value>) {
    let on = wire != Wire::Off;
    let effort = match wire {
        Wire::Effort(name) => Some(name),
        _ => None,
    };
    match model.reasoning.control {
        Control::None | Control::Claude { .. } | Control::ResponsesEffort | Control::StepResponses => {}
        Control::AdaptiveSwitch => {
            body.insert("thinking".into(), json!({ "type": if on { "adaptive" } else { "disabled" } }));
        }
        Control::Effort => {
            // `none` turns reasoning off; a level the model names no grade for turns it on at the server's own amount.
            let value = match wire {
                Wire::Off if model.reasoning.off_unsent => None,
                Wire::Off => Some("none"),
                Wire::Effort(name) => Some(name),
                Wire::On => Some("high"),
                Wire::Budget(_) => None,
            };
            if let Some(value) = value {
                body.insert("reasoning_effort".into(), json!(value));
            }
        }
        Control::Thinking { keep } => {
            let mut thinking = json!({ "type": if on { "enabled" } else { "disabled" } });
            if keep && on {
                thinking["clear_thinking"] = json!(false);
            }
            body.insert("thinking".into(), thinking);
            if let Some(effort) = effort {
                body.insert("reasoning_effort".into(), json!(effort));
            }
        }
        Control::DashScope => {
            // A model that always thinks takes no switch.
            if model.reasoning.wire(Level::Off).is_some() {
                body.insert("enable_thinking".into(), json!(on));
            }
            match wire {
                Wire::Effort(name) => {
                    body.insert("reasoning_effort".into(), json!(name));
                }
                Wire::Budget(tokens) => {
                    body.insert("thinking_budget".into(), json!(tokens));
                }
                Wire::Off | Wire::On => {}
            }
        }
        Control::KimiTemplate => {
            body.insert("chat_template_kwargs".into(), json!({ "thinking": on }));
        }
        Control::Template => {
            body.insert("chat_template_kwargs".into(), json!({ "enable_thinking": on }));
            if let Some(effort) = effort {
                body.insert("reasoning_effort".into(), json!(effort));
            }
        }
        Control::OpenRouter => {
            let reasoning = match wire {
                Wire::Off => json!({ "effort": "none" }),
                Wire::On => json!({ "enabled": true }),
                Wire::Effort(name) => json!({ "effort": name }),
                Wire::Budget(tokens) => json!({ "max_tokens": tokens }),
            };
            body.insert("reasoning".into(), reasoning);
        }
        Control::Together => match effort {
            Some(effort) => {
                body.insert("reasoning_effort".into(), json!(effort));
            }
            None => {
                body.insert("reasoning".into(), json!({ "enabled": on }));
            }
        },
    }
}

#[derive(Default)]
struct CompletionsReader {
    text: Option<usize>,
    thinking: Option<usize>,
    /// Tool call blocks by the stream's index and by id, with their arguments as written so far.
    by_index: HashMap<u64, usize>,
    by_id: HashMap<String, usize>,
    arguments: HashMap<usize, String>,
    finished: bool,
}

fn stop_reason(reason: &str) -> (&'static str, Option<String>) {
    match reason {
        "stop" | "end" => ("stop", None),
        "length" => ("length", None),
        "function_call" | "tool_calls" => ("toolUse", None),
        other => ("error", Some(format!("Provider finish_reason: {other}"))),
    }
}

fn chunk_usage(raw: &Value) -> rainy_protocol::chat::Usage {
    let number = |value: Option<&Value>| value.and_then(Value::as_u64).unwrap_or(0);
    let prompt = number(raw.get("prompt_tokens"));
    let read = raw
        .pointer("/prompt_tokens_details/cached_tokens")
        .and_then(Value::as_u64)
        .or_else(|| raw.get("prompt_cache_hit_tokens").and_then(Value::as_u64))
        .or_else(|| raw.get("cached_tokens").and_then(Value::as_u64))
        .unwrap_or(0);
    let write = number(raw.pointer("/prompt_tokens_details/cache_write_tokens"));
    let reasoning = number(raw.pointer("/completion_tokens_details/reasoning_tokens"));
    usage(prompt.saturating_sub(read + write), number(raw.get("completion_tokens")), read, write, Some(reasoning))
}

impl Reader for CompletionsReader {
    fn event(&mut self, _name: &str, data: &str, output: &mut AssistantMessage, emit: &mut dyn FnMut(Event, &AssistantMessage)) -> Result<(), String> {
        if data.trim() == "[DONE]" {
            return Ok(());
        }
        let Ok(chunk) = serde_json::from_str::<Value>(data) else { return Ok(()) };
        if let Some(error) = chunk.get("error").filter(|error| !error.is_null()) {
            let message = error.get("message").and_then(Value::as_str).map(str::to_owned).unwrap_or_else(|| error.to_string());
            return Err(message);
        }
        if let Some(id) = chunk.get("id").and_then(Value::as_str) {
            output.rest.entry("responseId").or_insert_with(|| json!(id));
        }
        if let Some(raw) = chunk.get("usage").filter(|usage| usage.is_object()) {
            output.usage = chunk_usage(raw);
        }
        let Some(choice) = chunk.get("choices").and_then(Value::as_array).and_then(|choices| choices.first()) else { return Ok(()) };
        if chunk.get("usage").is_none_or(Value::is_null)
            && let Some(raw) = choice.get("usage").filter(|usage| usage.is_object())
        {
            output.usage = chunk_usage(raw);
        }
        if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
            let (stop, error) = stop_reason(reason);
            output.stop_reason = stop.into();
            output.rest.insert("rawStopReason".into(), json!(reason));
            if error.is_some() {
                output.error_message = error;
            }
            self.finished = true;
        }
        let Some(delta) = choice.get("delta") else { return Ok(()) };
        if let Some(text) = delta.get("content").and_then(Value::as_str).filter(|text| !text.is_empty()) {
            let index = match self.text {
                Some(index) => index,
                None => {
                    output.content.push(AssistantBlock::Text { text: String::new(), text_signature: None, rest: Map::new() });
                    let index = output.content.len() - 1;
                    self.text = Some(index);
                    emit(Event::BlockStarted(index), output);
                    index
                }
            };
            if let AssistantBlock::Text { text: held, .. } = &mut output.content[index] {
                held.push_str(text);
            }
            emit(Event::Updated(index), output);
        }
        if let Some((field, text)) = ["reasoning_content", "reasoning", "reasoning_text"].iter().find_map(|field| delta.get(*field).and_then(Value::as_str).filter(|text| !text.is_empty()).map(|text| (*field, text))) {
            let index = match self.thinking {
                Some(index) => index,
                None => {
                    output.content.push(AssistantBlock::Thinking { thinking: String::new(), thinking_signature: Some(field.into()), redacted: None, rest: Map::new() });
                    let index = output.content.len() - 1;
                    self.thinking = Some(index);
                    emit(Event::BlockStarted(index), output);
                    index
                }
            };
            if let AssistantBlock::Thinking { thinking, .. } = &mut output.content[index] {
                thinking.push_str(text);
            }
            emit(Event::Updated(index), output);
        }
        for call in delta.get("tool_calls").and_then(Value::as_array).into_iter().flatten() {
            let stream_index = call.get("index").and_then(Value::as_u64);
            let id = call.get("id").and_then(Value::as_str).filter(|id| !id.is_empty());
            let name = call.pointer("/function/name").and_then(Value::as_str).unwrap_or_default();
            let known = stream_index.and_then(|at| self.by_index.get(&at).copied()).or_else(|| id.and_then(|id| self.by_id.get(id).copied()));
            let index = match known {
                Some(index) => index,
                None => {
                    output.content.push(AssistantBlock::ToolCall { id: id.unwrap_or_default().into(), name: name.into(), arguments: Map::new(), rest: Map::new() });
                    let index = output.content.len() - 1;
                    self.arguments.insert(index, String::new());
                    emit(Event::BlockStarted(index), output);
                    index
                }
            };
            if let Some(at) = stream_index {
                self.by_index.entry(at).or_insert(index);
            }
            if let Some(id) = id {
                self.by_id.insert(id.to_owned(), index);
            }
            let partial = self.arguments.entry(index).or_default();
            if let Some(more) = call.pointer("/function/arguments").and_then(Value::as_str) {
                partial.push_str(more);
            }
            if let AssistantBlock::ToolCall { id: held_id, name: held_name, arguments, .. } = &mut output.content[index] {
                if held_id.is_empty()
                    && let Some(id) = id
                {
                    *held_id = id.into();
                }
                if held_name.is_empty() && !name.is_empty() {
                    *held_name = name.into();
                }
                *arguments = preview_arguments(partial);
            }
            emit(Event::Updated(index), output);
        }
        Ok(())
    }

    fn finish(&mut self, output: &mut AssistantMessage, emit: &mut dyn FnMut(Event, &AssistantMessage)) -> Result<(), String> {
        unique_call_ids(output);
        for index in 0..output.content.len() {
            if let AssistantBlock::ToolCall { arguments, .. } = &mut output.content[index] {
                *arguments = parse_arguments(self.arguments.get(&index).map_or("", String::as_str));
            }
            emit(Event::BlockEnded(index), output);
        }
        if output.stop_reason == "error" {
            return Err(output.error_message.clone().unwrap_or_else(|| "Provider returned an error stop reason".into()));
        }
        if !self.finished || output.stop_reason == "pending" {
            return Err("Stream ended without finish_reason".into());
        }
        Ok(())
    }
}

/// Some OpenAI-compatible servers send tool calls without an id, or reuse one within a reply. Undo snapshots and
/// approvals are keyed by the id, so each call gets its own: an empty or repeated id is replaced by a fresh one.
fn unique_call_ids(output: &mut AssistantMessage) {
    let mut seen = std::collections::HashSet::new();
    for block in &mut output.content {
        if let AssistantBlock::ToolCall { id, .. } = block
            && (id.is_empty() || !seen.insert(id.clone()))
        {
            *id = format!("call_{}", uuid::Uuid::new_v4().simple());
            seen.insert(id.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_calls_without_ids_or_with_repeated_ids_get_their_own() {
        let call = |id: &str| AssistantBlock::ToolCall { id: id.into(), name: "write".into(), arguments: Map::new(), rest: Map::new() };
        let mut output = AssistantMessage { content: vec![call(""), call("a"), call("a"), call("")], ..serde_json::from_value(json!({ "content": [] })).unwrap() };
        unique_call_ids(&mut output);
        let ids: Vec<String> = output.content.iter().filter_map(|block| match block {
            AssistantBlock::ToolCall { id, .. } => Some(id.clone()),
            _ => None,
        }).collect();
        assert_eq!(ids[1], "a");
        assert!(ids.iter().all(|id| !id.is_empty()));
        assert_eq!(ids.iter().collect::<std::collections::HashSet<_>>().len(), 4);
    }
    use crate::agent::llm::test_support::{body_for, reasoning_fields, setup};
    use crate::agent::llm::{Api, ToolSpec};
    use crate::settings::ModelSetup;

    fn model(provider: &str, url: &str) -> Model {
        Model::from_setup(&ModelSetup { provider: provider.into(), ..setup(Api::Completions, url, "deepseek-flash") }, 8000)
    }

    fn fields(base_url: &str, id: &str, level: Option<Level>) -> Value {
        reasoning_fields(&body_for(&Model::from_setup(&setup(Api::Completions, base_url, id), 8000), level))
    }

    #[test]
    fn builds_deepseek_requests() {
        let model = model("deepseek", "https://api.deepseek.com");
        let mut reply = crate::agent::llm::empty_reply(&model);
        reply.stop_reason = "toolUse".into();
        reply.content = vec![
            AssistantBlock::Thinking { thinking: "plan".into(), thinking_signature: Some("reasoning_content".into()), redacted: None, rest: Map::new() },
            AssistantBlock::ToolCall { id: "c1".into(), name: "read".into(), arguments: json!({ "path": "a" }).as_object().unwrap().clone(), rest: Map::new() },
        ];
        let messages = vec![Message::user("hi"), Message::Assistant(reply)];
        let tools = vec![ToolSpec { name: "read".into(), description: "Read".into(), parameters: json!({ "type": "object" }), freeform: None }];
        let request = Request { system: "sys", messages: &messages, tools: &tools, reasoning: Some(Level::High), max_tokens: None, session_id: Some("s"), unmark_last_user: false, no_cache: false, no_tool_calls: false, thread: None };
        let (http, _) = super::request(&model, &request, Some("k"), "ua");
        let body = &http.body;
        assert_eq!(http.url, "https://api.deepseek.com/chat/completions");
        assert_eq!(reasoning_fields(body), json!({ "thinking": { "type": "enabled" }, "reasoning_effort": "high" }));
        assert!(body.get("store").is_none());
        assert_eq!(body["messages"][0], json!({ "role": "system", "content": "sys" }));
        assert_eq!(body["messages"][2]["reasoning_content"], "plan");
        assert_eq!(body["messages"][2]["tool_calls"][0]["function"]["arguments"], r#"{"path":"a"}"#);
        // The unanswered call gets a failed result.
        assert_eq!(body["messages"][3]["content"], "No result provided");
    }

    #[test]
    fn sends_each_family_its_own_reasoning_fields() {
        use Level::{High, Low, Max, Medium, Minimal, Off, XHigh};
        let dashscope = "https://dashscope.aliyuncs.com/compatible-mode/v1";
        let cases: &[(&str, &str, Option<Level>, Value)] = &[
            ("https://api.stepfun.com/v1", "step-5", Some(Max), json!({ "reasoning_effort": "max" })),
            ("https://api.stepfun.ai/v1", "step-3.7-flash", Some(Max), json!({ "reasoning_effort": "high" })),
            ("https://api.ant-ling.com/v1", "Ling-3.2-air", Some(Off), json!({ "thinking": { "type": "disabled" } })),
            ("https://api.ant-ling.com/v1", "Ring-2.6-1T", Some(XHigh), json!({ "reasoning_effort": "xhigh" })),
            ("https://api.minimaxi.com/v1", "MiniMax-M3", Some(High), json!({ "thinking": { "type": "adaptive" } })),
            ("https://api.minimax.io/v1", "MiniMax-M4", Some(Off), json!({ "reasoning_effort": "low" })),
            ("https://api.x.ai/v1", "grok-5-beta", Some(Max), json!({ "reasoning_effort": "max" })),
            ("https://api.x.ai/v1", "grok-4.20-multi-agent", Some(High), json!({})),
            ("https://api.anthropic.com/v1", "claude-opus-5-5", Some(High), json!({})),
            ("https://api.kimi.com/v1", "kimi-k3.2-flash", Some(Medium), json!({ "reasoning_effort": "medium" })),
            ("http://localhost:8000/v1", "moonshotai/Kimi-K2.6", Some(Off), json!({ "chat_template_kwargs": { "thinking": false } })),
            (dashscope, "stepfun/step-5", Some(Max), json!({ "reasoning_effort": "high" })),
            (dashscope, "kimi/kimi-k3.1-pro", Some(Off), json!({ "reasoning_effort": "max" })),
            (dashscope, "kimi-k3.1-pro", Some(Medium), json!({ "enable_thinking": true, "reasoning_effort": "medium" })),
            (dashscope, "MiniMax/MiniMax-M3", Some(Off), json!({ "thinking": { "type": "disabled" } })),
            (dashscope, "qwen4-max", Some(Max), json!({ "enable_thinking": true, "reasoning_effort": "xhigh" })),
            // DeepSeek: a switch and low, high or max; medium asks for high, as DeepSeek maps it.
            ("https://api.deepseek.com", "deepseek-flash", Some(Off), json!({ "thinking": { "type": "disabled" } })),
            ("https://api.deepseek.com", "deepseek-v4-pro", Some(Medium), json!({ "thinking": { "type": "enabled" }, "reasoning_effort": "high" })),
            ("https://api.deepseek.com", "deepseek-v4-pro", Some(Max), json!({ "thinking": { "type": "enabled" }, "reasoning_effort": "max" })),
            // OpenAI: `none` turns reasoning off where a model allows it; GPT-5.5 stops at xhigh.
            ("https://api.openai.com/v1", "gpt-5.5", Some(Off), json!({ "reasoning_effort": "none" })),
            ("https://api.openai.com/v1", "gpt-5.5", Some(Max), json!({ "reasoning_effort": "xhigh" })),
            ("https://api.openai.com/v1", "gpt-6.1-sol", Some(Off), json!({ "reasoning_effort": "low" })),
            ("https://api.openai.com/v1", "gpt-5-mini", Some(Minimal), json!({ "reasoning_effort": "minimal" })),
            ("https://api.openai.com/v1", "gpt-4.1", Some(High), json!({})),
            // Gemini and xAI take OpenAI's field with their own names; no level asks for the weakest.
            ("https://generativelanguage.googleapis.com/v1beta/openai", "gemini-3.1-pro-preview", None, json!({ "reasoning_effort": "low" })),
            ("https://generativelanguage.googleapis.com/v1beta/openai", "gemini-2.5-flash", Some(Off), json!({ "reasoning_effort": "none" })),
            ("https://api.x.ai/v1", "grok-4.7", Some(XHigh), json!({ "reasoning_effort": "xhigh" })),
            ("https://co.air-outer.com/v1", "unknown-model", Some(Off), json!({})),
            ("https://co.air-outer.com/v1", "step-5", Some(Off), json!({ "reasoning_effort": "low" })),
            ("https://co.air-outer.com/v1", "step-5", Some(High), json!({ "reasoning_effort": "high" })),
            ("https://api.x.ai/v1", "grok-4.20-0309-reasoning", Some(High), json!({})),
            // Zhipu GLM keeps earlier reasoning; GLM-5.3 always thinks.
            ("https://open.bigmodel.cn/api/paas/v4", "glm-5.2", Some(Max), json!({ "thinking": { "type": "enabled", "clear_thinking": false }, "reasoning_effort": "max" })),
            ("https://open.bigmodel.cn/api/paas/v4", "glm-5.2", Some(Off), json!({ "thinking": { "type": "disabled" } })),
            ("https://api.z.ai/api/paas/v4", "glm-5.3", Some(Off), json!({ "thinking": { "type": "enabled", "clear_thinking": false }, "reasoning_effort": "low" })),
            ("https://api.z.ai/api/paas/v4", "glm-4.7", Some(High), json!({ "thinking": { "type": "enabled", "clear_thinking": false } })),
            // Moonshot: Kimi K3 grades with `reasoning_effort`, K2.6 only switches.
            ("https://api.moonshot.cn/v1", "kimi-k3.1-pro", Some(High), json!({ "reasoning_effort": "high" })),
            ("https://api.moonshot.cn/v1", "kimi-k2.6", Some(Off), json!({ "thinking": { "type": "disabled" } })),
            // DashScope: `enable_thinking`, with Qwen3.8's names or a budget; a model that always thinks takes no switch.
            (dashscope, "qwen3.8-max", Some(High), json!({ "enable_thinking": true, "reasoning_effort": "xhigh" })),
            (dashscope, "qwen3.8-max", Some(Off), json!({ "enable_thinking": false })),
            (dashscope, "qwen3.6-plus", Some(Low), json!({ "enable_thinking": true, "thinking_budget": 4096 })),
            (dashscope, "qwen3.6-plus", Some(High), json!({ "enable_thinking": true })),
            (dashscope, "qwen3.7-max-preview", Some(Medium), json!({ "thinking_budget": 16384 })),
            (dashscope, "deepseek-v4.1-flash", Some(Low), json!({ "enable_thinking": true, "reasoning_effort": "low" })),
            // OpenRouter's own object, with budgets for models graded by them.
            ("https://openrouter.ai/api/v1", "openai/gpt-5.5", Some(High), json!({ "reasoning": { "effort": "high" } })),
            ("https://openrouter.ai/api/v1", "openai/gpt-5.5", Some(Off), json!({ "reasoning": { "effort": "none" } })),
            ("https://openrouter.ai/api/v1", "qwen/qwen3.6-plus", Some(Medium), json!({ "reasoning": { "max_tokens": 16384 } })),
            // Together switches hybrid models; gpt-oss is graded.
            ("https://api.together.xyz/v1", "deepseek-ai/DeepSeek-V4-Pro-0813", Some(Max), json!({ "reasoning": { "enabled": true } })),
            ("https://api.together.xyz/v1", "deepseek-ai/DeepSeek-V4-Pro-0813", Some(Off), json!({ "reasoning": { "enabled": false } })),
            ("https://api.together.xyz/v1", "openai/gpt-oss-120b", Some(Low), json!({ "reasoning_effort": "low" })),
            ("https://integrate.api.nvidia.com/v1", "nvidia/nemotron-3-super-120b-a12b", Some(Off), json!({ "chat_template_kwargs": { "enable_thinking": false } })),
            ("https://api.cerebras.ai/v1", "qwen-3.8-27b", Some(XHigh), json!({ "reasoning_effort": "high" })),
            ("https://api.mistral.ai/v1", "mistral-small-latest", Some(Low), json!({ "reasoning_effort": "high" })),
        ];
        for (url, id, level, expected) in cases {
            assert_eq!(fields(url, id, *level), *expected, "{id} at {level:?}");
        }
    }

    #[test]
    fn local_servers_take_the_format_the_profile_names() {
        let local = |id: &str, format: Option<&str>| {
            let setup = ModelSetup { local: true, thinking_format: format.map(str::to_owned), ..setup(Api::Completions, "http://127.0.0.1:8080/v1", id) };
            Model::from_setup(&setup, 8000)
        };
        let fields = |model: &Model, level: Level| reasoning_fields(&body_for(model, Some(level)));
        // llama.cpp and Ollama read `reasoning_effort`; Qwen3.8 keeps its own names, Qwen3.6 only switches.
        assert_eq!(fields(&local("Qwen3.8-27B", Some("openai")), Level::XHigh), json!({ "reasoning_effort": "xhigh" }));
        assert_eq!(fields(&local("Qwen3.8-27B", Some("openai")), Level::Off), json!({ "reasoning_effort": "none" }));
        assert_eq!(fields(&local("qwen3.6-35b-a3b", None), Level::Medium), json!({ "reasoning_effort": "high" }));
        // vLLM and SGLang switch Qwen through the chat template.
        assert_eq!(fields(&local("qwen3.6-35b-a3b", Some("qwen")), Level::Off), json!({ "chat_template_kwargs": { "enable_thinking": false } }));
        assert_eq!(fields(&local("Qwen3.8-27B", Some("qwen")), Level::Low), json!({ "chat_template_kwargs": { "enable_thinking": true }, "reasoning_effort": "low" }));
        // A model the table does not know follows its profile: OpenAI's names up to high, or nothing.
        assert_eq!(fields(&local("house-model", Some("openai")), Level::Max), json!({ "reasoning_effort": "high" }));
        let plain = Model::from_setup(&ModelSetup { thinking: None, local: true, ..setup(Api::Completions, "http://127.0.0.1:8080/v1", "house-model") }, 8000);
        assert_eq!(fields(&plain, Level::High), json!({}));
    }

    #[test]
    fn reads_a_stream() {
        let model = model("local", "http://127.0.0.1:8080/v1");
        let mut output = crate::agent::llm::empty_reply(&model);
        let mut reader = CompletionsReader::default();
        let mut events = Vec::new();
        let mut emit = |event: Event, _: &AssistantMessage| events.push(event);
        for data in [
            r#"{"id":"x","choices":[{"delta":{"reasoning_content":"think"}}]}"#,
            r#"{"choices":[{"delta":{"content":"Hi"}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"read","arguments":"{\"path\":"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"a.txt\"}"}}]},"finish_reason":"tool_calls"}]}"#,
            r#"{"choices":[],"usage":{"prompt_tokens":100,"completion_tokens":20,"prompt_tokens_details":{"cached_tokens":60}}}"#,
            "[DONE]",
        ] {
            reader.event("", data, &mut output, &mut emit).unwrap();
        }
        reader.finish(&mut output, &mut emit).unwrap();
        assert_eq!(output.stop_reason, "toolUse");
        assert_eq!((output.usage.input, output.usage.cache_read, output.usage.output), (40.0, 60.0, 20.0));
        assert!(matches!(&output.content[0], AssistantBlock::Thinking { thinking, .. } if thinking == "think"));
        assert!(matches!(&output.content[2], AssistantBlock::ToolCall { arguments, .. } if arguments["path"] == "a.txt"));
        assert!(events.contains(&Event::BlockStarted(0)) && events.contains(&Event::BlockEnded(2)));
    }

    #[test]
    fn normalizes_any_tool_call_id() {
        let openai = model("openai", "https://api.openai.com/v1");
        let long = format!("|{}", "x".repeat(60));
        assert!(normalize_id(&long, &openai).starts_with('_'));
        assert_eq!(normalize_id("call_1|", &openai), "call_1");
        let wide = "调用".repeat(30);
        assert_eq!(normalize_id(&wide, &openai).chars().count(), 40);
        assert_eq!(normalize_id(&wide, &model("other", "http://127.0.0.1:1")), wide);
    }
}
