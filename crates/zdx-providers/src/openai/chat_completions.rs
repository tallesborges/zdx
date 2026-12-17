//! OpenAI-compatible Chat Completions helpers.

use std::collections::{HashMap, VecDeque};
use std::pin::Pin;

use anyhow::Result;
use eventsource_stream::{EventStream, Eventsource};
use futures_util::Stream;
use reqwest::header::{HeaderMap, HeaderValue};
use serde::Serialize;
use serde_json::Value;
use zdx_types::{ToolDefinition, ToolResult};

use crate::debug_metrics::maybe_wrap_with_metrics;
use crate::shared::classify_reqwest_error;
use crate::{
    ChatContentBlock, ChatMessage, ContentBlockType, DebugTrace, MessageContent, ProviderError,
    ProviderErrorKind, ProviderResult, ProviderStream, StreamEvent, Usage,
    error_message_from_payload, map_event_stream_error, wrap_stream,
};

const CHAT_COMPLETIONS_PATH: &str = "/chat/completions";

/// OpenAI-compatible chat completions configuration.
#[derive(Debug, Clone)]
pub struct OpenAIChatCompletionsConfig {
    pub api_key: String,
    pub base_url: String,
    pub model: String,
    pub max_tokens: Option<u32>,
    pub max_completion_tokens: Option<u32>,
    pub reasoning_effort: Option<String>,
    pub prompt_cache_key: Option<String>,
    pub extra_headers: HeaderMap,
    pub include_usage: bool,
    pub include_reasoning_content: bool,
    pub replay_historical_tool_turns: bool,
    pub thinking: Option<ThinkingConfig>,
}

/// How replayed reasoning is written into an assistant message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReasoningReplayWire {
    /// A `reasoning_content` string next to `content` (`DeepSeek`, Kimi, `MiMo`, ...).
    #[default]
    ReasoningContent,
    /// A `thinking` chunk first in a `content` array (Mistral). Mistral
    /// rejects unknown message fields, so `reasoning_content` is never sent.
    ThinkingChunk,
}

/// OpenAI-compatible chat completions client.
pub struct OpenAIChatCompletionsClient {
    config: OpenAIChatCompletionsConfig,
    extra_body: HashMap<String, Value>,
    reasoning_wire: ReasoningReplayWire,
    http: reqwest::Client,
}

impl OpenAIChatCompletionsClient {
    /// The base URL requests go to.
    pub fn base_url(&self) -> String {
        self.config.base_url.clone()
    }

    pub fn new(config: OpenAIChatCompletionsConfig) -> Self {
        Self::with_extra_body(config, HashMap::new())
    }

    pub fn with_extra_body(
        config: OpenAIChatCompletionsConfig,
        extra_body: HashMap<String, Value>,
    ) -> Self {
        Self {
            config,
            extra_body,
            reasoning_wire: ReasoningReplayWire::default(),
            http: crate::shared::streaming_http_client(),
        }
    }

    /// Sets how replayed reasoning is written into assistant messages.
    #[must_use]
    pub fn with_reasoning_wire(mut self, wire: ReasoningReplayWire) -> Self {
        self.reasoning_wire = wire;
        self
    }

    #[cfg(test)]
    pub(crate) fn replays_historical_tool_turns(&self) -> bool {
        self.config.replay_historical_tool_turns
    }

    /// The request body this client sends for `messages` (no tools, no system).
    #[cfg(test)]
    pub(crate) fn request_json_for_test(&self, messages: &[ChatMessage]) -> Value {
        serde_json::to_value(ChatCompletionRequest::build(
            &self.config,
            &self.extra_body,
            self.reasoning_wire,
            messages,
            &[],
            None,
        ))
        .expect("chat completions request should serialize")
    }

    ///
    /// # Errors
    /// Returns an error if the operation fails.
    pub async fn send_messages_stream(
        &self,
        messages: &[ChatMessage],
        tools: &[ToolDefinition],
        system: Option<&str>,
    ) -> Result<ProviderStream> {
        self.send_messages_stream_with(
            "chat-completions",
            &self.config.api_key,
            &HeaderMap::new(),
            messages,
            tools,
            system,
        )
        .await
    }

    /// Sends with a per-request bearer token and headers, for proxies whose
    /// token rotates (GitHub Copilot). `request_headers` are applied last and
    /// replace any header of the same name.
    ///
    /// # Errors
    /// Returns an error if the request cannot be built or fails.
    pub async fn send_messages_stream_with(
        &self,
        client_label: &str,
        api_key: &str,
        request_headers: &HeaderMap,
        messages: &[ChatMessage],
        tools: &[ToolDefinition],
        system: Option<&str>,
    ) -> Result<ProviderStream> {
        let request = ChatCompletionRequest::build(
            &self.config,
            &self.extra_body,
            self.reasoning_wire,
            messages,
            tools,
            system,
        );
        let trace =
            DebugTrace::from_env(&self.config.model, self.config.prompt_cache_key.as_deref());

        let url = format!("{}{}", self.config.base_url, CHAT_COMPLETIONS_PATH);
        let mut headers = build_headers(api_key, &self.config.extra_headers)?;
        for (name, value) in request_headers {
            headers.insert(name, value.clone());
        }
        crate::shared::log_request(client_label, &url);

        let response = if let Some(trace) = &trace {
            let body = serde_json::to_vec(&request)?;
            trace.write_request(&body);
            self.http
                .post(&url)
                .headers(headers)
                .body(body)
                .send()
                .await
                .map_err(|e| classify_reqwest_error(&e))?
        } else {
            self.http
                .post(&url)
                .headers(headers)
                .json(&request)
                .send()
                .await
                .map_err(|e| classify_reqwest_error(&e))?
        };

        let response = crate::shared::check_response_status(client_label, response).await?;

        let byte_stream = wrap_stream(trace, response.bytes_stream());
        let event_stream = ChatCompletionsSseParser::new(byte_stream, self.config.model.clone());
        Ok(maybe_wrap_with_metrics(event_stream))
    }
}

fn build_headers(api_key: &str, extra_headers: &HeaderMap) -> anyhow::Result<HeaderMap> {
    let mut headers = HeaderMap::new();
    headers.insert(
        "Authorization",
        crate::shared::header_value("API key", &format!("Bearer {api_key}"))?,
    );
    headers.insert("accept", HeaderValue::from_static("text/event-stream"));
    headers.insert("content-type", HeaderValue::from_static("application/json"));
    headers.insert(
        "user-agent",
        HeaderValue::from_static(crate::shared::USER_AGENT),
    );

    for (name, value) in extra_headers {
        headers.insert(name, value.clone());
    }

    Ok(headers)
}

#[derive(Debug, Serialize)]
struct ChatCompletionRequest {
    model: String,
    stream: bool,
    messages: Vec<ChatCompletionMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<ChatToolDefinition>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_completion_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream_options: Option<StreamOptions>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning: Option<ReasoningConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<ThinkingConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    prompt_cache_key: Option<String>,
    #[serde(flatten)]
    extra_body: HashMap<String, Value>,
}

#[derive(Debug, Serialize)]
struct ReasoningConfig {
    effort: String,
}

#[derive(Debug, Serialize, Clone)]
pub struct ThinkingConfig {
    #[serde(rename = "type")]
    pub kind: String,
}

impl From<bool> for ThinkingConfig {
    fn from(enabled: bool) -> Self {
        if enabled {
            Self {
                kind: "enabled".to_string(),
            }
        } else {
            Self {
                kind: "disabled".to_string(),
            }
        }
    }
}

#[derive(Debug, Serialize)]
struct StreamOptions {
    include_usage: bool,
}

#[derive(Debug, Serialize)]
struct ChatCompletionMessage {
    role: String,
    // NOTE: We intentionally do NOT use skip_serializing_if here.
    // Prefix caching requires byte-for-byte alignment of the full context.
    // If content is None, we must serialize it as "content":null, not omit it.
    content: Option<ChatMessageContent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_calls: Option<Vec<ChatToolCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<String>,
}

/// Message content - either a simple string or an array of content parts.
#[derive(Debug, Serialize)]
#[serde(untagged)]
enum ChatMessageContent {
    /// Simple text content (serializes as a string)
    Text(String),
    /// Multi-part content with text and images (serializes as an array)
    Parts(Vec<ChatContentPart>),
}

/// Content part for multi-part messages.
#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ChatContentPart {
    /// Text content part
    Text { text: String },
    /// Image URL content part (supports both URLs and base64 data URLs)
    ImageUrl { image_url: ImageUrlData },
    /// Mistral thinking chunk; `thinking` holds `Text` parts.
    Thinking { thinking: Vec<ChatContentPart> },
}

/// Image URL data structure.
#[derive(Debug, Serialize)]
struct ImageUrlData {
    url: String,
}

#[derive(Debug, Serialize)]
struct ChatToolCall {
    id: String,
    #[serde(rename = "type")]
    tool_type: &'static str,
    function: ChatToolCallFunction,
}

