use serde::{Deserialize, Serialize};
use serde_json::Value;

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_false(value: &bool) -> bool {
    !*value
}

/// Token usage data for a single API request.
///
/// Used for both persistence (in thread files) and runtime tracking.
/// Supports event-sourcing: each request saves its own Usage, and cumulative
/// totals are derived by summing all events.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    /// Input tokens (non-cached) for this request
    pub input: u64,
    /// Output tokens for this request
    pub output: u64,
    /// Tokens read from cache for this request
    pub cache_read: u64,
    /// Tokens written to cache for this request
    pub cache_write: u64,
}

impl Usage {
    /// Creates a new Usage with all fields set.
    pub fn new(input: u64, output: u64, cache_read: u64, cache_write: u64) -> Self {
        Self {
            input,
            output,
            cache_read,
            cache_write,
        }
    }

    /// Total tokens for this request (for context window calculation).
    pub fn total(&self) -> u64 {
        self.input + self.output + self.cache_read + self.cache_write
    }

    /// Context tokens (input side) for context window percentage.
    pub fn context_input(&self) -> u64 {
        self.input + self.cache_read + self.cache_write
    }

    /// Adds another Usage to this one (for accumulation).
    pub fn add(&mut self, other: &Usage) {
        self.input += other.input;
        self.output += other.output;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
    }

    /// Returns a new Usage that is the sum of self and other.
    #[must_use]
    pub fn plus(&self, other: &Usage) -> Usage {
        Usage {
            input: self.input + other.input,
            output: self.output + other.output,
            cache_read: self.cache_read + other.cache_read,
            cache_write: self.cache_write + other.cache_write,
        }
    }
}

impl std::ops::Add for Usage {
    type Output = Usage;

    fn add(self, other: Usage) -> Usage {
        self.plus(&other)
    }
}

impl std::ops::AddAssign for Usage {
    fn add_assign(&mut self, other: Usage) {
        self.add(&other);
    }
}

/// Current schema version for new threads.
pub const SCHEMA_VERSION: u32 = 1;

