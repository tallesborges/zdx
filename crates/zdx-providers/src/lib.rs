//! LLM provider implementations.

mod debug_metrics;
mod debug_trace;
pub mod tool_names;

pub mod alibaba;
pub mod anthropic;
pub mod audio_chat;
pub mod cache;
pub mod deepseek;
pub mod embeddings;
pub mod gemini;
pub mod github_copilot;
pub mod grok_build;
pub mod lmstudio;
pub mod meta;
pub mod minimax;
pub mod mistral;
pub mod moonshot;
pub mod muse_code;
pub mod oauth;
pub mod openai;
pub mod openai_compatible;
pub mod opencode_go;
pub mod openrouter;
pub mod shared;
pub mod stepfun;
pub mod xai;
pub mod xiaomi;
pub mod xiaomi_plan;
pub mod zai;

use std::future::Future;
use std::pin::Pin;

pub use debug_trace::{DebugTrace, TraceStream, wrap_stream};
pub use shared::{
    ChatContentBlock, ChatMessage, ContentBlockType, IdOrigin, MessageContent, ProviderError,
    ProviderErrorKind, ProviderResult, ProviderStream, ReasoningBlock, ReplayToken,
    SignatureProvider, StreamEvent, Usage, UsageDelta, error_message_from_payload,
    map_event_stream_error, merge_cache_read_reported, resolve_api_key, resolve_base_url,
    strip_voice_transcript, wrap_voice_transcript,
};
use zdx_types::ToolDefinition;
use zdx_types::config::{ModelSpec, TextVerbosity, ThinkingLevel};

/// Object-safe trait for streaming LLM providers.
///
/// All provider clients implement this so the engine can hold a
/// `Box<dyn StreamingProvider>` instead of an enum with a match arm per
/// provider. The method mirrors the existing `send_messages_stream` on each
/// concrete client; the trait just adds a boxed-future shim so the call works
/// through dynamic dispatch.
pub trait StreamingProvider: Send + Sync {
    /// Streams a completion request, returning a boxed stream of events.
    fn stream_messages<'a>(
        &'a self,
        messages: &'a [ChatMessage],
        tools: &'a [ToolDefinition],
        system: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<ProviderStream>> + Send + 'a>>;

    /// The base URL this client sends its requests to, as resolved when it
    /// was built. It can hold private routing data (an account id in a
    /// path, credentials in the URL): show only a sanitized form.
    fn destination(&self) -> String;
}

macro_rules! impl_streaming_provider {
    ($($t:ty),* $(,)?) => {
        $(
            impl StreamingProvider for $t {
                fn stream_messages<'a>(
                    &'a self,
                    messages: &'a [ChatMessage],
                    tools: &'a [ToolDefinition],
                    system: Option<&'a str>,
                ) -> Pin<Box<dyn Future<Output = anyhow::Result<ProviderStream>> + Send + 'a>> {
                    Box::pin(self.send_messages_stream(messages, tools, system))
                }

                fn destination(&self) -> String {
                    self.base_url()
                }
            }
        )*
    };
}

impl_streaming_provider!(
    anthropic::api::AnthropicClient,
    anthropic::cli::ClaudeCliClient,
    alibaba::AlibabaClient,
    openai::api::OpenAIClient,
    openai::codex::OpenAICodexClient,
    openai::chat_completions::OpenAIChatCompletionsClient,
    openrouter::OpenRouterClient,
    deepseek::DeepSeekClient,
    gemini::api::GeminiClient,
    gemini::antigravity::AntigravityClient,
    xiaomi::XiaomiClient,
    xiaomi_plan::XiaomiPlanClient,
    mistral::MistralClient,
    moonshot::MoonshotClient,
    stepfun::StepfunClient,
    lmstudio::LMStudioClient,
    minimax::MinimaxClient,
    zai::ZaiClient,
    xai::XaiClient,
    grok_build::GrokBuildClient,
    github_copilot::GithubCopilotClient,
    meta::MetaClient,
    muse_code::MuseCodeClient,
    opencode_go::OpencodeGoClient,
    openai_compatible::OpenAICompatibleClient,
);

