//! `OpenAI` Codex (`ChatGPT` OAuth) provider.

use anyhow::Result;
use reqwest::header::{HeaderMap, HeaderValue};
use zdx_types::{TextVerbosity, ToolDefinition};

use crate::openai::responses::{ResponsesConfig, send_responses_stream};
use crate::{ProviderKind, ProviderStream};

const RESPONSES_PATH: &str = "/codex/responses";

const HEADER_ACCOUNT_ID: &str = "chatgpt-account-id";
const HEADER_ORIGINATOR: &str = "originator";
const HEADER_USER_AGENT: &str = "user-agent";
const HEADER_SESSION_ID: &str = "session-id";

const ORIGINATOR_VALUE: &str = "zdx";
const USER_AGENT_VALUE: &str = concat!("zdx/", env!("CARGO_PKG_VERSION"));

fn supports_reasoning_summary(model: &str) -> bool {
    // Current Codex backend rejects `reasoning.summary` for Spark tier.
    !model.eq_ignore_ascii_case("gpt-5.3-codex-spark")
}

/// Runtime config for `OpenAI` Codex requests.
#[derive(Debug, Clone)]
pub struct OpenAICodexConfig {
    pub model: String,
    pub reasoning_effort: Option<String>,
    pub text_verbosity: Option<TextVerbosity>,
    pub prompt_cache_key: Option<String>,
    /// Named OAuth account (`None` = default account).
    pub account: Option<String>,
}

impl OpenAICodexConfig {
    pub fn new(
        model: String,
        reasoning_effort: Option<String>,
        text_verbosity: Option<TextVerbosity>,
        prompt_cache_key: Option<String>,
        account: Option<String>,
    ) -> Self {
        Self {
            model,
            reasoning_effort,
            text_verbosity,
            prompt_cache_key,
            account,
        }
    }
}

/// The account's access token and `ChatGPT` account id.
pub struct OpenAICodexCredentials {
    pub access: String,
    pub account_id: String,
}

/// Resolves OAuth credentials, refreshing if expired.
///
/// # Errors
/// Returns an error if no credentials are stored, the refresh fails, or the
/// stored credentials carry no `ChatGPT` account id.
pub async fn resolve_credentials(account: Option<&str>) -> Result<OpenAICodexCredentials> {
    let creds =
        crate::oauth::fresh_credentials("openai-codex", account, "OpenAI Codex", "openai-codex")
            .await?;
    let account_id = creds.account_id.ok_or_else(|| {
        anyhow::anyhow!(
            "The OpenAI Codex credentials carry no ChatGPT account id. Run '{}' again.",
            crate::oauth::login_hint("openai-codex", account)
        )
    })?;
    Ok(OpenAICodexCredentials {
        access: creds.access,
        account_id,
    })
}

pub struct OpenAICodexClient {
    config: OpenAICodexConfig,
    fallback_system_prompt: String,
    http: reqwest::Client,
}

impl OpenAICodexClient {
    /// The base URL requests go to.
    pub fn base_url(&self) -> String {
        codex_responses_config(&self.config).base_url
    }

