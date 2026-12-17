//! Worker-thread types shared with the Go coordinator, which manages the
//! orchestrator profile's workers, and the persisted worker-thread helpers
//! it calls through `zdx engine thread-op`.
//!
//! Workers are ordinary visible ZDX threads bound to one project root. The
//! coordinator owns their queues and runs each prompt through
//! `zdx --thread <id> exec`. Its worker state is process-lifetime only: the
//! thread transcripts survive a restart, and a worker is re-attached with its
//! persisted root and model override ([`persisted_root`],
//! [`resolve_persisted_model`]).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::ThinkingLevel;
use crate::core::thread_persistence;

/// Lifecycle status of a managed worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerStatus {
    /// Prompts are queued but none has started yet.
    Queued,
    /// A prompt is currently executing.
    Running,
    /// The last prompt finished successfully.
    Completed,
    /// The last prompt failed.
    Failed,
    /// The worker was cancelled (queue cleared, current turn stopped).
    Cancelled,
}

impl WorkerStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Emitted after every finished worker prompt (one event per worker turn).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletionEvent {
    /// Orchestrator that queued this turn; may differ from the current owner.
    pub owner_thread_id: String,
    pub worker_thread_id: String,
    pub status: WorkerStatus,
    pub final_text: Option<String>,
    pub error: Option<String>,
    /// Link to the worker's surface mirror (Telegram topic), when registered.
    pub mirror_url: Option<String>,
    /// What happened to the steers this turn accepted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steers: Vec<SteerReceipt>,
}

/// What finally happened to a steer sent to a worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SteerState {
    /// Accepted for the running turn; not read yet.
    Pending,
    /// The worker's turn read it.
    Injected,
    /// It runs as a normal queued prompt (`prompt_id`).
    Queued,
    /// An explicit cancel dropped it.
    Discarded,
    /// The worker's report stream ended early (crash, kill, output failure),
    /// so whether it was read is unknown. It is not re-sent.
    Uncertain,
}

/// Why a steer was queued instead of joining the running turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SteerQueueReason {
    /// No turn was running.
    NotRunning,
    /// The running turn was being cancelled.
    Cancelling,
    /// Steering is closed for this turn (a steer write failed earlier).
    SteerClosed,
    /// The thread was not managed; it was re-attached and the message queued.
    NotManaged,
    /// The turn ended before reading it.
    TurnEnded,
}

/// One steer's outcome, reported in status and in the turn's completion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SteerReceipt {
    pub steer_id: u64,
    pub state: SteerState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<SteerQueueReason>,
}

/// Result of a steer sent to a worker.
#[derive(Debug, Clone)]
pub enum SteerOutcome {
    /// The message waits in the running turn; the worker reads it after its
    /// current tool calls finish. Not a promise of injection: if the turn
    /// ends first it is queued, and a cancel drops it (see the receipt).
    InTurn { steer_id: u64 },
    /// The message is a normal queued prompt.
    Queued {
        steer_id: u64,
        prompt_id: u64,
        reason: SteerQueueReason,
    },
}

/// Receipts kept per worker for status (the newest last).
pub const MAX_STEER_RECEIPTS: usize = 20;

pub fn not_managed_receipt(steer_id: u64, prompt_id: u64) -> SteerReceipt {
    SteerReceipt {
        steer_id,
        state: SteerState::Queued,
        prompt_id: Some(prompt_id),
        reason: Some(SteerQueueReason::NotManaged),
    }
}

/// One live tool-activity update from a running worker turn, decoded from the
/// child runner's stream chunks (`{"t":"start"|"input"|"done"|"error", ...}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkerActivity {
    ToolStarted { id: String, name: String },
    ToolInput { id: String, arg: String },
    ToolFinished { id: String, ok: bool },
}

impl WorkerActivity {
    pub fn from_chunk_value(value: &Value) -> Option<Self> {
        let id = value.get("id")?.as_str()?.to_string();
        match value.get("t")?.as_str()? {
            "start" => Some(Self::ToolStarted {
                id,
                name: value.get("name")?.as_str()?.to_string(),
            }),
            "input" => Some(Self::ToolInput {
                id,
                arg: value.get("arg")?.as_str()?.to_string(),
            }),
            "done" => Some(Self::ToolFinished { id, ok: true }),
            "error" => Some(Self::ToolFinished { id, ok: false }),
            _ => None,
        }
    }
}