/// Blanket impl so `Box<dyn StreamingProvider>` is itself a `StreamingProvider`.
/// This lets callers pass `&Box<dyn StreamingProvider>` where `&dyn StreamingProvider`
/// is expected without explicit dereferencing.
impl<T: StreamingProvider + ?Sized> StreamingProvider for Box<T> {
    fn stream_messages<'a>(
        &'a self,
        messages: &'a [ChatMessage],
        tools: &'a [ToolDefinition],
        system: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<ProviderStream>> + Send + 'a>> {
        (**self).stream_messages(messages, tools, system)
    }

    fn destination(&self) -> String {
        (**self).destination()
    }
}

/// Generic inputs for provider client construction.
///
/// Carries only raw/resolved inputs: model, provider kind, thinking level,
/// token limits, cache key, verbosity, and resolved per-provider config
/// (`base_url`, `api_key`, `api_hint`). Each provider derives
/// its own provider-specific config (reasoning effort, thinking budget,
/// Gemini thinking config) from `thinking_level` inside its `build()`.
///
/// The engine constructs this by resolving its `Config` and then calls
/// `ProviderKind::build_client(&ctx)`. This crate never needs to reference
/// the engine's `Config` type.
pub struct ProviderBuildContext<'a> {
    pub model: &'a str,
    pub provider: ProviderKind,
    /// Effective max tokens (`u32`) — used by `Anthropic`, `ClaudeCli`, `OpenAICodex`, `Xiaomi`.
    pub max_tokens: u32,
    /// Global `config.max_tokens` (`Option<u32>`) — used by `OpenAI`, `OpenRouter`, `Gemini`, etc.
    pub config_max_tokens: Option<u32>,
    pub thinking_level: ThinkingLevel,
    pub cache_key: Option<String>,
    pub text_verbosity: Option<TextVerbosity>,
    /// Resolved per-provider base URL override.
    pub base_url: Option<&'a str>,
    /// Resolved per-provider API key.
    pub api_key: Option<&'a str>,
    /// Per-provider text verbosity default.
    pub provider_text_verbosity: Option<TextVerbosity>,
    /// API routing hint for the `opencode-go` and `github-copilot` providers.
    pub api_hint: Option<String>,
    /// Named OAuth account for multi-account providers (`None` = default).
    pub account: Option<&'a str>,
    /// Explicit prompt-cache TTL, from `cache::requested_cache_ttl`
    /// (`None`: the route default). Only `ClaudeCli` can receive one.
    pub cache_ttl: Option<cache::PromptCacheTtl>,
    /// Send earlier turns' signed thinking back on Anthropic's first-party
    /// routes (`anthropic`, `claude-cli`); from `claude_thinking_replay`.
    pub replay_thinking: bool,
    /// System prompt for a request that has none. Only `OpenAICodex` uses it:
    /// its backend needs one.
    pub fallback_system_prompt: &'a str,
}

/// Provider selection based on model naming.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderKind {
    Anthropic,
    ClaudeCli,
    OpenAICodex,
    OpenAI,
    OpenRouter,
    DeepSeek,
    Xiaomi,
    XiaomiPlan,
    Mistral,
    Moonshot,
    Stepfun,
    LMStudio,
    Gemini,
    GoogleAntigravity,
    OpencodeGo,
    Minimax,
    Zai,
    Xai,
    GrokBuild,
    GithubCopilot,
    Meta,
    MuseCode,
    ElevenLabs,
    Alibaba,
    QwenCode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderAuthMode {
    OAuth,
    ApiKey,
}

/// Provider selection result with normalized model ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderSelection {
    pub kind: ProviderKind,
    pub model: String,
    /// Named OAuth account for multi-account providers (`provider@account:model`).
    /// `None` means the default account.
    pub account: Option<String>,
    /// Explicit thinking level from an `@<level>` modifier (`None` = unset).
    pub thinking: Option<ThinkingLevel>,
}

