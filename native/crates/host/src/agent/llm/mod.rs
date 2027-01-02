//! Model requests (3.x `llm.ts` on pi-ai): the three wire protocols Rainy speaks — OpenAI Chat Completions, OpenAI
//! Responses and Anthropic Messages — streamed into one reply format, the pi-ai `AssistantMessage` chats store.
//!
//! One request runs at a time per local server and four per remote origin; failed connections and overloaded servers
//! are retried twice before the reply starts; a stream that sends nothing for five minutes fails.

pub mod anthropic;
pub mod catalog;
pub mod completions;
pub mod json;
pub mod responses;
pub(crate) mod sse;
pub mod thread;

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use rainy_protocol::chat::{AssistantBlock, AssistantMessage, ResultContent, Usage};
use regex::Regex;
use serde_json::{Map, Value, json};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use crate::locale::l;
use crate::network::Network;
use crate::settings::ModelSetup;

/// No stream event for this long fails the request.
pub const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(300);
/// Upper bound for one model request to answer with its headers.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(1800);
/// Retries of a request that failed before its reply started.
const MAX_RETRIES: u32 = 2;
/// A server asking for a longer wait fails the request instead; the chat's own retry takes over.
const MAX_RETRY_DELAY: Duration = Duration::from_secs(10);
/// Error bodies are cut to this many characters.
const MAX_ERROR_BODY_CHARS: usize = 4000;

/// The wire protocol of a model, and Rainy's reasoning levels with what each model offers (shared with the interface).
pub use rainy_protocol::reasoning::{Api, Control, Level, Reasoning, Wire};

/// What a saved profile's model offers for reasoning.
pub fn reasoning_of(setup: &ModelSetup) -> Reasoning {
    rainy_protocol::reasoning::reasoning(&rainy_protocol::reasoning::Profile {
        api: Api::of(setup.api.as_deref(), setup.local),
        base_url: &setup.base_url,
        provider: &setup.provider,
        model: &setup.model,
        thinking_format: setup.thinking_format.as_deref(),
        local: setup.local,
        reasoning: setup.thinking.is_some(),
    })
}

/// Dollars per million tokens.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Cost {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
}

/// A model resolved for requests (pi-ai `Model`).
#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    pub api: Api,
    pub id: String,
    pub provider: String,
    pub base_url: String,
    pub images: bool,
    pub context_window: u64,
    /// The output budget of a request.
    pub max_tokens: u64,
    /// The reasoning levels the model offers and where a request carries them.
    pub reasoning: Reasoning,
    pub cost: Cost,
    /// `max_tokens` or `max_completion_tokens` (Chat Completions).
    pub max_tokens_field: Option<String>,
}

impl Model {
    /// The model a saved profile streams; its output budget comes from the profile.
    pub fn from_setup(setup: &ModelSetup, output_tokens: u64) -> Self {
        let api = Api::of(setup.api.as_deref(), setup.local);
        let price = (api == Api::Anthropic).then(|| catalog::claude_price(&setup.model)).flatten();
        Model {
            api,
            id: setup.model.clone(),
            provider: setup.provider.clone(),
            base_url: setup.base_url.clone(),
            images: setup.images.unwrap_or(price.is_some()),
            context_window: setup.context_window,
            max_tokens: output_tokens,
            reasoning: reasoning_of(setup),
            cost: price.unwrap_or_default(),
            max_tokens_field: (api == Api::Completions).then(|| setup.max_tokens_field.clone().unwrap_or_else(|| "max_tokens".into())),
        }
    }

    /// The level a request for `requested` sends with its wire form: `None` and off ask for no reasoning, which a
    /// model that cannot turn it off answers with its weakest level. Nothing for a model without levels.
    pub fn level(&self, requested: Option<Level>) -> Option<(Level, Wire)> {
        let level = self.reasoning.resolve(requested.unwrap_or(Level::Off))?;
        Some((level, self.reasoning.wire(level)?))
    }

    /// Whether the model behind a local address, which serves one request at a time.
    pub fn local(&self) -> bool {
        url::Url::parse(&self.base_url).ok().and_then(|url| url.host_str().map(str::to_owned)).is_some_and(|host| {
            let host = host.trim_start_matches('[').trim_end_matches(']');
            host == "localhost" || host == "::1" || host.starts_with("127.")
        })
    }
}

/// Text or image of a user message or tool result.
#[derive(Clone, Debug, PartialEq)]
pub enum Part {
    Text(String),
    Image { data: String, mime_type: String },
}

/// A user message: plain text, or parts (text with images).
#[derive(Clone, Debug, PartialEq)]
pub enum UserContent {
    Text(String),
    Parts(Vec<Part>),
}

/// A tool's answer to one call.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolResult {
    pub tool_call_id: String,
    pub tool_name: String,
    pub content: Vec<ResultContent>,
    pub is_error: bool,
    pub details: Option<Value>,
    pub timestamp: f64,
}

/// One message of a conversation sent to a model.
#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    User { content: UserContent, timestamp: f64 },
    Assistant(AssistantMessage),
    ToolResult(ToolResult),
}

impl Message {
    pub fn user(text: impl Into<String>) -> Self {
        Message::User { content: UserContent::Text(text.into()), timestamp: crate::text::now_ms() as f64 }
    }

    pub fn timestamp(&self) -> f64 {
        match self {
            Message::User { timestamp, .. } => *timestamp,
            Message::Assistant(message) => message.timestamp,
            Message::ToolResult(result) => result.timestamp,
        }
    }
}

/// A tool offered to a model: its name, what it does and its JSON-schema parameters.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    /// A Lark grammar: the Responses API offers the tool as a freeform custom tool whose raw text input the grammar
    /// shapes, given to the tool as `{"input": text}`. Other APIs offer the JSON function.
    pub freeform: Option<String>,
}

/// One model request.
pub struct Request<'a> {
    pub system: &'a str,
    pub messages: &'a [Message],
    pub tools: &'a [ToolSpec],
    /// The reasoning level; `None` and `Off` request no reasoning ([`Model::level`]).
    pub reasoning: Option<Level>,
    /// Output cap below the model's budget.
    pub max_tokens: Option<u64>,
    /// Groups the requests of one chat for prompt caching.
    pub session_id: Option<&'a str>,
    /// For Anthropic: leave the conversation's last user message without a cache breakpoint (compaction).
    pub unmark_last_user: bool,
    /// Write no prompt cache: the request's prefix will not be sent again.
    pub no_cache: bool,
    /// The tools stay declared but the model may not call them.
    pub no_tool_calls: bool,
    /// The conversation's Claude message thread: a request to Anthropic's own API sends only what was added after
    /// the previous reply ([`thread`]).
    pub thread: Option<&'a thread::Slot>,
}