/// Manager lifecycle events consumed by the surface bridge (Telegram bot).
///
/// Per worker the channel order is `Created` → (`Prompted` | `Activity`)* →
/// `Completed` for every turn: `Created` is sent before the FIFO task exists,
/// and the runner drains all `Activity` for a turn before that turn's
/// `Completed` is emitted.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkerEvent {
    /// A brand-new worker thread was created via `create_worker` (re-attached
    /// workers do not re-emit this).
    Created {
        owner_thread_id: String,
        worker_thread_id: String,
    },
    /// The orchestrator queued a follow-up prompt via `send_message`.
    /// Prompts typed in a legacy mirror topic do not emit this (the user's
    /// own message is already visible there).
    Prompted {
        worker_thread_id: String,
        prompt: String,
    },
    /// Live tool activity from the worker's running turn.
    Activity {
        worker_thread_id: String,
        activity: WorkerActivity,
    },
    /// A worker prompt finished (any terminal status).
    Completed(CompletionEvent),
    /// Waiting prompts were removed without running (cancel, remove), so an
    /// orchestrator may now be owed nothing more. No turn follows.
    QueueChanged { worker_thread_id: String },
}

/// A prompt waiting in a worker's FIFO. Ids are unique per manager process
/// and are how the orchestrator names one queued prompt to remove it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedPrompt {
    pub id: u64,
    pub text: String,
    /// Orchestrator that queued the prompt; its completion is routed there.
    pub requester_thread_id: String,
    /// Set when this prompt is a steer that could not join a running turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steer_id: Option<u64>,
}

/// Point-in-time view of a managed worker.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerSnapshot {
    pub thread_id: String,
    pub owner_thread_id: String,
    pub root: PathBuf,
    pub status: WorkerStatus,
    pub queue_depth: usize,
    /// Prompts still waiting, in run order (the running prompt is not here).
    pub queue: Vec<QueuedPrompt>,
    pub latest_final_text: Option<String>,
    pub last_error: Option<String>,
    /// Link to the worker's surface mirror (Telegram topic), when registered.
    pub mirror_url: Option<String>,
    /// The worker's legacy mirror topic, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror: Option<WorkerMirror>,
    /// Tool the current turn is running right now, when one is in flight.
    /// `None` between tools or when no turn is running.
    pub current_tool: Option<String>,
    /// One-line primary input for `current_tool`, capped at 200 characters.
    pub current_tool_input: Option<String>,
    /// Seconds since the last tool activity on the current turn. `None` when
    /// no turn is running or no activity has arrived yet.
    pub seconds_since_last_activity: Option<u64>,
    /// Seconds the current turn has been running. `None` when idle.
    pub turn_elapsed_seconds: Option<u64>,
    /// Recent steers and what happened to each (newest last).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steers: Vec<SteerReceipt>,
}

impl WorkerSnapshot {
    /// Idle means no prompt is running and nothing is queued.
    #[must_use]
    pub fn is_idle(&self) -> bool {
        self.status != WorkerStatus::Running && self.queue_depth == 0
    }
}

/// A worker's legacy mirror topic in Telegram: messages there go to the
/// worker, and its activity is posted there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerMirror {
    pub chat: i64,
    pub topic: i64,
    /// The topic's conversation thread id (`telegram-<chat>-topic-<topic>`).
    pub thread_id: String,
}

impl WorkerMirror {
    /// The mirror for a topic conversation id, when it is one.
    #[must_use]
    pub fn from_topic_thread(thread_id: &str) -> Option<Self> {
        let (chat, topic) = crate::telegram::parse_topic_conversation_id(thread_id)?;
        Some(Self {
            chat,
            topic,
            thread_id: thread_id.to_string(),
        })
    }

    /// The topic's `t.me/c` link (supergroups only).
    #[must_use]
    pub fn url(&self) -> Option<String> {
        crate::telegram::topic_link(self.chat, self.topic)
    }
}

