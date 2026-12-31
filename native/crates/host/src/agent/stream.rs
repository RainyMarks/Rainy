//! The streaming reply as the Host sends it to the page (3.x `shared/stream-patch.ts`): a whole message, then only what
//! each update adds. Text and reasoning grow at their end, so an update carries the appended characters; anything else
//! that changed is sent whole. Lengths count UTF-16 units, as the page's JavaScript and `rainy-protocol` do.

use rainy_protocol::chat::{AssistantBlock, AssistantMessage, Usage, utf16_len};
use serde_json::{Map, Value, json};

use super::llm::Event;

/// Mirror the provider's mutable reply for snapshots and the throttled sender. Only Updated text
/// and thinking grow by appending. A block's final event can replace its content or signatures.
pub fn update(held: &mut Option<AssistantMessage>, event: Event, reply: &AssistantMessage) {
    let Some(current) = held.as_mut().filter(|old| old.timestamp == reply.timestamp && event != Event::Started) else {
        *held = Some(reply.clone());
        return;
    };
    match event {
        Event::BlockStarted(index) if index == current.content.len() && reply.content.len() == index + 1 => {
            current.content.push(reply.content[index].clone());
        }
        Event::Updated(index) | Event::BlockEnded(index) if current.content.len() == reply.content.len() && index < current.content.len() => {
            let block = &mut current.content[index];
            let incoming = &reply.content[index];
            let grew = matches!(event, Event::Updated(_));
            match (&mut *block, incoming) {
                (AssistantBlock::Text { text, .. }, AssistantBlock::Text { text: new, .. })
                | (AssistantBlock::Thinking { thinking: text, .. }, AssistantBlock::Thinking { thinking: new, .. })
                    if grew && new.len() > text.len() && new.is_char_boundary(text.len()) =>
                {
                    text.push_str(&new[text.len()..]);
                }
                _ => block.clone_from(incoming),
            }
        }
        _ => {
            current.clone_from(reply);
            return;
        }
    }
    if current.usage != reply.usage {
        current.usage.clone_from(&reply.usage);
    }
    if current.rest != reply.rest {
        current.rest.clone_from(&reply.rest);
    }
    current.stop_reason.clone_from(&reply.stop_reason);
    current.error_message.clone_from(&reply.error_message);
    current.model.clone_from(&reply.model);
}

/// Trailing UTF-8 byte window kept per streamed text block to detect provider rewrites in O(1) without rescanning.
const TAIL_BYTES: usize = 32;

/// Non-content fields of [`AssistantMessage`], compared structurally with zero JSON serialization.
#[derive(Clone, PartialEq)]
struct HeaderBaseline {
    api: String,
    provider: String,
    model: String,
    usage: Usage,
    stop_reason: String,
    error_message: Option<String>,
    timestamp: f64,
    rest: Map<String, Value>,
}

impl HeaderBaseline {
    fn from_message(message: &AssistantMessage) -> Self {
        Self {
            api: message.api.clone(),
            provider: message.provider.clone(),
            model: message.model.clone(),
            usage: message.usage.clone(),
            stop_reason: message.stop_reason.clone(),
            error_message: message.error_message.clone(),
            timestamp: message.timestamp,
            rest: message.rest.clone(),
        }
    }

    fn matches(&self, message: &AssistantMessage) -> bool {
        self.api == message.api
            && self.provider == message.provider
            && self.model == message.model
            && self.usage == message.usage
            && self.stop_reason == message.stop_reason
            && self.error_message == message.error_message
            && self.timestamp == message.timestamp
            && self.rest == message.rest
    }
}

/// What the page holds of one block, tracked incrementally by UTF-8 and UTF-16 offsets.
#[derive(Clone)]
enum BlockBaseline {
    Text {
        byte_len: usize,
        utf16_len: usize,
        tail: String,
        text_signature: Option<String>,
        rest: Map<String, Value>,
    },
    Thinking {
        byte_len: usize,
        utf16_len: usize,
        tail: String,
        thinking_signature: Option<String>,
        redacted: Option<bool>,
        rest: Map<String, Value>,
    },
    ToolCall {
        id: String,
        name: String,
        arguments: Map<String, Value>,
        rest: Map<String, Value>,
    },
}

/// The sender's record of what the page received.
#[derive(Clone)]
pub struct Baseline {
    header: HeaderBaseline,
    blocks: Vec<BlockBaseline>,
}

fn tail_slice(text: &str) -> String {
    let start = super::util::ceil_char_boundary(text, text.len().saturating_sub(TAIL_BYTES));
    text[start..].to_owned()
}