/// Static metadata for a single provider kind.
struct ProviderMeta {
    id: &'static str,
    aliases: &'static [&'static str],
    label: &'static str,
    api_key_env: Option<&'static str>,
    base_url: &'static str,
    base_url_env: Option<&'static str>,
    supports_oauth: bool,
    is_subscription: bool,
}

impl ProviderKind {
    /// Returns the static metadata for this provider.
    #[allow(clippy::too_many_lines)]
    const fn meta(self) -> ProviderMeta {
        match self {
            Self::Anthropic => ProviderMeta {
                id: "anthropic",
                aliases: &["claude"],
                label: "Anthropic",
                api_key_env: Some("ANTHROPIC_API_KEY"),
                base_url: "https://api.anthropic.com",
                base_url_env: Some("ANTHROPIC_BASE_URL"),
                supports_oauth: false,
                is_subscription: false,
            },
            Self::ClaudeCli => ProviderMeta {
                id: "claude-cli",
                aliases: &[],
                label: "Claude CLI",
                api_key_env: None,
                base_url: "https://api.anthropic.com",
                base_url_env: Some("ANTHROPIC_BASE_URL"),
                supports_oauth: true,
                is_subscription: true,
            },
            Self::OpenAICodex => ProviderMeta {
                id: "openai-codex",
                aliases: &["codex"],
                label: "OpenAI Codex",
                api_key_env: None,
                base_url: "https://chatgpt.com/backend-api",
                base_url_env: None,
                supports_oauth: true,
                is_subscription: true,
            },
            Self::OpenAI => ProviderMeta {
                id: "openai",
                aliases: &["openai-api"],
                label: "OpenAI",
                api_key_env: Some("OPENAI_API_KEY"),
                base_url: "https://api.openai.com/v1",
                base_url_env: Some("OPENAI_BASE_URL"),
                supports_oauth: false,
                is_subscription: false,
            },
            Self::OpenRouter => ProviderMeta {
                id: "openrouter",
                aliases: &[],
                label: "OpenRouter",
                api_key_env: Some("OPENROUTER_API_KEY"),
                base_url: "https://openrouter.ai/api/v1",
                base_url_env: Some("OPENROUTER_BASE_URL"),
                supports_oauth: false,
                is_subscription: false,
            },
            Self::DeepSeek => ProviderMeta {
                id: "deepseek",
                aliases: &[],
                label: "DeepSeek",
                api_key_env: Some("DEEPSEEK_API_KEY"),
                base_url: "https://api.deepseek.com",
                base_url_env: Some("DEEPSEEK_BASE_URL"),
                supports_oauth: false,
                is_subscription: false,
            },
            Self::Xiaomi => ProviderMeta {
                id: "xiaomi",
                aliases: &[],
                label: "Xiaomi MiMo",
                api_key_env: Some("XIAOMI_API_KEY"),
                base_url: "https://api.xiaomimimo.com/v1",
                base_url_env: Some("XIAOMI_BASE_URL"),
                supports_oauth: false,
                is_subscription: false,
            },
            Self::XiaomiPlan => ProviderMeta {
                id: "xiaomi-plan",
                aliases: &["mimo-plan"],
                label: "Xiaomi MiMo Plan",
                api_key_env: Some("XIAOMI_PLAN_API_KEY"),
                base_url: "https://token-plan-sgp.xiaomimimo.com/v1",
                base_url_env: Some("XIAOMI_PLAN_BASE_URL"),
                supports_oauth: false,
                is_subscription: true,
            },
            Self::Mistral => ProviderMeta {
                id: "mistral",
                aliases: &[],
                label: "Mistral",
                api_key_env: Some("MISTRAL_API_KEY"),
                base_url: "https://api.mistral.ai/v1",
                base_url_env: Some("MISTRAL_BASE_URL"),
                supports_oauth: false,
                is_subscription: false,
            },
            Self::Moonshot => ProviderMeta {
                id: "moonshot",
                aliases: &["kimi"],
                label: "Moonshot",
                api_key_env: Some("MOONSHOT_API_KEY"),
                base_url: "https://api.moonshot.ai/v1",
                base_url_env: Some("MOONSHOT_BASE_URL"),
                supports_oauth: false,
                is_subscription: false,
            },
            Self::Stepfun => ProviderMeta {
                id: "stepfun",
                aliases: &[],
                label: "StepFun",
                api_key_env: Some("STEPFUN_API_KEY"),
                base_url: "https://api.stepfun.ai/v1",
                base_url_env: Some("STEPFUN_BASE_URL"),
                supports_oauth: false,
                is_subscription: false,
            },
            Self::LMStudio => ProviderMeta {
                id: "lmstudio",
                aliases: &[],
                label: "LMStudio",
                api_key_env: None,
                base_url: "http://127.0.0.1:1234/v1",
                base_url_env: Some("LMSTUDIO_BASE_URL"),
                supports_oauth: false,
                is_subscription: false,
            },
            Self::Gemini => ProviderMeta {
                id: "gemini",
                aliases: &["google"],
                label: "Gemini",
                api_key_env: Some("GEMINI_API_KEY"),
                base_url: "https://generativelanguage.googleapis.com/v1beta",
                base_url_env: Some("GEMINI_BASE_URL"),
                supports_oauth: false,
                is_subscription: false,
            },
            Self::GoogleAntigravity => ProviderMeta {
                id: "google-antigravity",
                aliases: &["antigravity"],
                label: "Google Antigravity",
                api_key_env: None,
                base_url: "https://daily-cloudcode-pa.googleapis.com",
                base_url_env: None,
                supports_oauth: true,
                is_subscription: true,
            },
            Self::OpencodeGo => ProviderMeta {
                id: "opencode-go",
                aliases: &["opencode", "go"],
                label: "OpenCode Go",
                api_key_env: Some("OPENCODE_API_KEY"),
                base_url: "https://opencode.ai/zen/go",
                base_url_env: Some("OPENCODE_GO_BASE_URL"),
                supports_oauth: false,
                is_subscription: true,
            },
            Self::Minimax => ProviderMeta {
                id: "minimax",
                aliases: &[],
                label: "MiniMax",
                api_key_env: Some("MINIMAX_API_KEY"),
                base_url: "https://api.minimax.io/v1",
                base_url_env: Some("MINIMAX_BASE_URL"),
                supports_oauth: false,
                is_subscription: false,
            },
            Self::Zai => ProviderMeta {
                id: "zai",
                aliases: &["zhipu", "glm"],
                label: "Z.AI",
                api_key_env: Some("ZAI_API_KEY"),
                base_url: "https://api.z.ai/api/paas/v4",
                base_url_env: Some("ZAI_BASE_URL"),
                supports_oauth: false,
                is_subscription: false,
            },
            Self::Xai => ProviderMeta {
                id: "xai",
                aliases: &["grok", "x"],
                label: "xAI",
                api_key_env: Some("XAI_API_KEY"),
                base_url: "https://api.x.ai/v1",
                base_url_env: Some("XAI_BASE_URL"),
                supports_oauth: false,
                is_subscription: false,
            },
            Self::GrokBuild => ProviderMeta {
                id: "grok-build",
                aliases: &["grokbuild"],
                label: "Grok Build",
                api_key_env: None,
                base_url: "https://cli-chat-proxy.grok.com/v1",
                base_url_env: None,
                supports_oauth: true,
                is_subscription: true,
            },
            Self::GithubCopilot => ProviderMeta {
                id: "github-copilot",
                aliases: &["copilot"],
                label: "GitHub Copilot",
                // The Copilot token comes from GitHub device-flow login.
                api_key_env: None,
                base_url: crate::github_copilot::DEFAULT_API_BASE_URL,
                base_url_env: Some("GITHUB_COPILOT_BASE_URL"),
                supports_oauth: true,
                is_subscription: true,
            },
            Self::Meta => ProviderMeta {
                id: "meta",
                aliases: &[],
                label: "Meta",
                api_key_env: Some("META_API_KEY"),
                base_url: "https://api.meta.ai/v1",
                base_url_env: Some("META_API_BASE"),
                supports_oauth: false,
                is_subscription: false,
            },
            Self::MuseCode => ProviderMeta {
                id: "muse-code",
                aliases: &["musecode"],
                label: "Muse Code",
                // The subscription credential is minted through device-code
                // login, never supplied as an API key.
                api_key_env: None,
                base_url: "https://api.meta.ai/v1",
                base_url_env: Some("META_API_BASE"),
                supports_oauth: true,
                is_subscription: true,
            },
            Self::ElevenLabs => ProviderMeta {
                id: "elevenlabs",
                aliases: &["11labs", "eleven"],
                label: "ElevenLabs",
                api_key_env: Some("ELEVENLABS_API_KEY"),
                base_url: "https://api.elevenlabs.io",
                base_url_env: Some("ELEVENLABS_BASE_URL"),
                supports_oauth: false,
                is_subscription: false,
            },
            Self::Alibaba => ProviderMeta {
                id: "alibaba",
                aliases: &["qwen", "dashscope"],
                label: "Alibaba",
                api_key_env: Some("ALIBABA_API_KEY"),
                base_url: "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
                base_url_env: Some("ALIBABA_BASE_URL"),
                supports_oauth: false,
                is_subscription: false,
            },
            Self::QwenCode => ProviderMeta {
                id: "qwen-code",
                aliases: &["alibaba-coding-plan"],
                label: "Qwen Code",
                api_key_env: Some("QWEN_CODE_API_KEY"),
                base_url: "https://coding-intl.dashscope.aliyuncs.com/v1",
                base_url_env: Some("QWEN_CODE_BASE_URL"),
                supports_oauth: false,
                is_subscription: true,
            },
        }
    }

