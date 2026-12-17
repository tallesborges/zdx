//! Structured streaming rendering and exec wrapper.
//!
//! This module provides:
//! - `ExecRenderer` + `spawn_exec_renderer_task` for JSONL agent events
//! - `run_exec` for single-shot exec mode

use std::io::{Stdout, Write, stdout};
use std::path::PathBuf;

use anyhow::Result;
use tokio::task::JoinHandle;
use tracing::{info, warn};
use zdx_engine::config::Config;
use zdx_engine::core::agent::{AgentOptions, ToolConfig};
use zdx_engine::core::events::{AgentEvent, TurnStatus};
use zdx_engine::core::thread_persistence::{self, Thread, ThreadEvent};
use zdx_engine::orchestration::updates::InputImage;
use zdx_engine::providers::{ChatContentBlock, ChatMessage, MessageContent};

/// The exec layer, plus the worker layer on an orchestrator worker's run.
pub(crate) fn exec_instruction_layers(worker: bool) -> Vec<&'static str> {
    let assets = zdx_engine::assets::bundled();
    let worker_layer = worker.then_some(assets.worker_instruction_layer);
    std::iter::once(assets.exec_instruction_layer)
        .chain(worker_layer)
        .map(str::trim)
        .filter(|layer| !layer.is_empty())
        .collect()
}

/// Options for exec execution.
#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools)]
pub struct ExecOptions {
    /// Root directory for file operations.
    pub root: PathBuf,
    /// Tool configuration.
    pub tool_config: ToolConfig,
    /// Optional event type filters to emit.
    pub event_filter: Vec<String>,
    /// Emit incremental `assistant_delta` events instead of only the completed text.
    pub stream: bool,
    /// Optional prebuilt prompt (system prompt plus runtime-context snapshot)
    /// used instead of composing the default exec prompt.
    pub effective_prompt: Option<zdx_engine::core::context::EffectivePrompt>,
    /// Disable all system prompt/context composition.
    pub no_system_prompt: bool,
    /// Logical role for this run in the active-agents registry.
    pub activity_kind: Option<String>,
    /// Parent thread id when this run was spawned by another agent.
    pub activity_parent_thread_id: Option<String>,
    /// Named subagent invoked when this is a `invoke_subagent` child.
    pub activity_subagent_name: Option<String>,
    /// Per-run cap on a single tool call, from a job's `timeout_secs`.
    pub tool_timeout: Option<std::time::Duration>,
    /// Worker steer file (`--steer-file`), read at safe points.
    pub steer_file: Option<PathBuf>,
    /// An orchestrator worker's run (`--worker-exec`): adds the worker
    /// instruction layer, and writes `{"type":"worker_activity","activity":…}`
    /// lines: each tool call's start, key argument, and end, as the engine
    /// service's worker manager reads them from a worker's stream
    /// (`core::subagent::tool_chunks`).
    pub worker: bool,
    /// Parts of the prompt when a helper assembled it (`--helper-prompt-parts`).
    pub helper_prompt_parts: Option<zdx_engine::core::usage_request::PromptBytes>,
    /// End at the first response that asks for tools without running them
    /// (`--stop-at-tool-calls`, Eval decision runs).
    pub stop_at_tool_calls: bool,
    /// Eval's check of the first request (`--eval-resolve`/`--eval-expect`).
    pub eval_input: Option<zdx_engine::core::agent::EvalInputCheck>,
}

impl From<&ExecOptions> for AgentOptions {
    fn from(opts: &ExecOptions) -> Self {
        AgentOptions {
            conversation_id: None,
            root: opts.root.clone(),
            tool_config: opts.tool_config.clone(),
            surface: Some("exec".to_string()),
            text_verbosity: None,
            activity_kind: opts.activity_kind.clone(),
            activity_parent_thread_id: opts.activity_parent_thread_id.clone(),
            activity_subagent_name: opts.activity_subagent_name.clone(),
            tool_timeout: opts.tool_timeout,
            steer: opts
                .steer_file
                .clone()
                .map(|path| std::sync::Arc::new(zdx_engine::core::steer::SteerFile::new(path))),
            run_lease: None,
            helper_prompt_parts: opts.helper_prompt_parts.map(Box::new),
            stop_at_tool_calls: opts.stop_at_tool_calls,
            eval_input: opts.eval_input.clone(),
        }
    }
}

