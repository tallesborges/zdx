//! OpenAI-compatible provider helpers and clients.

use zdx_types::config::ThinkingLevel;

pub mod api;
pub mod chat_completions;
pub mod codex;
pub mod images_api;
pub mod responses;
mod responses_sse;
mod responses_types;

pub use api::{OpenAIClient, OpenAIConfig};
pub use codex::{OpenAICodexClient, OpenAICodexConfig};
pub use images_api::{
    OpenAIGeneratedImage, OpenAIImageFormat, OpenAIImageInput, OpenAIImageUsage,
    OpenAIImagesClient, OpenAIImagesRequest, OpenAIImagesResponse, OpenAISvgUsage,
};

/// Maps a ZDX thinking level to the `reasoning_effort` vocabulary used by
/// `OpenAI`-compatible providers. Returns `None` when thinking is off.
pub(crate) fn reasoning_effort_from_thinking_level(level: ThinkingLevel) -> Option<&'static str> {
    match level {
        ThinkingLevel::Off => None,
        ThinkingLevel::Low => Some("low"),
        ThinkingLevel::Medium => Some("medium"),
        ThinkingLevel::High => Some("high"),
        ThinkingLevel::XHigh | ThinkingLevel::Max => Some("xhigh"),
    }
}

/// Bare model id, with any `provider:` prefix stripped.
fn bare_model_id(model: &str) -> &str {
    model.rsplit(':').next().unwrap_or(model)
}

/// Models accepting the `max` reasoning effort on the Responses API.
fn supports_max_effort(model: &str) -> bool {
    let id = bare_model_id(model);
    id.starts_with("gpt-5.6") || id.starts_with("gpt-6")
}

/// Models that reject `none`/`minimal` effort because reasoning cannot be
/// disabled. `gpt-6-astra` only accepts `low`..=`max`; `gpt-6.1-terra` accepts
/// `none`.
fn requires_reasoning(model: &str) -> bool {
    let id = bare_model_id(model);
    id.starts_with("gpt-6") && !id.starts_with("gpt-6.1-terra")
}

/// Reasoning effort for the first-party `OpenAI` Responses API (API-key and
/// Codex paths). Unlike the shared mapping, `Off` sends an explicit `"none"`:
/// omitting the field makes GPT-5.5/5.6 fall back to their `medium` default
/// instead of disabling reasoning. Models that cannot disable reasoning clamp
/// `Off` to their lowest accepted effort instead.
#[must_use]
pub fn responses_reasoning_effort(level: ThinkingLevel, model: &str) -> Option<&'static str> {
    match level {
        ThinkingLevel::Off if requires_reasoning(model) => Some("low"),
        ThinkingLevel::Off => Some("none"),
        ThinkingLevel::Max if supports_max_effort(model) => Some("max"),
        other => reasoning_effort_from_thinking_level(other),
    }
}

/// Whether `model` on `route` replays earlier turns' reasoning. GPT-6.2 Sol
/// and Astra do on both first-party routes. GPT-6.3 Astra does on the Codex
/// route only: that is where live requests showed the backend accepts the
/// replayed items and keeps the next turn's prefix. The API-key route stays
/// on current-turn replay until it is checked the same way.
fn replays_earlier_turns(route: &str, model: &str) -> bool {
    match model {
        "gpt-6.2-sol" | "gpt-6.2-astra" => true,
        "gpt-6.3-astra" => route == crate::ProviderKind::OpenAICodex.id(),
        _ => false,
    }
}

/// Responses reasoning-replay origin for a first-party `OpenAI` route, or
/// `None` when the model keeps the shared current-turn replay.
///
/// Only the routes and models of `replays_earlier_turns` opt in: on these,
/// ZDX asks for `all_turns` reasoning and replays every earlier turn's item
/// with this same origin.
/// The origin names the route, a fingerprint of the credential that decides
/// which organization or account can decrypt the item, and the exact model.
/// Any change of route, credential, or model gives a new origin, so items
/// from the old one stay out of the request. The fingerprint is a truncated
/// SHA-256, so thread files never hold the credential itself.
pub(crate) fn all_turns_reasoning_origin(
    route: &str,
    credential: &str,
    model: &str,
) -> Option<String> {
    use sha2::{Digest, Sha256};

    let model = bare_model_id(model);
    if !replays_earlier_turns(route, model) {
        return None;
    }
    let digest = Sha256::digest(format!("zdx-reasoning-origin\0{route}\0{credential}"));
    let fingerprint = u64::from_be_bytes(digest[..8].try_into().ok()?);
    Some(format!("{route}/{fingerprint:016x}/{model}"))
}