fn block_baseline(block: &AssistantBlock) -> BlockBaseline {
    match block {
        AssistantBlock::Text { text, text_signature, rest } => BlockBaseline::Text {
            byte_len: text.len(),
            utf16_len: utf16_len(text),
            tail: tail_slice(text),
            text_signature: text_signature.clone(),
            rest: rest.clone(),
        },
        AssistantBlock::Thinking { thinking, thinking_signature, redacted, rest } => BlockBaseline::Thinking {
            byte_len: thinking.len(),
            utf16_len: utf16_len(thinking),
            tail: tail_slice(thinking),
            thinking_signature: thinking_signature.clone(),
            redacted: *redacted,
            rest: rest.clone(),
        },
        AssistantBlock::ToolCall { id, name, arguments, rest } => BlockBaseline::ToolCall {
            id: id.clone(),
            name: name.clone(),
            arguments: arguments.clone(),
            rest: rest.clone(),
        },
    }
}

fn is_append(text: &str, prev_byte_len: usize, prev_tail: &str) -> bool {
    text.len() >= prev_byte_len
        && text.is_char_boundary(prev_byte_len)
        && prev_byte_len >= prev_tail.len()
        && text.is_char_boundary(prev_byte_len - prev_tail.len())
        && &text[prev_byte_len - prev_tail.len()..prev_byte_len] == prev_tail
}

/// Record what the page holds after receiving `message`.
pub fn baseline(message: &AssistantMessage) -> Baseline {
    Baseline {
        header: HeaderBaseline::from_message(message),
        blocks: message.content.iter().map(block_baseline).collect(),
    }
}

/// Update `state` in place and compute the minimal patch for `message`, avoiding cloning unchanged headers,
/// signatures, or `ToolCall.arguments` maps on every streaming tick. Returns `None` when the whole message must be sent.
pub fn patch_in_place(state: &mut Baseline, message: &AssistantMessage) -> Option<Value> {
    if !state.header.matches(message) || message.content.len() < state.blocks.len() {
        *state = baseline(message);
        return None;
    }
    let (mut append, mut blocks) = (Vec::new(), Vec::new());

    for (index, block) in message.content.iter().enumerate() {
        if index >= state.blocks.len() {
            blocks.push(json!({ "index": index, "block": block }));
            state.blocks.push(block_baseline(block));
            continue;
        }
        let previous = &mut state.blocks[index];
        match (previous, block) {
            (
                BlockBaseline::Text { byte_len, utf16_len: prev_u16, tail, text_signature: prev_sig, rest: prev_rest },
                AssistantBlock::Text { text, text_signature, rest },
            ) => {
                if prev_sig == text_signature && prev_rest == rest && is_append(text, *byte_len, tail) {
                    let delta = &text[*byte_len..];
                    if !delta.is_empty() {
                        append.push(json!({ "index": index, "at": *prev_u16, "text": delta }));
                        *prev_u16 += utf16_len(delta);
                        *byte_len = text.len();
                        *tail = tail_slice(text);
                    }
                } else {
                    blocks.push(json!({ "index": index, "block": block }));
                    state.blocks[index] = block_baseline(block);
                }
            }
            (
                BlockBaseline::Thinking { byte_len, utf16_len: prev_u16, tail, thinking_signature: prev_sig, redacted: prev_redacted, rest: prev_rest },
                AssistantBlock::Thinking { thinking, thinking_signature, redacted, rest },
            ) => {
                if prev_sig == thinking_signature && prev_redacted == redacted && prev_rest == rest && is_append(thinking, *byte_len, tail) {
                    let delta = &thinking[*byte_len..];
                    if !delta.is_empty() {
                        append.push(json!({ "index": index, "at": *prev_u16, "text": delta }));
                        *prev_u16 += utf16_len(delta);
                        *byte_len = thinking.len();
                        *tail = tail_slice(thinking);
                    }
                } else {
                    blocks.push(json!({ "index": index, "block": block }));
                    state.blocks[index] = block_baseline(block);
                }
            }
            (
                BlockBaseline::ToolCall { id: prev_id, name: prev_name, arguments: prev_args, rest: prev_rest },
                AssistantBlock::ToolCall { id, name, arguments, rest },
            ) => {
                if prev_id != id || prev_name != name || prev_args != arguments || prev_rest != rest {
                    blocks.push(json!({ "index": index, "block": block }));
                    *prev_id = id.clone();
                    *prev_name = name.clone();
                    *prev_args = arguments.clone();
                    *prev_rest = rest.clone();
                }
            }
            // Block kind changed at this index: resend the whole message.
            _ => {
                *state = baseline(message);
                return None;
            }
        }
    }

    let mut patch = serde_json::Map::new();
    if !append.is_empty() {
        patch.insert("append".into(), Value::Array(append));
    }
    if !blocks.is_empty() {
        patch.insert("blocks".into(), Value::Array(blocks));
    }
    Some(Value::Object(patch))
}