/// Sends a prompt to the LLM and streams JSONL events to stdout.
///
/// If a thread is provided, logs the user prompt and final assistant response,
/// plus `tool_use` and `tool_result` events for full history.
/// Implements tool loop - if the model requests tools, executes them and continues.
/// Returns the complete response text.
///
/// Logs effective context info (project context files, skills) at startup.
fn log_effective_context(effective: &zdx_engine::core::context::EffectivePrompt) {
    if !effective.loaded_agents_paths.is_empty() {
        let paths_str: Vec<String> = effective
            .loaded_agents_paths
            .iter()
            .map(|p| p.display().to_string())
            .collect();
        info!(paths = %paths_str.join(", "), "exec inlined project context files");
    }
    if !effective.scoped_context_paths.is_empty() {
        let paths_str: Vec<String> = effective
            .scoped_context_paths
            .iter()
            .map(|p| p.display().to_string())
            .collect();
        info!(paths = %paths_str.join(", "), "exec scoped project context files");
    }
    if !effective.loaded_skills.is_empty() {
        let names: Vec<String> = effective
            .loaded_skills
            .iter()
            .map(|skill| skill.name.clone())
            .collect();
        info!(skills = %names.join(", "), "exec loaded skills");
    }
}

/// This is a backward-compatible wrapper that uses the agent internally.
///
/// `images` go inline with the prompt to this turn only; the thread records
/// the text, as a chat turn does.
pub async fn run_exec(
    prompt: &str,
    images: &[InputImage],
    config: &Config,
    mut thread: Option<Thread>,
    options: &ExecOptions,
) -> Result<String> {
    // Dropped on every return, after the renderer has written every event.
    let mut steer_closed = SteerClosedMarker {
        enabled: options.steer_file.is_some(),
        reports_complete: true,
    };
    let thread_id_ref = thread.as_ref().map(|t| t.id.as_str());
    // Held from before the user message is recorded until the turn is
    // persisted: no other run may write this thread meanwhile.
    let run_lease = thread_id_ref
        .map(zdx_engine::core::thread_lease::ThreadRunLease::try_acquire)
        .transpose()?
        .map(std::sync::Arc::new);

    // The run's ZDX_* values reach its tools through their context; the
    // process environment is never changed (other threads may read it).
    let _ = zdx_engine::skills::ensure_bundled_skills_materialized();

    let effective = if options.no_system_prompt {
        None
    } else if let Some(prompt) = options.effective_prompt.as_ref() {
        Some(prompt.clone())
    } else {
        let instruction_layers = exec_instruction_layers(options.worker);
        Some(
            zdx_engine::core::context::build_effective_system_prompt_with_paths_and_instruction_layers(
                config,
                &options.root,
                &instruction_layers,
            )?,
        )
    };

    if let Some(effective) = &effective {
        for warning in &effective.warnings {
            warn!(message = %warning.message, "exec context warning");
        }
    }

    // Emit context info (project context files, skills)
    if let Some(effective) = &effective {
        log_effective_context(effective);
    }

    // Load thread history if continuing an existing thread
    let (mut messages, last_attached_key) = if let Some(ref existing_thread) = thread {
        let history = thread_persistence::load_thread_as_messages(&existing_thread.id)?;
        let last_key = thread_persistence::last_attached_context_key_from_messages(&history);
        (history, last_key)
    } else {
        (Vec::new(), None)
    };

    // Attach the advisory runtime-context snapshot to the new user message per
    // the approved initial-only rule (full snapshot on first attach; a
    // replacement block only when the change key moves), so it persists and
    // replays identically.
    let runtime_context = effective
        .as_ref()
        .and_then(|effective| effective.runtime_context.as_ref());
    let attach = zdx_engine::core::context::resolve_context_to_attach(
        runtime_context,
        last_attached_key.as_deref(),
    );
    let (block, key) = match attach {
        Some(attach) => (Some(attach.block), Some(attach.key)),
        None => (None, None),
    };
    messages.push(user_message(prompt, images).with_runtime_context(block.clone(), key.clone()));

    // Log user message to thread (ensures meta is written for new threads)
    if let Some(ref mut s) = thread {
        s.append(&ThreadEvent::user_message_with_context(prompt, block, key))?;
    }
    let mut agent_opts = AgentOptions::from(options);
    agent_opts.run_lease.clone_from(&run_lease);

    // Create channels for broadcast
    let (agent_tx, agent_rx) = zdx_engine::core::agent::create_event_channel();
    let (render_tx, render_rx) = zdx_engine::core::agent::create_event_channel();

    // Spawn renderer task
    let renderer_handle = spawn_exec_renderer_task_with_filter(
        render_rx,
        options.event_filter.clone(),
        options.stream,
        options.worker,
    );

    // Spawn persist task if thread exists
    let thread_id = thread.as_ref().map(|t| t.id.clone());
    let persist_handle = if let Some(thread_handle) = thread.clone() {
        let (persist_tx, persist_rx) = zdx_engine::core::agent::create_event_channel();
        let broadcaster =
            zdx_engine::core::agent::spawn_broadcaster(agent_rx, vec![render_tx, persist_tx]);
        let persist = thread_persistence::spawn_thread_persist_task(thread_handle, persist_rx);
        Some((broadcaster, persist))
    } else {
        // No thread - just broadcast to renderer
        let broadcaster = zdx_engine::core::agent::spawn_broadcaster(agent_rx, vec![render_tx]);
        Some((broadcaster, tokio::spawn(async {}))) // Dummy persist task
    };

    // Run the agent turn
    let result = zdx_engine::core::agent::run_turn(
        messages,
        config,
        &agent_opts,
        effective.as_ref().and_then(|e| e.prompt.as_deref()),
        thread_id.as_deref(),
        agent_tx,
    )
    .await;

    // Wait for all tasks to complete (even on error, to flush error events)
    let mut events_complete = true;
    if let Some((broadcaster, persist)) = persist_handle {
        events_complete &= broadcaster.await.is_ok();
        let _ = persist.await;
    }
    drop(run_lease);
    events_complete &= renderer_handle.await.unwrap_or(false);
    // A steer report that may not have reached stdout makes every unreported
    // steer uncertain, so no marker then.
    steer_closed.reports_complete = events_complete;

    // Propagate error after tasks complete
    let (final_text, _messages) = result?;

    emit_final_turn_finished(&final_text, &options.event_filter);

    Ok(final_text)
}

