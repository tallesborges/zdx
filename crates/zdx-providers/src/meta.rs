//! Meta Model API provider (Responses API).
//!
//! Serves Meta's Muse Wonder and Muse Spark models. Chat Completions is deliberately not
//! used: Meta redacts `reasoning_content` to empty for external keys and
//! exposes no reasoning summaries there, so thinking would never display.
//! The Responses API requests a natural-language summary via
//! `reasoning: { effort, summary: "auto" }` (streamed as
//! `response.reasoning_summary_text.*` events, already handled by the shared
//! Responses SSE parser) and replays reasoning statelessly across multi-turn
//! tool loops via `include: ["reasoning.encrypted_content"]`.

use anyhow::Result;
use reqwest::header::{HeaderMap, HeaderValue};
use zdx_types::ToolDefinition;

use crate::openai::responses::{ResponsesConfig, send_responses_stream};
use crate::shared::merge_system_prompt;
use crate::{ProviderKind, ProviderStream};

const RESPONSES_PATH: &str = "/responses";

/// Bare model id, with any `provider:` prefix stripped.
fn bare_model_id(model: &str) -> &str {
    model.rsplit(':').next().unwrap_or(model)
}

/// Whether this Muse model accepts the `max` reasoning effort.
/// Per Meta docs, `max` is supported by `muse-wonder-1.0`, Muse Wonder Full,
/// and Standard-tier `muse-spark-1.3`; `muse-spark-1.3-contributor` rejects
/// it. The Muse Code `muse-wonder-1.0-contributor` id also accepts it
/// (verified live 2026-10-12, as was `muse-wonder-full-1.0`).
fn supports_max_effort(model: &str) -> bool {
    matches!(
        bare_model_id(model),
        "muse-wonder-full-1.0"
            | "muse-wonder-1.0"
            | "muse-wonder-1.0-contributor"
            | "muse-spark-1.3"
    )
}

/// Maps a ZDX thinking level to Meta's `reasoning_effort` vocabulary.
/// Muse models always reason: `"none"` is HTTP 400 and omitting the field
/// hands depth to the model (~20x the tokens of `minimal` on trivial turns,
/// measured 2026-09-16), so `Off` clamps to `minimal` — the lowest accepted
/// effort — and the caller keeps the summary off so nothing is displayed.
pub(crate) fn reasoning_effort_from_thinking_level(
    level: zdx_types::ThinkingLevel,
    model: &str,
) -> &'static str {
    match level {
        zdx_types::ThinkingLevel::Off => "minimal",
        zdx_types::ThinkingLevel::Low => "low",
        zdx_types::ThinkingLevel::Medium => "medium",
        zdx_types::ThinkingLevel::High => "high",
        zdx_types::ThinkingLevel::Max if supports_max_effort(model) => "max",
        zdx_types::ThinkingLevel::XHigh | zdx_types::ThinkingLevel::Max => "xhigh",
    }
}

/// Builds the shared Muse Responses configuration.
///
/// Shared with the `muse-code` subscription provider, which sends the same
/// request shape with an OAuth-minted key instead of an API key.
pub(crate) fn responses_config(
    base_url: String,
    model: String,
    max_tokens: Option<u32>,
    prompt_cache_key: Option<String>,
    reasoning_effort: String,
    reasoning_summary: bool,
) -> ResponsesConfig {
    // A reasoning summary is what makes thinking visible: raw reasoning
    // stays private on Meta's API, so request the compact `auto` summary
    // whenever thinking is enabled. Summaries are best-effort — Meta may
    // return an empty summary when the model barely reasons.
    ResponsesConfig {
        base_url,
        path: RESPONSES_PATH.to_string(),
        model,
        max_output_tokens: max_tokens,
        reasoning_effort: Some(reasoning_effort),
        reasoning_summary: reasoning_summary.then(|| "auto".to_string()),
        text_verbosity: None,
        store: Some(false),
        include: Some(vec!["reasoning.encrypted_content".to_string()]),
        stream_options: None,
        prompt_cache_key,
        parallel_tool_calls: Some(true),
        tool_choice: Some("auto".to_string()),
        truncation: None,
        reasoning_origin: None,
    }
}

/// Meta Model API configuration.
#[derive(Debug, Clone)]
pub struct MetaConfig {
    pub api_key: String,
    pub base_url: String,
    pub model: String,
    pub max_tokens: Option<u32>,
    pub prompt_cache_key: Option<String>,
    pub reasoning_effort: String,
    /// Request a natural-language reasoning summary. Off when thinking is
    /// `off`: the model still reasons at `minimal`, but nothing is displayed.
    pub reasoning_summary: bool,
}