/// What changed since `before`: the patch (empty when nothing did, `None` when only the whole message describes the
/// change), and the baseline of `message`, which the page holds once it applied either.
#[cfg(test)]
pub fn patch(before: &Baseline, message: &AssistantMessage) -> (Option<Value>, Baseline) {
    let mut next = before.clone();
    let value = patch_in_place(&mut next, message);
    (value, next)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rainy_protocol::stream::{StreamPatch, apply_stream_patch};

    fn message(text: &str) -> AssistantMessage {
        serde_json::from_value(json!({ "role": "assistant", "content": [{ "type": "text", "text": text }], "api": "a", "provider": "p", "model": "m", "stopReason": "pending", "timestamp": 1, "usage": {} })).unwrap()
    }

    #[test]
    fn mirrors_interleaved_deltas_and_replacements() {
        let mut reply = message("你好");
        let mut held = None;
        update(&mut held, Event::BlockStarted(0), &reply);
        reply.content.push(AssistantBlock::Thinking { thinking: "思".into(), thinking_signature: None, redacted: None, rest: Map::new() });
        update(&mut held, Event::BlockStarted(1), &reply);
        reply.usage.output = 5.;
        if let AssistantBlock::Text { text, .. } = &mut reply.content[0] {
            text.push('😀');
        }
        update(&mut held, Event::Updated(0), &reply);
        if let AssistantBlock::Thinking { thinking, .. } = &mut reply.content[1] {
            thinking.push('考');
        }
        update(&mut held, Event::Updated(1), &reply);
        assert_eq!(held.as_ref(), Some(&reply));
        if let AssistantBlock::Thinking { thinking_signature, .. } = &mut reply.content[1] {
            *thinking_signature = Some("done".into());
        }
        update(&mut held, Event::Updated(1), &reply);
        reply.content.push(serde_json::from_value(json!({"type": "toolCall", "id": "call", "name": "read", "arguments": {}})).unwrap());
        update(&mut held, Event::BlockStarted(2), &reply);
        if let AssistantBlock::ToolCall { arguments, .. } = &mut reply.content[2] {
            arguments.insert("path".into(), json!("a.txt"));
        }
        update(&mut held, Event::Updated(2), &reply);
        assert_eq!(held.as_ref(), Some(&reply));
        reply.content[0] = message("different final answer").content.remove(0);
        update(&mut held, Event::BlockEnded(0), &reply);
        assert_eq!(held.as_ref(), Some(&reply));
        let next = message("");
        update(&mut held, Event::Started, &next);
        assert_eq!(held.as_ref(), Some(&next));
    }

    #[test]
    #[ignore = "manual A/B timing for the host's in-memory streaming mirror"]
    fn stream_performance() {
        use std::{hint::black_box, time::Instant};
        let delta = "一段中文和 emoji 😀 ".repeat(2);
        let replay = |incremental: bool| {
            let mut reply = message("");
            let mut held = Some(reply.clone());
            let start = Instant::now();
            for _ in 0..4096 {
                let AssistantBlock::Text { text, .. } = &mut reply.content[0] else { unreachable!() };
                text.push_str(&delta);
                if incremental {
                    update(&mut held, Event::Updated(0), &reply);
                } else {
                    held = Some(reply.clone());
                }
                black_box(&held);
            }
            let elapsed = start.elapsed();
            assert_eq!(held.as_ref(), Some(&reply));
            elapsed
        };
        eprintln!("host mirror, 4096 chunks x {} bytes: clone {:?}, incremental {:?}", delta.len(), replay(false), replay(true));
    }

    #[test]
    fn patches_what_the_page_applies() {
        let held = message("你好😀");
        let base = baseline(&held);
        let grown = message("你好😀！ok");
        let (patch_value, next_base) = patch(&base, &grown);
        let patch_value = patch_value.unwrap();
        assert_eq!(patch_value["append"][0]["at"], 4);
        let mut page = held.clone();
        let parsed: StreamPatch = serde_json::from_value(patch_value).unwrap();
        assert!(apply_stream_patch(&mut page, &parsed));
        assert_eq!(page.content, grown.content);
        // Second incremental append advances UTF-16 offset without rescanning from zero.
        let grown2 = message("你好😀！ok🚀");
        let (patch2, _) = patch(&next_base, &grown2);
        let parsed2: StreamPatch = serde_json::from_value(patch2.unwrap()).unwrap();
        assert!(apply_stream_patch(&mut page, &parsed2));
        assert_eq!(page.content, grown2.content);
        let (rewritten, _) = patch(&base, &message("Hello"));
        assert!(rewritten.unwrap()["blocks"].is_array());

        // `patch_in_place` mutates the baseline directly without re-emitting unchanged ToolCall blocks.
        let mut with_tool = message("step");
        with_tool.content.push(serde_json::from_value(json!({"type": "toolCall", "id": "t1", "name": "read", "arguments": {"path": "a.rs"}})).unwrap());
        let mut state = baseline(&with_tool);
        if let AssistantBlock::Text { text, .. } = &mut with_tool.content[0] {
            text.push_str(" 2");
        }
        let in_place = patch_in_place(&mut state, &with_tool).unwrap();
        assert_eq!(in_place["append"][0]["text"], " 2");
        assert!(in_place.get("blocks").is_none());
        // No further changes yield an empty patch object.
        let empty = patch_in_place(&mut state, &with_tool).unwrap();
        assert!(empty.as_object().unwrap().is_empty());
    }
}