#[derive(Debug, Serialize)]
struct ChatToolCallFunction {
    name: String,
    arguments: String,
}

#[derive(Debug, Serialize)]
struct ChatToolDefinition {
    #[serde(rename = "type")]
    tool_type: &'static str,
    function: ChatToolFunction,
}

#[derive(Debug, Serialize)]
struct ChatToolFunction {
    name: String,
    description: String,
    parameters: serde_json::Value,
}

impl From<&ToolDefinition> for ChatToolDefinition {
    fn from(tool: &ToolDefinition) -> Self {
        // Use lowercase tool names for OpenAI-compatible chat completions.
        let tool = tool.with_lowercase_name();
        let description = tool
            .description_for_wire(str::to_ascii_lowercase)
            .into_owned();
        Self {
            tool_type: "function",
            function: ChatToolFunction {
                name: tool.name,
                description,
                parameters: tool.input_schema,
            },
        }
    }
}

impl ChatCompletionRequest {
    #[cfg(test)]
    fn new(
        config: &OpenAIChatCompletionsConfig,
        extra_body: &HashMap<String, Value>,
        messages: &[ChatMessage],
        tools: &[ToolDefinition],
        system: Option<&str>,
    ) -> Self {
        Self::build(
            config,
            extra_body,
            ReasoningReplayWire::default(),
            messages,
            tools,
            system,
        )
    }

    fn build(
        config: &OpenAIChatCompletionsConfig,
        extra_body: &HashMap<String, Value>,
        reasoning_wire: ReasoningReplayWire,
        messages: &[ChatMessage],
        tools: &[ToolDefinition],
        system: Option<&str>,
    ) -> Self {
        let mut out_messages = Vec::new();
        push_system_message(system, &mut out_messages);
        // Most backends need only the in-flight turn; MiMo also validates every
        // reasoning block from historical turns that used tools.
        let replay = zdx_types::ReasoningReplay::for_messages(messages);
        let historical_tool_turns = (config.replay_historical_tool_turns
            && config.include_reasoning_content)
            .then(|| tool_call_turn_replay(messages));
        for (index, msg) in messages.iter().enumerate() {
            let replay_reasoning = replay.allows(index, msg)
                || historical_tool_turns
                    .as_ref()
                    .is_some_and(|turns| turns[index]);
            append_chat_message(
                config,
                reasoning_wire,
                msg,
                &mut out_messages,
                replay_reasoning,
            );
        }

        Self {
            model: config.model.clone(),
            stream: true,
            messages: out_messages,
            tools: (!tools.is_empty())
                .then(|| tools.iter().map(ChatToolDefinition::from).collect()),
            max_tokens: config.max_tokens,
            max_completion_tokens: config.max_completion_tokens,
            stream_options: config.include_usage.then_some(StreamOptions {
                include_usage: true,
            }),
            reasoning: config
                .reasoning_effort
                .clone()
                .map(|effort| ReasoningConfig { effort }),
            thinking: config.thinking.clone(),
            prompt_cache_key: config.prompt_cache_key.clone(),
            extra_body: extra_body.clone(),
        }
    }
}

#[cfg(test)]
pub(crate) fn request_json_for_test(
    config: &OpenAIChatCompletionsConfig,
    messages: &[ChatMessage],
) -> Value {
    serde_json::to_value(ChatCompletionRequest::new(
        config,
        &HashMap::new(),
        messages,
        &[],
        None,
    ))
    .expect("chat completions request should serialize")
}

fn tool_call_turn_replay(messages: &[ChatMessage]) -> Vec<bool> {
    let mut replay = vec![false; messages.len()];
    let mut turn_start = 0;
    let mut turn_has_tool_call = false;

    for (index, message) in messages.iter().enumerate() {
        if index > turn_start && message.starts_turn() {
            if turn_has_tool_call {
                replay[turn_start..index].fill(true);
            }
            turn_start = index;
            turn_has_tool_call = false;
        }

        if let MessageContent::Blocks(blocks) = &message.content
            && blocks
                .iter()
                .any(|block| matches!(block, ChatContentBlock::ToolUse { .. }))
        {
            turn_has_tool_call = true;
        }
    }

    if turn_has_tool_call {
        replay[turn_start..].fill(true);
    }

    replay
}

fn push_system_message(system: Option<&str>, out_messages: &mut Vec<ChatCompletionMessage>) {
    if let Some(prompt) = system
        && !prompt.trim().is_empty()
    {
        out_messages.push(simple_message(
            "system",
            ChatMessageContent::Text(prompt.to_string()),
        ));
    }
}

fn append_chat_message(
    config: &OpenAIChatCompletionsConfig,
    reasoning_wire: ReasoningReplayWire,
    msg: &ChatMessage,
    out_messages: &mut Vec<ChatCompletionMessage>,
    replay_reasoning: bool,
) {
    match (&msg.role[..], &msg.content) {
        ("user", MessageContent::Text(text)) => {
            out_messages.push(simple_message(
                "user",
                ChatMessageContent::Text(text.clone()),
            ));
        }
        ("assistant", MessageContent::Text(text)) => {
            out_messages.push(simple_message(
                "assistant",
                ChatMessageContent::Text(text.clone()),
            ));
        }
        ("assistant", MessageContent::Blocks(blocks)) => {
            if let Some(message) = assistant_blocks_message(
                blocks,
                config.include_reasoning_content,
                replay_reasoning,
                reasoning_wire,
            ) {
                out_messages.push(message);
            }
        }
        ("user", MessageContent::Blocks(blocks)) => {
            out_messages.extend(user_blocks_messages(blocks));
        }
        _ => {}
    }
}

fn simple_message(role: &str, content: ChatMessageContent) -> ChatCompletionMessage {
    ChatCompletionMessage {
        role: role.to_string(),
        content: Some(content),
        reasoning_content: None,
        tool_calls: None,
        tool_call_id: None,
    }
}

fn assistant_blocks_message(
    blocks: &[ChatContentBlock],
    include_reasoning_content: bool,
    replay_reasoning: bool,
    reasoning_wire: ReasoningReplayWire,
) -> Option<ChatCompletionMessage> {
    let mut text = String::new();
    let mut reasoning_content = String::new();
    let mut tool_calls = Vec::new();

    for block in blocks {
        match block {
            ChatContentBlock::Text { text: value, .. } => text.push_str(value),
            ChatContentBlock::ToolUse {
                id, name, input, ..
            } => {
                let arguments = serde_json::to_string(input).unwrap_or_else(|_| "{}".to_string());
                tool_calls.push(ChatToolCall {
                    id: id.clone(),
                    tool_type: "function",
                    function: ChatToolCallFunction {
                        name: name.clone(),
                        arguments,
                    },
                });
            }
            ChatContentBlock::Reasoning(reasoning) => {
                if include_reasoning_content
                    && replay_reasoning
                    && let Some(text) = &reasoning.text
                {
                    reasoning_content.push_str(text);
                }
            }
            ChatContentBlock::ToolResult(_) | ChatContentBlock::Image { .. } => {}
        }
    }

    if text.is_empty() && tool_calls.is_empty() && reasoning_content.is_empty() {
        return None;
    }

    let has_tool_calls = !tool_calls.is_empty();

    if reasoning_wire == ReasoningReplayWire::ThinkingChunk {
        return Some(ChatCompletionMessage {
            role: "assistant".to_string(),
            content: thinking_chunk_content(reasoning_content, text),
            reasoning_content: None,
            tool_calls: has_tool_calls.then_some(tool_calls),
            tool_call_id: None,
        });
    }
    // DeepSeek, Moonshot/Kimi, and MiMo require `reasoning_content` to be present
    // on assistant tool-call messages when thinking is enabled — otherwise they
    // reject the next turn with HTTP 400. MiMo additionally receives the full
    // reasoning for every assistant message in historical turns that used a
    // tool. Emit an empty string when no captured text is available.
    let reasoning_content =
        if include_reasoning_content && (has_tool_calls || !reasoning_content.is_empty()) {
            Some(reasoning_content)
        } else {
            None
        };
    let content = if !text.is_empty() || (!has_tool_calls && reasoning_content.is_some()) {
        Some(ChatMessageContent::Text(text))
    } else {
        None
    };

    Some(ChatCompletionMessage {
        role: "assistant".to_string(),
        content,
        reasoning_content,
        tool_calls: has_tool_calls.then_some(tool_calls),
        tool_call_id: None,
    })
}

/// Assistant `content` for the thinking-chunk wire: a plain string without
/// reasoning (the shape earlier turns keep), otherwise `[thinking, text]`.
fn thinking_chunk_content(reasoning: String, text: String) -> Option<ChatMessageContent> {
    if reasoning.is_empty() {
        return (!text.is_empty()).then_some(ChatMessageContent::Text(text));
    }
    let mut parts = vec![ChatContentPart::Thinking {
        thinking: vec![ChatContentPart::Text { text: reasoning }],
    }];
    if !text.is_empty() {
        parts.push(ChatContentPart::Text { text });
    }
    Some(ChatMessageContent::Parts(parts))
}

