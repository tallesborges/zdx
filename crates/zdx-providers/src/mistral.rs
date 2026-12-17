//! Mistral provider (OpenAI-compatible Chat Completions).
//!
//! Mistral rejects request fields it does not know (`thinking` returns HTTP
//! 422 `extra_forbidden`), so this client never sends a thinking toggle or a
//! `reasoning_content` message field. Reasoning models take a top-level
//! `reasoning_effort` instead and get their thinking back as `thinking`
//! content chunks.

use std::collections::HashMap;

use anyhow::Result;
use reqwest::header::HeaderMap;
use serde_json::{Value, json};
use zdx_types::{ThinkingLevel, ToolDefinition};

use crate::openai::chat_completions::{
    OpenAIChatCompletionsClient, OpenAIChatCompletionsConfig, ReasoningReplayWire,
};
use crate::shared::merge_system_prompt;
use crate::{ProviderKind, ProviderStream};

/// Mistral API configuration.
#[derive(Debug, Clone)]
pub struct MistralConfig {
    pub api_key: String,
    pub base_url: String,
    pub model: String,
    pub max_tokens: Option<u32>,
    pub prompt_cache_key: Option<String>,
    pub thinking_level: ThinkingLevel,
}

impl MistralConfig {
    /// Creates a new config from environment.
    ///
    /// Authentication resolution order:
    /// 1. `config_api_key` parameter (from config file)
    /// 2. `MISTRAL_API_KEY` environment variable
    ///
    /// Environment variables:
    /// - `MISTRAL_API_KEY` (fallback if not in config)
    /// - `MISTRAL_BASE_URL` (optional)
    ///
    /// # Errors
    /// Returns an error if the operation fails.
    pub fn from_env(
        model: String,
        max_tokens: Option<u32>,
        config_base_url: Option<&str>,
        config_api_key: Option<&str>,
        prompt_cache_key: Option<String>,
        thinking_level: ThinkingLevel,
    ) -> Result<Self> {
        let api_key = ProviderKind::Mistral.resolve_api_key(config_api_key)?;
        let base_url = ProviderKind::Mistral.resolve_base_url(config_base_url)?;

        Ok(Self {
            api_key,
            base_url,
            model,
            max_tokens,
            prompt_cache_key,
            thinking_level,
        })
    }
}

/// Mistral client.
pub struct MistralClient {
    inner: OpenAIChatCompletionsClient,
}

impl MistralClient {
    /// The base URL requests go to.
    pub fn base_url(&self) -> String {
        self.inner.base_url()
    }

    pub fn new(config: MistralConfig) -> Self {
        let (chat_config, extra_body) = mistral_chat_config(config);
        Self {
            inner: OpenAIChatCompletionsClient::with_extra_body(chat_config, extra_body)
                .with_reasoning_wire(ReasoningReplayWire::ThinkingChunk),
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
        self.inner
            .send_messages_stream(messages, tools, system.as_deref())
            .await
    }
}

/// Request settings for one model + level. Only the Mistral 5 models get a
/// `reasoning_effort` and replay their thinking; other models keep the plain
/// request they had before.
fn mistral_chat_config(
    config: MistralConfig,
) -> (OpenAIChatCompletionsConfig, HashMap<String, Value>) {
    let effort = mistral_5_effort(&config.model, config.thinking_level);
    let mut extra_body = HashMap::new();
    if let Some(effort) = effort {
        extra_body.insert("reasoning_effort".to_string(), json!(effort));
    }

    (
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
            include_reasoning_content: effort.is_some(),
            replay_historical_tool_turns: false,
            thinking: None,
        },
        extra_body,
    )
}

/// `reasoning_effort` for the Mistral 5 models, which always reason and
/// accept only `low`, `high` (their default), and `max`. Off sends `low`, the
/// least reasoning they allow. `None` for every other model.
fn mistral_5_effort(model: &str, level: ThinkingLevel) -> Option<&'static str> {
    if !is_mistral_5(model) {
        return None;
    }
    Some(match level {
        ThinkingLevel::Off | ThinkingLevel::Low => "low",
        ThinkingLevel::Medium | ThinkingLevel::High | ThinkingLevel::XHigh => "high",
        ThinkingLevel::Max => "max",
    })
}

fn is_mistral_5(model: &str) -> bool {
    matches!(
        model.rsplit(':').next().unwrap_or(model),
        "mistral-5-flash" | "mistral-5-0-flash" | "mistral-5-nano" | "mistral-5-0-nano"
    )
}