impl<'a> Request<'a> {
    /// A request with the defaults of a chat request.
    pub fn new(system: &'a str, messages: &'a [Message], tools: &'a [ToolSpec]) -> Self {
        Self { system, messages, tools, reasoning: None, max_tokens: None, session_id: None, unmark_last_user: false, no_cache: false, no_tool_calls: false, thread: None }
    }
}

/// What changed in the reply being streamed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// The reply started; it is empty.
    Started,
    /// A content block was added at this index.
    BlockStarted(usize),
    /// This block grew by appending text/thinking, or its tool preview or signature changed.
    Updated(usize),
    /// The block at this index is complete.
    BlockEnded(usize),
}

/// A request ready to send.
pub(crate) struct HttpRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Value,
}

/// A protocol's reading of the reply stream.
pub(crate) trait Reader: Send {
    /// One server-sent event; errors end the reply.
    fn event(&mut self, name: &str, data: &str, output: &mut AssistantMessage, emit: &mut dyn FnMut(Event, &AssistantMessage)) -> Result<(), String>;
    /// The stream ended.
    fn finish(&mut self, output: &mut AssistantMessage, emit: &mut dyn FnMut(Event, &AssistantMessage)) -> Result<(), String>;
}

/// A reply with nothing in it yet.
pub fn empty_reply(model: &Model) -> AssistantMessage {
    let mut rest = Map::new();
    rest.insert("role".into(), json!("assistant"));
    AssistantMessage {
        content: Vec::new(),
        api: model.api.as_str().into(),
        provider: model.provider.clone(),
        model: model.id.clone(),
        usage: usage(0, 0, 0, 0, None),
        stop_reason: "pending".into(),
        error_message: None,
        timestamp: crate::text::now_ms() as f64,
        rest,
    }
}

/// Token counts in pi-ai's form, priced later by [`price`].
pub fn usage(input: u64, output: u64, cache_read: u64, cache_write: u64, reasoning: Option<u64>) -> Usage {
    let mut rest = Map::new();
    rest.insert("totalTokens".into(), json!(input + output + cache_read + cache_write));
    rest.insert("cost".into(), json!({ "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0 }));
    Usage { input: input as f64, output: output as f64, cache_read: cache_read as f64, cache_write: cache_write as f64, reasoning: reasoning.map(|value| value as f64), rest }
}

/// Fill in the total and the cost of a reply's usage.
pub fn price(model: &Model, usage: &mut Usage) {
    let part = |rate: f64, tokens: f64| rate / 1_000_000.0 * tokens;
    let (input, output, read, write) = (part(model.cost.input, usage.input), part(model.cost.output, usage.output), part(model.cost.cache_read, usage.cache_read), part(model.cost.cache_write, usage.cache_write));
    usage.rest.insert("totalTokens".into(), json!(usage.input + usage.output + usage.cache_read + usage.cache_write));
    usage.rest.insert("cost".into(), json!({ "input": input, "output": output, "cacheRead": read, "cacheWrite": write, "total": input + output + read + write }));
}

/// The cost a provider's prices give a reply, when it has one.
pub fn cost_of(usage: &Usage) -> f64 {
    usage.rest.get("cost").and_then(|cost| cost.get("total")).and_then(Value::as_f64).unwrap_or(0.0)
}

/// Arguments the page shows of a tool call still being written: the paths, commands and queries named so far.
pub fn preview_arguments(partial: &str) -> Map<String, Value> {
    static PREVIEW: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""(file_path|path|command|pattern|query|url|description)"\s*:\s*"((?:[^"\\]|\\.)*)""#).unwrap());
    let mut preview = Map::new();
    for captures in PREVIEW.captures_iter(crate::text::truncate_chars(partial, 4096)) {
        if preview.contains_key(&captures[1]) {
            continue;
        }
        if let Ok(Value::String(text)) = serde_json::from_str(&format!("\"{}\"", &captures[2])) {
            preview.insert(captures[1].to_owned(), Value::String(text));
        }
    }
    preview
}

/// The text of a reply.
pub fn reply_text(message: &AssistantMessage) -> String {
    message.content.iter().filter_map(|block| if let AssistantBlock::Text { text, .. } = block { Some(text.as_str()) } else { None }).collect()
}

static NON_RETRYABLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)GoUsageLimitError|FreeUsageLimitError|Monthly usage limit reached|available balance|insufficient_quota|out of budget|quota exceeded|billing|subscription_sharing_usage_limit_exceeded").unwrap()
});
static RETRYABLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)overloaded|currently experiencing high demand|rate.?limit|too many requests|429|500|502|503|504|520|524|service.?unavailable|server.?error|internal.?error|",
        r"provider.?returned.?error|exceeded request buffer limit while retrying upstream|network.?error|connection.?error|connection.?refused|connection.?lost|",
        r"other side closed|fetch failed|getaddrinfo|ENOTFOUND|EAI_AGAIN|upstream.?connect|reset before headers|socket hang up|socket connection was closed|",
        r"timed? out|timeout|terminated|websocket.?closed|websocket.?error|ended without|stream ended before message_stop|",
        r"stream ended before a terminal response event|http2 request did not get a response|retry delay|you can retry your request|try your request again|",
        r"please retry your request|ResourceExhausted|subscription_sharing_usage_unavailable|subscription_sharing_user_unavailable|",
        r"error sending request|connection closed|connection reset|broken pipe"
    ))
    .unwrap()
});

/// Whether a failed reply looks like a passing failure: overload, rate limits, dropped connections, timeouts.
pub fn retryable(message: &AssistantMessage) -> bool {
    let Some(text) = message.error_message.as_deref().filter(|_| message.stop_reason == "error") else { return false };
    !NON_RETRYABLE.is_match(text) && RETRYABLE.is_match(text)
}