fn user_blocks_messages(blocks: &[ChatContentBlock]) -> Vec<ChatCompletionMessage> {
    let mut messages = Vec::new();
    let mut content_parts = Vec::new();
    let mut tool_results: Vec<&ToolResult> = Vec::new();

    for block in blocks {
        match block {
            ChatContentBlock::Text { text: value, .. } => {
                content_parts.push(ChatContentPart::Text {
                    text: value.clone(),
                });
            }
            ChatContentBlock::Image { mime_type, data } => {
                let url = format!("data:{mime_type};base64,{data}");
                content_parts.push(ChatContentPart::ImageUrl {
                    image_url: ImageUrlData { url },
                });
            }
            ChatContentBlock::ToolResult(result) => tool_results.push(result),
            _ => {}
        }
    }

    let mut tool_images = Vec::new();
    for result in tool_results {
        let (text, image) = crate::shared::extract_tool_result_with_image(&result.content);
        messages.push(ChatCompletionMessage {
            role: "tool".to_string(),
            content: Some(ChatMessageContent::Text(text)),
            reasoning_content: None,
            tool_calls: None,
            tool_call_id: Some(result.tool_use_id.clone()),
        });

        if let Some((mime_type, data)) = image {
            let url = format!("data:{mime_type};base64,{data}");
            tool_images.push(ChatContentPart::ImageUrl {
                image_url: ImageUrlData { url },
            });
        }
    }

    content_parts.extend(tool_images);

    if !content_parts.is_empty() {
        messages.push(simple_message(
            "user",
            collapse_user_content_parts(content_parts),
        ));
    }

    messages
}

fn collapse_user_content_parts(content_parts: Vec<ChatContentPart>) -> ChatMessageContent {
    let has_images = content_parts
        .iter()
        .any(|part| matches!(part, ChatContentPart::ImageUrl { .. }));
    if has_images {
        return ChatMessageContent::Parts(content_parts);
    }

    let mut text_parts = content_parts.iter().filter_map(|part| match part {
        ChatContentPart::Text { text } => Some(text.as_str()),
        ChatContentPart::ImageUrl { .. } | ChatContentPart::Thinking { .. } => None,
    });
    let Some(first) = text_parts.next() else {
        return ChatMessageContent::Parts(content_parts);
    };
    let Some(second) = text_parts.next() else {
        return ChatMessageContent::Text(first.to_string());
    };

    let mut combined = String::with_capacity(first.len() + second.len());
    combined.push_str(first);
    combined.push_str(second);
    for text in text_parts {
        combined.push_str(text);
    }
    ChatMessageContent::Text(combined)
}

#[derive(Debug)]
struct ToolCallState {
    stream_index: usize,
}

struct SseTerminatedStream<S> {
    inner: S,
    emitted_terminator: bool,
}

impl<S> SseTerminatedStream<S> {
    fn new(inner: S) -> Self {
        Self {
            inner,
            emitted_terminator: false,
        }
    }
}