/// The run's user message: the prompt, then each image as an image block.
fn user_message(prompt: &str, images: &[InputImage]) -> ChatMessage {
    let mut message = ChatMessage::user(prompt);
    if !images.is_empty() {
        let mut blocks = Vec::with_capacity(1 + images.len());
        blocks.push(ChatContentBlock::text(prompt));
        blocks.extend(images.iter().map(|image| ChatContentBlock::Image {
            mime_type: image.mime_type.clone(),
            data: image.data.clone(),
        }));
        message.content = MessageContent::Blocks(blocks);
    }
    message
}

/// Writes the closing steer marker on drop, so a worker's manager knows the
/// run has written every steer report (`core::subagent::STEER_CLOSED_LINE`).
/// No marker when a report may be missing: the manager then reports unread
/// steers as uncertain instead of re-sending them.
struct SteerClosedMarker {
    enabled: bool,
    /// False once an event write failed or the renderer did not finish.
    reports_complete: bool,
}

impl Drop for SteerClosedMarker {
    fn drop(&mut self) {
        if self.enabled && self.reports_complete {
            let mut out = stdout();
            let _ = writeln!(out, "{}", zdx_engine::core::subagent::STEER_CLOSED_LINE);
            let _ = out.flush();
        }
    }
}

/// CLI renderer that writes agent events as compact JSONL to stdout.
pub struct ExecRenderer {
    stdout: Stdout,
    event_filter: Vec<String>,
    stream: bool,
    /// A line could not be written: the parent may have missed an event.
    write_failed: bool,
    /// Tool call ids whose start was written as worker activity; `None`
    /// writes no worker activity.
    activity: Option<std::collections::HashSet<String>>,
    /// An Eval child (`ZDX_EVAL_PROFILE`): provider error text is redacted
    /// and its raw details are dropped from stdout. With `--debug-trace`,
    /// the raw events go to `diagnostics.jsonl` in the trace folder.
    eval_private: Option<EvalPrivacy>,
}

/// Where an Eval child keeps raw provider errors: only in its private trace
/// folder, when request capture is on.
struct EvalPrivacy {
    diagnostics: Option<PathBuf>,
}

