//! TLDR/recap generation for an existing thread using an LLM subagent.
//!
//! Loads the thread's persisted events, formats them as a transcript, and
//! asks a cheap subagent (configured via `Config::tldr_model`) to summarize
//! the user's most recent activity.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, ensure};

use crate::config::ThinkingLevel;
use crate::core::subagent::{ExecSubagentOptions, run_exec_subagent};
use crate::core::thread_persistence as tp;

/// Builds the TLDR prompt: the rules and the transcript, nothing else. Also
/// returns the size of each part.
fn build_tldr_prompt(transcript: &str) -> (String, zdx_types::PromptBytes) {
    fill_tldr_prompt(
        crate::assets::bundled().thread_tldr_prompt_template,
        transcript,
    )
}

/// The TLDR helper input from `template` and the trimmed transcript.
/// Production passes the bundled template; Eval passes the same or an edited
/// copy.
#[must_use]
pub fn render_tldr_prompt(template: &str, transcript: &str) -> String {
    fill_tldr_prompt(template, transcript).0
}

fn fill_tldr_prompt(template: &str, transcript: &str) -> (String, zdx_types::PromptBytes) {
    zdx_types::fill_helper_template(
        template,
        &[(
            "{{TRANSCRIPT}}",
            zdx_types::HelperPart::Transcript,
            transcript,
        )],
    )
}

/// Generate a TLDR/recap of the given thread using the configured TLDR model.
///
/// Returns the model's plain markdown summary on success.
///
/// # Errors
/// Returns an error when the thread cannot be loaded, has no events, or the
/// subagent fails / times out / returns an empty response.
pub async fn generate_tldr(thread_id: &str, tldr_model: &str, root: &Path) -> Result<String> {
    let events = tp::load_thread_events(thread_id)
        .with_context(|| format!("load thread '{thread_id}' for TLDR"))?;
    ensure!(!events.is_empty(), "Thread has no events to summarize");

    let transcript = tp::format_transcript(&events);
    let trimmed = transcript.trim();
    ensure!(!trimmed.is_empty(), "Thread transcript is empty");

    let (prompt, parts) = build_tldr_prompt(trimmed);

    let spec = crate::models::ModelSpec::parse(tldr_model);
    let options = ExecSubagentOptions {
        model: Some(spec.without_thinking()),
        system_prompt: None,
        thinking_level: Some(spec.thinking.unwrap_or(ThinkingLevel::Low)),
        no_tools: true,
        no_system_prompt: true,
        tools_override: None,
        event_filter: Some(vec!["turn_finished".to_string()]),
        timeout: Some(Duration::from_mins(1)),
        activity_kind: Some("helper:tldr".to_string()),
        activity_parent_thread_id: Some(thread_id.to_string()),
        thread_origin_kind: Some("helper:tldr".to_string()),
        helper_prompt_parts: Some(parts),
        ..Default::default()
    };

    let raw = run_exec_subagent(root, &prompt, &options).await?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("Empty TLDR generated"));
    }
    Ok(trimmed.to_string())
}
