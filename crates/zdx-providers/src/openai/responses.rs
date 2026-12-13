//! Shared OpenAI-compatible Responses API helpers.

use anyhow::{Result, bail};
use reqwest::header::HeaderMap;
use zdx_types::{ImagePosition, RequestPointer, ToolDefinition};

pub use super::responses_sse::ResponsesSseParser;
pub use super::responses_types::{
    FunctionTool, InputContent, InputItem, ReasoningConfig, RequestBody, StreamOptions,
    SummaryItem, TextConfig,
};
use crate::debug_metrics::maybe_wrap_with_metrics;
use crate::shared::classify_reqwest_error;
use crate::tool_names::ToolNames;
use crate::{
    ChatContentBlock, ChatMessage, DebugTrace, ProviderError, ProviderStream, ReasoningBlock,
    ReplayToken, wrap_stream,
};

/// Shared configuration for Responses API requests.
#[derive(Debug, Clone)]
pub struct ResponsesConfig {
    pub base_url: String,
    pub path: String,
    pub model: String,
    pub max_output_tokens: Option<u32>,
    pub reasoning_effort: Option<String>,
    pub reasoning_summary: Option<String>,
    pub text_verbosity: Option<String>,
    pub store: Option<bool>,
    pub include: Option<Vec<String>>,
    pub stream_options: Option<StreamOptions>,
    pub prompt_cache_key: Option<String>,
    pub parallel_tool_calls: Option<bool>,
    /// Tool selection strategy: "auto" (default), "required", or "none"
    pub tool_choice: Option<String>,
    /// Truncation strategy: "auto" or "disabled" (default)
    /// "auto" drops items from conversation start if context is exceeded
    pub truncation: Option<String>,
    /// Opt-in replay of earlier turns' reasoning, for routes whose model
    /// renders it (`reasoning.context: "all_turns"`). The value identifies the
    /// route, credential, and model: completed reasoning items are stamped
    /// with it, an earlier turn's item is replayed only when its stamp equals
    /// it, and the request asks for `all_turns`. `None` (every route but the
    /// first-party `OpenAI` ones on supported models) keeps the shared
    /// current-turn rule. Never derive it from a model name alone: other
    /// Responses-compatible backends reuse `OpenAI` model ids.
    pub reasoning_origin: Option<String>,
}

/// Sends a Responses API request and returns a stream of normalized events.
///
/// # Errors
/// Returns an error if the operation fails.
pub async fn send_responses_stream(
    provider: &str,
    http: &reqwest::Client,
    config: &ResponsesConfig,
    headers: HeaderMap,
    messages: &[ChatMessage],
    tools: &[ToolDefinition],
    system: Option<&str>,
) -> Result<ProviderStream> {
    send_responses_stream_named(
        provider,
        http,
        config,
        headers,
        messages,
        tools,
        system,
        ToolNames::default(),
    )
    .await
}

/// [`send_responses_stream`] with the tool names of `names` on the wire:
/// in the declared tools, in replayed tool calls, and back in streamed ones.
///
/// # Errors
/// Returns an error if the operation fails.
#[allow(clippy::too_many_arguments)] // the shared call plus its name table
pub async fn send_responses_stream_named(
    provider: &str,
    http: &reqwest::Client,
    config: &ResponsesConfig,
    headers: HeaderMap,
    messages: &[ChatMessage],
    tools: &[ToolDefinition],
    system: Option<&str>,
    names: ToolNames,
) -> Result<ProviderStream> {
    use futures_util::StreamExt as _;

    let (input, sources) =
        build_input_with_sources(messages, system, config.reasoning_origin.as_deref(), &names);
    if input.is_empty() {
        bail!("No input messages provided for OpenAI request");
    }
    let request = request_body(config, input, tools, &names);

    let url = format!("{}{}", config.base_url, config.path);

    let trace = DebugTrace::from_env(&config.model, config.prompt_cache_key.as_deref());
    crate::shared::log_request(provider, &url);

    let response = if let Some(trace) = &trace {
        let body = serde_json::to_vec(&request)?;
        trace.write_request(&body);
        http.post(&url)
            .headers(headers)
            .body(body)
            .send()
            .await
            .map_err(|e| classify_reqwest_error(&e))?
    } else {
        http.post(&url)
            .headers(headers)
            .json(&request)
            .send()
            .await
            .map_err(|e| classify_reqwest_error(&e))?
    };

    let response = crate::shared::check_response_status(provider, response)
        .await
        .map_err(|err| with_request_pointer(err, &sources))?;

    let byte_stream = wrap_stream(trace, response.bytes_stream());
    let event_stream = ResponsesSseParser::new(byte_stream, config.model.clone())
        .with_reasoning_origin(config.reasoning_origin.clone());
    if !names.renames() {
        return Ok(maybe_wrap_with_metrics(event_stream));
    }
    let event_stream = event_stream.map(move |event| event.map(|event| names.restore(event)));
    Ok(maybe_wrap_with_metrics(event_stream))
}