/// Writes a new worker thread's meta line (so it exists on disk, visible in
/// listings and re-attachable after a restart, before its first turn runs)
/// and returns its id: rooted at `root` (a checked worker root), with its
/// orchestrator as parent, its title, the model it runs with, and the
/// subagent profile it runs as (`subagent`, checked by the caller; every
/// worker run of the thread reads it).
///
/// # Errors
/// When the thread cannot be written.
pub fn write_worker_thread(
    owner_thread_id: &str,
    root: &Path,
    title: Option<&str>,
    model: Option<&str>,
    thinking_level: Option<ThinkingLevel>,
    subagent: Option<&str>,
) -> Result<String> {
    let mut thread = thread_persistence::Thread::new_with_root(root)
        .context("Failed to create worker thread")?;
    thread.set_worker_subagent(subagent.map(str::to_string));
    // The owning orchestrator is the worker's parent (lineage only: no
    // `origin_kind`, so the worker stays a visible top-level thread).
    // Persisted so surfaces can link back to the orchestrator after a
    // restart, when the manager no longer knows the owner.
    thread.set_origin(None, Some(owner_thread_id.to_string()), None);
    thread
        .set_root_path(root)
        .context("Failed to persist worker thread root")?;
    if let Some(title) = title.map(str::trim).filter(|t| !t.is_empty()) {
        thread
            .set_title(Some(title.to_string()))
            .context("Failed to set worker thread title")?;
    }
    // Record the overrides on the thread too, so surfaces that describe the
    // worker (status cards, `zdx threads`) report what it really runs with;
    // the runner still passes them explicitly to the child.
    if let Some(model_spec) = model {
        let persisted = thinking_level.map_or_else(
            || model_spec.to_string(),
            |level| crate::models::format_model_thinking(model_spec, level),
        );
        thread
            .set_model_override(Some(persisted))
            .context("Failed to set worker model override")?;
    }
    Ok(thread.id.clone())
}

/// An existing thread's persisted project root, for re-attachment.
///
/// # Errors
/// When the thread does not exist or records no root.
pub fn persisted_root(worker_thread_id: &str) -> Result<PathBuf> {
    ensure!(
        thread_persistence::thread_exists(worker_thread_id),
        "Thread '{worker_thread_id}' not found"
    );
    thread_persistence::read_thread_root_path(worker_thread_id)?
        .map(PathBuf::from)
        .ok_or_else(|| anyhow::anyhow!("Thread '{worker_thread_id}' has no recorded project root"))
}

/// Resolves an existing thread's persisted model override (`provider:model@thinking`)
/// for re-attachment, so a resumed worker keeps running the model its status
/// cards report instead of falling back to whatever the project root's config
/// layers resolve to now. `None` means the worker was never pinned to a model
/// and follows those layers by design.
pub fn resolve_persisted_model(worker_thread_id: &str) -> Option<String> {
    match thread_persistence::read_thread_model_override(worker_thread_id) {
        Ok(model) => model,
        Err(err) => {
            tracing::debug!(
                worker = %worker_thread_id,
                err = %format!("{err:#}"),
                "Failed to read worker model override"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(raw: &str) -> Option<WorkerActivity> {
        WorkerActivity::from_chunk_value(&serde_json::from_str(raw).ok()?)
    }

    #[test]
    fn activity_decodes_stream_chunks() {
        assert_eq!(
            chunk(r#"{"t":"start","id":"a","name":"edit"}"#),
            Some(WorkerActivity::ToolStarted {
                id: "a".to_string(),
                name: "edit".to_string()
            })
        );
        assert_eq!(
            chunk(r#"{"t":"input","id":"a","arg":"src/x.rs"}"#),
            Some(WorkerActivity::ToolInput {
                id: "a".to_string(),
                arg: "src/x.rs".to_string()
            })
        );
        assert_eq!(
            chunk(r#"{"t":"error","id":"a"}"#),
            Some(WorkerActivity::ToolFinished {
                id: "a".to_string(),
                ok: false
            })
        );
        assert_eq!(chunk("not json"), None);
        assert_eq!(chunk(r#"{"t":"other","id":"a"}"#), None);
    }
}