impl Default for ExecRenderer {
    fn default() -> Self {
        Self::new(Vec::new(), false, false)
    }
}

impl ExecRenderer {
    /// Creates a new CLI renderer.
    pub fn new(event_filter: Vec<String>, stream: bool, worker_activity: bool) -> Self {
        Self {
            stdout: stdout(),
            event_filter,
            stream,
            write_failed: false,
            activity: worker_activity.then(std::collections::HashSet::new),
            eval_private: std::env::var_os("ZDX_EVAL_PROFILE").map(|_| EvalPrivacy {
                diagnostics: std::env::var_os("ZDX_DEBUG_TRACE")
                    .map(PathBuf::from)
                    .filter(|dir| dir.is_absolute() && dir.is_dir())
                    .map(|dir| dir.join("diagnostics.jsonl")),
            }),
        }
    }

    /// Handles a single agent event by writing a compact JSON object per line.
    pub fn handle_event(&mut self, event: &AgentEvent) {
        self.write_activity(event);
        self.write_event(event);
    }

    /// The event's worker activity lines, before the event's own line.
    fn write_activity(&mut self, event: &AgentEvent) {
        let Some(seen) = self.activity.as_mut() else {
            return;
        };
        for chunk in zdx_engine::core::subagent::tool_chunks(event, seen) {
            let Some(activity) =
                zdx_engine::core::workers::WorkerActivity::from_chunk_value(&chunk)
            else {
                continue;
            };
            let line = serde_json::json!({"type": "worker_activity", "activity": activity});
            let written = writeln!(self.stdout, "{line}").and_then(|()| self.stdout.flush());
            self.write_failed |= written.is_err();
        }
    }

    fn write_event(&mut self, event: &AgentEvent) {
        // An Eval child reports a failed turn as an `error` event, so its
        // parent never needs the raw stderr text.
        let failed = match (&self.eval_private, event) {
            (
                Some(_),
                AgentEvent::TurnFinished {
                    status:
                        TurnStatus::Failed {
                            kind,
                            message,
                            details,
                        },
                    ..
                },
            ) => Some(AgentEvent::Error {
                kind: kind.clone(),
                message: message.clone(),
                details: details.clone(),
            }),
            _ => None,
        };
        let Some(mut event) = failed.or_else(|| sanitize_exec_event(event, self.stream)) else {
            return;
        };
        if let Some(privacy) = &self.eval_private {
            event = eval_private_event(event, privacy.diagnostics.as_deref());
        }

        if !self.event_filter.is_empty()
            && !self
                .event_filter
                .iter()
                .any(|wanted| wanted.eq_ignore_ascii_case(event_type_name(&event)))
        {
            return;
        }

        match serde_json::to_string(&event) {
            Ok(line) => {
                let written = writeln!(self.stdout, "{line}").and_then(|()| self.stdout.flush());
                self.write_failed |= written.is_err();
            }
            Err(_) => self.write_failed = true,
        }
    }

    pub fn finish() {}
}

/// Spawns a renderer task that consumes events from a channel.
///
/// The task owns the `ExecRenderer` and processes events until the channel closes.
/// Returns a `JoinHandle` that resolves when all events have been rendered,
/// with `false` when a line could not be written.
pub fn spawn_exec_renderer_task_with_filter(
    mut rx: zdx_engine::core::agent::AgentEventRx,
    event_filter: Vec<String>,
    stream: bool,
    worker_activity: bool,
) -> JoinHandle<bool> {
    tokio::spawn(async move {
        let mut renderer = ExecRenderer::new(event_filter, stream, worker_activity);

        while let Some(event) = rx.recv().await {
            renderer.handle_event(&event);
        }

        ExecRenderer::finish();
        !renderer.write_failed
    })
}

