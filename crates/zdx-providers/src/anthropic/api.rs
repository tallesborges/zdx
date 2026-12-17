//! Anthropic API key provider (Messages API).

use anyhow::{Result, bail};
use reqwest::header::HeaderMap;
use zdx_types::ToolDefinition;

use super::shared::{
    after_thinking_rejection, build_api_messages_with_cache_control, build_beta_header,
    build_system_blocks, build_thinking_and_output_config, build_tool_defs, is_thinking_rejection,
    replay_start, send_streaming_request, should_enable_interleaved_thinking_beta,
};
use super::types::{
    CountTokensRequest, CountTokensResponse, EffortLevel, StreamingMessagesRequest, ThinkingConfig,
};
use crate::ProviderKind;
use crate::shared::{ChatMessage, ProviderStream};

const API_VERSION: &str = "2023-06-01";

/// Configuration for the Anthropic client.
#[derive(Debug, Clone)]
pub struct AnthropicConfig {
    /// The authentication token (API key)
    pub api_key: String,
    pub base_url: String,
    pub model: String,
    pub max_tokens: u32,
    /// Whether extended thinking is enabled
    pub thinking_enabled: bool,
    /// Token budget for thinking (only used when `thinking_enabled` = true)
    pub thinking_budget_tokens: u32,
    /// Optional effort level for supported models
    pub thinking_effort: Option<EffortLevel>,
    /// Send `thinking: {"type": "disabled"}` instead of omitting the field
    /// when thinking is off. Anthropic-compatible backends whose models
    /// think by default (e.g. `DeepSeek`) treat omission as enabled; only
    /// custom providers opt in, since not every proxied backend accepts the
    /// explicit value.
    pub explicit_thinking_off: bool,
    /// Extra headers sent with every request (e.g. proxy routing headers).
    pub extra_headers: HeaderMap,
    /// Route identity for sending earlier turns' thinking back (see
    /// `super::thinking_origin`). Set only on the first-party `anthropic`
    /// route with `claude_thinking_replay` on; `None` (proxies, custom
    /// providers) sends the in-flight turn's thinking only.
    pub thinking_replay_identity: Option<String>,
}

impl AnthropicConfig {
    /// Creates a new config from environment.
    ///
    /// Authentication resolution order:
    /// 1. `config_api_key` parameter (from config file)
    /// 2. `ANTHROPIC_API_KEY` environment variable
    ///
    /// Environment variables:
    /// - `ANTHROPIC_API_KEY`: API key (fallback if not in config)
    /// - `ANTHROPIC_BASE_URL`: Optional base URL override
    ///
    /// Base URL resolution order:
    /// 1. `ANTHROPIC_BASE_URL` env var (if set and non-empty)
    /// 2. `config_base_url` parameter (if Some and non-empty)
    /// 3. Default: `https://api.anthropic.com`
    ///
    /// # Errors
    /// Returns an error if the operation fails.
    pub fn from_env(
        model: String,
        max_tokens: u32,
        config_base_url: Option<&str>,
        config_api_key: Option<&str>,
        thinking_enabled: bool,
        thinking_budget_tokens: u32,
        thinking_effort: Option<EffortLevel>,
    ) -> Result<Self> {
        let api_key = ProviderKind::Anthropic.resolve_api_key(config_api_key)?;
        let base_url = ProviderKind::Anthropic.resolve_base_url(config_base_url)?;

        Ok(Self {
            api_key,
            base_url,
            model,
            max_tokens,
            thinking_enabled,
            thinking_budget_tokens,
            thinking_effort,
            explicit_thinking_off: false,
            extra_headers: HeaderMap::new(),
            thinking_replay_identity: None,
        })
    }
}