static OVERFLOW: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)prompt (?:is )?too long|prompt exceeds max length|request_too_large|input is too long for requested model|exceeds the context window|",
        r"exceeds (?:the )?(?:model'?s )?maximum context length(?: of [\d,]+ tokens?|\s*\([\d,]+\))|input token count.*exceeds the maximum|maximum prompt length is \d+|",
        r"reduce the length of the messages|maximum context length is \d+ tokens|exceeds (?:the )?maximum allowed input length of [\d,]+ tokens?|",
        r"input \(\d+ tokens\) is longer than the model'?s context length \(\d+ tokens\)|exceeds the limit of \d+|exceeds the available context size|",
        r"greater than the context length|context window exceeds limit|exceeded model token limit|too large for model with \d+ maximum context length|",
        r"prompt has [\d,]+ tokens?, but the configured context size is [\d,]+ tokens?|model_context_window_exceeded|prompt too long; exceeded (?:max )?context length|",
        r"range of input length should be|context[_ ]length[_ ]exceeded|too many tokens|token limit exceeded"
    ))
    .unwrap()
});
static NOT_OVERFLOW: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(Throttling error|Service unavailable):|rate limit|too many requests").unwrap());

/// Whether a reply failed (or was cut) because the conversation no longer fits the model's window.
pub fn context_overflow(message: &AssistantMessage, context_window: u64) -> bool {
    if message.stop_reason == "error"
        && let Some(text) = message.error_message.as_deref()
        && !NOT_OVERFLOW.is_match(text)
        && OVERFLOW.is_match(text)
    {
        return true;
    }
    let input = message.usage.input + message.usage.cache_read + message.usage.cache_write;
    (message.stop_reason == "stop" && input > context_window as f64) || (message.stop_reason == "length" && message.usage.output == 0.0 && input >= context_window as f64 * 0.99)
}

/// Tokens of the window always left free when an output cap is fitted to it (pi-ai `CONTEXT_SAFETY_TOKENS`).
const CONTEXT_SAFETY_TOKENS: u64 = 4096;

/// Rough tokens of a conversation (pi-ai `estimateContextTokens`): what the provider counted for the last reply, plus
/// four characters a token for what came after it. A reply older than a message before it, such as the summary of a
/// compaction, was counted for a longer conversation and is passed over (pi-ai `getLastAssistantUsageInfo`). Also
/// whether a provider's count was used.
pub fn context_tokens(messages: &[Message]) -> (u64, bool) {
    let chars = |message: &Message| -> usize {
        match message {
            Message::User { content: UserContent::Text(text), .. } => text.chars().count(),
            Message::User { content: UserContent::Parts(parts), .. } => parts.iter().map(|part| if let Part::Text(text) = part { text.chars().count() } else { 4800 }).sum(),
            Message::ToolResult(result) => result.content.iter().map(|part| if let ResultContent::Text { text } = part { text.chars().count() } else { 4800 }).sum(),
            Message::Assistant(reply) => reply
                .content
                .iter()
                .map(|block| match block {
                    AssistantBlock::Text { text, .. } => text.chars().count(),
                    AssistantBlock::Thinking { thinking, .. } => thinking.chars().count(),
                    AssistantBlock::ToolCall { name, arguments, .. } => name.chars().count() + serde_json::to_string(arguments).unwrap_or_default().chars().count(),
                })
                .sum(),
        }
    };
    let mut counted = None;
    let mut newest = f64::NEG_INFINITY;
    for (index, message) in messages.iter().enumerate() {
        if let Message::Assistant(reply) = message
            && reply.timestamp >= newest
            && reply.stop_reason != "error"
            && reply.stop_reason != "aborted"
        {
            let total = reply.usage.input + reply.usage.output + reply.usage.cache_read + reply.usage.cache_write;
            if total > 0.0 {
                counted = Some((index, total as u64));
            }
        }
        newest = newest.max(message.timestamp());
    }
    let (from, base) = counted.map_or((0, 0), |(index, total)| (index + 1, total));
    (base + messages[from..].iter().map(|message| chars(message).div_ceil(4) as u64).sum::<u64>(), counted.is_some())
}

/// What a request's prompt takes of the window: the conversation, and the system prompt unless a provider's count
/// already holds it.
fn prompt_tokens(request: &Request<'_>) -> u64 {
    match context_tokens(request.messages) {
        (tokens, true) => tokens,
        (tokens, false) => tokens + (request.system.chars().count() as u64).div_ceil(4),
    }
}

/// An output cap within what the window leaves after the prompt and a safety margin (pi-ai `clampMaxTokensToContext`);
/// a model without a known window is not limited.
pub fn clamp_to_context(model: &Model, request: &Request<'_>, tokens: u64) -> u64 {
    if model.context_window == 0 {
        return tokens.max(1);
    }
    tokens.min(model.context_window.saturating_sub(prompt_tokens(request) + CONTEXT_SAFETY_TOKENS).max(1))
}

/// The output cap of a request: the asked cap within the model's budget, and within what the window leaves.
pub fn max_tokens(model: &Model, request: &Request<'_>) -> u64 {
    match request.max_tokens {
        None => clamp_to_context(model, request, model.max_tokens),
        Some(cap) if model.context_window == 0 => cap.min(model.max_tokens),
        Some(cap) => cap.min(model.max_tokens).min(model.context_window.saturating_sub(prompt_tokens(request)).max(1)),
    }
}

/// A failure before the reply started.
struct Failure {
    message: String,
    /// The response's status and body, when the server answered.
    status: Option<u16>,
    body: String,
    /// The server may answer next time.
    retry: bool,
    /// The wait the server asked for.
    delay: Option<Duration>,
}

/// Sends model requests.
pub struct Llm {
    network: Arc<Network>,
    lanes: Mutex<HashMap<String, Arc<Semaphore>>>,
    user_agent: String,
}

impl Llm {
    pub fn new(network: Arc<Network>, version: &str) -> Self {
        Self { network, lanes: Mutex::default(), user_agent: format!("Rainy/{version}") }
    }

    fn lane(&self, model: &Model) -> Arc<Semaphore> {
        let origin = url::Url::parse(&model.base_url).map(|url| url.origin().ascii_serialization()).unwrap_or_else(|_| model.base_url.clone());
        let mut lanes = self.lanes.lock().unwrap();
        lanes.entry(origin).or_insert_with(|| Arc::new(Semaphore::new(if model.local() { 1 } else { 4 }))).clone()
    }

    /// Stream one reply. `emit` sees the reply grow; the finished reply is returned, with failures recorded in its
    /// `stopReason` (`error` or `aborted`) and `errorMessage`, never as an `Err`.
    pub async fn stream(&self, model: &Model, request: &Request<'_>, api_key: Option<String>, cancel: &CancellationToken, emit: &mut (dyn FnMut(Event, &AssistantMessage) + Send)) -> AssistantMessage {
        let mut output = empty_reply(model);
        let result = tokio::select! {
            result = self.run(model, request, api_key, &mut output, emit) => result,
            () = cancel.cancelled() => Err(l("请求已停止。", "Request was aborted.")),
        };
        if let Err(message) = result {
            output.stop_reason = if cancel.is_cancelled() { "aborted".into() } else { "error".into() };
            output.error_message = Some(message);
        }
        price(model, &mut output.usage);
        output
    }