/// A thread event (polymorphic, tag-based).
///
/// This enum represents all event types that can be persisted in a thread.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ThreadEvent {
    /// Meta event: first line of a v1+ thread file.
    Meta {
        schema_version: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        root_path: Option<String>,
        /// The ID of the parent thread this was handed off from (if any).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        handoff_from: Option<String>,
        /// Origin kind for threads spawned by another agent run (e.g.
        /// `"subagent"`, `"helper:title"`). `None` for top-level user threads.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin_kind: Option<String>,
        /// Parent thread id that spawned this run (subagent/helper). `None`
        /// for top-level user threads.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_thread_id: Option<String>,
        /// Named subagent (e.g. `"explorer"`) when `origin_kind == "subagent"`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subagent_name: Option<String>,
        /// Model override for this thread (overrides config.model).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model_override: Option<String>,
        /// Thinking override for this thread (overrides `config.thinking_level`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thinking_override: Option<crate::config::ThinkingLevel>,
        /// Whether the next qualifying user message should generate the topic title.
        #[serde(default, skip_serializing_if = "is_false")]
        pending_topic_title: bool,
        /// Source thread this thread aliases (redirects) to. When set, the bot
        /// loads history from and persists new events to the source thread; this
        /// thread stays a thin pointer (used by Telegram "resume" topics).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        alias_to: Option<String>,
        /// Marks a Telegram mirror topic for a managed worker thread. Messages
        /// in such topics are queued into the worker FIFO instead of running an
        /// in-process turn (the worker child process owns the aliased JSONL).
        #[serde(default, skip_serializing_if = "is_false")]
        worker_topic: bool,
        /// Subagent profile an orchestrator worker runs as (e.g.
        /// `"html-artifact-specialist"`): every worker run of the thread uses
        /// that profile's prompt, tools, and model. Not a persistent profile
        /// (`subagent_name`), so the thread stays an ordinary worker.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worker_subagent: Option<String>,
        ts: String,
    },

    /// Message event: user or assistant text.
    Message {
        role: String,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        phase: Option<String>,
        /// Serialized `<runtime_context>` block attached to a user message.
        /// Persisted here so replay reconstructs the exact provider-visible
        /// projection (`live == replay == what was sent`). `text` stays pure
        /// for titles, search, exports, and UI. `None` on assistant messages
        /// and older transcripts.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context: Option<String>,
        /// Stable change key of the attached context block (SHA-256 over the
        /// update-eligible sections only). Persisted so later turns/processes
        /// can detect a meaningful environment/capability update without
        /// re-attaching on ambient tree/memory churn.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context_key: Option<String>,
        /// Note the turn sent as the last text block of this user message
        /// (the orchestrator's `<live_workers>` list). Persisted so replay
        /// sends the same bytes again and the provider's prompt cache keeps
        /// matching; `text` stays pure for titles, search, exports, and UI.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input_note: Option<String>,
        /// Provider-specific replay metadata (e.g. Gemini per-text-part
        /// `thoughtSignature`). Persisted so the request builder can replay
        /// the signature exactly on the next turn. Defaults to `None` for
        /// older transcripts.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replay: Option<crate::providers::ReplayToken>,
        ts: String,
    },

    /// Tool use event: model requested a tool call.
    ToolUse {
        id: String,
        name: String,
        input: Value,
        /// Whether `id` was emitted by the provider (`Real`) or synthesized
        /// locally because the provider omitted one (`Synthesized`). Used by
        /// the Gemini request builder to decide whether to replay the id on
        /// the wire. Defaults to `Synthesized` for migration safety.
        #[serde(default)]
        id_origin: zdx_types::IdOrigin,
        /// Provider-specific replay metadata (e.g. Gemini per-tool-call
        /// `thoughtSignature`). Defaults to `None` for older transcripts.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replay: Option<crate::providers::ReplayToken>,
        ts: String,
    },

    /// Tool result event: output from tool execution.
    ToolResult {
        tool_use_id: String,
        output: Value,
        ok: bool,
        /// Client-observed execution duration. Absent on older threads and
        /// synthetic results that did not execute a real tool.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
        /// Explicit client-observed execution boundaries. Absent on older
        /// threads and synthetic results without an honest execution span.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_at: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        completed_at: Option<String>,
        ts: String,
    },

    /// Interrupted event: thread was interrupted by user.
    Interrupted {
        #[serde(default = "default_interrupted_role")]
        role: String,
        #[serde(default = "default_interrupted_text")]
        text: String,
        ts: String,
    },

    /// Reasoning event: provider-agnostic reasoning block with replay data.
    Reasoning {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replay: Option<crate::providers::ReplayToken>,
        ts: String,
    },

    /// Usage event: token usage snapshot after a turn.
    Usage {
        input_tokens: u64,
        output_tokens: u64,
        cache_read_tokens: u64,
        cache_write_tokens: u64,
        /// Model id that produced this usage. `None` on older transcripts and
        /// on usage recorded before per-request attribution existed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// Provider id that served the request (e.g. `anthropic`, `claude-cli`,
        /// or a custom provider name). `None` on older transcripts.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
        /// Wall-clock request duration in milliseconds. `Some` only on the
        /// terminal usage event of a successful request. `None` on older
        /// transcripts and interim/failed usage.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
        /// Time-to-first-token in milliseconds. `Some` only on the terminal
        /// usage event when content arrived. `None` on older transcripts.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ttft_ms: Option<u64>,
        /// Explicit boundaries for the successful provider request. Absent on
        /// interim/failed usage and older transcripts.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_at: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        completed_at: Option<String>,
        /// Fingerprint of the request's system prompt, tool definitions, and
        /// thinking level (see `AgentEvent::UsageUpdate`). A change between
        /// two requests means the provider cache prefix changed. `None` on
        /// older transcripts.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prefix_key: Option<String>,
        /// Explicit prompt-cache TTL the request asked for, in seconds (see
        /// `AgentEvent::UsageUpdate`). `None` when it used the route default,
        /// and on older transcripts, whose requests never asked for one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_ttl_secs: Option<u64>,
        /// Whether the provider reported this request's cache-read count.
        /// `Some(false)`: `cache_read_tokens` is 0 but unknown, not a
        /// confirmed 0. `None` on routes that do not record it and on older
        /// transcripts, where a Gemini-wire 0 stays ambiguous.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_read_reported: Option<bool>,
        /// Counts of the input items the provider reported withholding from
        /// the model for this request (`{}`: it reported none). `None` when
        /// the response carried no report and on older transcripts.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input_transformations: Option<zdx_types::InputTransformations>,
        /// UTF-8 byte sizes of what ZDX assembled for this request, per part,
        /// and its image count (`zdx_types::PromptBytes`; no content). Kept on
        /// the request's prompt-bearing event only. `None` on older
        /// transcripts and on events that carry no prompt.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_bytes: Option<zdx_types::PromptBytes>,
        ts: String,
    },

    /// Informational notice from the model or runtime
    /// (e.g. `refusal`, `model_context_window_exceeded`).
    ///
    /// Persisted so the UI can render it on thread reload, but never
    /// rehydrated as a chat message — it is purely informational and
    /// MUST NOT be sent back to providers as part of the conversation.
    Notice {
        kind: zdx_types::NoticeKind,
        message: String,
        ts: String,
    },

    /// What a chat surface actually delivered for the preceding final reply
    /// (see `crate::core::delivery`). A pending record is written before the
    /// sends and the outcome after them, with the same `record.id`; the later
    /// one wins. Replay projects undelivered items into the next user message.
    Delivery {
        #[serde(flatten)]
        record: crate::core::delivery::DeliveryRecord,
        ts: String,
    },

    /// The provider rejected the earlier turns' thinking a request sent back
    /// (`AgentEvent::ThinkingReplayCutoff`). On replay, signed thinking before
    /// the turn this event belongs to is not sent back again
    /// (`zdx_types::cut_earlier_thinking_replay`). Holds no reasoning content.
    ThinkingReplayCutoff { ts: String },

    /// A message another run posted into this chat conversation (see
    /// `crate::core::posted`). Never a conversation turn: replay projects it
    /// into the next user message as a note.
    Posted {
        #[serde(flatten)]
        post: crate::core::posted::PostedMessage,
        ts: String,
    },
}

