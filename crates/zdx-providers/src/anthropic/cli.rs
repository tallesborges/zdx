//! Claude CLI (Anthropic OAuth) provider.

use anyhow::Result;
use zdx_types::ToolDefinition;

use super::shared::{
    after_thinking_rejection, build_api_messages_with_cache_control, build_beta_header,
    build_system_blocks, build_thinking_and_output_config, build_tool_defs, is_thinking_rejection,
    replay_start, send_streaming_request, should_enable_interleaved_thinking_beta,
};
use super::types::{EffortLevel, StreamingMessagesRequest};
use crate::cache::PromptCacheTtl;
use crate::oauth::OAuthCredentials;
use crate::shared::{ChatMessage, ProviderStream};

/// Provider key for Claude CLI in the OAuth cache.
const PROVIDER_KEY: &str = "claude-cli";
const API_VERSION: &str = "2023-06-01";
const BETA_HEADER: &str = "claude-code-20250219,oauth-2025-04-20";
/// The prelude this route sends before the run's own system prompt.
pub const CLAUDE_CODE_SYSTEM_PROMPT: &str =
    "You are Claude Code, Anthropic's official CLI for Claude.";

/// Runtime config for Claude CLI requests.
#[derive(Debug, Clone)]
pub struct ClaudeCliConfig {
    pub model: String,
    pub max_tokens: u32,
    pub base_url: String,
    /// Whether extended thinking is enabled
    pub thinking_enabled: bool,
    /// Token budget for thinking (only used when `thinking_enabled` = true)
    pub thinking_budget_tokens: u32,
    /// Optional effort level for supported models
    pub thinking_effort: Option<EffortLevel>,
    /// Named OAuth account (`None` = default account).
    pub account: Option<String>,
    /// Explicit TTL for every cache breakpoint (`None`: the 5-minute
    /// default), from `cache::requested_cache_ttl`.
    pub cache_ttl: Option<PromptCacheTtl>,
    /// Send earlier turns' thinking back (`claude_thinking_replay`).
    pub replay_thinking: bool,
}

impl ClaudeCliConfig {
    pub fn new(
        model: String,
        max_tokens: u32,
        base_url: Option<&str>,
        thinking_enabled: bool,
        thinking_budget_tokens: u32,
        thinking_effort: Option<EffortLevel>,
        account: Option<String>,
    ) -> Self {
        let base_url = base_url
            .unwrap_or(crate::ProviderKind::Anthropic.default_base_url())
            .to_string();
        Self {
            model,
            max_tokens,
            base_url,
            thinking_enabled,
            thinking_budget_tokens,
            thinking_effort,
            account,
            cache_ttl: None,
            replay_thinking: false,
        }
    }

    #[must_use]
    pub fn with_cache_ttl(mut self, cache_ttl: Option<PromptCacheTtl>) -> Self {
        self.cache_ttl = cache_ttl;
        self
    }

    #[must_use]
    pub fn with_thinking_replay(mut self, replay_thinking: bool) -> Self {
        self.replay_thinking = replay_thinking;
        self
    }

    /// Replay origin of a request, or `None` with replay off. The route
    /// identity includes the account: signed thinking is bound to it.
    fn thinking_origin(&self, system: Option<&str>, tools: &[ToolDefinition]) -> Option<String> {
        self.replay_thinking.then(|| {
            let identity = format!("claude-cli\0{}", self.account.as_deref().unwrap_or(""));
            super::thinking_origin(&identity, &self.model, system, tools)
        })
    }
}

/// Resolves OAuth credentials for an account, refreshing if expired.
///
/// # Errors
/// Returns an error if no credentials are stored or the refresh fails.
pub async fn resolve_credentials(account: Option<&str>) -> Result<OAuthCredentials> {
    crate::oauth::fresh_credentials(PROVIDER_KEY, account, "Claude CLI", "claude-cli").await
}

/// Claude CLI API client.
pub struct ClaudeCliClient {
    config: ClaudeCliConfig,
    http: reqwest::Client,
}

impl ClaudeCliClient {
    /// The base URL requests go to.
    pub fn base_url(&self) -> String {
        self.config.base_url.clone()
    }

    /// Creates a new Claude CLI client with the given configuration.
    pub fn new(config: ClaudeCliConfig) -> Self {
        Self {
            config,
            http: crate::shared::streaming_http_client(),
        }
    }

    /// Sends a thread and returns an async stream of events.
    ///
    /// # Errors
    /// Returns an error if the operation fails.
    pub async fn send_messages_stream(
        &self,
        messages: &[ChatMessage],
        tools: &[ToolDefinition],
        system: Option<&str>,
    ) -> Result<ProviderStream> {
        let creds = resolve_credentials(self.config.account.as_deref()).await?;
        let origin = self.config.thinking_origin(system, tools);
        let replays = origin
            .as_deref()
            .is_some_and(|origin| replay_start(messages, origin).is_some());

        let request = self.build_streaming_request(messages, tools, system, origin.as_deref())?;
        match self.send(&request, &creds.access, origin.as_deref()).await {
            Err(err) if replays && is_thinking_rejection(&err) => {
                tracing::warn!(
                    client = "claude-cli",
                    "Earlier turns' thinking rejected; sending again without it"
                );
                let request = self.build_streaming_request(messages, tools, system, None)?;
                let stream = self
                    .send(&request, &creds.access, origin.as_deref())
                    .await?;
                Ok(after_thinking_rejection(stream))
            }
            result => result,
        }
    }