    /// `fallback_system_prompt` is sent when a request has no system prompt:
    /// the Codex backend needs one.
    pub fn new(config: OpenAICodexConfig, fallback_system_prompt: String) -> Self {
        Self {
            config,
            fallback_system_prompt,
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
        let creds = resolve_credentials(self.config.account.as_deref()).await?;
        let headers = build_headers(
            &creds.account_id,
            &creds.access,
            self.config.prompt_cache_key.as_deref(),
        )?;
        let config = codex_request_config(&self.config, &creds.account_id);
        let system = codex_system_prompt(system, &self.fallback_system_prompt);

        // GPT-6.2+ appends top-level `instructions` after `input`, outside the
        // cacheable prefix, so the system prompt goes in as the leading
        // `developer` input item instead.
        send_responses_stream(
            "codex",
            &self.http,
            &config,
            headers,
            messages,
            tools,
            Some(&system),
        )
        .await
    }
}

fn codex_system_prompt(system: Option<&str>, fallback: &str) -> String {
    system
        .map(str::trim)
        .filter(|prompt| !prompt.is_empty())
        .unwrap_or_else(|| fallback.trim())
        .to_string()
}

/// Request config for one signed-in account. GPT-6.2 Sol/Astra and GPT-6.3
/// Astra replay earlier turns' reasoning made under the same `ChatGPT`
/// account and model.
fn codex_request_config(config: &OpenAICodexConfig, account_id: &str) -> ResponsesConfig {
    ResponsesConfig {
        reasoning_origin: super::all_turns_reasoning_origin(
            ProviderKind::OpenAICodex.id(),
            account_id,
            &config.model,
        ),
        ..codex_responses_config(config)
    }
}

fn codex_responses_config(config: &OpenAICodexConfig) -> ResponsesConfig {
    ResponsesConfig {
        base_url: ProviderKind::OpenAICodex.default_base_url().to_string(),
        path: RESPONSES_PATH.to_string(),
        model: config.model.clone(),
        max_output_tokens: None,
        reasoning_effort: config.reasoning_effort.clone(),
        reasoning_summary: supports_reasoning_summary(&config.model).then(|| "auto".to_string()),
        text_verbosity: Some(
            config
                .text_verbosity
                .unwrap_or_default()
                .as_str()
                .to_string(),
        ),
        store: Some(false),
        include: Some(vec!["reasoning.encrypted_content".to_string()]),
        stream_options: None,
        prompt_cache_key: config.prompt_cache_key.clone(),
        parallel_tool_calls: Some(true),
        tool_choice: Some("auto".to_string()),
        truncation: None, // Default: "disabled" - fail if context exceeded
        reasoning_origin: None,
    }
}

fn build_headers(
    account_id: &str,
    access_token: &str,
    session_id: Option<&str>,
) -> anyhow::Result<HeaderMap> {
    let mut headers = HeaderMap::new();
    headers.insert(
        "Authorization",
        crate::shared::header_value("Codex access token", &format!("Bearer {access_token}"))?,
    );
    headers.insert(
        HEADER_ACCOUNT_ID,
        crate::shared::header_value("Codex account id", account_id)?,
    );
    headers.insert(
        HEADER_ORIGINATOR,
        HeaderValue::from_static(ORIGINATOR_VALUE),
    );
    headers.insert(
        HEADER_USER_AGENT,
        HeaderValue::from_static(USER_AGENT_VALUE),
    );
    headers.insert("accept", HeaderValue::from_static("text/event-stream"));
    headers.insert("content-type", HeaderValue::from_static("application/json"));
    if let Some(value) = session_id
        && let Ok(header_value) = HeaderValue::from_str(value)
    {
        headers.insert(HEADER_SESSION_ID, header_value);
    }
    Ok(headers)
}

/// Headers for the Codex Images endpoints, which take and return plain JSON.
/// Matches the live-probed request: bearer, account id, originator, user agent.
pub(super) fn build_json_headers(account_id: &str, access_token: &str) -> Result<HeaderMap> {
    let mut headers = build_headers(account_id, access_token, None)?;
    headers.insert("accept", HeaderValue::from_static("application/json"));
    Ok(headers)
}

/// Constructs the `OpenAI Codex` client from the given context.
///
/// # Errors
/// Never returns an error; construction is infallible.
pub fn build(
    ctx: &crate::ProviderBuildContext<'_>,
) -> anyhow::Result<Box<dyn crate::StreamingProvider>> {
    Ok(Box::new(OpenAICodexClient::new(
        OpenAICodexConfig::new(
            ctx.model.to_string(),
            super::responses_reasoning_effort(ctx.thinking_level, ctx.model).map(str::to_owned),
            ctx.text_verbosity.or(ctx.provider_text_verbosity),
            ctx.cache_key.clone(),
            ctx.account.map(ToString::to_string),
        ),
        ctx.fallback_system_prompt.to_string(),
    )))
}

#[cfg(test)]
mod tests {
    use zdx_types::TextVerbosity;

