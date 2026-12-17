//! `OpenRouter` provider (OpenAI-compatible Chat Completions).

use anyhow::Result;
use reqwest::header::{HeaderMap, HeaderValue};
use zdx_types::ToolDefinition;

use crate::openai::chat_completions::{OpenAIChatCompletionsClient, OpenAIChatCompletionsConfig};
use crate::shared::merge_system_prompt;
use crate::{ProviderKind, ProviderStream};

/// `OpenRouter` API configuration.
#[derive(Debug, Clone)]
pub struct OpenRouterConfig {
    pub api_key: String,
    pub base_url: String,
    pub model: String,
    pub max_tokens: Option<u32>,
    pub reasoning_effort: Option<String>,
    pub prompt_cache_key: Option<String>,
    pub include_openrouter_headers: bool,
}

impl OpenRouterConfig {
    /// Creates a new config from environment.
    ///
    /// Authentication resolution order:
    /// 1. `config_api_key` parameter (from config file)
    /// 2. `OPENROUTER_API_KEY` environment variable
    ///
    /// Environment variables:
    /// - `OPENROUTER_API_KEY` (fallback if not in config)
    /// - `OPENROUTER_BASE_URL` (optional)
    ///
    /// # Errors
    /// Returns an error if the operation fails.
    pub fn from_env(
        model: String,
        max_tokens: Option<u32>,
        config_base_url: Option<&str>,
        config_api_key: Option<&str>,
        reasoning_effort: Option<String>,
        prompt_cache_key: Option<String>,
    ) -> Result<Self> {
        let api_key = ProviderKind::OpenRouter.resolve_api_key(config_api_key)?;
        let base_url = ProviderKind::OpenRouter.resolve_base_url(config_base_url)?;

        Ok(Self {
            api_key,
            base_url,
            model,
            max_tokens,
            reasoning_effort,
            prompt_cache_key,
            include_openrouter_headers: true,
        })
    }
}

/// `OpenRouter` client.
pub struct OpenRouterClient {
    inner: OpenAIChatCompletionsClient,
}

impl OpenRouterClient {
    /// The base URL requests go to.
    pub fn base_url(&self) -> String {
        self.inner.base_url()
    }

    pub fn new(config: OpenRouterConfig) -> Self {
        let extra_headers = build_openrouter_headers(config.include_openrouter_headers);
        let inner = OpenAIChatCompletionsClient::new(OpenAIChatCompletionsConfig {
            api_key: config.api_key,
            base_url: config.base_url,
            model: config.model,
            max_tokens: config.max_tokens,
            max_completion_tokens: None,
            reasoning_effort: config.reasoning_effort,
            prompt_cache_key: config.prompt_cache_key,
            extra_headers,
            include_usage: true,
            include_reasoning_content: false,
            replay_historical_tool_turns: false,
            thinking: None,
        });

        Self { inner }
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
        self.inner
            .send_messages_stream(messages, tools, system.as_deref())
            .await
    }
}

fn build_openrouter_headers(include_openrouter_headers: bool) -> HeaderMap {
    let mut headers = HeaderMap::new();

    if include_openrouter_headers {
        headers.insert(
            "HTTP-Referer",
            HeaderValue::from_static("https://github.com/tallesborges/zdx"),
        );
        headers.insert("X-Title", HeaderValue::from_static("Zdx"));
    }

    headers
}

/// Constructs the `OpenRouter` client from the given context.
///
/// # Errors
/// Returns an error if the API key / base URL cannot be resolved from env or config.
pub fn build(
    ctx: &crate::ProviderBuildContext<'_>,
) -> anyhow::Result<Box<dyn crate::StreamingProvider>> {
    Ok(Box::new(OpenRouterClient::new(OpenRouterConfig::from_env(
        ctx.model.to_string(),
        ctx.config_max_tokens,
        ctx.base_url,
        ctx.api_key,
        crate::openai::reasoning_effort_from_thinking_level(ctx.thinking_level).map(str::to_owned),
        ctx.cache_key.clone(),
    )?)))
}