/// Builds the full Responses request body.
///
/// # Errors
/// Returns an error when there are no input messages to send.
pub fn build_request_body(
    config: &ResponsesConfig,
    messages: &[ChatMessage],
    tools: &[ToolDefinition],
    system: Option<&str>,
) -> Result<RequestBody> {
    build_request_body_named(config, messages, tools, system, &ToolNames::default())
}

/// [`build_request_body`] with the tool names of `names`.
///
/// # Errors
/// Returns an error when there are no input messages to send.
pub fn build_request_body_named(
    config: &ResponsesConfig,
    messages: &[ChatMessage],
    tools: &[ToolDefinition],
    system: Option<&str>,
    names: &ToolNames,
) -> Result<RequestBody> {
    let input = build_input_named(messages, system, config.reasoning_origin.as_deref(), names);
    if input.is_empty() {
        bail!("No input messages provided for OpenAI request");
    }

    Ok(request_body(config, input, tools, names))
}

fn request_body(
    config: &ResponsesConfig,
    input: Vec<InputItem>,
    tools: &[ToolDefinition],
    names: &ToolNames,
) -> RequestBody {
    let tool_defs = if tools.is_empty() {
        None
    } else {
        Some(
            tools
                .iter()
                .map(|tool| FunctionTool::named(tool, names))
                .collect(),
        )
    };

    RequestBody {
        model: config.model.clone(),
        stream: true,
        stream_options: config.stream_options.clone(),
        store: config.store,
        max_output_tokens: config.max_output_tokens,
        text: config.text_verbosity.as_ref().map(|verbosity| TextConfig {
            verbosity: verbosity.clone(),
        }),
        reasoning: config
            .reasoning_effort
            .as_ref()
            .map(|effort| ReasoningConfig {
                effort: effort.clone(),
                summary: config.reasoning_summary.clone(),
                context: config
                    .reasoning_origin
                    .as_ref()
                    .map(|_| "all_turns".to_string()),
            }),
        include: config.include.clone(),
        input,
        tool_choice: tool_defs.as_ref().and(config.tool_choice.clone()),
        tools: tool_defs,
        truncation: config.truncation.clone(),
        prompt_cache_key: config.prompt_cache_key.clone(),
        parallel_tool_calls: config.parallel_tool_calls,
    }
}

fn build_input_named(
    messages: &[ChatMessage],
    system: Option<&str>,
    reasoning_origin: Option<&str>,
    names: &ToolNames,
) -> Vec<InputItem> {
    build_input_with_sources(messages, system, reasoning_origin, names).0
}

/// Where each input item came from, so a rejection that names a wire
/// position can be mapped back to history.
#[derive(Debug, Default, PartialEq, Eq)]
struct InputSources {
    /// For each input item, the index of the message it was built from
    /// (`None` for the system prompt item). An item index is not a message
    /// index: the system prompt is an item, and one message can become
    /// several items or none.
    messages: Vec<Option<usize>>,
    /// Every image part on the wire.
    images: Vec<WireImage>,
}

/// One image part on the wire: `input[item].content[part]`, and the index of
/// that image in its message's `ChatMessage::image_positions`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WireImage {
    item: usize,
    part: usize,
    image: usize,
}

/// An image part as the builder emits it, before it is tied to its message's
/// image list.
type EmittedImage = (usize, usize, ImagePosition);

/// The request's input items and where each one came from.
fn build_input_with_sources(
    messages: &[ChatMessage],
    system: Option<&str>,
    reasoning_origin: Option<&str>,
    names: &ToolNames,
) -> (Vec<InputItem>, InputSources) {
    let mut input = Vec::new();
    let mut sources = InputSources::default();
    if let Some(prompt) = system {
        input.push(message_item(
            "developer",
            None,
            vec![InputContent::InputText {
                text: prompt.to_string(),
            }],
        ));
        sources.messages.push(None);
    }

    // By default only the in-flight turn's reasoning is replayed; see
    // `ReasoningReplay`. That is all a model using `current_turn` reasoning
    // reads. Models that render `all_turns` (the first-party routes and
    // models of `openai::replays_earlier_turns`) also read earlier turns'
    // items, and dropping them changes the prefix of the next request, so
    // its prompt cache misses from the first dropped item on. Those routes
    // set `reasoning_origin` and get every earlier item stamped with that
    // same origin back, in its original place.
    let replay = zdx_types::ReasoningReplay::for_messages(messages);
    for (index, msg) in messages.iter().enumerate() {
        let scope = if replay.allows(index, msg) {
            ReplayScope::All
        } else {
            reasoning_origin.map_or(ReplayScope::None, ReplayScope::Origin)
        };
        let mut emitted = Vec::new();
        append_input_for_message(msg, scope, names, &mut input, &mut emitted);
        sources.messages.resize(input.len(), Some(index));
        if !emitted.is_empty() {
            let positions = msg.image_positions();
            sources
                .images
                .extend(emitted.into_iter().filter_map(|(item, part, position)| {
                    let image = positions.iter().position(|known| *known == position)?;
                    Some(WireImage { item, part, image })
                }));
        }
    }

    (input, sources)
}