fn event_type_name(event: &AgentEvent) -> &'static str {
    match event {
        AgentEvent::TurnStarted => "turn_started",
        AgentEvent::ThinkingReplayCutoff => "thinking_replay_cutoff",
        AgentEvent::ReasoningCompleted { .. } => "reasoning_completed",
        AgentEvent::AssistantCompleted { .. } => "assistant_completed",
        AgentEvent::ToolRequested { .. } => "tool_requested",
        AgentEvent::ToolInputCompleted { .. } => "tool_input_completed",
        AgentEvent::ToolStarted { .. } => "tool_started",
        AgentEvent::ToolCompleted { .. } => "tool_completed",
        AgentEvent::Error { .. } => "error",
        AgentEvent::Notice { .. } => "notice",
        AgentEvent::ProviderRetry { .. } => "provider_retry",
        AgentEvent::UsageUpdate { .. } => "usage_update",
        AgentEvent::UserMessageInjected { .. } => "user_message_injected",
        // Only emitted under `--stream`; addressable via `--filter` so a
        // streaming caller can narrow to deltas plus the final text.
        AgentEvent::AssistantDelta { .. } => "assistant_delta",
        // These variants are filtered out earlier by `sanitize_exec_event`,
        // so they are not addressable via `--filter`. If the sanitization
        // policy changes, give them concrete names here.
        AgentEvent::ReasoningDelta { .. }
        | AgentEvent::ToolInputDelta { .. }
        | AgentEvent::ToolOutputDelta { .. }
        | AgentEvent::TurnCheckpoint { .. }
        | AgentEvent::TurnFinished { .. } => {
            unreachable!("dropped by sanitize_exec_event before filter check")
        }
    }
}

/// An Eval child's provider error, retry, or notice as written to stdout:
/// the message with credentials redacted, URLs cut to their host, and cut
/// short, without the raw `details` (which can hold a whole response body).
/// When request capture is on, the raw event is kept in the private trace
/// folder instead.
fn eval_private_event(event: AgentEvent, diagnostics: Option<&std::path::Path>) -> AgentEvent {
    let safe = |message: &str| {
        let mut text = thread_persistence::redact_secrets(&zdx_engine::eval_inputs::redact_urls(
            message.trim(),
        ));
        if let Some((cut, _)) = text
            .char_indices()
            .nth(thread_persistence::TURN_FAILED_MAX_CHARS)
        {
            text.truncate(cut);
            text.push('…');
        }
        text
    };
    let raw = matches!(
        event,
        AgentEvent::Error { .. } | AgentEvent::ProviderRetry { .. } | AgentEvent::Notice { .. }
    );
    if raw && let Some(path) = diagnostics {
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        if let (Ok(mut file), Ok(line)) = (options.open(path), serde_json::to_string(&event)) {
            let _ = writeln!(file, "{line}");
        }
    }
    match event {
        AgentEvent::Error { kind, message, .. } => AgentEvent::Error {
            kind,
            message: safe(&message),
            details: None,
        },
        AgentEvent::ProviderRetry {
            kind,
            message,
            attempt,
            max_retries,
            delay_ms,
            ..
        } => AgentEvent::ProviderRetry {
            kind,
            message: safe(&message),
            details: None,
            attempt,
            max_retries,
            delay_ms,
        },
        AgentEvent::Notice { kind, message, .. } => AgentEvent::Notice {
            kind,
            message: safe(&message),
            details: None,
        },
        other => other,
    }
}

fn sanitize_exec_event(event: &AgentEvent, stream: bool) -> Option<AgentEvent> {
    match event {
        AgentEvent::AssistantDelta { .. } => stream.then(|| event.clone()),
        AgentEvent::ReasoningDelta { .. }
        | AgentEvent::ToolOutputDelta { .. }
        | AgentEvent::ToolInputDelta { .. }
        | AgentEvent::TurnCheckpoint { .. }
        | AgentEvent::TurnFinished { .. } => None,
        AgentEvent::ReasoningCompleted { block } => {
            let sanitized = zdx_engine::providers::ReasoningBlock {
                text: block.text.clone(),
                replay: None,
            };
            if sanitized.text.is_some() {
                Some(AgentEvent::ReasoningCompleted { block: sanitized })
            } else {
                None
            }
        }
        _ => Some(event.clone()),
    }
}

fn emit_final_turn_finished(final_text: &str, event_filter: &[String]) {
    if !event_filter.is_empty()
        && !event_filter
            .iter()
            .any(|wanted| wanted.eq_ignore_ascii_case("turn_finished"))
    {
        return;
    }

    let event = AgentEvent::TurnFinished {
        status: TurnStatus::Completed,
        final_text: final_text.to_string(),
        messages: Vec::new(),
        prior_message_count: 0,
    };
    if let Ok(line) = serde_json::to_string(&event) {
        let mut out = stdout();
        let _ = writeln!(out, "{line}");
        let _ = out.flush();
    }
}