impl ThreadEvent {
    /// Creates a new meta event with an optional root path.
    pub fn meta_with_root(root_path: Option<String>) -> Self {
        Self::Meta {
            schema_version: SCHEMA_VERSION,
            title: None,
            root_path,
            handoff_from: None,
            origin_kind: None,
            parent_thread_id: None,
            subagent_name: None,
            model_override: None,
            thinking_override: None,
            pending_topic_title: false,
            alias_to: None,
            worker_topic: false,
            worker_subagent: None,
            ts: chrono_timestamp(),
        }
    }

    /// Creates a new meta event with root path and handoff source.
    pub fn meta_with_root_and_source(
        root_path: Option<String>,
        handoff_from: Option<String>,
    ) -> Self {
        Self::Meta {
            schema_version: SCHEMA_VERSION,
            title: None,
            root_path,
            handoff_from,
            origin_kind: None,
            parent_thread_id: None,
            subagent_name: None,
            model_override: None,
            thinking_override: None,
            pending_topic_title: false,
            alias_to: None,
            worker_topic: false,
            worker_subagent: None,
            ts: chrono_timestamp(),
        }
    }

    /// Creates a new meta event carrying subagent/helper lineage.
    pub fn meta_with_lineage(
        root_path: Option<String>,
        handoff_from: Option<String>,
        origin_kind: Option<String>,
        parent_thread_id: Option<String>,
        subagent_name: Option<String>,
    ) -> Self {
        Self::Meta {
            schema_version: SCHEMA_VERSION,
            title: None,
            root_path,
            handoff_from,
            origin_kind,
            parent_thread_id,
            subagent_name,
            model_override: None,
            thinking_override: None,
            pending_topic_title: false,
            alias_to: None,
            worker_topic: false,
            worker_subagent: None,
            ts: chrono_timestamp(),
        }
    }

    /// Creates a new user message event.
    pub fn user_message(text: impl Into<String>) -> Self {
        Self::user_message_with_context(text, None, None)
    }

