//! `OpenAI` API key provider (Responses API).

use anyhow::Result;
use reqwest::header::{HeaderMap, HeaderValue};
use zdx_types::{TextVerbosity, ToolDefinition};

use crate::openai::responses::{ResponsesConfig, StreamOptions, send_responses_stream};
use crate::{ProviderKind, ProviderStream};

const RESPONSES_PATH: &str = "/responses";

/// `OpenAI` API configuration.
#[derive(Debug, Clone)]
pub struct OpenAIConfig {
    pub api_key: String,
    pub base_url: String,
    pub model: String,
    pub max_output_tokens: Option<u32>,
    pub reasoning_effort: Option<String>,
    pub text_verbosity: Option<TextVerbosity>,
    pub prompt_cache_key: Option<String>,
    /// Extra headers sent with every HTTP request (e.g. proxy routing headers).
    pub extra_headers: HeaderMap,
}

impl OpenAIConfig {
    /// Creates a new config from environment.
    ///
    /// Authentication resolution order:
    /// 1. `config_api_key` parameter (from config file)
    /// 2. `OPENAI_API_KEY` environment variable
    ///
    /// Environment variables:
    /// - `OPENAI_API_KEY` (fallback if not in config)
    /// - `OPENAI_BASE_URL` (optional)
    ///
    /// # Errors
    /// Returns an error if the operation fails.
    #[allow(clippy::too_many_arguments)]
    pub fn from_env(
        model: String,
        max_output_tokens: Option<u32>,
        config_base_url: Option<&str>,
        config_api_key: Option<&str>,
        reasoning_effort: Option<String>,
        text_verbosity: Option<TextVerbosity>,
        prompt_cache_key: Option<String>,
    ) -> Result<Self> {
        let api_key = ProviderKind::OpenAI.resolve_api_key(config_api_key)?;
        let base_url = ProviderKind::OpenAI.resolve_base_url(config_base_url)?;

        Ok(Self {
            api_key,
            base_url,
            model,
            max_output_tokens,
            reasoning_effort,
            text_verbosity,
            prompt_cache_key,
            extra_headers: HeaderMap::new(),
        })
    }
}

/// `OpenAI` API client.
pub struct OpenAIClient {
    config: OpenAIConfig,
    http: reqwest::Client,
}

impl OpenAIClient {
    /// The base URL requests go to.
    pub fn base_url(&self) -> String {
        self.config.base_url.clone()
    }