    /// Returns all provider kinds.
    pub fn all() -> &'static [ProviderKind] {
        &[
            ProviderKind::Anthropic,
            ProviderKind::ClaudeCli,
            ProviderKind::OpenAICodex,
            ProviderKind::OpenAI,
            ProviderKind::OpenRouter,
            ProviderKind::DeepSeek,
            ProviderKind::Xiaomi,
            ProviderKind::XiaomiPlan,
            ProviderKind::Mistral,
            ProviderKind::Moonshot,
            ProviderKind::Stepfun,
            ProviderKind::LMStudio,
            ProviderKind::Gemini,
            ProviderKind::GoogleAntigravity,
            ProviderKind::OpencodeGo,
            ProviderKind::Minimax,
            ProviderKind::Zai,
            ProviderKind::Xai,
            ProviderKind::GrokBuild,
            ProviderKind::GithubCopilot,
            ProviderKind::Meta,
            ProviderKind::MuseCode,
            ProviderKind::ElevenLabs,
            ProviderKind::Alibaba,
            ProviderKind::QwenCode,
        ]
    }

    /// Returns the string identifier used in config files and model registry.
    pub fn id(self) -> &'static str {
        self.meta().id
    }

    /// Returns the `ProviderKind` for a given id string.
    pub fn from_id(id: &str) -> Option<ProviderKind> {
        let lower = id.to_lowercase();
        for kind in Self::all() {
            let meta = kind.meta();
            if meta.id == lower || meta.aliases.contains(&lower.as_str()) {
                return Some(*kind);
            }
        }
        None
    }

    /// Returns the human-readable label for display.
    pub fn label(self) -> &'static str {
        self.meta().label
    }

    pub fn supports_oauth(self) -> bool {
        self.meta().supports_oauth
    }

    /// Returns true if this provider is subscription-based (usage included in subscription).
    pub fn is_subscription(self) -> bool {
        self.meta().is_subscription
    }

    pub fn api_key_env_var(self) -> Option<&'static str> {
        self.meta().api_key_env
    }

    /// Returns the default base URL for this provider's API.
    pub fn default_base_url(self) -> &'static str {
        self.meta().base_url
    }

    /// Returns the environment variable name for the base URL override.
    pub fn base_url_env_var(self) -> Option<&'static str> {
        self.meta().base_url_env
    }

    /// Resolves the base URL: env var > config > default.
    ///
    /// # Errors
    /// Returns an error if the resolved URL is invalid.
    pub fn resolve_base_url(self, config_base_url: Option<&str>) -> anyhow::Result<String> {
        shared::resolve_base_url(
            config_base_url,
            self.base_url_env_var().unwrap_or_default(),
            self.default_base_url(),
            self.label(),
        )
    }

    /// Resolves the API key: config > env var.
    ///
    /// # Errors
    /// Returns an error if no API key is found.
    pub fn resolve_api_key(self, config_api_key: Option<&str>) -> anyhow::Result<String> {
        shared::resolve_api_key(
            config_api_key,
            self.api_key_env_var().unwrap_or_default(),
            self.id(),
        )
    }

    pub fn auth_mode(self) -> ProviderAuthMode {
        if self.supports_oauth() {
            ProviderAuthMode::OAuth
        } else {
            ProviderAuthMode::ApiKey
        }
    }

    /// Builds a provider client from the given context.
    ///
    /// Thin dispatcher that delegates to each provider module's `build()` function.
    /// Adding a new provider: implement the client + `StreamingProvider` trait,
    /// add a `build()` function in the module, add a `ProviderKind` variant +
    /// `ProviderMeta` entry, then add one match arm here.
    ///
    /// # Errors
    /// Returns an error if the selected provider's configuration cannot be resolved.
    pub fn build_client(
        &self,
        ctx: &ProviderBuildContext<'_>,
    ) -> anyhow::Result<Box<dyn StreamingProvider>> {
        match self {
            Self::Anthropic => anthropic::api::build(ctx),
            Self::ClaudeCli => anthropic::cli::build(ctx),
            Self::OpenAICodex => openai::codex::build(ctx),
            Self::OpenAI => openai::api::build(ctx),
            Self::OpenRouter => openrouter::build(ctx),
            Self::DeepSeek => deepseek::build(ctx),
            Self::Xiaomi => xiaomi::build(ctx),
            Self::XiaomiPlan => xiaomi_plan::build(ctx),
            Self::Mistral => mistral::build(ctx),
            Self::Moonshot => moonshot::build(ctx),
            Self::Stepfun => stepfun::build(ctx),
            Self::LMStudio => lmstudio::build(ctx),
            Self::Gemini => gemini::api::build(ctx),
            Self::GoogleAntigravity => gemini::antigravity::build(ctx),
            Self::OpencodeGo => opencode_go::build(ctx),
            Self::Minimax => minimax::build(ctx),
            Self::Zai => zai::build(ctx),
            Self::Xai => xai::build(ctx),
            Self::GrokBuild => grok_build::build(ctx),
            Self::GithubCopilot => github_copilot::build(ctx),
            Self::Meta => meta::build(ctx),
            Self::MuseCode => muse_code::build(ctx),
            Self::Alibaba | Self::QwenCode => alibaba::build(ctx),
            // ElevenLabs is a speech-to-text-only provider (Scribe); it is used
            // by the transcription pipeline, not the chat/streaming path.
            Self::ElevenLabs => anyhow::bail!(
                "ElevenLabs is a speech-to-text provider and cannot be used as a chat model"
            ),
        }
    }
}