#[derive(Clone, Copy)]
enum Credential<'a> {
    ApiKey(&'a str),
    Bearer(&'a str),
}

/// Anthropic API client.
pub struct AnthropicClient {
    config: AnthropicConfig,
    http: reqwest::Client,
}

impl AnthropicClient {
    /// The base URL requests go to.
    pub fn base_url(&self) -> String {
        self.config.base_url.clone()
    }

    /// Creates a new Anthropic client with the given configuration.
    ///
    /// # Panics
    /// - In test builds (`#[cfg(test)]`), panics if `base_url` is the production API.
    /// - At runtime, panics if `ZDX_BLOCK_REAL_API=1` and `base_url` is the production API.
    ///
    /// This prevents tests from accidentally making real network requests.
    /// Use `ANTHROPIC_BASE_URL` env var or config to point to a mock server.
    pub fn new(config: AnthropicConfig) -> Self {
        // Compile-time guard for unit tests
        #[cfg(test)]
        assert!(
            (config.base_url != ProviderKind::Anthropic.default_base_url()),
            "Tests must not use the production Anthropic API!\n\
                 Set ANTHROPIC_BASE_URL to a mock server (e.g., wiremock).\n\
                 Found base_url: {}",
            config.base_url
        );

        // Runtime guard for integration tests (set ZDX_BLOCK_REAL_API=1 in test harness)
        #[cfg(not(test))]
        if std::env::var("ZDX_BLOCK_REAL_API").is_ok_and(|v| v == "1")
            && config.base_url == ProviderKind::Anthropic.default_base_url()
        {
            panic!(
                "ZDX_BLOCK_REAL_API=1 but trying to use production Anthropic API!\n\
                 Set ANTHROPIC_BASE_URL to a mock server.\n\
                 Found base_url: {}",
                config.base_url
            );
        }

        Self {
            config,
            http: crate::shared::streaming_http_client(),
        }
    }

    /// Sends a thread and returns an async stream of events.
    ///
    /// This enables chunk-by-chunk token streaming from the API.
    ///
    /// # Errors
    /// Returns an error if the operation fails.
    pub async fn send_messages_stream(
        &self,
        messages: &[ChatMessage],
        tools: &[ToolDefinition],
        system: Option<&str>,
    ) -> Result<ProviderStream> {
        self.stream(
            "anthropic",
            Credential::ApiKey(&self.config.api_key),
            &HeaderMap::new(),
            messages,
            tools,
            system,
        )
        .await
    }

    /// Sends with a per-request bearer token and headers, for proxies that
    /// serve the Messages API with a short-lived bearer (GitHub Copilot).
    /// `request_headers` replace any header of the same name, including the
    /// default `user-agent`.
    ///
    /// # Errors
    /// Returns an error if the request cannot be built or fails.
    pub async fn send_messages_stream_bearer(
        &self,
        client_label: &str,
        token: &str,
        request_headers: &HeaderMap,
        messages: &[ChatMessage],
        tools: &[ToolDefinition],
        system: Option<&str>,
    ) -> Result<ProviderStream> {
        self.stream(
            client_label,
            Credential::Bearer(token),
            request_headers,
            messages,
            tools,
            system,
        )
        .await
    }

    async fn stream(
        &self,
        client_label: &str,
        credential: Credential<'_>,
        request_headers: &HeaderMap,
        messages: &[ChatMessage],
        tools: &[ToolDefinition],
        system: Option<&str>,
    ) -> Result<ProviderStream> {
        let origin = self
            .config
            .thinking_replay_identity
            .as_deref()
            .map(|identity| super::thinking_origin(identity, &self.config.model, system, tools));
        let replays = origin
            .as_deref()
            .is_some_and(|origin| replay_start(messages, origin).is_some());

        let request = self.build_streaming_request(messages, tools, system, origin.as_deref())?;
        let send = |request| {
            self.send(
                client_label,
                credential,
                request_headers,
                request,
                origin.as_deref(),
            )
        };
        match send(&request).await {
            Err(err) if replays && is_thinking_rejection(&err) => {
                tracing::warn!(
                    client = client_label,
                    "Earlier turns' thinking rejected; sending again without it"
                );
                let request = self.build_streaming_request(messages, tools, system, None)?;
                let stream = send(&request).await?;
                Ok(after_thinking_rejection(stream))
            }
            result => result,
        }
    }

    async fn send(
        &self,
        client_label: &str,
        credential: Credential<'_>,
        request_headers: &HeaderMap,
        request: &StreamingMessagesRequest<'_>,
        thinking_origin: Option<&str>,
    ) -> Result<ProviderStream> {
        let include_interleaved_beta = should_enable_interleaved_thinking_beta(
            &self.config.model,
            self.config.thinking_enabled,
        );
        let beta_header = build_beta_header(&[], include_interleaved_beta);

        let url = format!("{}/v1/messages", self.config.base_url);

        send_streaming_request(
            client_label,
            &self.http,
            &url,
            request,
            thinking_origin,
            |builder| {
                let mut builder = builder.header("anthropic-version", API_VERSION);
                builder = match credential {
                    Credential::ApiKey(key) => builder.header("x-api-key", key),
                    Credential::Bearer(token) => builder.bearer_auth(token),
                };

                for (name, value) in &self.config.extra_headers {
                    builder = builder.header(name, value);
                }

                if !beta_header.is_empty() {
                    builder = builder.header("anthropic-beta", beta_header);
                }

                if request_headers.is_empty() {
                    builder
                } else {
                    builder.headers(request_headers.clone())
                }
            },
        )
        .await
    }

    /// Counts the input tokens an outgoing request would consume.
    ///
    /// Calls `POST /v1/messages/count_tokens` with the same shape as
    /// `send_messages_stream` (system + tools + messages) and returns the
    /// `input_tokens` field. Used by the TUI context-analyzer overlay to
    /// size each section of the current LLM context.
    ///
    /// The endpoint requires `messages` to be non-empty; callers should
    /// pass a single placeholder user message (e.g. `["."]`) when measuring
    /// baseline / system-only / tools-only variants.
    ///
    /// # Errors
    /// Returns an error if the HTTP request fails or the response is not
    /// 2xx.
    pub async fn count_tokens(
        &self,
        messages: &[ChatMessage],
        tools: &[ToolDefinition],
        system: Option<&str>,
    ) -> Result<u64> {
        let api_messages = build_api_messages_with_cache_control(messages, None, None);
        let tool_defs = build_tool_defs(tools);
        let system_blocks = build_system_blocks(system, None, None);

        let request = CountTokensRequest {
            model: &self.config.model,
            messages: api_messages,
            tools: tool_defs,
            system: system_blocks,
        };

        let url = format!("{}/v1/messages/count_tokens", self.config.base_url);

        let response = self
            .http
            .post(&url)
            .header("anthropic-version", API_VERSION)
            .header("x-api-key", &self.config.api_key)
            .header("content-type", "application/json")
            .header("accept", "application/json")
            .json(&request)
            .send()
            .await?;

        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            bail!("count_tokens failed ({status}): {body}");
        }

        let parsed: CountTokensResponse = response.json().await?;
        Ok(parsed.input_tokens)
    }

    fn build_streaming_request<'a>(
        &'a self,
        messages: &[ChatMessage],
        tools: &'a [ToolDefinition],
        system: Option<&str>,
        thinking_origin: Option<&str>,
    ) -> Result<StreamingMessagesRequest<'a>> {
        let api_messages = build_api_messages_with_cache_control(messages, None, thinking_origin);

        let tool_defs = build_tool_defs(tools);

        let system_blocks = build_system_blocks(system, None, None);

        let (mut thinking, output_config) = build_thinking_and_output_config(
            &self.config.model,
            self.config.thinking_enabled,
            self.config.thinking_budget_tokens,
            self.config.thinking_effort,
        )?;
        if !self.config.thinking_enabled && self.config.explicit_thinking_off {
            thinking = Some(ThinkingConfig::Disabled);
        }

        let request = StreamingMessagesRequest {
            model: &self.config.model,
            max_tokens: self.config.max_tokens,
            messages: api_messages,
            tools: tool_defs,
            system: system_blocks,
            thinking,
            output_config,
            stream: true,
        };

        Ok(request)
    }
}