impl<S, E> Stream for SseTerminatedStream<S>
where
    S: Stream<Item = std::result::Result<bytes::Bytes, E>> + Unpin,
{
    type Item = std::result::Result<bytes::Bytes, E>;

    fn poll_next(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        use std::task::Poll;

        if self.emitted_terminator {
            return Poll::Ready(None);
        }

        match Pin::new(&mut self.inner).poll_next(cx) {
            Poll::Ready(Some(item)) => Poll::Ready(Some(item)),
            Poll::Ready(None) => {
                self.emitted_terminator = true;
                Poll::Ready(Some(Ok(bytes::Bytes::from_static(b"\n\n"))))
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

/// SSE parser for OpenAI-compatible chat completions.
struct ChatCompletionsSseParser<S> {
    inner: EventStream<SseTerminatedStream<S>>,
    model: String,
    pending: VecDeque<StreamEvent>,
    next_index: usize,
    text_index: Option<usize>,
    reasoning_index: Option<usize>,
    reasoning_details_snapshot: String,
    saw_tool: bool,
    tool_calls: HashMap<u32, ToolCallState>,
    final_usage: Option<Usage>,
    final_finish_reason: Option<String>,
    emitted_done: bool,
}

impl<S> ChatCompletionsSseParser<S> {
    fn new<E>(stream: S, model: String) -> Self
    where
        S: Stream<Item = std::result::Result<bytes::Bytes, E>> + Unpin,
    {
        Self {
            inner: SseTerminatedStream::new(stream).eventsource(),
            model,
            pending: VecDeque::new(),
            next_index: 0,
            text_index: None,
            reasoning_index: None,
            reasoning_details_snapshot: String::new(),
            saw_tool: false,
            tool_calls: HashMap::new(),
            final_usage: None,
            final_finish_reason: None,
            emitted_done: false,
        }
    }

    fn ensure_reasoning_block(&mut self) -> usize {
        if let Some(index) = self.reasoning_index {
            return index;
        }

        let index = self.next_index;
        self.next_index += 1;
        self.reasoning_index = Some(index);
        self.pending.push_back(StreamEvent::ContentBlockStart {
            index,
            block_type: ContentBlockType::Reasoning,
            id: None,
            name: None,
            data: None,
            id_origin: None,
        });
        index
    }

    fn emit_reasoning_delta(&mut self, reasoning: &str) {
        if reasoning.is_empty() {
            return;
        }
        let index = self.ensure_reasoning_block();
        self.pending.push_back(StreamEvent::ReasoningDelta {
            index,
            reasoning: reasoning.to_string(),
        });
    }

    /// Normalizes a `reasoning_details` array into the text not yet seen, advancing
    /// the snapshot. Providers send either incremental deltas or cumulative
    /// snapshots there; both collapse to incremental text here.
    fn normalize_reasoning_details(&mut self, value: &Value) -> String {
        let Some(details) = value.get("reasoning_details").and_then(|v| v.as_array()) else {
            return String::new();
        };

        let mut incremental = String::new();
        for detail in details {
            if let Some(text) = detail.get("text").and_then(|v| v.as_str())
                && !text.is_empty()
            {
                if let Some(delta) = text.strip_prefix(&self.reasoning_details_snapshot) {
                    self.reasoning_details_snapshot = text.to_string();
                    incremental.push_str(delta);
                } else {
                    self.reasoning_details_snapshot.push_str(text);
                    incremental.push_str(text);
                }
            }
        }
        incremental
    }

    /// Emit completion events. Called either when we have both `finish_reason` + usage,
    /// or when the stream ends (force=true).
    fn emit_completion_if_pending(&mut self, force: bool) {
        if self.emitted_done {
            return;
        }

        // In normal mode, require finish_reason. In force mode (stream end), emit anyway.
        let reason = match &self.final_finish_reason {
            Some(r) => r.clone(),
            None if force => "stop".to_string(), // Default stop reason on stream end
            None => return,
        };

        self.emitted_done = true;

        let mut open_indices: Vec<usize> = self
            .tool_calls
            .values()
            .map(|state| state.stream_index)
            .collect();
        open_indices.extend(self.text_index.take());
        open_indices.extend(self.reasoning_index.take());
        open_indices.sort_unstable();
        for index in open_indices {
            self.pending.push_back(StreamEvent::ContentBlockCompleted {
                index,
                signature: None,
            });
        }

        let usage = self.final_usage.clone().unwrap_or_default();
        let stop_reason = if self.saw_tool || reason == "tool_calls" {
            Some("tool_use".to_string())
        } else {
            Some(map_finish_reason(&reason))
        };

        self.pending.push_back(StreamEvent::MessageStart {
            model: self.model.clone(),
            usage: usage.clone(),
        });
        self.pending.push_back(StreamEvent::MessageDelta {
            stop_reason,
            usage: Some(usage.into()),
        });
        self.pending.push_back(StreamEvent::MessageCompleted);
    }

    fn handle_event_data(&mut self, data: &str) -> ProviderResult<()> {
        let trimmed = data.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        if trimmed == "[DONE]" {
            self.emit_completion_if_pending(true);
            return Ok(());
        }

        let value = serde_json::from_str::<Value>(trimmed).map_err(|err| {
            ProviderError::new(
                ProviderErrorKind::Parse,
                format!("Failed to parse SSE JSON: {err}"),
            )
        })?;
        self.handle_chunk(&value);
        Ok(())
    }
    fn handle_chunk(&mut self, value: &Value) {
        // Handle errors first - these are terminal, no completion should follow
        if let Some(error) = value.get("error") {
            let error_type = ["code", "type"]
                .iter()
                .find_map(|key| error.get(key).and_then(Value::as_str))
                .unwrap_or("error")
                .to_string();
            let message = error_message_from_payload(error, &["message"]);
            self.pending.push_back(StreamEvent::Error {
                error_type,
                message,
            });
            // Mark as done to prevent completion events after error
            self.emitted_done = true;
            return;
        }

        // Parse choices first (may be absent in usage-only chunks)
        let first_choice = value
            .get("choices")
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.first());

        if let Some(choice) = first_choice {
            // Extract finish_reason if present
            if let Some(finish_reason) = choice.get("finish_reason").and_then(|v| v.as_str()) {
                self.final_finish_reason = Some(finish_reason.to_string());
            }

            if let Some(delta) = choice.get("delta") {
                self.process_delta_reasoning(delta);
            }

            // MiniMax may send reasoning_details directly on choice (not only delta).
            let choice_details = self.normalize_reasoning_details(choice);
            self.emit_reasoning_delta(&choice_details);

            // Also check message level (some providers send final chunk with message instead of delta)
            if let Some(message) = choice.get("message") {
                let message_details = self.normalize_reasoning_details(message);
                self.emit_reasoning_delta(&message_details);
            }

            if let Some(delta) = choice.get("delta") {
                self.process_delta_content(delta);
            }
        }

        // Parse usage (can arrive in any chunk, often in a separate final chunk)
        // Check root level first (standard OpenAI), then choice level (Moonshot/Kimi)
        let usage_value = value
            .get("usage")
            .or_else(|| first_choice.and_then(|choice| choice.get("usage")));
        if let Some(usage) = usage_value {
            self.final_usage = Some(parse_usage(usage));

            // Some providers (e.g., MiMo/OpenAI) send a usage-only chunk with empty choices.
            // Treat this as end-of-stream and emit completion using the latest usage.
            let choices_empty = value
                .get("choices")
                .and_then(|v| v.as_array())
                .is_some_and(std::vec::Vec::is_empty);
            if choices_empty && !self.emitted_done {
                self.emit_completion_if_pending(true);
            }
        }
    }

    fn process_delta_reasoning(&mut self, delta: &Value) {
        // Handle reasoning content (Moonshot/Kimi, StepFun and other OpenAI-compatible
        // providers). Reasoning arrives as a scalar field, as `reasoning_details`
        // (MiniMax), or, on OpenRouter-backed proxies, as both carrying the same text,
        // so each distinct representation is emitted once.
        let scalar_reasoning = ["reasoning_content", "reasoning"]
            .into_iter()
            .filter_map(|key| delta.get(key).and_then(|v| v.as_str()))
            .find(|text| !text.is_empty())
            .unwrap_or_default()
            .to_string();
        let detail_reasoning = self.normalize_reasoning_details(delta);

        self.emit_reasoning_delta(&scalar_reasoning);
        if detail_reasoning != scalar_reasoning {
            self.emit_reasoning_delta(&detail_reasoning);
        }
    }

    fn emit_text_delta(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let index = if let Some(index) = self.text_index {
            index
        } else {
            let index = self.next_index;
            self.next_index += 1;
            self.text_index = Some(index);
            self.pending.push_back(StreamEvent::ContentBlockStart {
                index,
                block_type: ContentBlockType::Text,
                id: None,
                name: None,
                data: None,
                id_origin: None,
            });
            index
        };
        self.pending.push_back(StreamEvent::TextDelta {
            index,
            text: text.to_string(),
        });
    }

    fn process_delta_content(&mut self, delta: &Value) {
        match delta.get("content") {
            Some(Value::String(text)) => self.emit_text_delta(text),
            // Mistral streams reasoning as a chunk list: `thinking` chunks,
            // then one list with the closing `thinking` and the first `text`
            // chunk, then plain strings.
            Some(Value::Array(chunks)) => {
                for chunk in chunks {
                    match chunk.get("type").and_then(Value::as_str) {
                        Some("thinking") => {
                            let thinking = thinking_chunk_text(chunk);
                            self.emit_reasoning_delta(&thinking);
                        }
                        Some("text") => {
                            if let Some(text) = chunk.get("text").and_then(Value::as_str) {
                                self.emit_text_delta(text);
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }

        // Handle tool calls
        if let Some(tool_calls) = delta.get("tool_calls").and_then(|v| v.as_array()) {
            for tool_call in tool_calls {
                let idx = u32::try_from(
                    tool_call
                        .get("index")
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or(0),
                )
                .unwrap_or(u32::MAX);
                let id = tool_call.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let function = tool_call.get("function").unwrap_or(&Value::Null);
                let name = function.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let args = function
                    .get("arguments")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");

                // Skip tool calls with empty name only if we haven't seen this index before.
                // In normal streaming, name appears only in the first delta; later deltas
                // carry only arguments with empty name. We must process those for existing entries.
                if name.is_empty() && !self.tool_calls.contains_key(&idx) {
                    continue;
                }

                let entry = self.tool_calls.entry(idx).or_insert_with(|| {
                    let stream_index = self.next_index;
                    self.next_index += 1;
                    let tool_id = if id.is_empty() {
                        format!("toolcall-{idx}")
                    } else {
                        id.to_string()
                    };
                    self.saw_tool = true;
                    self.pending.push_back(StreamEvent::ContentBlockStart {
                        index: stream_index,
                        block_type: ContentBlockType::ToolUse,
                        id: Some(tool_id.clone()),
                        name: Some(name.to_string()),
                        data: None,
                        id_origin: None,
                    });
                    ToolCallState { stream_index }
                });

                if !args.is_empty() {
                    self.pending.push_back(StreamEvent::InputJsonDelta {
                        index: entry.stream_index,
                        partial_json: args.to_string(),
                    });
                }
            }
        }
    }
}

impl<S, E> Stream for ChatCompletionsSseParser<S>
where
    S: Stream<Item = std::result::Result<bytes::Bytes, E>> + Unpin,
    E: std::error::Error + Send + Sync + 'static,
{
    type Item = ProviderResult<StreamEvent>;

    fn poll_next(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        use std::task::Poll;

        loop {
            if let Some(event) = self.pending.pop_front() {
                return Poll::Ready(Some(Ok(event)));
            }

            let inner = Pin::new(&mut self.inner);
            match inner.poll_next(cx) {
                Poll::Ready(Some(Ok(event))) => {
                    if let Err(err) = self.handle_event_data(&event.data) {
                        return Poll::Ready(Some(Err(err)));
                    }
                }
                Poll::Ready(Some(Err(e))) => {
                    return Poll::Ready(Some(Err(map_event_stream_error(e))));
                }
                Poll::Ready(None) => {
                    // Stream ended - force emit completion if we haven't yet
                    // (handles providers that don't send usage data or finish_reason)
                    self.emit_completion_if_pending(true);
                    if let Some(event) = self.pending.pop_front() {
                        return Poll::Ready(Some(Ok(event)));
                    }
                    return Poll::Ready(None);
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

/// Text of a Mistral `thinking` chunk, whose `thinking` field is a list of
/// text chunks (other chunk kinds, such as tool references, carry no text).
fn thinking_chunk_text(chunk: &Value) -> String {
    match chunk.get("thinking") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter(|part| part.get("type").and_then(Value::as_str).unwrap_or("text") == "text")
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect(),
        _ => String::new(),
    }
}

fn map_finish_reason(reason: &str) -> String {
    match reason {
        "length" => "max_tokens".to_string(),
        "content_filter" => "error".to_string(),
        other => other.to_string(),
    }
}

/// Parse usage from a JSON value.
/// Handles both standard `OpenAI` format and provider-specific variations (e.g., Moonshot/Kimi's `cached_tokens`).
fn parse_usage(usage: &Value) -> Usage {
    let prompt_tokens = usage
        .get("prompt_tokens")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let completion_tokens = usage
        .get("completion_tokens")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);

    // Parse cached tokens - different providers use different field names:
    // - `cached_tokens` (Moonshot/Kimi)
    // - `prompt_tokens_details.cached_tokens` (OpenAI)
    let cached_tokens = usage
        .get("cached_tokens")
        .and_then(serde_json::Value::as_u64)
        .or_else(|| {
            usage
                .get("prompt_tokens_details")
                .and_then(|d| d.get("cached_tokens"))
                .and_then(serde_json::Value::as_u64)
        })
        .unwrap_or(0);

    // prompt_tokens includes cached tokens for OpenAI-compatible APIs.
    // Convert to non-cached input tokens to avoid double-counting in cost.
    let non_cached_input = prompt_tokens.saturating_sub(cached_tokens);

    Usage {
        input_tokens: non_cached_input,
        output_tokens: completion_tokens,
        cache_read_input_tokens: cached_tokens,
        cache_creation_input_tokens: 0,
        cache_read_reported: None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use reqwest::header::HeaderMap;
    use serde_json::json;

    use super::{
        ChatCompletionRequest, ChatCompletionsSseParser, ContentBlockType,
        OpenAIChatCompletionsConfig, StreamEvent, ThinkingConfig, parse_usage,
        tool_call_turn_replay,
    };

    /// Tool references render as the declared lowercase names.
    #[test]
    fn tool_refs_render_as_declared_names() {
        let tools = crate::tool_names::ToolNames::tool_ref_fixture();
        let declared: Vec<serde_json::Value> = tools
            .iter()
            .map(|tool| serde_json::to_value(super::ChatToolDefinition::from(tool)).unwrap())
            .collect();
        assert_eq!(declared[1]["function"]["name"], "edit");
        assert_eq!(declared[2]["function"]["name"], "apply_patch");
        assert_eq!(
            declared[0]["function"]["description"],
            "Use edit or apply_patch."
        );
        assert_eq!(
            declared[3]["function"]["description"],
            crate::tool_names::LITERAL_REF_TEXT
        );
    }

    #[test]
    fn test_stream_error_uses_type_when_code_is_not_a_string() {
        let stream =
            futures_util::stream::empty::<std::result::Result<bytes::Bytes, std::io::Error>>();
        let mut parser = ChatCompletionsSseParser::new(stream, "test-model".to_string());

        parser.handle_chunk(&json!({
            "error": {
                "code": null,
                "type": "overloaded_error",
                "message": "busy"
            }
        }));

        assert!(matches!(
            parser.pending.pop_front(),
            Some(StreamEvent::Error { error_type, message })
                if error_type == "overloaded_error" && message == "busy"
        ));
    }

    #[test]
    fn test_request_flattens_extra_body_fields() {
        let mut extra_body = HashMap::new();
        extra_body.insert("reasoning_split".to_string(), json!(true));
        extra_body.insert("custom_flag".to_string(), json!("enabled"));

        let config = OpenAIChatCompletionsConfig {
            api_key: "test-key".to_string(),
            base_url: "https://api.example.com/v1".to_string(),
            model: "MiniMax-M2.5".to_string(),
            max_tokens: Some(4096),
            max_completion_tokens: None,
            reasoning_effort: None,
            prompt_cache_key: None,
            extra_headers: HeaderMap::new(),
            include_usage: true,
            include_reasoning_content: true,
            replay_historical_tool_turns: false,
            thinking: Some(ThinkingConfig::from(true)),
        };

        let request = ChatCompletionRequest::new(&config, &extra_body, &[], &[], None);
        let value = serde_json::to_value(&request).expect("request should serialize");

        assert_eq!(value.get("reasoning_split"), Some(&json!(true)));
        assert_eq!(value.get("custom_flag"), Some(&json!("enabled")));
        assert!(value.get("extra_body").is_none());
    }

    /// Helper: builds a config with a given `include_reasoning_content` flag.
    fn test_config(include_reasoning_content: bool) -> OpenAIChatCompletionsConfig {
        test_config_for_model("deepseek-v4-pro", include_reasoning_content)
    }

    fn test_config_for_model(
        model: &str,
        include_reasoning_content: bool,
    ) -> OpenAIChatCompletionsConfig {
        test_config_with_replay(model, include_reasoning_content, false)
    }

    fn test_config_with_replay(
        model: &str,
        include_reasoning_content: bool,
        replay_historical_tool_turns: bool,
    ) -> OpenAIChatCompletionsConfig {
        OpenAIChatCompletionsConfig {
            api_key: "test-key".to_string(),
            base_url: "https://api.example.com/v1".to_string(),
            model: model.to_string(),
            max_tokens: Some(4096),
            max_completion_tokens: None,
            reasoning_effort: None,
            prompt_cache_key: None,
            extra_headers: HeaderMap::new(),
            include_usage: true,
            include_reasoning_content,
            replay_historical_tool_turns,
            thinking: Some(ThinkingConfig::from(include_reasoning_content)),
        }
    }

    /// Extracts the first assistant message from a serialized request.
    fn assistant_message(value: &serde_json::Value) -> &serde_json::Value {
        value
            .get("messages")
            .and_then(|m| m.as_array())
            .and_then(|arr| {
                arr.iter()
                    .find(|m| m.get("role") == Some(&json!("assistant")))
            })
            .expect("request should contain an assistant message")
    }

    fn assistant_messages(value: &serde_json::Value) -> Vec<&serde_json::Value> {
        value["messages"]
            .as_array()
            .expect("messages array")
            .iter()
            .filter(|message| message["role"] == json!("assistant"))
            .collect()
    }

    /// Regression test for the `DeepSeek` HTTP 400
    /// "The `reasoning_content` in the thinking mode must be passed back to the API."
    ///
    /// When an assistant message has a tool call but no captured reasoning text
    /// and thinking is enabled, we must still emit `reasoning_content: ""` so
    /// `DeepSeek`/Moonshot accept the next turn.
    #[test]
    fn test_assistant_tool_call_emits_empty_reasoning_content_when_thinking_enabled() {
        use crate::{ChatContentBlock, ChatMessage};

        let config = test_config(true);
        let messages = vec![
            ChatMessage::user("use a tool"),
            ChatMessage::assistant_blocks(vec![ChatContentBlock::ToolUse {
                id: "call_1".to_string(),
                name: "some_tool".to_string(),
                input: json!({"arg": "value"}),
                id_origin: zdx_types::IdOrigin::Synthesized,
                replay: None,
            }]),
        ];

        let request = ChatCompletionRequest::new(&config, &HashMap::new(), &messages, &[], None);
        let value = serde_json::to_value(&request).expect("request should serialize");
        let assistant = assistant_message(&value);

        assert_eq!(
            assistant.get("reasoning_content"),
            Some(&json!("")),
            "assistant tool-call message must include empty reasoning_content when thinking is enabled"
        );
        assert!(
            assistant.get("tool_calls").is_some(),
            "tool_calls must be present"
        );
    }

    /// Counterpart: when thinking is disabled (`include_reasoning_content: false`),
    /// `reasoning_content` must NOT be present on tool-call messages.
    #[test]
    fn test_assistant_tool_call_omits_reasoning_content_when_thinking_disabled() {
        use crate::{ChatContentBlock, ChatMessage};

        let config = test_config(false);
        let messages = vec![
            ChatMessage::user("use a tool"),
            ChatMessage::assistant_blocks(vec![ChatContentBlock::ToolUse {
                id: "call_1".to_string(),
                name: "some_tool".to_string(),
                input: json!({"arg": "value"}),
                id_origin: zdx_types::IdOrigin::Synthesized,
                replay: None,
            }]),
        ];

        let request = ChatCompletionRequest::new(&config, &HashMap::new(), &messages, &[], None);
        let value = serde_json::to_value(&request).expect("request should serialize");
        let assistant = assistant_message(&value);

        assert!(
            assistant.get("reasoning_content").is_none(),
            "reasoning_content must be omitted when thinking is disabled, got: {:?}",
            assistant.get("reasoning_content")
        );
        assert!(
            assistant.get("tool_calls").is_some(),
            "tool_calls must still be present"
        );
    }

    /// When thinking is enabled and reasoning text was captured, the actual
    /// text must be sent (not an empty string).
    #[test]
    fn test_assistant_tool_call_preserves_captured_reasoning_text() {
        use crate::{ChatContentBlock, ChatMessage, ReasoningBlock};

        let config = test_config(true);
        let messages = vec![
            ChatMessage::user("use a tool"),
            ChatMessage::assistant_blocks(vec![
                ChatContentBlock::Reasoning(ReasoningBlock {
                    text: Some("let me think about this".to_string()),
                    replay: None,
                }),
                ChatContentBlock::ToolUse {
                    id: "call_1".to_string(),
                    name: "some_tool".to_string(),
                    input: json!({"arg": "value"}),
                    id_origin: zdx_types::IdOrigin::Synthesized,
                    replay: None,
                },
            ]),
        ];

        let request = ChatCompletionRequest::new(&config, &HashMap::new(), &messages, &[], None);
        let value = serde_json::to_value(&request).expect("request should serialize");
        let assistant = assistant_message(&value);

        assert_eq!(
            assistant.get("reasoning_content"),
            Some(&json!("let me think about this")),
            "captured reasoning text must be preserved"
        );
    }

    /// A prior-turn assistant message whose only content was reasoning is
    /// dropped: its reasoning is not replayed, and an assistant message with
    /// nothing else to say carries no information for the next request.
    #[test]
    fn test_reasoning_only_prior_turn_assistant_message_is_dropped() {
        use crate::{ChatContentBlock, ChatMessage, ReasoningBlock};

        let config = test_config(true);
        let messages = vec![
            ChatMessage::user("inspect the project"),
            ChatMessage::assistant_blocks(vec![ChatContentBlock::Reasoning(ReasoningBlock {
                text: Some("I should inspect the project first".to_string()),
                replay: None,
            })]),
            ChatMessage::user("focus on the tests"),
        ];

        let request = ChatCompletionRequest::new(&config, &HashMap::new(), &messages, &[], None);
        let value = serde_json::to_value(&request).expect("request should serialize");
        let roles: Vec<&str> = value["messages"]
            .as_array()
            .expect("messages array")
            .iter()
            .map(|m| m["role"].as_str().unwrap_or_default())
            .collect();

        assert_eq!(roles, vec!["user", "user"]);
        assert!(
            !value.to_string().contains("inspect the project first"),
            "prior-turn reasoning must not reach the wire"
        );
    }

    /// The in-flight turn's reasoning is replayed, and the empty-string
    /// fallback still applies to its tool-call messages.
    #[test]
    fn test_current_turn_reasoning_is_replayed() {
        use crate::{ChatContentBlock, ChatMessage, ReasoningBlock};

        let config = test_config(true);
        let messages = vec![
            ChatMessage::user("first"),
            ChatMessage::assistant_blocks(vec![ChatContentBlock::Reasoning(ReasoningBlock {
                text: Some("old thinking".to_string()),
                replay: None,
            })]),
            ChatMessage::user("second"),
            ChatMessage::assistant_blocks(vec![ChatContentBlock::Reasoning(ReasoningBlock {
                text: Some("current thinking".to_string()),
                replay: None,
            })]),
        ];

        let request = ChatCompletionRequest::new(&config, &HashMap::new(), &messages, &[], None);
        let value = serde_json::to_value(&request).expect("request should serialize");
        let serialized = value.to_string();

        assert!(
            serialized.contains("current thinking"),
            "current-turn reasoning must be replayed"
        );
        assert!(
            !serialized.contains("old thinking"),
            "prior-turn reasoning must be dropped"
        );
    }

    fn mixed_historical_transcript() -> Vec<crate::ChatMessage> {
        use zdx_types::{ToolResult, ToolResultContent};

        use crate::{ChatContentBlock, ChatMessage, ReasoningBlock};

        vec![
            ChatMessage::user("summarize the project"),
            ChatMessage::assistant_blocks(vec![
                ChatContentBlock::Reasoning(ReasoningBlock {
                    text: Some("This non-tool turn stays private".to_string()),
                    replay: None,
                }),
                ChatContentBlock::text("Project summary"),
            ]),
            ChatMessage::user("inspect the project"),
            ChatMessage::assistant_blocks(vec![
                ChatContentBlock::Reasoning(ReasoningBlock {
                    text: Some("I should inspect the files".to_string()),
                    replay: None,
                }),
                ChatContentBlock::ToolUse {
                    id: "call_1".to_string(),
                    name: "read".to_string(),
                    input: json!({"file_path": "src/lib.rs"}),
                    id_origin: zdx_types::IdOrigin::Synthesized,
                    replay: None,
                },
            ]),
            ChatMessage::tool_results(vec![ToolResult {
                tool_use_id: "call_1".to_string(),
                content: ToolResultContent::Text("file contents".to_string()),
                is_error: false,
            }]),
            ChatMessage::assistant_blocks(vec![
                ChatContentBlock::Reasoning(ReasoningBlock {
                    text: Some("The file confirms the behavior".to_string()),
                    replay: None,
                }),
                ChatContentBlock::text("Done"),
            ]),
            ChatMessage::user("now inspect the tests"),
        ]
    }

    #[test]
    fn opted_in_provider_replays_exact_historical_tool_turn_reasoning() {
        let config = test_config_with_replay("mimo-v2.6-pro", true, true);
        let messages = mixed_historical_transcript();

        let request = ChatCompletionRequest::new(&config, &HashMap::new(), &messages, &[], None);
        let value = serde_json::to_value(&request).expect("request should serialize");
        let assistant = assistant_messages(&value);

        assert_eq!(assistant.len(), 3);
        assert!(assistant[0].get("reasoning_content").is_none());
        assert_eq!(
            assistant[1].get("reasoning_content"),
            Some(&json!("I should inspect the files"))
        );
        assert_eq!(
            assistant[2].get("reasoning_content"),
            Some(&json!("The file confirms the behavior"))
        );
    }

    #[test]
    fn non_opted_in_providers_do_not_replay_historical_reasoning() {
        let messages = mixed_historical_transcript();

        for model in ["deepseek-v4-pro", "MiMo-example.gguf"] {
            let config = test_config_with_replay(model, true, false);
            let request =
                ChatCompletionRequest::new(&config, &HashMap::new(), &messages, &[], None);
            let value = serde_json::to_value(&request).expect("request should serialize");
            let assistant = assistant_messages(&value);

            assert_eq!(assistant.len(), 3, "{model}");
            assert!(assistant[0].get("reasoning_content").is_none(), "{model}");
            assert_eq!(
                assistant[1].get("reasoning_content"),
                Some(&json!("")),
                "{model}"
            );
            assert!(assistant[2].get("reasoning_content").is_none(), "{model}");
        }
    }

    #[test]
    fn disabled_reasoning_skips_historical_replay_mask() {
        let config = test_config_with_replay("mimo-v2.6-pro", false, true);
        let messages = mixed_historical_transcript();

        let request = ChatCompletionRequest::new(&config, &HashMap::new(), &messages, &[], None);
        let value = serde_json::to_value(&request).expect("request should serialize");
        let assistant = assistant_messages(&value);

        assert_eq!(assistant.len(), 3);
        assert!(
            assistant
                .iter()
                .all(|message| message.get("reasoning_content").is_none())
        );
    }

    #[test]
    fn historical_tool_turn_mask_handles_turn_boundaries() {
        use zdx_types::{ToolResult, ToolResultContent};

        use crate::{ChatContentBlock, ChatMessage, MessageContent};

        assert!(tool_call_turn_replay(&[]).is_empty());

        let leading = vec![
            ChatMessage {
                role: "system".to_string(),
                phase: None,
                context: None,
                context_key: None,
                content: MessageContent::Text("system".to_string()),
            },
            ChatMessage::assistant_blocks(vec![ChatContentBlock::tool_use(
                "call_1",
                "read",
                json!({}),
            )]),
            ChatMessage::user("next turn"),
        ];
        assert_eq!(tool_call_turn_replay(&leading), vec![true, true, false]);

        let consecutive_users = vec![
            ChatMessage::user("first"),
            ChatMessage::user("second"),
            ChatMessage::assistant_blocks(vec![ChatContentBlock::tool_use(
                "call_2",
                "read",
                json!({}),
            )]),
        ];
        assert_eq!(
            tool_call_turn_replay(&consecutive_users),
            vec![false, true, true]
        );

        let mut mixed_tool_result = ChatMessage::tool_results(vec![ToolResult {
            tool_use_id: "call_3".to_string(),
            content: ToolResultContent::Text("result".to_string()),
            is_error: false,
        }]);
        let MessageContent::Blocks(blocks) = &mut mixed_tool_result.content else {
            unreachable!("tool results use block content");
        };
        blocks.insert(0, ChatContentBlock::text("tool result context"));
        let mixed = vec![
            ChatMessage::user("inspect"),
            ChatMessage::assistant_blocks(vec![ChatContentBlock::tool_use(
                "call_3",
                "read",
                json!({}),
            )]),
            mixed_tool_result,
            ChatMessage::assistant_blocks(vec![ChatContentBlock::text("done")]),
            ChatMessage::user("next turn"),
        ];
        assert_eq!(
            tool_call_turn_replay(&mixed),
            vec![true, true, true, true, false]
        );
    }

    /// Text-only assistant turn (no tool call, no captured reasoning) should
    /// NOT emit `reasoning_content` — even when thinking is enabled — to avoid
    /// polluting non-tool turns with empty fields.
    #[test]
    fn test_assistant_text_only_omits_empty_reasoning_content() {
        use crate::{ChatContentBlock, ChatMessage};

        let config = test_config(true);
        let messages = vec![
            ChatMessage::user("hi"),
            ChatMessage::assistant_blocks(vec![ChatContentBlock::text("hello")]),
        ];

        let request = ChatCompletionRequest::new(&config, &HashMap::new(), &messages, &[], None);
        let value = serde_json::to_value(&request).expect("request should serialize");
        let assistant = assistant_message(&value);

        assert!(
            assistant.get("reasoning_content").is_none(),
            "text-only assistant message must not emit empty reasoning_content"
        );
        assert_eq!(assistant.get("content"), Some(&json!("hello")));
    }

    /// Regression test for parallel tool calls where one returns an image and one returns text.
    ///
    /// The API requires all `tool` messages responding to the assistant's `tool_calls`
    /// to immediately follow the assistant message. Any tool-result images (or mixed user content)
    /// must be placed in a user message *after* all `tool` messages, never interleaved between them.
    #[test]
    fn test_parallel_tool_results_with_image_maintains_tool_message_adjacency() {
        use zdx_types::{ToolResult, ToolResultBlock, ToolResultContent};

        use crate::{ChatContentBlock, ChatMessage};

        let config = test_config(false);
        let messages = vec![
            ChatMessage::user("digest this image and pr"),
            ChatMessage::assistant_blocks(vec![
                ChatContentBlock::ToolUse {
                    id: "call_read_img".to_string(),
                    name: "read".to_string(),
                    input: json!({"file_path": "photo.jpg"}),
                    id_origin: zdx_types::IdOrigin::Synthesized,
                    replay: None,
                },
                ChatContentBlock::ToolUse {
                    id: "call_bash_pr".to_string(),
                    name: "bash".to_string(),
                    input: json!({"command": "gh pr view 77"}),
                    id_origin: zdx_types::IdOrigin::Synthesized,
                    replay: None,
                },
            ]),
            ChatMessage::tool_results(vec![
                ToolResult {
                    tool_use_id: "call_read_img".to_string(),
                    content: ToolResultContent::Blocks(vec![
                        ToolResultBlock::Text {
                            text: "Image loaded".to_string(),
                        },
                        ToolResultBlock::Image {
                            mime_type: "image/jpeg".to_string(),
                            data: "base64data".to_string(),
                        },
                    ]),
                    is_error: false,
                },
                ToolResult {
                    tool_use_id: "call_bash_pr".to_string(),
                    content: ToolResultContent::Text("PR details".to_string()),
                    is_error: false,
                },
            ]),
        ];

        let request = ChatCompletionRequest::new(&config, &HashMap::new(), &messages, &[], None);
        let value = serde_json::to_value(&request).expect("request should serialize");
        let serialized_messages = value
            .get("messages")
            .and_then(|m| m.as_array())
            .expect("should have messages array");

        let roles: Vec<&str> = serialized_messages
            .iter()
            .map(|m| m.get("role").and_then(|r| r.as_str()).unwrap_or(""))
            .collect();

        // Must be: user -> assistant -> tool (call_read_img) -> tool (call_bash_pr) -> user (with image)
        assert_eq!(
            roles,
            vec!["user", "assistant", "tool", "tool", "user"],
            "tool messages must be consecutive with no user message interleaved"
        );

        assert_eq!(
            serialized_messages[2].get("tool_call_id"),
            Some(&json!("call_read_img"))
        );
        assert_eq!(
            serialized_messages[3].get("tool_call_id"),
            Some(&json!("call_bash_pr"))
        );

        // Trailing user message carries the image
        let trailing_user_content = serialized_messages[4].get("content").unwrap();
        assert!(
            trailing_user_content
                .to_string()
                .contains("data:image/jpeg;base64,base64data")
        );
    }

    /// Tests that multiple image-bearing tool results have all tool messages first,
    /// followed by a single user message containing all images.
    #[test]
    fn test_multiple_image_tool_results_order() {
        use zdx_types::{ToolResult, ToolResultBlock, ToolResultContent};

        use crate::{ChatContentBlock, ChatMessage};

        let config = test_config(false);
        let messages = vec![
            ChatMessage::user("read two images"),
            ChatMessage::assistant_blocks(vec![
                ChatContentBlock::ToolUse {
                    id: "call_img1".to_string(),
                    name: "read".to_string(),
                    input: json!({"file_path": "a.png"}),
                    id_origin: zdx_types::IdOrigin::Synthesized,
                    replay: None,
                },
                ChatContentBlock::ToolUse {
                    id: "call_img2".to_string(),
                    name: "read".to_string(),
                    input: json!({"file_path": "b.png"}),
                    id_origin: zdx_types::IdOrigin::Synthesized,
                    replay: None,
                },
            ]),
            ChatMessage::tool_results(vec![
                ToolResult {
                    tool_use_id: "call_img1".to_string(),
                    content: ToolResultContent::Blocks(vec![ToolResultBlock::Image {
                        mime_type: "image/png".to_string(),
                        data: "img1data".to_string(),
                    }]),
                    is_error: false,
                },
                ToolResult {
                    tool_use_id: "call_img2".to_string(),
                    content: ToolResultContent::Blocks(vec![ToolResultBlock::Image {
                        mime_type: "image/png".to_string(),
                        data: "img2data".to_string(),
                    }]),
                    is_error: false,
                },
            ]),
        ];

        let request = ChatCompletionRequest::new(&config, &HashMap::new(), &messages, &[], None);
        let value = serde_json::to_value(&request).expect("request should serialize");
        let serialized_messages = value
            .get("messages")
            .and_then(|m| m.as_array())
            .expect("should have messages array");

        let roles: Vec<&str> = serialized_messages
            .iter()
            .map(|m| m.get("role").and_then(|r| r.as_str()).unwrap_or(""))
            .collect();

        assert_eq!(
            roles,
            vec!["user", "assistant", "tool", "tool", "user"],
            "both tool messages must precede the user image message"
        );
    }

    /// Tests that text-only tool results produce no trailing user message.
    #[test]
    fn test_text_only_tool_results_no_trailing_user_message() {
        use zdx_types::{ToolResult, ToolResultContent};

        use crate::{ChatContentBlock, ChatMessage};

        let config = test_config(false);
        let messages = vec![
            ChatMessage::user("run command"),
            ChatMessage::assistant_blocks(vec![ChatContentBlock::ToolUse {
                id: "call_bash".to_string(),
                name: "bash".to_string(),
                input: json!({"command": "ls"}),
                id_origin: zdx_types::IdOrigin::Synthesized,
                replay: None,
            }]),
            ChatMessage::tool_results(vec![ToolResult {
                tool_use_id: "call_bash".to_string(),
                content: ToolResultContent::Text("file.txt".to_string()),
                is_error: false,
            }]),
        ];

        let request = ChatCompletionRequest::new(&config, &HashMap::new(), &messages, &[], None);
        let value = serde_json::to_value(&request).expect("request should serialize");
        let serialized_messages = value
            .get("messages")
            .and_then(|m| m.as_array())
            .expect("should have messages array");

        let roles: Vec<&str> = serialized_messages
            .iter()
            .map(|m| m.get("role").and_then(|r| r.as_str()).unwrap_or(""))
            .collect();

        assert_eq!(roles, vec!["user", "assistant", "tool"]);
    }

    #[test]
    fn test_parse_usage_subtracts_cached_tokens() {
        let usage = json!({
            "prompt_tokens": 100,
            "completion_tokens": 25,
            "cached_tokens": 40
        });
        let parsed = parse_usage(&usage);
        assert_eq!(parsed.input_tokens, 60);
        assert_eq!(parsed.cache_read_input_tokens, 40);
        assert_eq!(parsed.output_tokens, 25);
    }

    #[test]
    fn test_parse_usage_prompt_tokens_details_cached_tokens() {
        let usage = json!({
            "prompt_tokens": 5199,
            "completion_tokens": 11,
            "prompt_tokens_details": { "cached_tokens": 3 }
        });
        let parsed = parse_usage(&usage);
        assert_eq!(parsed.input_tokens, 5196);
        assert_eq!(parsed.cache_read_input_tokens, 3);
        assert_eq!(parsed.output_tokens, 11);
    }

    /// Helper to parse SSE data and collect all events
    async fn parse_sse(sse_data: &str, model: &str) -> Vec<StreamEvent> {
        use futures_util::StreamExt;

        use super::ChatCompletionsSseParser;

        let stream = futures_util::stream::iter(vec![Ok::<_, std::io::Error>(bytes::Bytes::from(
            sse_data.to_string(),
        ))]);
        let parser = ChatCompletionsSseParser::new(stream, model.to_string());
        parser.filter_map(|r| async { r.ok() }).collect().await
    }

    /// Helper to extract tool names from `ContentBlockStart` events
    fn extract_tool_names(events: &[StreamEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                StreamEvent::ContentBlockStart {
                    block_type: ContentBlockType::ToolUse,
                    name,
                    ..
                } => name.clone(),
                _ => None,
            })
            .collect()
    }

    fn extract_reasoning_deltas(events: &[StreamEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                StreamEvent::ReasoningDelta { reasoning, .. } => Some(reasoning.clone()),
                _ => None,
            })
            .collect()
    }

    fn extract_block_starts(events: &[StreamEvent]) -> Vec<(usize, ContentBlockType)> {
        events
            .iter()
            .filter_map(|event| match event {
                StreamEvent::ContentBlockStart {
                    index, block_type, ..
                } => Some((*index, *block_type)),
                _ => None,
            })
            .collect()
    }

    fn extract_block_completions(events: &[StreamEvent]) -> Vec<usize> {
        events
            .iter()
            .filter_map(|event| match event {
                StreamEvent::ContentBlockCompleted { index, .. } => Some(*index),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn mistral_thinking_chunks_stream_as_reasoning_then_text() {
        let sse = r#"data: {"choices":[{"delta":{"role":"assistant","content":[{"type":"thinking","thinking":[{"type":"text","text":"Let me "}]}]}}]}

data: {"choices":[{"delta":{"content":[{"type":"thinking","thinking":[{"type":"text","text":"think."}]},{"type":"text","text":"The "}]}}]}

data: {"choices":[{"delta":{"content":"answer."}}]}

data: {"choices":[{"delta":{"content":""},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":5}}

data: [DONE]
"#;

        let events = parse_sse(sse, "mistral-5-flash").await;
        assert_eq!(
            extract_block_starts(&events),
            vec![
                (0, ContentBlockType::Reasoning),
                (1, ContentBlockType::Text)
            ]
        );
        assert_eq!(extract_reasoning_deltas(&events).concat(), "Let me think.");
        let text: String = events
            .iter()
            .filter_map(|event| match event {
                StreamEvent::TextDelta { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text, "The answer.");
        assert_eq!(extract_block_completions(&events), vec![0, 1]);
    }

    #[tokio::test]
    async fn test_empty_content_placeholder_does_not_precede_reasoning() {
        let sse = r#"data: {"choices":[{"delta":{"content":"","reasoning_content":"thinking"}}]}

data: {"choices":[{"delta":{"content":"answer"}}]}

data: {"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":5}}

data: [DONE]
"#;

        let events = parse_sse(sse, "test-model").await;
        assert_eq!(
            extract_block_starts(&events),
            vec![
                (0, ContentBlockType::Reasoning),
                (1, ContentBlockType::Text)
            ]
        );
        assert_eq!(extract_block_completions(&events), vec![0, 1]);
    }

    #[tokio::test]
    async fn test_same_delta_reasoning_precedes_content() {
        let sse = r#"data: {"choices":[{"delta":{"content":"answer","reasoning_content":"thinking"}}]}

data: {"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":5}}

data: [DONE]
"#;

        let events = parse_sse(sse, "test-model").await;
        assert_eq!(
            extract_block_starts(&events),
            vec![
                (0, ContentBlockType::Reasoning),
                (1, ContentBlockType::Text)
            ]
        );
    }

    #[tokio::test]
    async fn test_late_reasoning_preserves_stream_order() {
        let sse = r#"data: {"choices":[{"delta":{"content":"answer"}}]}

data: {"choices":[{"delta":{"reasoning_content":"late thinking"}}]}

data: {"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":5}}

data: [DONE]
"#;

        let events = parse_sse(sse, "test-model").await;
        assert_eq!(
            extract_block_starts(&events),
            vec![
                (0, ContentBlockType::Text),
                (1, ContentBlockType::Reasoning)
            ]
        );
    }

    #[tokio::test]
    async fn test_choice_reasoning_details_precede_delta_content() {
        let sse = r#"data: {"choices":[{"delta":{"content":"answer"},"reasoning_details":[{"text":"thinking"}]}]}

data: {"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":5}}

data: [DONE]
"#;

        let events = parse_sse(sse, "test-model").await;
        assert_eq!(
            extract_block_starts(&events),
            vec![
                (0, ContentBlockType::Reasoning),
                (1, ContentBlockType::Text)
            ]
        );
    }

    #[tokio::test]
    async fn test_minimax_reasoning_details_normalized_to_incremental_deltas() {
        let sse = r#"data: {"choices":[{"delta":{"reasoning_details":[{"text":"Think"}]}}]}

data: {"choices":[{"delta":{"reasoning_details":[{"text":"Thinking"}]}}]}

data: {"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":5}}

data: [DONE]
"#;

        let events = parse_sse(sse, "MiniMax-M2.5").await;
        assert_eq!(extract_reasoning_deltas(&events), vec!["Think", "ing"]);

        let reasoning_starts = events
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    StreamEvent::ContentBlockStart {
                        block_type: ContentBlockType::Reasoning,
                        ..
                    }
                )
            })
            .count();
        assert_eq!(reasoning_starts, 1);
    }

    /// OpenRouter-backed proxies (e.g. opencode-go) repeat the same reasoning delta
    /// in both `reasoning` and `reasoning_details`, which must not double the text.
    #[tokio::test]
    async fn test_duplicate_scalar_and_details_reasoning_emitted_once() {
        let sse = r#"data: {"choices":[{"delta":{"content":"","reasoning":"We","reasoning_details":[{"type":"reasoning.text","text":"We","index":0}]}}]}

data: {"choices":[{"delta":{"content":"","reasoning":" need","reasoning_details":[{"type":"reasoning.text","text":" need","index":0}]}}]}

data: {"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":5}}

data: [DONE]
"#;

        let events = parse_sse(sse, "hy3").await;
        assert_eq!(extract_reasoning_deltas(&events), vec!["We", " need"]);
    }

    /// A chunk carrying genuinely different text in each field must keep both.
    #[tokio::test]
    async fn test_complementary_scalar_and_details_reasoning_both_emitted() {
        let sse = r#"data: {"choices":[{"delta":{"reasoning":"summary","reasoning_details":[{"text":" supporting detail"}]}}]}

data: {"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":5}}

data: [DONE]
"#;

        let events = parse_sse(sse, "test-model").await;
        assert_eq!(
            extract_reasoning_deltas(&events),
            vec!["summary", " supporting detail"]
        );
    }

    /// The details snapshot must advance even when a duplicate scalar suppressed its
    /// emission, so a later cumulative details-only chunk stays incremental.
    #[tokio::test]
    async fn test_scalar_to_cumulative_details_transition_stays_incremental() {
        let sse = r#"data: {"choices":[{"delta":{"reasoning":"Think","reasoning_details":[{"text":"Think"}]}}]}

data: {"choices":[{"delta":{"reasoning_details":[{"text":"Thinking"}]}}]}

data: {"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":5}}

data: [DONE]
"#;

        let events = parse_sse(sse, "test-model").await;
        assert_eq!(extract_reasoning_deltas(&events), vec!["Think", "ing"]);
    }

    /// An empty `reasoning_content` must not mask a non-empty `reasoning`.
    #[tokio::test]
    async fn test_empty_reasoning_content_falls_back_to_reasoning() {
        let sse = r#"data: {"choices":[{"delta":{"reasoning_content":"","reasoning":"actual"}}]}

data: {"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":5}}

data: [DONE]
"#;

        let events = parse_sse(sse, "test-model").await;
        assert_eq!(extract_reasoning_deltas(&events), vec!["actual"]);
    }

    #[tokio::test]
    async fn test_malformed_tool_call_ignored() {
        // Tool calls with empty 'name' fields should be ignored.
        // This prevents malformed/incomplete tool calls from providers like StepFun.
        let sse = r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"t1","function":{"name":"","arguments":"{"}}]}}]}

data: {"choices":[{"delta":{"tool_calls":[{"index":1,"id":"t2","function":{"name":"","arguments":""}}]}}]}

data: {"choices":[{"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":100,"completion_tokens":10}}

data: [DONE]
"#;
        let events = parse_sse(sse, "test-model").await;

        assert!(
            extract_tool_names(&events).is_empty(),
            "Expected no tools for empty-name tool calls"
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, StreamEvent::MessageCompleted)),
            "Expected MessageCompleted"
        );
    }

    #[tokio::test]
    async fn test_valid_tool_call_alongside_malformed() {
        // Valid tool calls should work even when malformed ones (empty name) are present.
        let sse = r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"valid","function":{"name":"bash","arguments":"{\"command\":\"echo hi\"}"}}]}}]}