#[cfg(test)]
mod tests {
    use zdx_engine::core::events::AgentEvent;
    use zdx_engine::providers::{ReasoningBlock, ReplayToken};

    use super::sanitize_exec_event;

    /// A job's `timeout_secs` frontmatter is the only source of a
    /// tool-call deadline. It used to travel by mutating the global config
    /// field; it now rides on the run options, so it must survive the
    /// conversion.
    #[test]
    fn only_worker_runs_add_the_worker_layer() {
        let assets = zdx_engine::assets::bundled();
        let plain = super::exec_instruction_layers(false);
        let worker = super::exec_instruction_layers(true);
        assert_eq!(plain, [assets.exec_instruction_layer.trim()]);
        assert_eq!(
            worker,
            [
                assets.exec_instruction_layer.trim(),
                assets.worker_instruction_layer.trim()
            ]
        );
    }

    #[test]
    fn exec_options_carry_the_per_run_tool_timeout() {
        use zdx_engine::core::agent::AgentOptions;

        let opts = super::ExecOptions {
            root: std::path::PathBuf::from("."),
            tool_config: zdx_engine::core::agent::ToolConfig::default(),
            event_filter: Vec::new(),
            stream: false,
            effective_prompt: None,
            no_system_prompt: false,
            activity_kind: None,
            activity_parent_thread_id: None,
            activity_subagent_name: None,
            tool_timeout: Some(std::time::Duration::from_secs(45)),
            steer_file: None,
            worker: false,
            helper_prompt_parts: None,
            stop_at_tool_calls: false,
            eval_input: None,
        };

        assert_eq!(
            AgentOptions::from(&opts).tool_timeout,
            Some(std::time::Duration::from_secs(45))
        );
    }

    /// `zdx exec` is also how every `invoke_subagent` child and orchestrator
    /// worker runs, so it must enable the Bash auto-background handoff. It is
    /// safe there because the exec command drains adopted jobs before the
    /// process exits rather than dropping their leases.
    #[test]
    fn exec_surface_enables_background_handoff() {
        use zdx_engine::core::agent::AgentOptions;
        use zdx_engine::tools::surface_keeps_background_jobs;

        let opts = super::ExecOptions {
            root: std::path::PathBuf::from("."),
            tool_config: zdx_engine::core::agent::ToolConfig::default(),
            event_filter: Vec::new(),
            stream: false,
            effective_prompt: None,
            no_system_prompt: false,
            activity_kind: None,
            activity_parent_thread_id: None,
            activity_subagent_name: None,
            tool_timeout: None,
            steer_file: None,
            worker: false,
            helper_prompt_parts: None,
            stop_at_tool_calls: false,
            eval_input: None,
        };
        let agent_opts = AgentOptions::from(&opts);

        assert_eq!(agent_opts.surface.as_deref(), Some("exec"));
        assert!(surface_keeps_background_jobs(agent_opts.surface.as_deref()));
    }

    #[test]
    fn sanitize_exec_event_drops_empty_reasoning() {
        let event = AgentEvent::ReasoningCompleted {
            block: ReasoningBlock {
                text: None,
                replay: None,
            },
        };

        assert!(sanitize_exec_event(&event, false).is_none());
    }

    #[test]
    fn sanitize_exec_event_gates_assistant_delta_on_stream() {
        let event = AgentEvent::AssistantDelta {
            text: "chunk".to_string(),
        };

        assert!(sanitize_exec_event(&event, false).is_none());
        assert_eq!(sanitize_exec_event(&event, true), Some(event));
    }

    #[test]
    fn sanitize_exec_event_strips_reasoning_replay() {
        let event = AgentEvent::ReasoningCompleted {
            block: ReasoningBlock {
                text: Some("thinking".to_string()),
                replay: Some(ReplayToken::OpenAI {
                    id: "r1".to_string(),
                    encrypted_content: "secret".to_string(),
                    origin: String::new(),
                }),
            },
        };

        let sanitized = sanitize_exec_event(&event, false).expect("event should remain");
        match sanitized {
            AgentEvent::ReasoningCompleted { block } => {
                assert_eq!(block.text.as_deref(), Some("thinking"));
                assert!(block.replay.is_none());
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }
}