    /// Creates a new user message event with an optional runtime-context block
    /// and its change key.
    pub fn user_message_with_context(
        text: impl Into<String>,
        context: Option<String>,
        context_key: Option<String>,
    ) -> Self {
        Self::Message {
            role: "user".to_string(),
            text: text.into(),
            phase: None,
            context,
            context_key,
            input_note: None,
            replay: None,
            ts: chrono_timestamp(),
        }
    }

    /// Sets the note a user message sent after its text (see
    /// [`ThreadEvent::Message`]'s `input_note`). Other events are unchanged.
    #[must_use]
    pub fn with_input_note(mut self, note: Option<String>) -> Self {
        if let Self::Message { input_note, .. } = &mut self {
            *input_note = note;
        }
        self
    }

    /// Creates a new assistant message event.
    pub fn assistant_message(text: impl Into<String>) -> Self {
        Self::assistant_message_with_phase(text, None)
    }

    /// Creates a new assistant message event with optional phase.
    pub fn assistant_message_with_phase(text: impl Into<String>, phase: Option<String>) -> Self {
        Self::Message {
            role: "assistant".to_string(),
            text: text.into(),
            phase,
            context: None,
            context_key: None,
            input_note: None,
            replay: None,
            ts: chrono_timestamp(),
        }
    }

    /// Creates a new tool use event with synthesized id and no replay metadata.
    pub fn tool_use(id: impl Into<String>, name: impl Into<String>, input: Value) -> Self {
        Self::ToolUse {
            id: id.into(),
            name: name.into(),
            input,
            id_origin: zdx_types::IdOrigin::Synthesized,
            replay: None,
            ts: chrono_timestamp(),
        }
    }

    /// Creates a new tool result event.
    pub fn tool_result(tool_use_id: impl Into<String>, output: Value, ok: bool) -> Self {
        Self::ToolResult {
            tool_use_id: tool_use_id.into(),
            output,
            ok,
            duration_ms: None,
            started_at: None,
            completed_at: None,
            ts: chrono_timestamp(),
        }
    }

    /// Creates a new interrupted event.
    pub fn interrupted() -> Self {
        Self::Interrupted {
            role: default_interrupted_role(),
            text: default_interrupted_text(),
            ts: chrono_timestamp(),
        }
    }

    /// Creates a delivery event for a reply sent to a chat surface.
    pub fn delivery(record: crate::core::delivery::DeliveryRecord) -> Self {
        Self::Delivery {
            record,
            ts: chrono_timestamp(),
        }
    }

    /// Creates an event for a message another run posted into this chat.
    pub fn posted(post: crate::core::posted::PostedMessage) -> Self {
        Self::Posted {
            post,
            ts: chrono_timestamp(),
        }
    }

    /// Creates a new reasoning event.
    pub fn reasoning(text: Option<String>, replay: Option<crate::providers::ReplayToken>) -> Self {
        Self::Reasoning {
            text,
            replay,
            ts: chrono_timestamp(),
        }
    }

    /// Creates a new usage event with optional model/provider attribution and
    /// per-request latency (present only on a request's terminal usage event).
    pub fn usage(
        usage: Usage,
        model: Option<String>,
        provider: Option<String>,
        duration_ms: Option<u64>,
        ttft_ms: Option<u64>,
    ) -> Self {
        Self::usage_with_span(usage, model, provider, duration_ms, ttft_ms, None, None)
    }

    /// Creates a usage event with optional model/provider attribution,
    /// latency, and explicit request boundaries.
    pub fn usage_with_span(
        usage: Usage,
        model: Option<String>,
        provider: Option<String>,
        duration_ms: Option<u64>,
        ttft_ms: Option<u64>,
        started_at: Option<String>,
        completed_at: Option<String>,
    ) -> Self {
        Self::Usage {
            input_tokens: usage.input,
            output_tokens: usage.output,
            cache_read_tokens: usage.cache_read,
            cache_write_tokens: usage.cache_write,
            model,
            provider,
            duration_ms,
            ttft_ms,
            started_at,
            completed_at,
            prefix_key: None,
            cache_ttl_secs: None,
            cache_read_reported: None,
            input_transformations: None,
            prompt_bytes: None,
            ts: chrono_timestamp(),
        }
    }