    async fn send(
        &self,
        request: &StreamingMessagesRequest<'_>,
        access: &str,
        thinking_origin: Option<&str>,
    ) -> Result<ProviderStream> {
        let include_interleaved_beta = should_enable_interleaved_thinking_beta(
            &self.config.model,
            self.config.thinking_enabled,
        );
        let beta_header = build_beta_header(&[BETA_HEADER], include_interleaved_beta);

        let url = format!("{}/v1/messages?beta=true", self.config.base_url);

        send_streaming_request(
            "claude-cli",
            &self.http,
            &url,
            request,
            thinking_origin,
            |builder| {
                builder
                    .header("anthropic-version", API_VERSION)
                    .header("Authorization", format!("Bearer {access}"))
                    .header("anthropic-beta", beta_header)
                    .header("user-agent", "claude-cli/2.1.2 (external, cli)")
                    .header("anthropic-dangerous-direct-browser-access", "true")
                    .header("x-app", "cli")
            },
        )
        .await
    }

    fn build_streaming_request<'a>(
        &'a self,
        messages: &[ChatMessage],
        tools: &'a [ToolDefinition],
        system: Option<&str>,
        thinking_origin: Option<&str>,
    ) -> Result<StreamingMessagesRequest<'a>> {
        let api_messages =
            build_api_messages_with_cache_control(messages, self.config.cache_ttl, thinking_origin);

        let tool_defs = build_tool_defs(tools);

        let system_blocks = build_system_blocks(
            system,
            Some(CLAUDE_CODE_SYSTEM_PROMPT),
            self.config.cache_ttl,
        );

        let (thinking, output_config) = build_thinking_and_output_config(
            &self.config.model,
            self.config.thinking_enabled,
            self.config.thinking_budget_tokens,
            self.config.thinking_effort,
        )?;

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

/// Constructs the Claude CLI client from the given context.
///
/// # Errors
/// Never returns an error; construction is infallible.
pub fn build(
    ctx: &crate::ProviderBuildContext<'_>,
) -> anyhow::Result<Box<dyn crate::StreamingProvider>> {
    let thinking_budget_tokens = ctx
        .thinking_level
        .compute_reasoning_budget(ctx.max_tokens)
        .unwrap_or(0);
    Ok(Box::new(ClaudeCliClient::new(
        ClaudeCliConfig::new(
            ctx.model.to_string(),
            ctx.max_tokens,
            ctx.base_url,
            ctx.thinking_level.is_enabled(),
            thinking_budget_tokens,
            EffortLevel::from_thinking_level(ctx.thinking_level, ctx.model),
            ctx.account.map(ToString::to_string),
        )
        .with_cache_ttl(ctx.cache_ttl)
        .with_thinking_replay(ctx.replay_thinking),
    )))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn cache_controls(cache_ttl: Option<PromptCacheTtl>) -> Vec<serde_json::Value> {
        let config = ClaudeCliConfig::new(
            "claude-opus-4-7".to_string(),
            4096,
            Some("http://mock-server"),
            false,
            0,
            None,
            None,
        )
        .with_cache_ttl(cache_ttl);
        let client = ClaudeCliClient::new(config);
        let messages = [
            ChatMessage::user("first"),
            ChatMessage::assistant_text("answer", None),
            ChatMessage::user("second"),
        ];
        let request = client
            .build_streaming_request(&messages, &[], Some("system prompt"), None)
            .unwrap();
        let payload = serde_json::to_value(&request).unwrap();
        let mut controls = Vec::new();
        let mut collect = |blocks: &serde_json::Value| {
            for block in blocks.as_array().into_iter().flatten() {
                if let Some(control) = block.get("cache_control") {
                    controls.push(control.clone());
                }
            }
        };
        collect(&payload["system"]);
        for message in payload["messages"].as_array().unwrap() {
            collect(&message["content"]);
        }
        controls
    }

    #[test]
    fn one_hour_ttl_marks_every_cache_breakpoint() {
        let controls = cache_controls(Some(PromptCacheTtl::OneHour));
        // Claude Code prelude, system prompt, previous turn's start, last user block.
        assert_eq!(controls.len(), 4);
        for control in controls {
            assert_eq!(control, json!({"type": "ephemeral", "ttl": "1h"}));
        }
    }

    #[test]
    fn default_ttl_sends_no_ttl_field() {
        let controls = cache_controls(None);
        assert_eq!(controls.len(), 4);
        for control in controls {
            assert_eq!(control, json!({"type": "ephemeral"}));
        }
    }

    #[test]
    fn build_request_for_legacy_model_keeps_budget_thinking() {
        let config = ClaudeCliConfig::new(
            "claude-opus-4-5".to_string(),
            4096,
            Some("http://mock-server"),
            true,
            1024,
            Some(EffortLevel::Low),
            None,
        );
        let client = ClaudeCliClient::new(config);

        let request = client
            .build_streaming_request(&[ChatMessage::user("hi")], &[], None, None)
            .unwrap();

        let payload = serde_json::to_value(&request).unwrap();
        assert_eq!(
            payload["thinking"],
            json!({"type": "enabled", "budget_tokens": 1024})
        );
        assert_eq!(payload["output_config"], json!({"effort": "low"}));
    }
}