    async fn run(&self, model: &Model, request: &Request<'_>, api_key: Option<String>, output: &mut AssistantMessage, emit: &mut (dyn FnMut(Event, &AssistantMessage) + Send)) -> Result<(), String> {
        let lane = self.lane(model);
        let _permit = lane.acquire().await.map_err(|error| error.to_string())?;
        let (http, mut reader): (HttpRequest, Box<dyn Reader>) = match model.api {
            Api::Completions => completions::request(model, request, api_key.as_deref(), &self.user_agent),
            Api::Responses => responses::request(model, request, api_key.as_deref(), &self.user_agent),
            Api::Anthropic => anthropic::request(model, request, api_key.as_deref(), output),
        };
        let started = Instant::now();
        let threaded = request.thread.filter(|_| thread::applies(model)).and_then(|slot| Some((slot, thread::plan(slot, &http)?)));
        let (response, sent) = match &threaded {
            Some((slot, plan)) => self.send_threaded(slot, plan, &http).await?,
            None => (self.send(&http).await.map_err(|failure| failure.message)?, "whole"),
        };
        // A long stream only needs the thread fingerprints, not the request bodies or headers.
        drop(http);
        let threaded = threaded.map(|(slot, plan)| (slot, plan.fingerprint));
        emit(Event::Started, output);
        // When the first block started, for the log.
        let mut first_block = None;
        let mut timed = |event: Event, message: &AssistantMessage| {
            if first_block.is_none() && matches!(event, Event::BlockStarted(_)) {
                first_block = Some(started.elapsed());
            }
            emit(event, message);
        };
        let emit = &mut timed;
        let body = response.bytes_stream();
        read_sse_stream(body, &mut *reader, output, emit, STREAM_IDLE_TIMEOUT).await?;
        reader.finish(output, emit)?;
        log::debug!("[llm] {} ({sent}): first block after {} ms", model.id, first_block.unwrap_or_else(|| started.elapsed()).as_millis());
        if let Some((slot, fingerprint)) = threaded
            && output.stop_reason != "error"
            && let Some(id) = output.rest.get("responseId").and_then(Value::as_str)
        {
            thread::stored(slot, fingerprint, id);
        }
        Ok(())
    }

    /// Send a request planned on a thread: continue it, start it again with the whole conversation when it can't be
    /// continued, or send the conversation without a thread when Anthropic refuses one. Also which was sent.
    async fn send_threaded(&self, slot: &thread::Slot, plan: &thread::Plan, whole: &HttpRequest) -> Result<(reqwest::Response, &'static str), String> {
        if let Some(continued) = &plan.continued {
            match self.send(continued).await {
                Ok(response) => return Ok((response, "thread continued")),
                Err(failure) if failure.status.is_some_and(|status| thread::refusal(true, status, &failure.body) == thread::Refusal::Restart) => {
                    log::info!("[llm] message thread not continued, starting it again: {}", failure.message);
                }
                Err(failure) => return Err(failure.message),
            }
        }
        match self.send(&plan.created).await {
            Ok(response) => Ok((response, "thread created")),
            Err(failure) if failure.status.is_some_and(|status| thread::refusal(false, status, &failure.body) == thread::Refusal::Unthreaded) => {
                log::warn!("[llm] message thread refused, the conversation goes on with whole requests: {}", failure.message);
                thread::give_up(slot);
                Ok((self.send(whole).await.map_err(|failure| failure.message)?, "whole"))
            }
            Err(failure) => Err(failure.message),
        }
    }

    /// Send a request, retrying connection failures and overloaded servers before the reply starts.
    async fn send(&self, http: &HttpRequest) -> Result<reqwest::Response, Failure> {
        let url = url::Url::parse(&http.url).map_err(|error| Failure { message: error.to_string(), status: None, body: String::new(), retry: false, delay: None })?;
        let client = self.network.client(&url).await;
        let payload = bytes::Bytes::from(http.body.to_string());
        let mut attempt = 0;
        loop {
            let failure = match self.attempt(&client, http, payload.clone()).await {
                Ok(response) => return Ok(response),
                Err(failure) => failure,
            };
            if attempt >= MAX_RETRIES || !failure.retry {
                return Err(failure);
            }
            let delay = match failure.delay {
                Some(delay) if delay > MAX_RETRY_DELAY => {
                    let message = format!("Server requested {}s retry delay (max: {}s). {}", delay.as_secs_f64().ceil(), MAX_RETRY_DELAY.as_secs(), failure.message);
                    return Err(Failure { message, ..failure });
                }
                Some(delay) => delay,
                None => {
                    let base = (0.5 * 2f64.powi(attempt as i32)).min(8.0);
                    Duration::from_secs_f64(base * (1.0 - jitter() * 0.25))
                }
            };
            attempt += 1;
            tokio::time::sleep(delay).await;
        }
    }

    async fn attempt(&self, client: &reqwest::Client, http: &HttpRequest, payload: bytes::Bytes) -> Result<reqwest::Response, Failure> {
        let mut builder = client.post(&http.url).header("user-agent", &self.user_agent).header("content-type", "application/json");
        for (name, value) in &http.headers {
            builder = builder.header(name, value);
        }
        // The timeout ends with the response's headers, as the SDKs' does; a long stream after them is bounded by the
        // idle timeout between its events only.
        log::debug!("[llm] request of {} bytes", payload.len());
        let response = match tokio::time::timeout(REQUEST_TIMEOUT, builder.body(payload).send()).await {
            Ok(sent) => sent.map_err(|error| Failure { message: transport_error(&error), status: None, body: String::new(), retry: true, delay: None })?,
            Err(_) => return Err(Failure { message: "Request timed out".into(), status: None, body: String::new(), retry: true, delay: None }),
        };
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let headers = response.headers().clone();
        let header = |name: &str| headers.get(name).and_then(|value| value.to_str().ok()).map(str::to_owned);
        let delay = retry_delay(header("retry-after-ms").as_deref(), header("retry-after").as_deref());
        let retry = match header("x-should-retry").as_deref() {
            Some("true") => true,
            Some("false") => false,
            _ => matches!(status.as_u16(), 408 | 409 | 429) || status.is_server_error(),
        };
        let text = tokio::time::timeout(STREAM_IDLE_TIMEOUT, crate::agent::util::read_http_body_limited(response, 256 * 1024))
            .await
            .ok()
            .and_then(Result::ok)
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .unwrap_or_default();
        Err(Failure { message: http_error(status.as_u16(), &text), status: Some(status.as_u16()), body: text, retry, delay })
    }
}