    use super::{
        OpenAICodexConfig, build_headers, codex_request_config, codex_responses_config,
        codex_system_prompt, supports_reasoning_summary,
    };
    use crate::ChatMessage;
    use crate::openai::responses::build_request_body;

    /// Matches the official Codex CLI, which sends only the hyphenated
    /// `session-id` header; its client derives `ChatGPT` cache affinity from it.
    #[test]
    fn codex_headers_send_the_thread_as_session_id_header() {
        let headers = build_headers("account-a", "token-a", Some("thread-a")).unwrap();

        assert_eq!(headers["session-id"], "thread-a");
        assert!(headers.get("session_id").is_none());

        let without = build_headers("account-a", "token-a", None).unwrap();
        assert!(without.get("session-id").is_none());
    }

    /// The header and the body's `prompt_cache_key` carry the same thread id.
    #[test]
    fn codex_session_header_and_prompt_cache_key_match() {
        let config = OpenAICodexConfig::new(
            "gpt-6.2-sol".to_string(),
            None,
            None,
            Some("thread-a".to_string()),
            None,
        );
        let headers =
            build_headers("account-a", "token-a", config.prompt_cache_key.as_deref()).unwrap();
        let body = build_request_body(
            &codex_responses_config(&config),
            &[ChatMessage::user("hello")],
            &[],
            None,
        )
        .unwrap();

        assert_eq!(headers["session-id"], "thread-a");
        assert_eq!(body.prompt_cache_key.as_deref(), Some("thread-a"));
    }

    /// Tool references render as the names Codex declares the tools under.
    #[test]
    fn tool_refs_render_as_declared_names() {
        let config = OpenAICodexConfig::new("gpt-6.2-sol".to_string(), None, None, None, None);
        let tools = crate::tool_names::ToolNames::tool_ref_fixture();
        let body = build_request_body(
            &codex_responses_config(&config),
            &[ChatMessage::user("hello")],
            &tools,
            None,
        )
        .unwrap();
        let body = serde_json::to_value(body).unwrap();
        assert!(body.get("service_tier").is_none());
        assert_eq!(body["tools"][1]["name"], "edit");
        assert_eq!(body["tools"][2]["name"], "apply_patch");
        assert_eq!(body["tools"][0]["description"], "Use edit or apply_patch.");
        assert_eq!(
            body["tools"][3]["description"],
            crate::tool_names::LITERAL_REF_TEXT
        );
    }

    #[test]
    fn spark_model_disables_reasoning_summary() {
        assert!(!supports_reasoning_summary("gpt-5.3-codex-spark"));
    }

    #[test]
    fn non_spark_models_keep_reasoning_summary() {
        assert!(supports_reasoning_summary("gpt-5.3-codex"));
    }

    #[test]
    fn codex_system_prompt_falls_back_when_missing_or_blank() {
        assert_eq!(codex_system_prompt(None, " fallback \n"), "fallback");
        assert_eq!(codex_system_prompt(Some("   "), "fallback"), "fallback");
    }

    #[test]
    fn codex_system_prompt_prefers_explicit_system_prompt() {
        assert_eq!(
            codex_system_prompt(Some(" custom system "), "fallback"),
            "custom system"
        );
    }

    /// GPT-6.2+ appends top-level `instructions` after `input`, outside the
    /// cacheable prefix, so the system prompt must be the leading `developer`
    /// input item and `instructions` must be absent.
    #[test]
    fn codex_request_sends_system_prompt_as_leading_developer_item() {
        let config = OpenAICodexConfig::new("gpt-6.2-sol".to_string(), None, None, None, None);
        let system = codex_system_prompt(Some("custom system"), "fallback");
        let body = build_request_body(
            &codex_responses_config(&config),
            &[ChatMessage::user("hello")],
            &[],
            Some(&system),
        )
        .unwrap();
        let value = serde_json::to_value(&body).unwrap();

        assert!(value.get("instructions").is_none());
        assert_eq!(value["input"][0]["role"], "developer");
        assert_eq!(value["input"][0]["content"][0]["text"], "custom system");
        assert_eq!(value["input"][1]["role"], "user");
    }