    pub fn new(config: OpenAIConfig) -> Self {
        Self {
            config,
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
        let headers = build_headers(&self.config.api_key, &self.config.extra_headers)?;
        let config = responses_config(&self.config);
        send_responses_stream(
            "openai", &self.http, &config, headers, messages, tools, system,
        )
        .await
    }
}

/// Replay origin for first-party API requests: GPT-6.2 Sol/Astra on
/// `api.openai.com` replay earlier turns' reasoning made with the same API key
/// and model. GPT-6.3 Astra does not on this route (see
/// `replays_earlier_turns`). Any other base URL (a proxy, `OpenCode` Go, a
/// custom endpoint) may reuse the model ids without the same reasoning
/// contract, so it keeps the shared current-turn replay.
fn reasoning_origin(config: &OpenAIConfig) -> Option<String> {
    if config.base_url.trim_end_matches('/') != ProviderKind::OpenAI.default_base_url() {
        return None;
    }
    super::all_turns_reasoning_origin(ProviderKind::OpenAI.id(), &config.api_key, &config.model)
}

fn responses_config(config: &OpenAIConfig) -> ResponsesConfig {
    ResponsesConfig {
        base_url: config.base_url.clone(),
        path: RESPONSES_PATH.to_string(),
        model: config.model.clone(),
        max_output_tokens: config.max_output_tokens,
        reasoning_effort: config.reasoning_effort.clone(),
        reasoning_summary: None,
        text_verbosity: Some(
            config
                .text_verbosity
                .unwrap_or_default()
                .as_str()
                .to_string(),
        ),
        store: Some(false),
        include: Some(vec!["reasoning.encrypted_content".to_string()]),
        stream_options: Some(StreamOptions {
            include_obfuscation: Some(false),
        }),
        prompt_cache_key: config.prompt_cache_key.clone(),
        parallel_tool_calls: Some(true),
        tool_choice: Some("auto".to_string()),
        truncation: None, // Default: "disabled" - fail if context exceeded
        reasoning_origin: reasoning_origin(config),
    }
}

fn build_headers(api_key: &str, extra_headers: &HeaderMap) -> anyhow::Result<HeaderMap> {
    let mut headers = HeaderMap::new();
    headers.insert(
        "Authorization",
        crate::shared::header_value("OpenAI API key", &format!("Bearer {api_key}"))?,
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

/// Constructs the `OpenAI` API client from the given context.
///
/// # Errors
/// Returns an error if the API key / base URL cannot be resolved from env or config.
pub fn build(
    ctx: &crate::ProviderBuildContext<'_>,
) -> anyhow::Result<Box<dyn crate::StreamingProvider>> {
    Ok(Box::new(OpenAIClient::new(OpenAIConfig::from_env(
        ctx.model.to_string(),
        ctx.config_max_tokens,
        ctx.base_url,
        ctx.api_key,
        super::responses_reasoning_effort(ctx.thinking_level, ctx.model).map(str::to_owned),
        ctx.text_verbosity.or(ctx.provider_text_verbosity),
        ctx.cache_key.clone(),
    )?)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn api_config(base_url: &str, api_key: &str, model: &str) -> OpenAIConfig {
        OpenAIConfig {
            api_key: api_key.to_string(),
            base_url: base_url.to_string(),
            model: model.to_string(),
            max_output_tokens: None,
            reasoning_effort: Some("medium".to_string()),
            text_verbosity: None,
            prompt_cache_key: Some("thread-a".to_string()),
            extra_headers: HeaderMap::new(),
        }
    }

    fn next_turn_body(config: &ResponsesConfig, origin: Option<String>) -> serde_json::Value {
        use crate::{ChatContentBlock, ChatMessage, ReasoningBlock, ReplayToken};

        let history = vec![
            ChatMessage::user("find the bug"),
            ChatMessage::assistant_blocks(vec![
                ChatContentBlock::Reasoning(ReasoningBlock {
                    text: None,
                    replay: Some(ReplayToken::OpenAI {
                        id: "rs_1".to_string(),
                        encrypted_content: "enc".to_string(),
                        origin: origin.unwrap_or_default(),
                    }),
                }),
                ChatContentBlock::text("line 3"),
            ]),
            ChatMessage::user("now fix it"),
        ];
        let body = crate::openai::responses::build_request_body(config, &history, &[], None);
        serde_json::to_value(body.unwrap()).unwrap()
    }

    fn reasoning_items(body: &serde_json::Value) -> usize {
        body["input"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["type"] == "reasoning")
            .count()
    }

    const FIRST_PARTY: &str = "https://api.openai.com/v1";

    /// GPT-6.2 Sol and Astra on `api.openai.com` ask for `all_turns` and
    /// replay the earlier turn's encrypted reasoning made with the same key,
    /// in a stateless (`store: false`) request.
    #[test]
    fn first_party_gpt_6_2_replays_earlier_turns_reasoning_of_the_same_key() {
        for base_url in [FIRST_PARTY, "https://api.openai.com/v1/"] {
            for model in ["gpt-6.2-sol", "gpt-6.2-astra"] {
                let config = responses_config(&api_config(base_url, "key-a", model));
                let body = next_turn_body(&config, config.reasoning_origin.clone());

                assert_eq!(body["reasoning"]["context"], "all_turns", "{model}");
                assert_eq!(body["store"], false);
                assert!(body.get("service_tier").is_none(), "{model}");
                assert_eq!(body["include"][0], "reasoning.encrypted_content");
                assert_eq!(reasoning_items(&body), 1, "{model}");
            }
        }
    }

    /// A different key or model, or an item made on the signed-in Codex
    /// route, gives a different origin, so the earlier item stays out.
    #[test]
    fn first_party_keeps_earlier_reasoning_of_other_keys_models_and_codex_out() {
        let made =
            responses_config(&api_config(FIRST_PARTY, "key-a", "gpt-6.2-sol")).reasoning_origin;
        let codex_made = crate::openai::all_turns_reasoning_origin(
            ProviderKind::OpenAICodex.id(),
            "key-a",
            "gpt-6.2-sol",
        );
        let same = responses_config(&api_config(FIRST_PARTY, "key-a", "gpt-6.2-sol"));
        assert_eq!(reasoning_items(&next_turn_body(&same, codex_made)), 0);
        for config in [
            responses_config(&api_config(FIRST_PARTY, "key-b", "gpt-6.2-sol")),
            responses_config(&api_config(FIRST_PARTY, "key-a", "gpt-6.2-astra")),
        ] {
            assert_eq!(reasoning_items(&next_turn_body(&config, made.clone())), 0);
        }
    }

    /// Other base URLs (proxies, `OpenCode` Go, custom endpoints) and other
    /// models keep the current-turn rule even when the model id matches, and
    /// send no `reasoning.context`.
    #[test]
    fn other_endpoints_and_models_keep_current_turn_replay() {
        let made =
            responses_config(&api_config(FIRST_PARTY, "key-a", "gpt-6.2-sol")).reasoning_origin;
        for (base_url, model) in [
            ("https://proxy.example.com/v1", "gpt-6.2-sol"),
            ("https://opencode.ai/zen/go/v1", "gpt-6.2-astra"),
            ("http://api.openai.com/v1", "gpt-6.2-sol"),
            (FIRST_PARTY, "gpt-6.1-sol"),
            (FIRST_PARTY, "gpt-5.6-sol"),
            // Checked live on the Codex route only.
            (FIRST_PARTY, "gpt-6.3-astra"),
        ] {
            let config = responses_config(&api_config(base_url, "key-a", model));
            assert_eq!(config.reasoning_origin, None, "{base_url} {model}");
            let body = next_turn_body(&config, made.clone());
            assert!(
                body["reasoning"].get("context").is_none(),
                "{base_url} {model}"
            );
            assert_eq!(reasoning_items(&body), 0, "{base_url} {model}");
        }
    }

    #[test]
    fn openai_config_defaults_text_verbosity_to_medium_when_unset() {
        let config = OpenAIConfig {
            api_key: "test-key".to_string(),
            base_url: "https://api.openai.com/v1".to_string(),
            model: "gpt-5.4".to_string(),
            max_output_tokens: None,
            reasoning_effort: None,
            text_verbosity: None,
            prompt_cache_key: None,
            extra_headers: HeaderMap::new(),
        };

        assert_eq!(
            config.text_verbosity.unwrap_or_default().as_str(),
            TextVerbosity::Medium.as_str()
        );
    }
}