#[cfg(test)]
mod tests {
    use zdx_types::ThinkingLevel;

    use super::{
        all_turns_reasoning_origin, reasoning_effort_from_thinking_level,
        responses_reasoning_effort,
    };

    #[test]
    fn all_turns_origin_is_limited_to_the_opted_in_routes_and_models() {
        for model in ["gpt-6.2-sol", "gpt-6.2-astra", "openai:gpt-6.2-sol"] {
            assert!(all_turns_reasoning_origin("openai", "key-a", model).is_some());
            assert!(all_turns_reasoning_origin("openai-codex", "key-a", model).is_some());
        }
        for model in [
            "gpt-6.1-sol",
            "gpt-6-astra",
            "gpt-6.2-sol-mini",
            "gpt-6.3-astra-mini",
            "gpt-5.6-sol",
        ] {
            assert_eq!(all_turns_reasoning_origin("openai", "key-a", model), None);
            assert_eq!(
                all_turns_reasoning_origin("openai-codex", "key-a", model),
                None
            );
        }
    }

    /// GPT-6.3 Astra replays earlier turns on the Codex route only, the one
    /// route where the replay was checked with live requests.
    #[test]
    fn gpt_6_3_astra_replays_earlier_turns_on_codex_only() {
        let codex = all_turns_reasoning_origin("openai-codex", "account-a", "gpt-6.3-astra");
        assert!(codex.unwrap().ends_with("/gpt-6.3-astra"));
        for route in ["openai", "github-copilot", "opencode-go"] {
            assert_eq!(
                all_turns_reasoning_origin(route, "account-a", "gpt-6.3-astra"),
                None,
                "{route}"
            );
        }
    }

    /// Route, credential, and model each separate origins, and the stored
    /// value never contains the credential.
    #[test]
    fn all_turns_origin_separates_route_credential_and_model() {
        let base = all_turns_reasoning_origin("openai", "secret-key-a", "gpt-6.2-sol").unwrap();
        assert!(base.starts_with("openai/") && base.ends_with("/gpt-6.2-sol"));
        assert!(!base.contains("secret-key-a"));
        assert_eq!(
            Some(base.clone()),
            all_turns_reasoning_origin("openai", "secret-key-a", "gpt-6.2-sol")
        );
        for other in [
            all_turns_reasoning_origin("openai-codex", "secret-key-a", "gpt-6.2-sol"),
            all_turns_reasoning_origin("openai", "secret-key-b", "gpt-6.2-sol"),
            all_turns_reasoning_origin("openai", "secret-key-a", "gpt-6.2-astra"),
        ] {
            assert_ne!(other.unwrap(), base);
        }
    }

    #[test]
    fn generic_openai_compatible_max_clamps_to_xhigh() {
        assert_eq!(
            reasoning_effort_from_thinking_level(ThinkingLevel::Max),
            Some("xhigh")
        );
    }

    #[test]
    fn first_party_openai_max_is_model_aware() {
        assert_eq!(
            responses_reasoning_effort(ThinkingLevel::Max, "gpt-5.6-sol"),
            Some("max")
        );
        assert_eq!(
            responses_reasoning_effort(ThinkingLevel::Max, "openai:gpt-5.6"),
            Some("max")
        );
        assert_eq!(
            responses_reasoning_effort(ThinkingLevel::Max, "gpt-5.5"),
            Some("xhigh")
        );
        assert_eq!(
            responses_reasoning_effort(ThinkingLevel::Off, "gpt-5.6-sol"),
            Some("none")
        );
    }

    #[test]
    fn gpt_6_accepts_max_and_never_disables_reasoning() {
        for model in ["gpt-6-astra", "openai:gpt-6-astra", "gpt-6.1-sol"] {
            assert_eq!(
                responses_reasoning_effort(ThinkingLevel::Max, model),
                Some("max")
            );
            // `none` is rejected by gpt-6-astra, so `Off` clamps to `low`.
            assert_eq!(
                responses_reasoning_effort(ThinkingLevel::Off, model),
                Some("low")
            );
            assert_eq!(
                responses_reasoning_effort(ThinkingLevel::XHigh, model),
                Some("xhigh")
            );
        }
    }

    #[test]
    fn gpt_6_1_terra_accepts_none_and_max() {
        for model in ["gpt-6.1-terra", "openai:gpt-6.1-terra"] {
            assert_eq!(
                responses_reasoning_effort(ThinkingLevel::Off, model),
                Some("none")
            );
            assert_eq!(
                responses_reasoning_effort(ThinkingLevel::Max, model),
                Some("max")
            );
        }
    }
}