/// Adds, to a rejection that names an input position (`input[<n>]` or
/// `input[<n>].content[<m>]`), that position mapped back to history: the
/// message and image it names, or `RequestPointer::Other` when it does not
/// name exactly one image. The engine strips a rejected image from history,
/// so it needs the message and image, not wire positions.
fn with_request_pointer(err: anyhow::Error, sources: &InputSources) -> anyhow::Error {
    match err.downcast::<ProviderError>() {
        Ok(mut err) => {
            err.request_pointer =
                named_input_position(&err).map(|(item, part)| resolve_pointer(sources, item, part));
            err.into()
        }
        Err(err) => err,
    }
}

/// Maps a wire position to the one image it names.
fn resolve_pointer(sources: &InputSources, item: usize, part: Option<usize>) -> RequestPointer {
    let Some(Some(message)) = sources.messages.get(item).copied() else {
        return RequestPointer::Other;
    };
    rejected_image(sources, item, part).map_or(RequestPointer::Other, |image| {
        RequestPointer::Image { message, image }
    })
}

/// The image of item `item` a rejection names: the one at content part
/// `part` when the rejection names a part, otherwise the item's only image.
fn rejected_image(sources: &InputSources, item: usize, part: Option<usize>) -> Option<usize> {
    let mut images = sources.images.iter().filter(|wire| wire.item == item);
    match part {
        Some(part) => images.find(|wire| wire.part == part).map(|wire| wire.image),
        None => match (images.next(), images.next()) {
            (Some(only), None) => Some(only.image),
            _ => None,
        },
    }
}

/// The input item index a provider error names (`input[<n>]`), and the
/// content part index right after it (`input[<n>].content[<m>]`) when it
/// names one.
fn named_input_position(err: &ProviderError) -> Option<(usize, Option<usize>)> {
    let haystack = format!("{} {}", err.message, err.details.as_deref().unwrap_or(""));
    let (item, rest) = bracketed_index(&haystack, "input[")?;
    let part = rest
        .strip_prefix(".content[")
        .and_then(|rest| bracketed_index(rest, ""))
        .map(|(part, _)| part);
    Some((item, part))
}

/// Parses `<prefix><n>]` at the first `prefix` in `text`, returning `n` and
/// the text after the `]`.
fn bracketed_index<'a>(text: &'a str, prefix: &str) -> Option<(usize, &'a str)> {
    let start = text.find(prefix)? + prefix.len();
    let rest = &text[start..];
    let end = rest.find(']')?;
    let index = rest[..end].trim().parse().ok()?;
    Some((index, &rest[end + 1..]))
}

/// Which reasoning items of one message go back on the wire.
#[derive(Debug, Clone, Copy)]
enum ReplayScope<'a> {
    /// Every `OpenAI` reasoning item (the in-flight turn).
    All,
    /// Only items stamped with this origin (an earlier turn, opted-in route).
    Origin(&'a str),
    /// None (an earlier turn).
    None,
}

impl ReplayScope<'_> {
    fn allows(self, replay: Option<&ReplayToken>) -> bool {
        match self {
            Self::All => true,
            Self::Origin(origin) => matches!(
                replay,
                Some(ReplayToken::OpenAI { origin: stamped, .. })
                    if !stamped.is_empty() && stamped == origin
            ),
            Self::None => false,
        }
    }
}