/// Stream SSE chunks into `reader`, enforcing `idle_timeout` strictly against semantic SSE progress (deltas, block
/// lifecycle events, usage updates, or stop reasons) rather than raw TCP bytes or `: keep-alive` / `ping` comments.
async fn read_sse_stream<S, B, E>(
    mut body: S,
    reader: &mut dyn Reader,
    output: &mut AssistantMessage,
    emit: &mut (dyn FnMut(Event, &AssistantMessage) + Send),
    idle_timeout: Duration,
) -> Result<(), String>
where
    S: futures::Stream<Item = Result<B, E>> + Unpin,
    B: AsRef<[u8]>,
    E: Into<StreamReadError>,
{
    let mut events = sse::Events::default();
    let mut last_progress = Instant::now();
    let timeout_error = || {
        let seconds = idle_timeout.as_secs();
        l(&format!("模型在 {seconds} 秒内没有返回数据，请求已超时。"), &format!("The model sent nothing for {seconds} seconds, so the request timed out."))
    };
    loop {
        let remaining = idle_timeout.checked_sub(last_progress.elapsed()).ok_or_else(timeout_error)?;
        let chunk = match tokio::time::timeout(remaining, body.next()).await {
            Err(_) => return Err(timeout_error()),
            Ok(None) => break,
            Ok(Some(Err(error))) => return Err(error.into().0),
            Ok(Some(Ok(chunk))) => chunk,
        };
        for (name, data) in events.push(chunk.as_ref()) {
            if is_keepalive_event(&name, &data) {
                continue;
            }
            let mut emitted = false;
            let stop_before = output.stop_reason.clone();
            let usage_before = (output.usage.input, output.usage.output, output.usage.cache_read, output.usage.cache_write);
            let mut track = |event: Event, msg: &AssistantMessage| {
                emitted = true;
                emit(event, msg);
            };
            reader.event(&name, &data, output, &mut track)?;
            let usage_after = (output.usage.input, output.usage.output, output.usage.cache_read, output.usage.cache_write);
            if emitted || output.stop_reason != stop_before || usage_after != usage_before {
                last_progress = Instant::now();
            }
        }
        if last_progress.elapsed() >= idle_timeout {
            return Err(timeout_error());
        }
    }
    for (name, data) in events.finish() {
        reader.event(&name, &data, output, emit)?;
    }
    Ok(())
}

struct StreamReadError(String);

impl From<reqwest::Error> for StreamReadError {
    fn from(error: reqwest::Error) -> Self {
        Self(transport_error(&error))
    }
}

#[cfg(test)]
impl From<String> for StreamReadError {
    fn from(error: String) -> Self {
        Self(error)
    }
}

fn is_keepalive_event(name: &str, data: &str) -> bool {
    let trimmed = data.trim();
    if trimmed.is_empty() || name.eq_ignore_ascii_case("ping") {
        return true;
    }
    if trimmed.starts_with('{')
        && trimmed.len() <= 64
        && let Ok(val) = serde_json::from_str::<Value>(trimmed)
        && matches!(val.get("type").and_then(Value::as_str), Some("ping" | "keepalive"))
    {
        return true;
    }
    false
}

/// The wait a failed response asks for in `retry-after-ms` or `retry-after` (seconds). A value that is no number of
/// seconds a `Duration` holds, such as `NaN`, `inf` or `1e30`, is ignored like one that does not parse.
fn retry_delay(milliseconds: Option<&str>, seconds: Option<&str>) -> Option<Duration> {
    let parse = |value: Option<&str>, scale: f64| {
        let value = value?.trim().parse::<f64>().ok().filter(|value| value.is_finite())?;
        Duration::try_from_secs_f64(value.max(0.0) / scale).ok()
    };
    parse(milliseconds, 1000.0).or_else(|| parse(seconds, 1.0))
}

fn jitter() -> f64 {
    (uuid::Uuid::new_v4().as_u128() % 1_000_000) as f64 / 1_000_000.0
}

/// `"<status> <what the server said>"`, the way the OpenAI and Anthropic SDKs word a failed request.
pub(crate) fn http_error(status: u16, body: &str) -> String {
    let body = body.trim();
    let parsed: Option<Value> = serde_json::from_str(body).ok();
    let detail = parsed
        .as_ref()
        .and_then(|value| {
            let error = value.get("error").unwrap_or(value);
            error.get("message").and_then(Value::as_str).map(str::to_owned).or_else(|| error.as_str().map(str::to_owned))
        })
        .map(|message| {
            let kind = parsed.as_ref().and_then(|value| value.get("error")).and_then(|error| error.get("type").or_else(|| error.get("code"))).and_then(Value::as_str);
            match kind {
                Some(kind) if !message.contains(kind) => format!("{message} ({kind})"),
                _ => message,
            }
        })
        .unwrap_or_else(|| if body.is_empty() { "status code (no body)".into() } else { body.to_owned() });
    let detail = if detail.chars().count() > MAX_ERROR_BODY_CHARS { format!("{}... [truncated]", crate::text::truncate_chars(&detail, MAX_ERROR_BODY_CHARS)) } else { detail };
    format!("{status} {detail}")
}

/// A request failure with its causes and never its URL, which may carry a key in the query.
pub(crate) fn transport_error(error: &reqwest::Error) -> String {
    use std::error::Error as _;
    let mut message = if error.is_timeout() { "Request timed out".to_owned() } else { "Connection error".to_owned() };
    let mut source = error.source();
    while let Some(cause) = source {
        message.push_str(&format!(": {cause}"));
        source = cause.source();
    }
    message
}

/// Join text blocks without adding separators for images.
pub(crate) fn text_parts(content: &[ResultContent]) -> String {
    if let [ResultContent::Text { text }] = content {
        return text.clone();
    }
    content.iter().filter_map(|part| if let ResultContent::Text { text } = part { Some(text.as_str()) } else { None }).collect::<Vec<_>>().join("\n")
}