impl MetaConfig {
    /// Creates a new config from environment/config.
    ///
    /// Authentication resolution order:
    /// 1. `config_api_key` parameter (from config file)
    /// 2. `META_API_KEY` environment variable
    ///
    /// Environment variables:
    /// - `META_API_KEY` (fallback if not in config)
    /// - `META_API_BASE` (optional base URL override)
    ///
    /// # Errors
    /// Returns an error if the API key / base URL cannot be resolved.
    pub fn from_env(
        model: String,
        max_tokens: Option<u32>,
        config_base_url: Option<&str>,
        config_api_key: Option<&str>,
        prompt_cache_key: Option<String>,
        reasoning_effort: String,
        reasoning_summary: bool,
    ) -> Result<Self> {
        let api_key = ProviderKind::Meta.resolve_api_key(config_api_key)?;
        let base_url = ProviderKind::Meta.resolve_base_url(config_base_url)?;

        Ok(Self {
            api_key,
            base_url,
            model,
            max_tokens,
            prompt_cache_key,
            reasoning_effort,
            reasoning_summary,
        })
    }
}

fn build_headers(api_key: &str) -> anyhow::Result<HeaderMap> {
    let mut headers = HeaderMap::new();
    headers.insert(
        "Authorization",
        crate::shared::header_value("Meta API key", &format!("Bearer {api_key}"))?,
    );
    headers.insert("accept", HeaderValue::from_static("text/event-stream"));
    headers.insert("content-type", HeaderValue::from_static("application/json"));
    headers.insert(
        "user-agent",
        HeaderValue::from_static(crate::shared::USER_AGENT),
    );
    Ok(headers)
}

/// Meta Model API client using the Responses API.
pub struct MetaClient {
    api_key: String,
    config: ResponsesConfig,
    http: reqwest::Client,
}

impl MetaClient {
    /// The base URL requests go to.
    pub fn base_url(&self) -> String {
        self.config.base_url.clone()
    }

    pub fn new(config: MetaConfig) -> Self {
        Self {
            api_key: config.api_key,
            config: responses_config(
                config.base_url,
                config.model,
                config.max_tokens,
                config.prompt_cache_key,
                config.reasoning_effort,
                config.reasoning_summary,
            ),
            http: crate::shared::streaming_http_client(),
        }
    }

    ///
    /// # Errors
    /// Returns an error if the operation fails.
    pub async fn send_messages_stream(
        &self,
        messages: &[crate::ChatMessage],
        tools: &[ToolDefinition],
        system: Option<&str>,
    ) -> Result<ProviderStream> {
        let system = merge_system_prompt(system);
        send_responses_stream(
            "meta",
            &self.http,
            &self.config,
            build_headers(&self.api_key)?,
            messages,
            tools,
            system.as_deref(),
        )
        .await
    }
}

/// Constructs the Meta client from the given context.
///
/// # Errors
/// Returns an error if the API key / base URL cannot be resolved from env or config.
pub fn build(
    ctx: &crate::ProviderBuildContext<'_>,
) -> anyhow::Result<Box<dyn crate::StreamingProvider>> {
    Ok(Box::new(MetaClient::new(MetaConfig::from_env(
        ctx.model.to_string(),
        ctx.config_max_tokens,
        ctx.base_url,
        ctx.api_key,
        ctx.cache_key.clone(),
        reasoning_effort_from_thinking_level(ctx.thinking_level, ctx.model).to_owned(),
        ctx.thinking_level.is_enabled(),
    )?)))
}

#[cfg(test)]
mod tests {
    use zdx_types::ThinkingLevel;

    use super::{MetaClient, MetaConfig, RESPONSES_PATH, reasoning_effort_from_thinking_level};
    use crate::{ChatMessage, MessageContent, ProviderKind, resolve_provider};

    fn test_config(model: &str, effort: &str, summary: bool) -> MetaConfig {
        MetaConfig {
            api_key: "test-key".to_string(),
            base_url: "https://api.meta.ai/v1".to_string(),
            model: model.to_string(),
            max_tokens: Some(1024),
            prompt_cache_key: Some("thread-123".to_string()),
            reasoning_effort: effort.to_string(),
            reasoning_summary: summary,
        }
    }

    fn user_message(text: &str) -> ChatMessage {
        ChatMessage {
            role: "user".to_string(),
            phase: None,
            context: None,
            context_key: None,
            content: MessageContent::Text(text.to_string()),
        }
    }

    #[test]
    fn meta_prefix_routes_to_meta_with_bare_model() {
        let selection = resolve_provider("meta:muse-spark-1.1");
        assert_eq!(selection.kind, ProviderKind::Meta);
        assert_eq!(selection.model, "muse-spark-1.1");
    }

    #[test]
    fn meta_id_resolves_kind() {
        assert_eq!(ProviderKind::from_id("meta"), Some(ProviderKind::Meta));
    }