fn append_input_for_message(
    msg: &ChatMessage,
    replay_reasoning: ReplayScope<'_>,
    names: &ToolNames,
    input: &mut Vec<InputItem>,
    images: &mut Vec<EmittedImage>,
) {
    use crate::MessageContent;

    match (&msg.role[..], &msg.content) {
        ("user", MessageContent::Text(text)) => {
            input.push(message_item(
                "user",
                None,
                vec![InputContent::InputText { text: text.clone() }],
            ));
        }
        ("assistant", MessageContent::Text(text)) => {
            input.push(message_item(
                "assistant",
                msg.phase.as_deref().or(Some("final_answer")),
                vec![InputContent::OutputText { text: text.clone() }],
            ));
        }
        ("assistant", MessageContent::Blocks(blocks)) => {
            append_assistant_blocks(
                blocks,
                msg.phase.as_deref(),
                replay_reasoning,
                names,
                input,
                images,
            );
        }
        ("user", MessageContent::Blocks(blocks)) => append_user_blocks(blocks, input, images),
        _ => {}
    }
}

fn append_assistant_blocks(
    blocks: &[ChatContentBlock],
    explicit_phase: Option<&str>,
    replay_reasoning: ReplayScope<'_>,
    names: &ToolNames,
    input: &mut Vec<InputItem>,
    images: &mut Vec<EmittedImage>,
) {
    let phase = explicit_phase.unwrap_or_else(|| assistant_phase_for_blocks(blocks));
    for (index, block) in blocks.iter().enumerate() {
        match block {
            ChatContentBlock::Text { text, .. } => {
                input.push(message_item(
                    "assistant",
                    Some(phase),
                    vec![InputContent::OutputText { text: text.clone() }],
                ));
            }
            ChatContentBlock::Reasoning(ReasoningBlock { text, replay }) => {
                if !replay_reasoning.allows(replay.as_ref()) {
                    continue;
                }
                if let Some(item) = reasoning_replay_item(text.as_deref(), replay.as_ref()) {
                    input.push(item);
                }
            }
            ChatContentBlock::ToolUse {
                id,
                name,
                input: arguments,
                ..
            } => input.push(function_call_item(id, &names.to_wire(name), arguments)),
            ChatContentBlock::ToolResult(result) => {
                append_tool_result(result, index, input, images);
            }
            ChatContentBlock::Image { .. } => {}
        }
    }
}

fn append_user_blocks(
    blocks: &[ChatContentBlock],
    input: &mut Vec<InputItem>,
    images: &mut Vec<EmittedImage>,
) {
    let mut content_parts = Vec::new();
    for (index, block) in blocks.iter().enumerate() {
        match block {
            ChatContentBlock::Text { text, .. } => {
                content_parts.push(InputContent::InputText { text: text.clone() });
            }
            ChatContentBlock::Image { mime_type, data } => {
                images.push((
                    input.len(),
                    content_parts.len(),
                    ImagePosition::Block(index),
                ));
                content_parts.push(input_image_content(mime_type, data));
            }
            ChatContentBlock::ToolResult(result) => {
                flush_user_content_parts(input, &mut content_parts);
                append_tool_result(result, index, input, images);
            }
            _ => {}
        }
    }
    flush_user_content_parts(input, &mut content_parts);
}

fn flush_user_content_parts(input: &mut Vec<InputItem>, content_parts: &mut Vec<InputContent>) {
    if content_parts.is_empty() {
        return;
    }
    input.push(message_item("user", None, std::mem::take(content_parts)));
}

/// Appends a tool result: a `function_call_output` item and, when the result
/// carries an image, a `user` item with its first image. `block` is the
/// result's block index in its message.
fn append_tool_result(
    result: &zdx_types::ToolResult,
    block: usize,
    input: &mut Vec<InputItem>,
    images: &mut Vec<EmittedImage>,
) {
    let (output, has_image) = crate::shared::extract_tool_result_with_image(&result.content);
    let call_id = result
        .tool_use_id
        .split('|')
        .next()
        .unwrap_or("")
        .to_string();
    if call_id.is_empty() {
        return;
    }

    input.push(function_call_output_item(call_id, output));
    if let Some((mime_type, data)) = has_image {
        if let zdx_types::ToolResultContent::Blocks(inner) = &result.content
            && let Some(inner) = inner
                .iter()
                .position(|part| matches!(part, zdx_types::ToolResultBlock::Image { .. }))
        {
            images.push((input.len(), 0, ImagePosition::ToolResult { block, inner }));
        }
        input.push(message_item(
            "user",
            None,
            vec![input_image_content(&mime_type, &data)],
        ));
    }
}

fn reasoning_replay_item(text: Option<&str>, replay: Option<&ReplayToken>) -> Option<InputItem> {
    let ReplayToken::OpenAI {
        id,
        encrypted_content,
        ..
    } = replay?
    else {
        return None;
    };

    let summary_text = text
        .filter(|value| !value.trim().is_empty())
        .map_or_else(|| "(reasoning)".to_string(), str::to_owned);
    Some(InputItem {
        id: Some(id.clone()),
        item_type: "reasoning".to_string(),
        role: None,
        phase: None,
        content: None,
        call_id: None,
        name: None,
        arguments: None,
        output: None,
        encrypted_content: Some(encrypted_content.clone()),
        summary: Some(vec![SummaryItem {
            item_type: "summary_text",
            text: summary_text,
        }]),
    })
}