/// The conversation as a model replays it (pi-ai `transformMessages`): failed and stopped replies are left out, a tool
/// call left without an answer gets an empty failed one, reasoning from another model becomes text, and tool call ids
/// from another model are rewritten with `normalize` where the provider needs another form.
/// Borrow unchanged entries. Only a protocol conversion, image omission or missing result needs owned data.
pub(crate) fn replay<'a>(messages: &'a [Message], model: &Model, normalize: &dyn Fn(&str, &AssistantMessage) -> String) -> Vec<Cow<'a, Message>> {
    let mut renamed: HashMap<String, String> = HashMap::new();
    let mut result = Vec::with_capacity(messages.len());
    // Calls of the last reply, and the ones answered so far.
    let mut pending: Vec<(String, String)> = Vec::new();
    let mut answered: Vec<String> = Vec::new();
    let close = |result: &mut Vec<Cow<'a, Message>>, pending: &mut Vec<(String, String)>, answered: &mut Vec<String>| {
        for (id, name) in pending.drain(..) {
            if !answered.contains(&id) {
                result.push(Cow::Owned(Message::ToolResult(ToolResult {
                    tool_call_id: id,
                    tool_name: name,
                    content: vec![ResultContent::Text { text: "No result provided".into() }],
                    is_error: true,
                    details: None,
                    timestamp: crate::text::now_ms() as f64,
                })));
            }
        }
        answered.clear();
    };
    let last_user_idx = messages.iter().rposition(|message| matches!(message, Message::User { .. }));
    for (msg_idx, message) in messages.iter().enumerate() {
        match message {
            Message::User { content, timestamp } => {
                close(&mut result, &mut pending, &mut answered);
                if let UserContent::Parts(parts) = content
                    && !model.images && parts.iter().any(|part| matches!(part, Part::Image { .. }))
                {
                    let texts = parts.iter().map(|part| if let Part::Text(text) = part { Some(text.as_str()) } else { None });
                    let parts = without_images(texts, "(image omitted: model does not support images)").map(Part::Text).collect();
                    result.push(Cow::Owned(Message::User { content: UserContent::Parts(parts), timestamp: *timestamp }));
                } else {
                    result.push(Cow::Borrowed(message));
                }
            }
            Message::ToolResult(tool) => {
                let id = renamed.get(&tool.tool_call_id);
                let omit = !model.images && tool.content.iter().any(|part| matches!(part, ResultContent::Image { .. }));
                let call_id = id.unwrap_or(&tool.tool_call_id);
                answered.push(call_id.clone());
                if id.is_none() && !omit {
                    result.push(Cow::Borrowed(message));
                    continue;
                }
                let content = if omit {
                    let texts = tool.content.iter().map(|part| if let ResultContent::Text { text } = part { Some(text.as_str()) } else { None });
                    without_images(texts, "(tool image omitted: model does not support images)").map(|text| ResultContent::Text { text }).collect()
                } else {
                    tool.content.clone()
                };
                result.push(Cow::Owned(Message::ToolResult(ToolResult {
                    tool_call_id: call_id.clone(), tool_name: tool.tool_name.clone(), content,
                    is_error: tool.is_error, details: tool.details.clone(), timestamp: tool.timestamp,
                })));
            }
            Message::Assistant(reply) => {
                close(&mut result, &mut pending, &mut answered);
                if reply.stop_reason == "error" || reply.stop_reason == "aborted" || reply.content.is_empty() {
                    continue;
                }
                let same = reply.provider == model.provider && reply.api == model.api.as_str() && reply.model == model.id;
                if same {
                    let keep = |block: &AssistantBlock| match block {
                        AssistantBlock::Thinking { thinking, thinking_signature, redacted, .. } =>
                            *redacted == Some(true) || thinking_signature.as_deref().is_some_and(|s| !s.is_empty()) || !thinking.trim().is_empty(),
                        _ => true,
                    };
                    pending.extend(tool_calls(reply));
                    if reply.content.iter().all(keep) {
                        result.push(Cow::Borrowed(message));
                    } else {
                        let mut filtered = reply.clone();
                        filtered.content.retain(keep);
                        if !filtered.content.is_empty() {
                            result.push(Cow::Owned(Message::Assistant(filtered)));
                        }
                    }
                    continue;
                }
                // On a model switch (cache already invalidated), drop stale foreign Thinking blocks from completed
                // prior turns instead of converting them into plain assistant text; preserve current-turn thinking.
                let prior_turn = last_user_idx.is_some_and(|u| msg_idx < u);
                let source = reply;
                let mut reply = source.clone();
                reply.content = std::mem::take(&mut reply.content)
                    .into_iter()
                    .filter_map(|block| match block {
                        AssistantBlock::Thinking { redacted: Some(true), .. } => None,
                        AssistantBlock::Thinking { thinking, .. } if prior_turn || thinking.trim().is_empty() => None,
                        AssistantBlock::Thinking { thinking: text, .. } | AssistantBlock::Text { text, .. } => Some(AssistantBlock::Text { text, text_signature: None, rest: Map::new() }),
                        AssistantBlock::ToolCall { id, name, arguments, mut rest } => {
                            rest.remove("thoughtSignature");
                            let normalized = normalize(&id, source);
                            if normalized != id {
                                renamed.insert(id, normalized.clone());
                            }
                            Some(AssistantBlock::ToolCall { id: normalized, name, arguments, rest })
                        }
                    })
                    .collect();
                if reply.content.is_empty() {
                    continue;
                }
                pending.extend(tool_calls(&reply));
                result.push(Cow::Owned(Message::Assistant(reply)));
            }
        }
    }
    close(&mut result, &mut pending, &mut answered);
    result
}

fn tool_calls(reply: &AssistantMessage) -> impl Iterator<Item = (String, String)> {
    reply.content.iter().filter_map(|block| if let AssistantBlock::ToolCall { id, name, .. } = block { Some((id.clone(), name.clone())) } else { None })
}

/// An absent text denotes an image. Never copy its Base64 payload just to drop it.
fn without_images<'a>(parts: impl Iterator<Item = Option<&'a str>>, placeholder: &'static str) -> impl Iterator<Item = String> {
    let mut previous_placeholder = false;
    parts.filter_map(move |part| {
        if part.is_none() && previous_placeholder {
            return None;
        }
        let text = part.unwrap_or(placeholder);
        previous_placeholder = text == placeholder;
        Some(text.to_owned())
    })
}