    fn codex_config(model: &str) -> OpenAICodexConfig {
        OpenAICodexConfig::new(
            model.to_string(),
            Some("medium".to_string()),
            None,
            Some("thread-a".to_string()),
            None,
        )
    }

    /// One finished turn whose reasoning was stamped by `origin`, then a new
    /// user message.
    fn next_turn_history(origin: Option<String>) -> Vec<ChatMessage> {
        use crate::{ChatContentBlock, ReasoningBlock, ReplayToken};

        vec![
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
        ]
    }

    fn reasoning_items(body: &serde_json::Value) -> usize {
        body["input"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["type"] == "reasoning")
            .count()
    }

    /// GPT-6.2 Sol and Astra and GPT-6.3 Astra on Codex ask for `all_turns`
    /// and replay the earlier turn's encrypted reasoning made under the same
    /// `ChatGPT` account, in a stateless request that returns encrypted items.
    #[test]
    fn codex_replays_earlier_turns_reasoning_of_the_same_account() {
        for model in ["gpt-6.2-sol", "gpt-6.2-astra", "gpt-6.3-astra"] {
            let config = codex_request_config(&codex_config(model), "account-a");
            let history = next_turn_history(config.reasoning_origin.clone());
            let body =
                serde_json::to_value(build_request_body(&config, &history, &[], None).unwrap())
                    .unwrap();

            assert_eq!(body["reasoning"]["context"], "all_turns", "{model}");
            assert_eq!(body["store"], false);
            assert_eq!(body["include"][0], "reasoning.encrypted_content");
            assert_eq!(reasoning_items(&body), 1, "{model}");
        }
    }

    /// A switch of account or model gives a new origin, so the earlier item
    /// stays out; other models keep the current-turn rule and send no
    /// `reasoning.context`.
    #[test]
    fn codex_keeps_earlier_reasoning_out_across_accounts_models_and_other_models() {
        let made = codex_request_config(&codex_config("gpt-6.2-sol"), "account-a").reasoning_origin;
        for config in [
            codex_request_config(&codex_config("gpt-6.2-sol"), "account-b"),
            codex_request_config(&codex_config("gpt-6.2-astra"), "account-a"),
            codex_request_config(&codex_config("gpt-6.3-astra"), "account-a"),
        ] {
            let body = build_request_body(&config, &next_turn_history(made.clone()), &[], None);
            let body = serde_json::to_value(body.unwrap()).unwrap();
            assert_eq!(body["reasoning"]["context"], "all_turns");
            assert_eq!(reasoning_items(&body), 0);
        }
        // An item made by GPT-6.3 Astra stays out of another account's
        // request and of a GPT-6.2 Astra request.
        let made_6_3 =
            codex_request_config(&codex_config("gpt-6.3-astra"), "account-a").reasoning_origin;
        for config in [
            codex_request_config(&codex_config("gpt-6.3-astra"), "account-b"),
            codex_request_config(&codex_config("gpt-6.2-astra"), "account-a"),
        ] {
            let body = build_request_body(&config, &next_turn_history(made_6_3.clone()), &[], None);
            assert_eq!(
                reasoning_items(&serde_json::to_value(body.unwrap()).unwrap()),
                0
            );
        }
        for model in ["gpt-6.1-sol", "gpt-6-astra", "gpt-5.6-terra"] {
            let config = codex_request_config(&codex_config(model), "account-a");
            assert_eq!(config.reasoning_origin, None, "{model}");
            let body = build_request_body(&config, &next_turn_history(made.clone()), &[], None);
            let body = serde_json::to_value(body.unwrap()).unwrap();
            assert!(body["reasoning"].get("context").is_none(), "{model}");
            assert_eq!(reasoning_items(&body), 0, "{model}");
        }
    }

    #[test]
    fn codex_config_defaults_text_verbosity_to_medium_when_unset() {
        let config = super::OpenAICodexConfig::new("gpt-5.4".to_string(), None, None, None, None);

        assert_eq!(
            config.text_verbosity.unwrap_or_default().as_str(),
            TextVerbosity::Medium.as_str()
        );
    }
}