    /// Sets the request prefix fingerprint of a usage event (see
    /// [`ThreadEvent::Usage`]'s `prefix_key`). Other events are unchanged.
    #[must_use]
    pub fn with_prefix_key(mut self, key: Option<String>) -> Self {
        if let Self::Usage { prefix_key, .. } = &mut self {
            *prefix_key = key;
        }
        self
    }

    /// Sets the explicit prompt-cache TTL of a usage event (see
    /// [`ThreadEvent::Usage`]'s `cache_ttl_secs`). Other events are unchanged.
    #[must_use]
    pub fn with_cache_ttl_secs(mut self, ttl_secs: Option<u64>) -> Self {
        if let Self::Usage { cache_ttl_secs, .. } = &mut self {
            *cache_ttl_secs = ttl_secs;
        }
        self
    }

    /// Sets whether the provider reported the cache read of a usage event
    /// (see [`ThreadEvent::Usage`]'s `cache_read_reported`). Other events are
    /// unchanged.
    #[must_use]
    pub fn with_cache_read_reported(mut self, reported: Option<bool>) -> Self {
        if let Self::Usage {
            cache_read_reported,
            ..
        } = &mut self
        {
            *cache_read_reported = reported;
        }
        self
    }

    /// Sets the input-transformation report of a usage event (see
    /// [`ThreadEvent::Usage`]'s `input_transformations`). Other events are
    /// unchanged.
    #[must_use]
    pub fn with_input_transformations(
        mut self,
        report: Option<zdx_types::InputTransformations>,
    ) -> Self {
        if let Self::Usage {
            input_transformations,
            ..
        } = &mut self
        {
            *input_transformations = report;
        }
        self
    }

    /// Sets the assembled prompt sizes of a usage event (see
    /// [`ThreadEvent::Usage`]'s `prompt_bytes`). Other events are unchanged.
    #[must_use]
    pub fn with_prompt_bytes(mut self, bytes: Option<zdx_types::PromptBytes>) -> Self {
        if let Self::Usage { prompt_bytes, .. } = &mut self {
            *prompt_bytes = bytes;
        }
        self
    }

    /// Converts an `AgentEvent` to a `ThreadEvent` if applicable.
    ///
    /// Streaming `AgentEvent`s (text/reasoning/tool-input deltas and their
    /// `*Completed` siblings) are intentionally not persisted here.
    /// `UsagePersistor` consumes `TurnCheckpoint` / `TurnFinished` and
    /// writes ordered batches of `ThreadEvent`s by walking the snapshot
    /// `messages: Vec<ChatMessage>` from `prior_message_count..` (see
    /// `flush_messages`). This guarantees on-disk block order matches what
    /// the provider streamed, which Gemini's implicit prompt cache
    /// depends on.
    ///
    /// This function still produces:
    /// - `ThreadEvent::Interrupted` as an interruption marker. Partial
    ///   assistant blocks for the interrupted turn are flushed by
    ///   `flush_messages` as a `commentary`-phased `Message` event before
    ///   this marker, so consumers can detect interruption without the
    ///   marker itself carrying any payload.
    /// - `ThreadEvent::Notice` for non-fatal informational notices.
    pub fn from_agent(event: &crate::core::events::AgentEvent) -> Option<Self> {
        use crate::core::events::AgentEvent;

        match event {
            AgentEvent::TurnFinished {
                status: crate::core::events::TurnStatus::Interrupted,
                ..
            } => Some(Self::interrupted()),
            AgentEvent::TurnFinished {
                status: crate::core::events::TurnStatus::Failed { message, .. },
                ..
            } => Some(Self::turn_failed(message)),
            // Persist informational notices (refusal, context window
            // exceeded) as a non-replayable thread event so they survive
            // reload but are NEVER re-sent to the provider as part of
            // the conversation history.
            AgentEvent::ThinkingReplayCutoff => Some(Self::ThinkingReplayCutoff {
                ts: chrono_timestamp(),
            }),
            AgentEvent::Notice { kind, message, .. } => Some(Self::Notice {
                kind: kind.clone(),
                message: message.clone(),
                ts: chrono_timestamp(),
            }),
            // Streaming events are consumed by the TUI directly; persistence
            // batches them via `flush_messages` on `TurnCheckpoint` /
            // `TurnFinished`.
            _ => None,
        }
    }
}