/// Resolves provider and model from a model identifier.
///
/// Supports explicit prefix format: `provider:model` or `provider/model`.
/// The provider segment may carry a named OAuth account:
/// `claude-cli@work:sonnet-4`. Without prefix, defaults to Anthropic.
///
/// A trailing `@<thinking>` modifier is stripped from the returned model id
/// and surfaced as [`ProviderSelection::thinking`].
pub fn resolve_provider(model: &str) -> ProviderSelection {
    let spec = ModelSpec::parse(model);
    let trimmed = spec.base;

    // Check for explicit provider prefix (e.g., "mistral:devstral-2512")
    if let Some((kind, account, rest)) = parse_provider_prefix(trimmed)
        && !rest.is_empty()
    {
        return ProviderSelection {
            kind,
            model: rest.to_string(),
            account: account.map(ToString::to_string),
            thinking: spec.thinking,
        };
    }

    // No prefix - default to Anthropic
    ProviderSelection {
        kind: ProviderKind::Anthropic,
        model: trimmed.to_string(),
        account: None,
        thinking: spec.thinking,
    }
}

/// Infers the provider from a model identifier.
pub fn provider_for_model(model: &str) -> ProviderKind {
    resolve_provider(model).kind
}

/// Returns the `ProviderKind` for a provider id string (e.g., "anthropic", "openai").
pub fn provider_kind_from_id(id: &str) -> Option<ProviderKind> {
    ProviderKind::from_id(id)
}