/// Constructs the Mistral client from the given context.
///
/// # Errors
/// Returns an error if the API key / base URL cannot be resolved from env or config.
pub fn build(
    ctx: &crate::ProviderBuildContext<'_>,
) -> anyhow::Result<Box<dyn crate::StreamingProvider>> {
    Ok(Box::new(MistralClient::new(MistralConfig::from_env(
        ctx.model.to_string(),
        ctx.config_max_tokens,
        ctx.base_url,
        ctx.api_key,
        ctx.cache_key.clone(),
        ctx.thinking_level,
    )?)))
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use zdx_types::{IdOrigin, ToolResult, ToolResultContent};

    use super::*;
    use crate::{ChatContentBlock, ChatMessage, ReasoningBlock};

    fn client(model: &str, level: ThinkingLevel) -> MistralClient {
        MistralClient::new(MistralConfig {
            api_key: "test-key".to_string(),
            base_url: "https://api.example.com/v1".to_string(),
            model: model.to_string(),
            max_tokens: Some(4096),
            prompt_cache_key: Some("thread-1".to_string()),
            thinking_level: level,
        })
    }

    fn reasoning(text: &str) -> ChatContentBlock {
        ChatContentBlock::Reasoning(ReasoningBlock {
            text: Some(text.to_string()),
            replay: None,
        })
    }

    /// A finished turn, then a tool loop still in flight.
    fn transcript() -> Vec<ChatMessage> {
        vec![
            ChatMessage::user("first question"),
            ChatMessage::assistant_blocks(vec![
                reasoning("old thinking"),
                ChatContentBlock::text("first answer"),
            ]),
            ChatMessage::user("second question"),
            ChatMessage::assistant_blocks(vec![
                reasoning("I should read the file"),
                ChatContentBlock::ToolUse {
                    id: "call_1".to_string(),
                    name: "read".to_string(),
                    input: json!({"file_path": "src/lib.rs"}),
                    id_origin: IdOrigin::Real,
                    replay: None,
                },
            ]),
            ChatMessage::tool_results(vec![ToolResult {
                tool_use_id: "call_1".to_string(),
                content: ToolResultContent::Text("file contents".to_string()),
                is_error: false,
            }]),
        ]
    }

    fn assistant_messages(request: &Value) -> Vec<&Value> {
        request["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .filter(|message| message["role"] == "assistant")
            .collect()
    }

    #[test]
    fn mistral_5_effort_uses_the_documented_vocabulary() {
        for model in [
            "mistral-5-flash",
            "mistral-5-nano",
            "mistral:mistral-5-0-flash",
        ] {
            assert_eq!(mistral_5_effort(model, ThinkingLevel::Off), Some("low"));
            assert_eq!(mistral_5_effort(model, ThinkingLevel::Low), Some("low"));
            assert_eq!(mistral_5_effort(model, ThinkingLevel::Medium), Some("high"));
            assert_eq!(mistral_5_effort(model, ThinkingLevel::High), Some("high"));
            assert_eq!(mistral_5_effort(model, ThinkingLevel::XHigh), Some("high"));
            assert_eq!(mistral_5_effort(model, ThinkingLevel::Max), Some("max"));
        }
    }

    /// Mistral 5 sends a top-level `reasoning_effort`, never `thinking` or
    /// `reasoning_content`, and replays the in-flight turn's thinking as a
    /// `thinking` content chunk.
    #[test]
    fn mistral_5_request_carries_effort_and_thinking_chunks() {
        let request = client("mistral-5-flash", ThinkingLevel::Max)
            .inner
            .request_json_for_test(&transcript());

        assert_eq!(request["reasoning_effort"], "max");
        assert_eq!(request["prompt_cache_key"], "thread-1");
        for field in ["thinking", "reasoning"] {
            assert!(request.get(field).is_none(), "unexpected `{field}` field");
        }

        let assistants = assistant_messages(&request);
        assert_eq!(assistants[0]["content"], "first answer");
        assert_eq!(
            assistants[1]["content"],
            json!([{"type": "thinking", "thinking": [{"type": "text", "text": "I should read the file"}]}])
        );
        assert_eq!(assistants[1]["tool_calls"][0]["id"], "call_1");
        for message in assistants {
            assert!(message.get("reasoning_content").is_none());
        }
    }

    /// Other Mistral models keep the request they had before: no effort, no
    /// thinking, and no reasoning in history.
    #[test]
    fn other_models_send_no_reasoning_fields() {
        let request = client("mistral-large-latest", ThinkingLevel::High)
            .inner
            .request_json_for_test(&transcript());

        for field in ["reasoning_effort", "thinking", "reasoning"] {
            assert!(request.get(field).is_none(), "unexpected `{field}` field");
        }
        let assistants = assistant_messages(&request);
        assert_eq!(assistants[0]["content"], "first answer");
        assert_eq!(assistants[1]["content"], Value::Null);
        assert!(!request.to_string().contains("I should read the file"));
    }
}