/// Longest error text a `turn_failed` notice keeps, in characters.
pub const TURN_FAILED_MAX_CHARS: usize = 1000;

impl ThreadEvent {
    /// The notice saved for a failed turn: the error's message (never its
    /// `details`, which can hold a whole response body), with credentials
    /// redacted and cut to [`TURN_FAILED_MAX_CHARS`].
    #[must_use]
    pub fn turn_failed(message: &str) -> Self {
        let mut text = redact_secrets(message.trim());
        if let Some((cut, _)) = text.char_indices().nth(TURN_FAILED_MAX_CHARS) {
            text.truncate(cut);
            text.push('…');
        }
        Self::Notice {
            kind: zdx_types::NoticeKind::TurnFailed,
            message: text,
            ts: chrono_timestamp(),
        }
    }
}

/// Key prefixes of the providers and services zdx talks to.
const SECRET_PREFIXES: [&str; 9] = [
    "sk-",
    "xai-",
    "AIza",
    "ghp_",
    "gho_",
    "ghs_",
    "github_pat_",
    "xoxb-",
    "glpat-",
];

/// Replaces what looks like a credential with `[redacted]`: the word after
/// `Bearer`, a word with a known key prefix, a `key=`/`token=` value, and
/// any word of 40 or more key characters.
#[must_use]
pub fn redact_secrets(text: &str) -> String {
    let is_key_char =
        |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | '+' | '=');
    let mut out = String::with_capacity(text.len());
    let mut after_bearer = false;
    let mut rest = text;
    while !rest.is_empty() {
        let start = rest
            .find(|c: char| !c.is_whitespace())
            .unwrap_or(rest.len());
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let word = &rest[..end];
        rest = &rest[end..];
        if word.is_empty() {
            continue;
        }
        let core = word.trim_matches(|c: char| !is_key_char(c) || c == '.');
        let lower = core.to_ascii_lowercase();
        let assigned = [
            "key=",
            "token=",
            "secret=",
            "password=",
            "api_key=",
            "access_token=",
        ]
        .iter()
        .find_map(|label| lower.find(label).map(|at| at + label.len()))
        .filter(|at| *at < core.len());
        let secret = after_bearer
            || SECRET_PREFIXES
                .iter()
                .any(|prefix| core.starts_with(prefix) && core.len() >= prefix.len() + 8)
            || (core.len() >= 40
                && core.chars().all(is_key_char)
                && core.chars().any(|c| c.is_ascii_digit()));
        after_bearer = lower == "bearer";
        if secret && !core.is_empty() {
            out.push_str(&word.replacen(core, "[redacted]", 1));
        } else if let Some(at) = assigned {
            out.push_str(&word.replacen(&core[at..], "[redacted]", 1));
        } else {
            out.push_str(word);
        }
    }
    out
}

fn default_interrupted_role() -> String {
    "system".to_string()
}

fn default_interrupted_text() -> String {
    "Interrupted".to_string()
}

/// Returns an RFC3339 UTC timestamp string.
/// Indices of `Delivery` events replaced by a later event with the same record
/// id (a pending record followed by its outcome). Display paths skip them so
/// one reply shows one delivery state.
#[must_use]
pub fn superseded_deliveries(events: &[ThreadEvent]) -> std::collections::HashSet<usize> {
    let mut last_by_id: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    let mut superseded = std::collections::HashSet::new();
    for (idx, event) in events.iter().enumerate() {
        if let ThreadEvent::Delivery { record, .. } = event
            && let Some(previous) = last_by_id.insert(record.id.as_str(), idx)
        {
            superseded.insert(previous);
        }
    }
    superseded
}

pub(crate) fn chrono_timestamp() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub(crate) fn normalize_title(title: impl Into<String>) -> Option<String> {
    let trimmed = title.into().trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}