data: {"choices":[{"delta":{"tool_calls":[{"index":1,"id":"bad","function":{"name":"","arguments":""}}]}}]}

data: {"choices":[{"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":100,"completion_tokens":10}}

data: [DONE]
"#;
        let events = parse_sse(sse, "test-model").await;
        let tools = extract_tool_names(&events);

        assert_eq!(tools, vec!["bash"], "Expected only the valid 'bash' tool");
    }

    #[tokio::test]
    async fn test_multi_delta_tool_call_accumulates_arguments() {
        // In OpenAI streaming, name appears only in first delta; later deltas have empty name.
        // Arguments should accumulate correctly across all deltas.
        let sse = r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"t1","function":{"name":"bash","arguments":""}}]}}]}

data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"name":"","arguments":"{\"com"}}]}}]}

data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"name":"","arguments":"mand\":\""}}]}}]}

data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"name":"","arguments":"echo hi\"}"}}]}}]}

data: {"choices":[{"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":100,"completion_tokens":10}}

data: [DONE]
"#;
        let events = parse_sse(sse, "test-model").await;

        assert_eq!(extract_tool_names(&events), vec!["bash"]);

        let json: String = events
            .iter()
            .filter_map(|e| match e {
                StreamEvent::InputJsonDelta { partial_json, .. } => Some(partial_json.clone()),
                _ => None,
            })
            .collect();

        assert_eq!(json, r#"{"command":"echo hi"}"#);
    }

    /// Transport-level errors mid-stream (socket reset, connection dropped,
    /// etc.) must surface as a retryable `ProviderError`. Mapping them to
    /// `ProviderErrorKind::Parse` would short-circuit `is_retryable()` to
    /// false and incorrectly treat transient socket failures as fatal.
    #[tokio::test]
    async fn test_transport_error_is_retryable() {
        use futures_util::StreamExt;

        use super::ChatCompletionsSseParser;
        use crate::ProviderErrorKind;

        let byte_stream = futures_util::stream::iter(vec![Err::<bytes::Bytes, std::io::Error>(
            std::io::Error::new(
                std::io::ErrorKind::ConnectionReset,
                "socket closed mid-stream",
            ),
        )]);
        let mut parser = ChatCompletionsSseParser::new(byte_stream, "test-model".to_string());

        let first = parser
            .next()
            .await
            .expect("stream should yield the transport error");
        let err = first.expect_err("transport failure must surface as Err");

        assert_ne!(
            err.kind,
            ProviderErrorKind::Parse,
            "transport error must not be classified as Parse (non-retryable)",
        );
        assert!(
            err.is_retryable(),
            "transient transport errors must be retryable, got {err:?}",
        );
    }
}
