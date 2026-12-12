//! Configuration-related pure value types.

use serde::{Deserialize, Serialize};

/// Thinking level for extended thinking feature.
///
/// Controls how much reasoning effort providers use before responding.
/// Higher levels use more tokens but provide deeper reasoning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThinkingLevel {
    /// No reasoning (default)
    #[default]
    Off,
    /// Low reasoning effort
    #[serde(alias = "minimal")]
    Low,
    /// Medium reasoning effort
    Medium,
    /// High reasoning effort
    High,
    /// Extended reasoning effort
    XHigh,
    /// Maximum available reasoning
    Max,
}

impl ThinkingLevel {
    /// Returns the token-budget percentage for providers that require one.
    /// Returns None for Off (thinking disabled).
    pub fn effort_percent(&self) -> Option<u32> {
        match self {
            ThinkingLevel::Off => None,
            ThinkingLevel::Low => Some(20),
            ThinkingLevel::Medium => Some(50),
            ThinkingLevel::High => Some(80),
            ThinkingLevel::XHigh | ThinkingLevel::Max => Some(95),
        }
    }

    /// Returns whether thinking is enabled for this level.
    pub fn is_enabled(&self) -> bool {
        !matches!(self, ThinkingLevel::Off)
    }

    /// Returns a human-readable description of this thinking level.
    pub fn description(&self) -> &'static str {
        match self {
            ThinkingLevel::Off => "No reasoning",
            ThinkingLevel::Low => "Fast and efficient",
            ThinkingLevel::Medium => "Balanced",
            ThinkingLevel::High => "Deep",
            ThinkingLevel::XHigh => "Extended",
            ThinkingLevel::Max => "Maximum capability",
        }
    }

    /// Returns the short display name for this level.
    pub fn display_name(&self) -> &'static str {
        match self {
            ThinkingLevel::Off => "off",
            ThinkingLevel::Low => "low",
            ThinkingLevel::Medium => "medium",
            ThinkingLevel::High => "high",
            ThinkingLevel::XHigh => "xhigh",
            ThinkingLevel::Max => "max",
        }
    }

    /// Parses a level from its [`Self::display_name`] (case-insensitive).
    /// Accepts `minimal` as an alias for `low` (matching the serde alias).
    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "off" => Some(ThinkingLevel::Off),
            "low" | "minimal" => Some(ThinkingLevel::Low),
            "medium" => Some(ThinkingLevel::Medium),
            "high" => Some(ThinkingLevel::High),
            "xhigh" => Some(ThinkingLevel::XHigh),
            "max" => Some(ThinkingLevel::Max),
            _ => None,
        }
    }

    /// Returns all thinking levels for iteration (e.g., in picker).
    pub fn all() -> &'static [ThinkingLevel] {
        &[
            ThinkingLevel::Off,
            ThinkingLevel::Low,
            ThinkingLevel::Medium,
            ThinkingLevel::High,
            ThinkingLevel::XHigh,
            ThinkingLevel::Max,
        ]
    }

    /// Computes the reasoning budget in tokens based on effort percent and `max_tokens`.
    ///
    /// `max_tokens` is expected to already be clamped to the model output limit
    /// by the caller. Uses min 1024 tokens to ensure meaningful reasoning.
    /// Returns None if thinking is Off.
    pub fn compute_reasoning_budget(&self, max_tokens: u32) -> Option<u32> {
        const MIN_BUDGET: u32 = 1024;

        let percent = self.effort_percent()?;

        let raw_budget =
            u32::try_from(u64::from(max_tokens) * u64::from(percent) / 100).unwrap_or(u32::MAX);

        Some(raw_budget.max(MIN_BUDGET))
    }
}

/// Text verbosity for `OpenAI` Responses-compatible providers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum TextVerbosity {
    Low,
    #[default]
    Medium,
    High,
}

impl TextVerbosity {
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            TextVerbosity::Low => "low",
            TextVerbosity::Medium => "medium",
            TextVerbosity::High => "high",
        }
    }
}

/// A parsed model spec: `provider:model` plus an optional `@<thinking>` modifier.
///
/// The modifier is a trailing `@` segment naming a [`ThinkingLevel`]. The
/// canonical rendering is `base[@thinking]`, e.g. `openai:gpt-5.2@high`.
/// Only the last `@` segment is read, and only when it names a level, so a
/// provider account prefix (`claude-cli@work:sonnet-4`) is never consumed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelSpec<'a> {
    /// Model id without the modifier, including any `provider:` prefix.
    pub base: &'a str,
    /// Explicit thinking level from an `@<level>` suffix.
    pub thinking: Option<ThinkingLevel>,
}