/// Human-readable provider label carrying an optional named OAuth account,
/// e.g. `Claude CLI @parity` (or just `Claude CLI` for the default account).
///
/// Shared by every surface that displays a provider — the TUI model picker and
/// the Telegram bot keyboards — so account naming stays consistent.
pub fn provider_account_label(provider_id: &str, account: Option<&str>) -> String {
    let label = ProviderKind::from_id(provider_id)
        .map_or_else(|| provider_id.to_string(), |kind| kind.label().to_string());
    match account {
        Some(account) => format!("{label} @{account}"),
        None => label,
    }
}

/// Same as [`provider_account_label`], for a composed provider key such as
/// `claude-cli` or `claude-cli@parity` (the form used in model-id prefixes).
pub fn provider_key_label(key: &str) -> String {
    let (provider_id, account) = oauth::split_cache_key(key);
    provider_account_label(provider_id, account)
}

fn parse_provider_prefix(model: &str) -> Option<(ProviderKind, Option<&str>, &str)> {
    for sep in [':', '/'] {
        if let Some((prefix, rest)) = model.split_once(sep) {
            let prefix = prefix.trim();
            let rest = rest.trim();
            let (id, account) = match prefix.split_once(oauth::ACCOUNT_SEPARATOR) {
                Some((id, account)) if !account.is_empty() => (id, Some(account)),
                Some(_) => continue,
                None => (prefix, None),
            };
            if let Some(kind) = ProviderKind::from_id(id) {
                return Some((kind, account, rest));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{ProviderKind, resolve_provider};

    #[test]
    fn resolve_provider_parses_named_oauth_account() {
        let selection = resolve_provider("claude-cli@work:claude-fable-5");

        assert_eq!(selection.kind, ProviderKind::ClaudeCli);
        assert_eq!(selection.model, "claude-fable-5");
        assert_eq!(selection.account.as_deref(), Some("work"));
    }

    #[test]
    fn resolve_provider_without_account_stays_default() {
        let selection = resolve_provider("claude-cli:claude-fable-5");

        assert_eq!(selection.kind, ProviderKind::ClaudeCli);
        assert_eq!(selection.model, "claude-fable-5");
        assert!(selection.account.is_none());
    }

    #[test]
    fn resolve_provider_strips_thinking_from_model_id() {
        let selection = resolve_provider("openai:gpt-5.2@high");

        assert_eq!(selection.kind, ProviderKind::OpenAI);
        assert_eq!(selection.model, "gpt-5.2");
        assert_eq!(selection.thinking, Some(zdx_types::ThinkingLevel::High));
    }

    #[test]
    fn resolve_provider_leaves_thinking_unset_without_modifier() {
        assert!(resolve_provider("openai:gpt-5.2").thinking.is_none());
    }
}
