//! Read thread tool.
//!
//! Answers a goal based on a saved thread transcript.

use serde::Deserialize;
use serde_json::{Value, json};
use zdx_types::{HelperPart, PromptBytes, fill_helper_template};

use super::{ToolContext, ToolDefinition};
use crate::core::events::ToolOutput;
use crate::core::subagent::{ExecSubagentOptions, run_exec_subagent_with_cancel};
use crate::core::thread_persistence as tp;

/// Returns the tool definition for the read thread tool.
pub fn definition() -> ToolDefinition {
    ToolDefinition {
        name: "Read_Thread".to_string(),
        description: "Answer a goal using a saved thread transcript. If the caller already provides a thread_id (for example the user pasted one), use it directly — do not call Thread_Search first. Only fall back to Thread_Search when the thread_id is unknown; never guess or invent one. Provide a specific `goal` describing what to extract; vague goals return vague answers. Best for historical thread context, prior decisions, or past outputs rather than current filesystem state. Returns response text only."
            .to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "thread_id": {
                    "type": "string",
                    "description": "ID of the thread to query"
                },
                "goal": {
                    "type": "string",
                    "description": "A clear description of what information you need from the thread. Be specific about what to extract."
                }
            },
            "required": ["thread_id", "goal"],
            "additionalProperties": false
        }),
    }
}

#[derive(Debug, Deserialize)]
struct ReadThreadInput {
    thread_id: String,
    goal: String,
}

/// Executes the read thread tool and returns a structured envelope.
pub async fn execute(input: &Value, ctx: &ToolContext) -> ToolOutput {
    let input: ReadThreadInput = match serde_json::from_value(input.clone()) {
        Ok(i) => i,
        Err(e) => {
            return ToolOutput::failure(
                "invalid_input",
                "Invalid input for read_thread tool",
                Some(format!("Parse error: {e}")),
            );
        }
    };

    let thread_id = input.thread_id.trim().to_string();
    if thread_id.is_empty() {
        return ToolOutput::failure("invalid_input", "thread_id cannot be empty", None);
    }

    let goal = input.goal.trim().to_string();
    if goal.is_empty() {
        return ToolOutput::failure("invalid_input", "goal cannot be empty", None);
    }

    let events = match tp::load_thread_events(&thread_id) {
        Ok(events) => events,
        Err(e) => {
            return ToolOutput::failure(
                "thread_not_found",
                format!("Thread '{thread_id}' not found"),
                Some(format!("Load error: {e}")),
            );
        }
    };

    if events.is_empty() {
        return ToolOutput::failure(
            "thread_not_found",
            format!("Thread '{thread_id}' not found"),
            None,
        );
    }

    let thread_content = tp::format_transcript(&events);
    let (prompt, parts) = build_read_thread_prompt(&thread_content, &goal);
    let parent = tp::extract_handoff_from_from_events(&events);

    match run_subagent(prompt, parts, ctx).await {
        Ok(response) => {
            let output = match &parent {
                Some(parent_id) => format!("{response}\n\nParent handoff thread: {parent_id}"),
                None => response,
            };
            ToolOutput::success(Value::String(output))
        }
        Err(_)
            if ctx
                .cancel_token
                .as_ref()
                .is_some_and(tokio_util::sync::CancellationToken::is_cancelled) =>
        {
            ToolOutput::canceled("Interrupted by user")
        }
        Err(err) => ToolOutput::failure("execution_failed", "Read thread failed", Some(err)),
    }
}

/// The prompt, and the size of each part it was filled with.
fn build_read_thread_prompt(thread_content: &str, goal: &str) -> (String, PromptBytes) {
    fill_read_thread_prompt(
        crate::assets::bundled().read_thread_prompt_template,
        thread_content,
        goal,
    )
}

/// The `Read_Thread` helper input from `template`. Production passes the
/// bundled template; Eval passes the same or an edited copy.
#[must_use]
pub fn render_read_thread_prompt(template: &str, thread_content: &str, goal: &str) -> String {
    fill_read_thread_prompt(template, thread_content, goal).0
}

fn fill_read_thread_prompt(
    template: &str,
    thread_content: &str,
    goal: &str,
) -> (String, PromptBytes) {
    fill_helper_template(
        template,
        &[
            ("{{THREAD_CONTENT}}", HelperPart::Transcript, thread_content),
            ("{{GOAL}}", HelperPart::Goal, goal),
        ],
    )
}

async fn run_subagent(
    prompt: String,
    parts: PromptBytes,
    ctx: &ToolContext,
) -> Result<String, String> {
    let model_spec = ctx
        .read_thread_model
        .clone()
        .unwrap_or_else(|| "gemini:gemini-3.5-flash-lite".to_string());
    let spec = crate::models::ModelSpec::parse(&model_spec);
    let options = ExecSubagentOptions {
        model: Some(spec.without_thinking()),
        system_prompt: None,
        // An explicit `@thinking` suffix wins; otherwise inherit the caller's level.
        thinking_level: spec.thinking.or(ctx.thinking_level),
        no_tools: true,
        no_system_prompt: true,
        tools_override: None,
        event_filter: Some(vec!["turn_finished".to_string()]),
        timeout: ctx.timeout,
        activity_kind: Some("helper:read_thread".to_string()),
        activity_parent_thread_id: ctx.current_thread_id.clone(),
        thread_origin_kind: Some("helper:read_thread".to_string()),
        thread_parent_id: ctx.current_thread_id.clone(),
        env: ctx.env.clone(),
        helper_prompt_parts: Some(parts),
        ..Default::default()
    };

    run_exec_subagent_with_cancel(&ctx.root, &prompt, &options, ctx.cancel_token.clone(), None)
        .await
        .map_err(|err| format!("Read thread failed: {err}"))
}