fn function_call_item(id: &str, name: &str, arguments: &serde_json::Value) -> InputItem {
    let arguments = serde_json::to_string(arguments).unwrap_or_else(|_| "{}".to_string());
    let mut parts = id.split('|');
    let call_id = parts.next().and_then(non_empty_owned);
    let tool_id = parts.next().and_then(non_empty_owned);

    InputItem {
        id: tool_id,
        item_type: "function_call".to_string(),
        role: None,
        phase: None,
        content: None,
        call_id,
        name: Some(name.to_string()),
        arguments: Some(arguments),
        output: None,
        encrypted_content: None,
        summary: None,
    }
}

fn function_call_output_item(call_id: String, output: String) -> InputItem {
    InputItem {
        id: None,
        item_type: "function_call_output".to_string(),
        role: None,
        phase: None,
        content: None,
        call_id: Some(call_id),
        name: None,
        arguments: None,
        output: Some(output),
        encrypted_content: None,
        summary: None,
    }
}

fn message_item(role: &str, phase: Option<&str>, content: Vec<InputContent>) -> InputItem {
    InputItem {
        id: None,
        item_type: "message".to_string(),
        role: Some(role.to_string()),
        phase: phase.map(std::string::ToString::to_string),
        content: Some(content),
        call_id: None,
        name: None,
        arguments: None,
        output: None,
        encrypted_content: None,
        summary: None,
    }
}

fn assistant_phase_for_blocks(blocks: &[ChatContentBlock]) -> &'static str {
    if blocks
        .iter()
        .any(|block| matches!(block, ChatContentBlock::ToolUse { .. }))
    {
        "commentary"
    } else {
        "final_answer"
    }
}

fn input_image_content(mime_type: &str, data: &str) -> InputContent {
    InputContent::InputImage {
        image_url: format!("data:{mime_type};base64,{data}"),
        detail: Some("auto".to_string()),
    }
}