/// Request bodies for the protocols' tests.
#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    /// An API model's profile with a reasoning level.
    pub fn setup(api: Api, base_url: &str, model: &str) -> ModelSetup {
        ModelSetup {
            provider: "p".into(),
            base_url: base_url.into(),
            model: model.into(),
            context_window: 128_000,
            max_tokens: Some(8000),
            local: false,
            api: Some(api.as_str().into()),
            thinking: Some("high".into()),
            thinking_format: None,
            max_tokens_field: None,
            images: None,
        }
    }

    /// The body of a one-message request at a reasoning level.
    pub fn body_for(model: &Model, level: Option<Level>) -> Value {
        let messages = [Message::user("hi")];
        let request = Request { reasoning: level, ..Request::new("sys", &messages, &[]) };
        let http = match model.api {
            Api::Completions => completions::request(model, &request, None, "ua").0,
            Api::Responses => responses::request(model, &request, None, "ua").0,
            Api::Anthropic => anthropic::request(model, &request, None, &mut empty_reply(model)).0,
        };
        http.body
    }

    /// The reasoning fields of a request body.
    pub fn reasoning_fields(body: &Value) -> Value {
        let keys = ["reasoning_effort", "thinking", "enable_thinking", "thinking_budget", "chat_template_kwargs", "reasoning", "include", "output_config"];
        Value::Object(keys.iter().filter_map(|key| body.get(*key).map(|value| ((*key).to_owned(), value.clone()))).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Local CPU and payload comparison, without network or a provider account.
    #[test]
    #[ignore = "manual request construction benchmark"]
    fn benchmark_long_tool_history() {
        use std::hash::{DefaultHasher, Hash, Hasher};
        use std::hint::black_box;

        for api in [Api::Completions, Api::Responses, Api::Anthropic] {
            let model = Model::from_setup(&test_support::setup(api, "https://example.org/v1", "test"), 8000);
            let mut messages = vec![Message::user("Read the logs")];
            for i in 0..40 {
                let id = format!("call_{i}");
                let mut reply = empty_reply(&model);
                reply.stop_reason = "toolUse".into();
                reply.content.push(AssistantBlock::ToolCall {
                    id: id.clone(), name: "read".into(),
                    arguments: Map::from_iter([("file_path".into(), json!(format!("file{i}.log")))]), rest: Map::new(),
                });
                messages.push(Message::Assistant(reply));
                messages.push(Message::ToolResult(ToolResult {
                    tool_call_id: id, tool_name: "read".into(), is_error: false, details: None, timestamp: 1.0,
                    content: vec![ResultContent::Text { text: format!("log {i} 数据 0123456789\n").repeat(320) }],
                }));
            }
            let request = Request::new("sys", &messages, &[]);
            let build = || match api {
                Api::Completions => completions::request(&model, &request, None, "ua").0.body,
                Api::Responses => responses::request(&model, &request, None, "ua").0.body,
                Api::Anthropic => anthropic::request(&model, &request, None, &mut empty_reply(&model)).0.body,
            };
            let wire = build().to_string();
            let mut hash = DefaultHasher::new();
            wire.hash(&mut hash);
            let mut samples = [Duration::ZERO; 11];
            for sample in &mut samples {
                let start = Instant::now();
                for _ in 0..50 {
                    black_box(build());
                }
                *sample = start.elapsed() / 50;
            }
            samples.sort_unstable();
            eprintln!("{api:?}: {} bytes, hash {:016x}, median build {:?}", wire.len(), hash.finish(), samples[5]);
        }
    }

    #[test]
    fn words_http_errors_like_the_sdks() {
        assert_eq!(http_error(429, r#"{"error":{"message":"Rate limit reached","type":"rate_limit_error"}}"#), "429 Rate limit reached (rate_limit_error)");
        assert_eq!(http_error(400, ""), "400 status code (no body)");
        assert_eq!(http_error(502, "<html>bad gateway</html>"), "502 <html>bad gateway</html>");
    }

    #[test]
    fn ignores_retry_delays_no_duration_holds() {
        assert_eq!(retry_delay(Some("1500"), Some("9")), Some(Duration::from_millis(1500)));
        assert_eq!(retry_delay(None, Some(" 2 ")), Some(Duration::from_secs(2)));
        assert_eq!(retry_delay(Some("-5"), None), Some(Duration::ZERO));
        for value in ["inf", "-inf", "NaN", "1e30", "soon"] {
            assert_eq!(retry_delay(Some(value), Some(value)), None, "{value}");
        }
        assert_eq!(retry_delay(Some("inf"), Some("3")), Some(Duration::from_secs(3)));
    }

    #[test]
    fn fits_the_output_cap_after_a_compaction() {
        let model = Model {
            api: Api::Completions,
            id: "m".into(),
            provider: "p".into(),
            base_url: "http://127.0.0.1:1".into(),
            images: false,
            context_window: 32_000,
            max_tokens: 8000,
            reasoning: Reasoning::NONE,
            cost: Cost::default(),
            max_tokens_field: None,
        };
        let reply = |timestamp: f64, input: u64| {
            let mut reply = empty_reply(&model);
            reply.stop_reason = "stop".into();
            reply.timestamp = timestamp;
            reply.usage = usage(input, 0, 0, 0, None);
            reply.content = vec![AssistantBlock::Text { text: "ok".into(), text_signature: None, rest: Map::new() }];
            Message::Assistant(reply)
        };
        let user = |timestamp: f64, text: &str| Message::User { content: UserContent::Text(text.into()), timestamp };
        let system = "s".repeat(4000);
        // The provider's count already holds the system prompt.
        let before = [user(1.0, "hi"), reply(2.0, 20_000), user(3.0, "next")];
        assert_eq!(context_tokens(&before), (20_001, true));
        assert_eq!(max_tokens(&model, &Request::new(&system, &before, &[])), 32_000 - 20_001 - 4096);
        // A compaction summary, newer than the kept reply after it, makes that reply's count stale.
        let after = [user(10.0, "summary"), reply(2.0, 31_000), user(11.0, "next")];
        assert_eq!(context_tokens(&after), (2 + 1 + 1, false));
        assert_eq!(max_tokens(&model, &Request::new(&system, &after, &[])), 8000);
        // A reply after the summary counts again.
        let later = [user(10.0, "summary"), reply(12.0, 5000), user(13.0, "next")];
        assert_eq!(context_tokens(&later), (5001, true));
        // A model without a known window is not limited.
        let unknown = Model { context_window: 0, ..model.clone() };
        assert_eq!(max_tokens(&unknown, &Request::new(&system, &after, &[])), 8000);
    }

    #[test]
    fn previews_tool_arguments() {
        let preview = preview_arguments(r#"{"path": "src/a.rs", "content": "fn main() {\n"#);
        assert_eq!(preview.get("path"), Some(&json!("src/a.rs")));
        assert!(!preview.contains_key("content"));
    }

    #[tokio::test]
    async fn sse_keepalives_and_pings_do_not_bypass_idle_timeout() {
        struct NoopReader;
        impl Reader for NoopReader {
            fn event(&mut self, _name: &str, _data: &str, _output: &mut AssistantMessage, _emit: &mut dyn FnMut(Event, &AssistantMessage)) -> Result<(), String> {
                Ok(())
            }
            fn finish(&mut self, _output: &mut AssistantMessage, _emit: &mut dyn FnMut(Event, &AssistantMessage)) -> Result<(), String> {
                Ok(())
            }
        }
        let model = Model::from_setup(&test_support::setup(Api::Responses, "https://api.deepseek.com", "deepseek-flash"), 8000);
        let mut output = empty_reply(&model);
        let mut reader = NoopReader;
        let mut emit = |_: Event, _: &AssistantMessage| {};
        // Stream emits `: keep-alive` comments and `ping` events every 15ms forever; idle_timeout of 60ms must fire.
        let body = futures::stream::unfold(0u32, |n| async move {
            tokio::time::sleep(Duration::from_millis(15)).await;
            let chunk: Vec<u8> = if n % 2 == 0 {
                b": keep-alive\n\n".to_vec()
            } else {
                b"event: ping\ndata: {\"type\":\"ping\"}\n\n".to_vec()
            };
            Some((Ok::<Vec<u8>, String>(chunk), n + 1))
        });
        let err = read_sse_stream(Box::pin(body), &mut reader, &mut output, &mut emit, Duration::from_millis(60)).await.unwrap_err();
        output.stop_reason = "error".into();
        output.error_message = Some(err.clone());
        assert!(retryable(&output) || err.contains("超时"), "timeout error must be retryable: {err}");
    }

    #[test]
    fn replay_borrows_unchanged_history_and_omits_images_only_for_text_models() {
        let mut model = Model::from_setup(&test_support::setup(Api::Completions, "https://example.org/v1", "test"), 8000);
        let mut reply = empty_reply(&model);
        reply.stop_reason = "toolUse".into();
        reply.content.push(AssistantBlock::ToolCall { id: "call".into(), name: "read".into(), arguments: Map::new(), rest: Map::new() });
        let image = ResultContent::Image { data: "AA==".into(), mime_type: "image/png".into() };
        let text = ResultContent::Text { text: "middle".into() };
        let messages = vec![
            Message::User { content: UserContent::Parts(vec![Part::Image { data: "AA==".into(), mime_type: "image/png".into() }]), timestamp: 1.0 },
            Message::Assistant(reply),
            Message::ToolResult(ToolResult {
                tool_call_id: "call".into(), tool_name: "read".into(), timestamp: 3.0, is_error: false, details: None,
                content: vec![image.clone(), image.clone(), text.clone(), image],
            }),
            Message::user("next"),
        ];
        let normalize = |_: &str, _: &AssistantMessage| "renamed".to_owned();
        model.images = true;
        let vision = replay(&messages, &model, &normalize);
        assert_eq!(vision.len(), messages.len());
        assert!(vision.iter().all(|m| matches!(m, Cow::Borrowed(_))));
        model.images = false;
        model.id = "other".into();
        let plain = replay(&messages, &model, &normalize);
        assert_eq!(plain.len(), messages.len());
        assert!(matches!(plain[0].as_ref(), Message::User { content: UserContent::Parts(parts), .. } if parts == &[Part::Text("(image omitted: model does not support images)".into())]));
        let Message::ToolResult(output) = plain[2].as_ref() else { panic!() };
        let omitted = ResultContent::Text { text: "(tool image omitted: model does not support images)".into() };
        assert_eq!(output.tool_call_id, "renamed");
        assert_eq!(output.content, [omitted.clone(), text, omitted]);
        assert!(matches!(plain[3], Cow::Borrowed(_)));
        let incomplete = replay(&messages[..2], &model, &normalize);
        assert!(matches!(incomplete[2].as_ref(), Message::ToolResult(t) if t.is_error && t.tool_call_id == "renamed"));
    }

    #[test]
    fn replay_keeps_signed_or_redacted_blank_thinking_and_skips_empty_replies() {
        let model = Model::from_setup(&test_support::setup(Api::Anthropic, "https://example.org/v1", "test"), 8000);
        let mut reply = empty_reply(&model);
        reply.stop_reason = "stop".into();
        let blank = |signed, redacted| AssistantBlock::Thinking {
            thinking: "  ".into(), thinking_signature: signed, redacted, rest: Map::new(),
        };
        reply.content.push(blank(None, None));
        let empty = Message::Assistant(reply.clone());
        reply.content.push(blank(Some("sig".into()), None));
        reply.content.push(blank(None, Some(true)));
        let messages = [empty, Message::Assistant(reply)];
        let replayed = replay(&messages, &model, &|_, _| unreachable!());
        assert_eq!(replayed.len(), 1);
        let Message::Assistant(filtered) = replayed[0].as_ref() else { panic!() };
        assert_eq!(filtered.content, [blank(Some("sig".into()), None), blank(None, Some(true))]);
    }

    #[test]
    fn replay_strips_prior_turn_foreign_thinking_on_model_switch() {
        let old_model = Model::from_setup(&test_support::setup(Api::Completions, "https://old.example/v1", "old-m"), 8000);
        let new_model = Model::from_setup(&test_support::setup(Api::Responses, "https://new.example/v1", "new-m"), 8000);
        let make_reply = |think: &str, text: &str| {
            let mut reply = empty_reply(&old_model);
            reply.stop_reason = "stop".into();
            reply.content = vec![
                AssistantBlock::Thinking { thinking: think.into(), thinking_signature: Some("reasoning_content".into()), redacted: None, rest: Map::new() },
                AssistantBlock::Text { text: text.into(), text_signature: None, rest: Map::new() },
            ];
            Message::Assistant(reply)
        };
        let messages = vec![
            Message::user("turn 1"),
            make_reply("stale foreign thought", "answer 1"),
            Message::user("turn 2"),
            make_reply("current foreign thought", "answer 2"),
        ];
        let replayed = replay(&messages, &new_model, &|id, _| id.to_owned());
        let Message::Assistant(first) = replayed[1].as_ref() else { panic!() };
        assert_eq!(first.content.len(), 1);
        assert!(matches!(&first.content[0], AssistantBlock::Text { text, .. } if text == "answer 1"));
        let Message::Assistant(second) = replayed[3].as_ref() else { panic!() };
        assert_eq!(second.content.len(), 2, "current-turn foreign thinking stays when switching mid-turn");
    }
}