impl<'a> ModelSpec<'a> {
    #[must_use]
    pub fn parse(spec: &'a str) -> Self {
        let trimmed = spec.trim();
        if let Some((head, suffix)) = trimmed.rsplit_once('@')
            && let Some(level) = ThinkingLevel::from_name(suffix)
        {
            return Self {
                base: head,
                thinking: Some(level),
            };
        }
        Self {
            base: trimmed,
            thinking: None,
        }
    }

    /// Renders the spec without the thinking modifier, for callers that carry
    /// the thinking level in a separate field.
    #[must_use]
    pub fn without_thinking(&self) -> String {
        self.base.to_string()
    }

    /// Returns the spec with an explicit thinking level.
    #[must_use]
    pub fn with_thinking(&self, thinking: ThinkingLevel) -> Self {
        Self {
            thinking: Some(thinking),
            ..*self
        }
    }
}

impl std::fmt::Display for ModelSpec<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.base)?;
        if let Some(level) = self.thinking {
            write!(f, "@{}", level.display_name())?;
        }
        Ok(())
    }
}

/// Fails for a spec that still carries `@fast`, a removed modifier that
/// requested the paid priority service tier. Without this check the
/// segment would reach the provider as part of the model id. The error
/// names the spec to use instead.
///
/// # Errors
/// Returns the message to show when a trailing `@` segment is `fast`.
pub fn reject_removed_fast_modifier(spec: &str) -> Result<(), String> {
    let mut rest = spec.trim();
    let mut thinking = None;
    let mut found = false;
    while let Some((head, suffix)) = rest.rsplit_once('@') {
        if suffix.eq_ignore_ascii_case("fast") {
            found = true;
        } else if let Some(level) = ThinkingLevel::from_name(suffix) {
            // The leftmost level is the one written with `@fast`; a level
            // after it was inherited when a surface canonicalized the spec.
            thinking = Some(level);
        } else {
            break;
        }
        rest = head;
    }
    if !found {
        return Ok(());
    }
    let replacement = ModelSpec {
        base: rest,
        thinking,
    };
    Err(format!(
        "model `{}` uses `@fast`, which ZDX no longer supports. Remove it from the model setting: use `{replacement}`.",
        spec.trim()
    ))
}

#[cfg(test)]
mod tests {
    use super::{ModelSpec, ThinkingLevel, reject_removed_fast_modifier};

    #[test]
    fn legacy_minimal_deserializes_as_low() {
        let level: ThinkingLevel = serde_json::from_str("\"minimal\"").unwrap();
        assert_eq!(level, ThinkingLevel::Low);
        assert_eq!(serde_json::to_string(&level).unwrap(), "\"low\"");
    }

    #[test]
    fn model_spec_parses_thinking_modifier() {
        let plain = ModelSpec::parse("gemini:x");
        assert_eq!(plain.base, "gemini:x");
        assert_eq!(plain.thinking, None);

        let thinking = ModelSpec::parse("gemini:x@high");
        assert_eq!(thinking.base, "gemini:x");
        assert_eq!(thinking.thinking, Some(ThinkingLevel::High));
        assert_eq!(thinking.to_string(), "gemini:x@high");
        assert_eq!(thinking.without_thinking(), "gemini:x");
    }

    #[test]
    fn model_spec_leaves_unknown_suffix_and_account_alone() {
        let unknown = ModelSpec::parse("gemini:x@bogus");
        assert_eq!(unknown.base, "gemini:x@bogus");
        assert_eq!(unknown.thinking, None);

        let account = ModelSpec::parse("claude-cli@work:sonnet-4@low");
        assert_eq!(account.base, "claude-cli@work:sonnet-4");
        assert_eq!(account.thinking, Some(ThinkingLevel::Low));
    }

    #[test]
    fn removed_fast_modifier_is_rejected_with_the_spec_to_use() {
        for (spec, replacement) in [
            ("openai:gpt-5@fast", "openai:gpt-5"),
            ("openai:gpt-5@high@fast", "openai:gpt-5@high"),
            (
                "openai-codex@work:gpt-5@FAST@max",
                "openai-codex@work:gpt-5@max",
            ),
            ("openai:gpt-5@high@fast@low", "openai:gpt-5@high"),
        ] {
            let err = reject_removed_fast_modifier(spec).unwrap_err();
            assert!(err.contains(&format!("use `{replacement}`")), "{err}");
        }
        for spec in [
            "openai:gpt-5@high",
            "fast@work:gpt-5",
            "lmstudio:qwen@q4_k_m",
            "mode:fast",
        ] {
            assert_eq!(reject_removed_fast_modifier(spec), Ok(()), "{spec}");
        }
    }
}