fn non_empty_owned(value: &str) -> Option<String> {
    (!value.is_empty()).then_some(value.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ChatContentBlock, ChatMessage, MessageContent};

    fn build_input(messages: &[ChatMessage], system: Option<&str>) -> Vec<InputItem> {
        build_input_named(messages, system, None, &ToolNames::default())
    }

    fn reasoning_message(text: &str, id: &str) -> ChatMessage {
        ChatMessage::assistant_blocks(vec![ChatContentBlock::Reasoning(ReasoningBlock {
            text: Some(text.to_string()),
            replay: Some(ReplayToken::OpenAI {
                id: id.to_string(),
                encrypted_content: "enc".to_string(),
                origin: String::new(),
            }),
        })])
    }

    /// Without an opt-in origin, prior turns' encrypted reasoning items are
    /// not replayed: a `current_turn` model reads only the in-flight turn's.
    #[test]
    fn prior_turn_reasoning_items_are_dropped() {
        let messages = vec![
            ChatMessage::user("first"),
            reasoning_message("prior reasoning", "rs_1"),
            ChatMessage::user("second"),
            reasoning_message("current reasoning", "rs_2"),
        ];

        let input = build_input(&messages, None);
        let reasoning: Vec<&InputItem> = input
            .iter()
            .filter(|item| item.item_type == "reasoning")
            .collect();

        assert_eq!(reasoning.len(), 1, "only the current turn's item survives");
        assert_eq!(reasoning[0].id.as_deref(), Some("rs_2"));
    }

    const ORIGIN: &str = "route-a/fp-a/model-a";

    fn config(reasoning_origin: Option<&str>) -> ResponsesConfig {
        ResponsesConfig {
            base_url: "https://example.invalid".to_string(),
            path: "/responses".to_string(),
            model: "model-a".to_string(),
            max_output_tokens: None,
            reasoning_effort: Some("medium".to_string()),
            reasoning_summary: None,
            text_verbosity: None,
            store: Some(false),
            include: Some(vec!["reasoning.encrypted_content".to_string()]),
            stream_options: None,
            prompt_cache_key: Some("thread-a".to_string()),
            parallel_tool_calls: Some(true),
            tool_choice: None,
            truncation: None,
            reasoning_origin: reasoning_origin.map(str::to_owned),
        }
    }

    fn body(config: &ResponsesConfig, messages: &[ChatMessage]) -> serde_json::Value {
        serde_json::to_value(build_request_body(config, messages, &[], Some("system")).unwrap())
            .unwrap()
    }

    fn stamped(id: &str, origin: &str) -> ChatContentBlock {
        ChatContentBlock::Reasoning(ReasoningBlock {
            text: Some("summary".to_string()),
            replay: Some(ReplayToken::OpenAI {
                id: id.to_string(),
                encrypted_content: format!("enc-{id}"),
                origin: origin.to_string(),
            }),
        })
    }

    fn tool_result(id: &str) -> ChatMessage {
        ChatMessage::tool_results(vec![zdx_types::ToolResult {
            tool_use_id: id.to_string(),
            content: zdx_types::ToolResultContent::Text("ok".to_string()),
            is_error: false,
        }])
    }

    /// Turn 1 of a coding thread: reasoning, a tool call, its result, then
    /// reasoning and the answer. Every item comes from `origin`.
    fn first_turn(origin: &str) -> Vec<ChatMessage> {
        vec![
            ChatMessage::user("find the bug"),
            ChatMessage::assistant_blocks(vec![
                stamped("rs_1", origin),
                ChatContentBlock::tool_use("call_1|fc_1", "read", serde_json::json!({"p": "a"})),
            ]),
            tool_result("call_1|fc_1"),
            ChatMessage::assistant_blocks(vec![
                stamped("rs_2", origin),
                ChatContentBlock::text("line 3"),
            ]),
        ]
    }

    fn input_ids(body: &serde_json::Value) -> Vec<String> {
        body["input"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| {
                let kind = item["type"].as_str().unwrap();
                let id = item["id"]
                    .as_str()
                    .or(item["call_id"].as_str())
                    .unwrap_or("");
                format!("{kind}:{id}")
            })
            .collect()
    }

    /// With an opt-in origin, a later turn sends every earlier item of that
    /// origin back in its original place, and asks for `all_turns`. Each
    /// request then extends the previous one, so the prompt cache prefix
    /// holds across the tool round trip and the turn boundary.
    #[test]
    fn opted_in_route_replays_earlier_turns_reasoning_in_order() {
        let config = config(Some(ORIGIN));
        let mut messages = first_turn(ORIGIN);
        let tool_round = body(&config, &messages[..3]);
        let answer_round = body(&config, &messages);
        messages.push(ChatMessage::user("now fix it"));
        let next_turn = body(&config, &messages);

        assert_eq!(next_turn["reasoning"]["context"], "all_turns");
        assert_eq!(
            input_ids(&next_turn),
            [
                "message:",
                "message:",
                "reasoning:rs_1",
                "function_call:fc_1",
                "function_call_output:call_1",
                "reasoning:rs_2",
                "message:",
                "message:",
            ]
        );
        for (earlier, later) in [(&tool_round, &answer_round), (&answer_round, &next_turn)] {
            let earlier = earlier["input"].as_array().unwrap();
            let later = later["input"].as_array().unwrap();
            assert_eq!(&later[..earlier.len()], &earlier[..], "prefix must hold");
        }
    }

    /// An earlier turn's item from another route, credential, or model, or
    /// one saved without an origin (old threads, other routes), stays out.
    /// The in-flight turn keeps replaying its own items whatever their stamp.
    #[test]
    fn opted_in_route_drops_earlier_items_of_another_or_unknown_origin() {
        let config = config(Some(ORIGIN));
        let messages = vec![
            ChatMessage::user("first"),
            ChatMessage::assistant_blocks(vec![
                stamped("rs_same", ORIGIN),
                stamped("rs_other", "route-b/fp-a/model-a"),
                stamped("rs_unknown", ""),
                ChatContentBlock::text("answer"),
            ]),
            ChatMessage::user("second"),
            ChatMessage::assistant_blocks(vec![
                stamped("rs_current_unknown", ""),
                ChatContentBlock::tool_use("call_2|fc_2", "read", serde_json::json!({})),
            ]),
            tool_result("call_2|fc_2"),
        ];

        let ids: Vec<String> = input_ids(&body(&config, &messages))
            .into_iter()
            .filter(|id| id.starts_with("reasoning:"))
            .collect();
        assert_eq!(ids, ["reasoning:rs_same", "reasoning:rs_current_unknown"]);
    }

    /// Routes without an origin (generic Responses backends, other models)
    /// keep the current-turn rule even for stamped items, and send no
    /// `reasoning.context`.
    #[test]
    fn routes_without_an_origin_keep_current_turn_replay() {
        let config = config(None);
        let mut messages = first_turn(ORIGIN);
        messages.push(ChatMessage::user("now fix it"));
        let body = body(&config, &messages);

        assert!(body["reasoning"].get("context").is_none());
        assert!(
            !input_ids(&body)
                .iter()
                .any(|id| id.starts_with("reasoning:"))
        );
    }

    /// A tool loop inside one turn keeps its reasoning items: that is the
    /// continuation `OpenAI` requires them for.
    #[test]
    fn reasoning_item_survives_a_tool_loop_in_the_same_turn() {
        use zdx_types::{ToolResult, ToolResultContent};

        let messages = vec![
            ChatMessage::user("go"),
            reasoning_message("step reasoning", "rs_step"),
            ChatMessage::tool_results(vec![ToolResult {
                tool_use_id: "call_1".to_string(),
                content: ToolResultContent::Text("ok".to_string()),
                is_error: false,
            }]),
        ];

        let input = build_input(&messages, None);

        assert!(
            input
                .iter()
                .any(|item| item.item_type == "reasoning" && item.id.as_deref() == Some("rs_step")),
            "the in-flight turn's reasoning item must survive its tool round trip"
        );
    }

    fn image(message: usize, image: usize) -> RequestPointer {
        RequestPointer::Image { message, image }
    }

    fn image_block() -> zdx_types::ToolResultBlock {
        zdx_types::ToolResultBlock::Image {
            mime_type: "image/png".to_string(),
            data: "AAAA".to_string(),
        }
    }

    /// A rejection names an input item. The system prompt item and messages
    /// that become several items shift item indexes away from message
    /// indexes, so the error gets the index of the message the item came
    /// from: here the tool-result message, not the user image before it.
    #[test]
    fn rejected_input_item_is_mapped_to_its_message() {
        let messages = vec![
            ChatMessage {
                role: "user".to_string(),
                phase: None,
                context: None,
                context_key: None,
                content: MessageContent::Blocks(vec![
                    ChatContentBlock::text("compare"),
                    ChatContentBlock::Image {
                        mime_type: "image/png".to_string(),
                        data: "BBBB".to_string(),
                    },
                ]),
            },
            ChatMessage::assistant_blocks(vec![
                ChatContentBlock::text("Reading."),
                ChatContentBlock::tool_use("call_1|fc_1", "read", serde_json::json!({})),
            ]),
            ChatMessage::tool_results(vec![zdx_types::ToolResult {
                tool_use_id: "call_1|fc_1".to_string(),
                content: zdx_types::ToolResultContent::Blocks(vec![
                    zdx_types::ToolResultBlock::Text {
                        text: "{}".to_string(),
                    },
                    image_block(),
                ]),
                is_error: false,
            }]),
        ];
        let (input, sources) =
            build_input_with_sources(&messages, Some("system"), None, &ToolNames::default());
        assert_eq!(
            sources.messages,
            [None, Some(0), Some(1), Some(1), Some(2), Some(2)],
            "developer, user, assistant text, call, output, image"
        );
        assert_eq!(input.len(), sources.messages.len());

        let reject = |body: &str| {
            let err: anyhow::Error = ProviderError::http_status(400, body).into();
            let err = with_request_pointer(err, &sources)
                .downcast::<ProviderError>()
                .unwrap();
            err.request_pointer
        };
        let named = r#"{"error":{"message":"invalid image data at input[5].content[0]"}}"#;
        assert_eq!(reject(named), Some(image(2, 0)));
        let system = r#"{"error":{"message":"Invalid value at input[0]"}}"#;
        assert_eq!(reject(system), Some(RequestPointer::Other));
        let out_of_range = r#"{"error":{"message":"invalid image data at input[9]"}}"#;
        assert_eq!(reject(out_of_range), Some(RequestPointer::Other));
        let call = r#"{"error":{"message":"invalid image data at input[3]"}}"#;
        assert_eq!(reject(call), Some(RequestPointer::Other));
        assert_eq!(reject("invalid image data"), None);
    }

    /// `input[n].content[m]` is a wire position: the system prompt shifts
    /// items, a tool result splits a user message into several items, and a
    /// part index counts text parts too. Each wire image maps back to its
    /// index in the message's image list, so only the rejected one is named.
    /// A position that is not exactly one image is `Other`, never a guess.
    #[test]
    fn rejected_image_part_is_mapped_through_wire_offsets() {
        let inline = |data: &str| ChatContentBlock::Image {
            mime_type: "image/png".to_string(),
            data: data.to_string(),
        };
        let messages = vec![
            ChatMessage::user("hi"),
            ChatMessage {
                role: "user".to_string(),
                phase: None,
                context: None,
                context_key: None,
                content: MessageContent::Blocks(vec![
                    ChatContentBlock::text("compare"),
                    inline("A"),
                    inline("B"),
                    ChatContentBlock::ToolResult(zdx_types::ToolResult {
                        tool_use_id: "call_1|fc_1".to_string(),
                        content: zdx_types::ToolResultContent::Blocks(vec![
                            zdx_types::ToolResultBlock::Text {
                                text: "{}".to_string(),
                            },
                            image_block(),
                        ]),
                        is_error: false,
                    }),
                    ChatContentBlock::text("and"),
                    inline("C"),
                ]),
            },
        ];
        let (input, sources) =
            build_input_with_sources(&messages, Some("system"), None, &ToolNames::default());
        assert_eq!(
            sources.messages,
            [None, Some(0), Some(1), Some(1), Some(1), Some(1)],
            "developer, user, user[text, A, B], output, user[tool image], user[text, C]"
        );
        assert_eq!(input.len(), sources.messages.len());
        let wire: Vec<_> = sources
            .images
            .iter()
            .map(|wire| (wire.item, wire.part, wire.image))
            .collect();
        assert_eq!(wire, [(2, 1, 0), (2, 2, 1), (4, 0, 2), (5, 1, 3)]);

        let reject = |message: &str| {
            let body = serde_json::json!({ "error": { "message": message } }).to_string();
            let err: anyhow::Error = ProviderError::http_status(400, &body).into();
            let err = with_request_pointer(err, &sources)
                .downcast::<ProviderError>()
                .unwrap();
            err.request_pointer
        };
        assert_eq!(
            reject("Invalid 'input[2].content[2].image_url'. invalid image data"),
            Some(image(1, 1))
        );
        assert_eq!(
            reject("invalid image data at input[4].content[0]"),
            Some(image(1, 2))
        );
        assert_eq!(
            reject("invalid image data at input[5].content[1]"),
            Some(image(1, 3))
        );
        assert_eq!(reject("invalid image data at input[4]"), Some(image(1, 2)));
        let other = Some(RequestPointer::Other);
        assert_eq!(
            reject("invalid image data at input[2]"),
            other,
            "two images"
        );
        assert_eq!(
            reject("invalid image data at input[2].content[0]"),
            other,
            "text"
        );
        assert_eq!(reject("invalid image data at input[2].content[9]"), other);
        assert_eq!(
            reject("invalid image data at input[3]"),
            other,
            "call output"
        );
        assert_eq!(reject("invalid image data at input[0]"), other, "system");
    }

    #[test]
    fn assistant_text_messages_are_marked_as_final_answer() {
        let messages = vec![ChatMessage {
            role: "assistant".to_string(),
            phase: None,
            context: None,
            context_key: None,
            content: MessageContent::Text("Done.".to_string()),
        }];

        let input = build_input(&messages, None);
        assert_eq!(input.len(), 1);
        assert_eq!(input[0].role.as_deref(), Some("assistant"));
        assert_eq!(input[0].phase.as_deref(), Some("final_answer"));
    }

    #[test]
    fn assistant_tool_preambles_are_marked_as_commentary() {
        let messages = vec![ChatMessage::assistant_blocks(vec![
            ChatContentBlock::text("I’ll inspect the file first."),
            ChatContentBlock::ToolUse {
                id: "call_1".to_string(),
                name: "read".to_string(),
                input: serde_json::json!({"file_path": "src/main.rs"}),
                id_origin: zdx_types::IdOrigin::Synthesized,
                replay: None,
            },
        ])];

        let input = build_input(&messages, None);
        let assistant_message = input
            .iter()
            .find(|item| item.role.as_deref() == Some("assistant"))
            .expect("assistant message");
        assert_eq!(assistant_message.phase.as_deref(), Some("commentary"));
    }

    #[test]
    fn explicit_assistant_phase_is_preserved_on_replay() {
        let messages = vec![ChatMessage::assistant_text(
            "Working on it.",
            Some("commentary".to_string()),
        )];

        let input = build_input(&messages, None);
        assert_eq!(input[0].phase.as_deref(), Some("commentary"));
    }

    #[test]
    fn tool_choice_is_omitted_when_no_tools_are_specified() {
        let config = ResponsesConfig {
            base_url: "https://api.x.ai/v1".to_string(),
            path: "/responses".to_string(),
            model: "grok-4.5".to_string(),
            max_output_tokens: None,
            reasoning_effort: None,
            reasoning_summary: None,
            text_verbosity: None,
            store: Some(false),
            include: None,
            stream_options: None,
            prompt_cache_key: None,
            parallel_tool_calls: Some(true),
            tool_choice: Some("auto".to_string()),
            truncation: None,
            reasoning_origin: None,
        };

        let without_tools = request_body(&config, vec![], &[], &ToolNames::default());
        assert!(without_tools.tools.is_none());
        assert!(without_tools.tool_choice.is_none());
    }
}
