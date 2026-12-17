//! `MiniMax` provider using OpenAI-compatible API.

use std::collections::HashMap;

use anyhow::Result;
use reqwest::header::HeaderMap;
use serde_json::Value;
use zdx_types::ToolDefinition;

use crate::openai::chat_completions::{OpenAIChatCompletionsClient, OpenAIChatCompletionsConfig};
use crate::shared::merge_system_prompt;
use crate::{ChatMessage, ProviderKind, ProviderStream};

/// `MiniMax` API configuration.
#[derive(Debug, Clone)]
pub struct MinimaxConfig {
    pub api_key: String,
    pub base_url: String,
    pub model: String,
    pub max_tokens: Option<u32>,
    pub prompt_cache_key: Option<String>,
    pub thinking_enabled: bool,
}

impl MinimaxConfig {
    /// Creates a new config from environment.
    ///
    /// Authentication resolution order:
    /// 1. `config_api_key` parameter (from config file)
    /// 2. `MINIMAX_API_KEY` environment variable
    ///
    /// Environment variables:
    /// - `MINIMAX_API_KEY` (fallback if not in config)
    /// - `MINIMAX_BASE_URL` (optional)
    ///
    /// # Errors
    /// Returns an error if the operation fails.
    pub fn from_env(
        model: String,
        max_tokens: Option<u32>,
        config_base_url: Option<&str>,
        config_api_key: Option<&str>,
        prompt_cache_key: Option<String>,
        thinking_enabled: bool,
    ) -> Result<Self> {
        let api_key = ProviderKind::Minimax.resolve_api_key(config_api_key)?;
        let base_url = ProviderKind::Minimax.resolve_base_url(config_base_url)?;

        Ok(Self {
            api_key,
            base_url,
            model,
            max_tokens,
            prompt_cache_key,
            thinking_enabled,
        })
    }
}

/// `MiniMax` client using OpenAI-compatible API.
pub struct MinimaxClient {
    inner: OpenAIChatCompletionsClient,
}

impl MinimaxClient {
    /// The base URL requests go to.
    pub fn base_url(&self) -> String {
        self.inner.base_url()
    }

    pub fn new(config: MinimaxConfig) -> Self {
        // MiniMax requires reasoning_split=true to return thinking in reasoning_details field.
        let mut extra_body = HashMap::new();
        if config.thinking_enabled {
            extra_body.insert("reasoning_split".to_string(), Value::Bool(true));
        }

        Self {
            inner: OpenAIChatCompletionsClient::with_extra_body(
                OpenAIChatCompletionsConfig {
                    api_key: config.api_key,
                    base_url: config.base_url,
                    model: config.model,
                    max_tokens: config.max_tokens,
                    max_completion_tokens: None,
                    reasoning_effort: None,
                    prompt_cache_key: config.prompt_cache_key,
                    extra_headers: HeaderMap::new(),
                    include_usage: true,
                    include_reasoning_content: config.thinking_enabled,
                    replay_historical_tool_turns: false,
                    // MiniMax uses reasoning_split in extra_body, not the thinking parameter.
                    thinking: None,
                },
                extra_body,
            ),
        }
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
        let system = merge_system_prompt(system);
        self.inner
            .send_messages_stream(messages, tools, system.as_deref())
            .await
    }
}

/// Constructs the `MiniMax` client from the given context.
///
/// # Errors
/// Returns an error if the API key / base URL cannot be resolved from env or config.
pub fn build(
    ctx: &crate::ProviderBuildContext<'_>,
) -> anyhow::Result<Box<dyn crate::StreamingProvider>> {
    Ok(Box::new(MinimaxClient::new(MinimaxConfig::from_env(
        ctx.model.to_string(),
        ctx.config_max_tokens,
        ctx.base_url,
        ctx.api_key,
        ctx.cache_key.clone(),
        ctx.thinking_level.is_enabled(),
    )?)))
}