    #[test]
    fn meta_metadata_matches_model_api() {
        assert_eq!(ProviderKind::Meta.id(), "meta");
        assert_eq!(
            ProviderKind::Meta.default_base_url(),
            "https://api.meta.ai/v1"
        );
        assert_eq!(ProviderKind::Meta.api_key_env_var(), Some("META_API_KEY"));
        assert_eq!(ProviderKind::Meta.base_url_env_var(), Some("META_API_BASE"));
        assert!(!ProviderKind::Meta.is_subscription());
        assert!(!ProviderKind::Meta.supports_oauth());
    }

    #[test]
    fn meta_reasoning_effort_maps_thinking_levels() {
        let model = "muse-spark-1.3";
        // Muse Spark cannot disable reasoning; `Off` clamps to the cheapest level.
        assert_eq!(
            reasoning_effort_from_thinking_level(ThinkingLevel::Off, model),
            "minimal"
        );
        assert_eq!(
            reasoning_effort_from_thinking_level(ThinkingLevel::Low, model),
            "low"
        );
        assert_eq!(
            reasoning_effort_from_thinking_level(ThinkingLevel::Medium, model),
            "medium"
        );
        assert_eq!(
            reasoning_effort_from_thinking_level(ThinkingLevel::High, model),
            "high"
        );
        assert_eq!(
            reasoning_effort_from_thinking_level(ThinkingLevel::XHigh, model),
            "xhigh"
        );
    }

    #[test]
    fn meta_max_effort_only_for_models_that_accept_it() {
        assert_eq!(
            reasoning_effort_from_thinking_level(ThinkingLevel::Max, "muse-spark-1.3"),
            "max"
        );
        // Prefixed ids resolve to the same bare model.
        assert_eq!(
            reasoning_effort_from_thinking_level(ThinkingLevel::Max, "meta:muse-spark-1.3"),
            "max"
        );
        for model in [
            "muse-wonder-1.0",
            "meta:muse-wonder-1.0",
            "muse-code:muse-wonder-1.0",
            "muse-code:muse-wonder-1.0-contributor",
            "muse-code:muse-wonder-full-1.0",
        ] {
            assert_eq!(
                reasoning_effort_from_thinking_level(ThinkingLevel::Max, model),
                "max",
                "{model}"
            );
        }
        // Contributor-tier models reject `max`; clamp to `xhigh`.
        for model in ["muse-spark-1.3-contributor", "muse-spark-1.1"] {
            assert_eq!(
                reasoning_effort_from_thinking_level(ThinkingLevel::Max, model),
                "xhigh",
                "{model}"
            );
        }
    }

    #[test]
    fn meta_uses_responses_api_with_encrypted_reasoning() {
        let client = MetaClient::new(test_config("muse-spark-1.3", "high", true));
        assert_eq!(client.config.path, RESPONSES_PATH);
        assert_eq!(client.config.model, "muse-spark-1.3");
        assert_eq!(client.config.store, Some(false));
        assert_eq!(
            client.config.include.as_ref(),
            Some(&vec!["reasoning.encrypted_content".to_string()])
        );
    }

    #[test]
    fn meta_requests_reasoning_summary_when_thinking_enabled() {
        let client = MetaClient::new(test_config("muse-spark-1.3", "high", true));
        let body = crate::openai::responses::build_request_body(
            &client.config,
            &[user_message(
                "Prove that the square root of 2 is irrational.",
            )],
            &[],
            None,
        )
        .expect("request body should build");
        let value = serde_json::to_value(&body).expect("request body should serialize");
        assert_eq!(
            value
                .get("reasoning")
                .and_then(|r| r.get("effort"))
                .and_then(serde_json::Value::as_str),
            Some("high")
        );
        assert_eq!(
            value
                .get("reasoning")
                .and_then(|r| r.get("summary"))
                .and_then(serde_json::Value::as_str),
            Some("auto")
        );
    }

    #[test]
    fn meta_sends_minimal_effort_without_summary_when_thinking_off() {
        let client = MetaClient::new(test_config("muse-spark-1.3", "minimal", false));
        let body = crate::openai::responses::build_request_body(
            &client.config,
            &[user_message("Hello.")],
            &[],
            None,
        )
        .expect("request body should build");
        let value = serde_json::to_value(&body).expect("request body should serialize");
        let reasoning = value
            .get("reasoning")
            .expect("reasoning must be sent: omitting it lets the model pick its own effort");
        assert_eq!(
            reasoning.get("effort").and_then(serde_json::Value::as_str),
            Some("minimal")
        );
        assert!(
            reasoning.get("summary").is_none(),
            "no summary when thinking is off, got: {reasoning}"
        );
    }
}