/// Constructs the Anthropic client from the given context.
///
/// # Errors
/// Returns an error if the API key / base URL cannot be resolved from env or config.
pub fn build(
    ctx: &crate::ProviderBuildContext<'_>,
) -> anyhow::Result<Box<dyn crate::StreamingProvider>> {
    let thinking_budget_tokens = ctx
        .thinking_level
        .compute_reasoning_budget(ctx.max_tokens)
        .unwrap_or(0);
    let mut config = AnthropicConfig::from_env(
        ctx.model.to_string(),
        ctx.max_tokens,
        ctx.base_url,
        ctx.api_key,
        ctx.thinking_level.is_enabled(),
        thinking_budget_tokens,
        EffortLevel::from_thinking_level(ctx.thinking_level, ctx.model),
    )?;
    // Signed thinking is bound to the account the key belongs to.
    config.thinking_replay_identity = ctx
        .replay_thinking
        .then(|| format!("anthropic\0{}\0{}", config.base_url, config.api_key));
    Ok(Box::new(AnthropicClient::new(config)))
}

/// Builds an Anthropic Messages client for a user-defined custom provider
/// (`[providers.custom.<name>]` with `api = "anthropic"`). `base_url` is the
/// API root; the client appends `/v1/messages`. Thinking budget and effort
/// derive from `thinking_level` exactly as for the first-party provider;
/// `off` is sent explicitly because proxied backends may think by default.
#[must_use]
pub fn build_custom(
    base_url: String,
    api_key: String,
    model: String,
    max_tokens: u32,
    thinking_level: zdx_types::ThinkingLevel,
) -> Box<dyn crate::StreamingProvider> {
    let thinking_budget_tokens = thinking_level
        .compute_reasoning_budget(max_tokens)
        .unwrap_or(0);
    let thinking_effort = EffortLevel::from_thinking_level(thinking_level, &model);
    Box::new(AnthropicClient::new(AnthropicConfig {
        api_key,
        base_url,
        model,
        max_tokens,
        thinking_enabled: thinking_level.is_enabled(),
        thinking_budget_tokens,
        thinking_effort,
        explicit_thinking_off: true,
        extra_headers: HeaderMap::new(),
        thinking_replay_identity: None,
    }))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn build_request_for_legacy_model_keeps_budget_thinking() {
        let config = AnthropicConfig {
            api_key: "test-key".to_string(),
            base_url: "http://mock-server".to_string(),
            model: "claude-opus-4-5".to_string(),
            max_tokens: 4096,
            thinking_enabled: true,
            thinking_budget_tokens: 1024,
            thinking_effort: Some(EffortLevel::Medium),
            explicit_thinking_off: false,
            extra_headers: HeaderMap::new(),
            thinking_replay_identity: None,
        };
        let client = AnthropicClient::new(config);

        let request = client
            .build_streaming_request(&[ChatMessage::user("hi")], &[], None, None)
            .unwrap();

        let payload = serde_json::to_value(&request).unwrap();
        assert_eq!(
            payload["thinking"],
            json!({"type": "enabled", "budget_tokens": 1024})
        );
        assert_eq!(payload["output_config"], json!({"effort": "medium"}));
    }

    /// Thinking off is omitted for first-party clients but sent as an
    /// explicit `disabled` by the custom-provider client.
    #[test]
    fn thinking_off_is_explicit_only_when_opted_in() {
        let request_for = |explicit_thinking_off: bool| {
            let client = AnthropicClient::new(AnthropicConfig {
                api_key: "test-key".to_string(),
                base_url: "http://mock-server".to_string(),
                model: "some-proxied-model".to_string(),
                max_tokens: 4096,
                thinking_enabled: false,
                thinking_budget_tokens: 0,
                thinking_effort: None,
                explicit_thinking_off,
                extra_headers: HeaderMap::new(),
                thinking_replay_identity: None,
            });
            let request = client
                .build_streaming_request(&[ChatMessage::user("hi")], &[], None, None)
                .unwrap();
            serde_json::to_value(&request).unwrap()
        };

        assert!(request_for(false).get("thinking").is_none());
        assert_eq!(request_for(true)["thinking"], json!({"type": "disabled"}));
        assert!(request_for(true).get("output_config").is_none());
    }
}
