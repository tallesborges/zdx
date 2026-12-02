//! `zdx engine chat-turn` and `zdx engine reconcile-turn`: the runner side
//! of a Go coordinator (`zdx-go coordinator`, SPEC §18 "Chat turn runner"
//! and "Go coordinator"). The coordinator keeps the queue, the thread's run
//! lease, subscriptions, steering, cancel, delivery holds, and the workers;
//! the runner runs one turn with [`run_ordinary`] or [`run_profile`], the
//! same functions the engine service runs in process, so the recorded user
//! message, the prompt, and the saved turn are the same.
//!
//! The boundary, per turn:
//! - **Lease.** The coordinator's locked lease file is the runner's
//!   descriptor 3 ([`ThreadRunLease::adopt_inherited`]): one open file, so
//!   the lock is held while either side has it open. The runner closes it
//!   once the turn is saved, before it waits for background commands.
//! - **Input.** A file (`0600`) with the message text and images, or the
//!   rerun flag ([`ChildInput`]).
//! - **Steers.** The coordinator writes steers to the turn's steer file,
//!   which the runner reads at safe points and reports in
//!   `user_message_injected`.
//! - **Events.** One JSON line per agent event on stdout, then
//!   [`ChildLine::Persisted`] once the turn is on disk.
//! - **Cancel.** `SIGINT` ends the turn as interrupted and saves it.
//! - **Thread controls.** A persistent-profile turn's worker tools run in
//!   the coordinator: the runner writes [`ChildLine::ToolCall`], and the
//!   coordinator answers on stdin ([`ToolReply`]).
//! - **Compatibility.** The coordinator passes `--protocol`
//!   [`CHILD_PROTOCOL`]; stdin is one channel for the whole turn. The runner
//!   reads its input, then answers [`ChildLine::Hello`] with the same
//!   number, or [`ChildLine::Refused`], and runs nothing until the
//!   coordinator writes [`GO_LINE`] on its stdin. A persistent-profile turn
//!   also names the worker exec contract the coordinator runs its workers
//!   with; another one is refused before anything runs.
//! - **Coordinator gone.** Before the turn is saved, the end of stdin means
//!   the coordinator is gone, and the runner stops without saving. After
//!   [`STDIN_HELD_LINE`], the end of stdin also stops a runner that waits
//!   for background commands after the turn is saved.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use super::protocol::Route;
use super::turns::{OrdinaryClient, OrdinaryTurn, ProfileTurn, run_ordinary, run_profile};
use super::updates::InputImage;
use crate::core::agent::{AgentEventTx, create_event_channel};
use crate::core::events::{AgentEvent, ToolOutput};
use crate::core::steer::SteerFile;
use crate::core::thread_lease::ThreadRunLease;
use crate::core::thread_persistence::ThreadEvent;
use crate::core::workers::WorkerSnapshot;
use crate::tools::orchestrator::{OrchestratorTool, RemoteThreadControls};

/// The coordinator/runner protocol this build speaks. Bump it with any
/// change to the input file, to the meaning or order of the lines, or to
/// what the coordinator writes on the runner's stdin: a coordinator and a
/// runner with different numbers never run a turn together. 1: the check (text, chat,
/// editor, Telegram, image, and rerun turns). 2: persistent-profile turns
/// with thread controls over stdin. [`STDIN_HELD_LINE`] needs no bump: a
/// child that does not know it skips it and behaves as without it.
pub const CHILD_PROTOCOL: u32 = 2;

/// The line the coordinator writes on the runner's stdin to start the turn.
pub const GO_LINE: &[u8] = b"\"go\"\n";

/// A line the coordinator writes after [`GO_LINE`]: it keeps the runner's
/// stdin open until the runner exits, so the end of stdin, even after the
/// turn is saved, means the coordinator is gone. The runner then stops:
/// moved commands stop with it, `background: true` ones keep running.
pub const STDIN_HELD_LINE: &str = "\"stdin_held\"";

/// One line of a child turn's stdout.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChildLine {
    /// The child read its input and can run it with this protocol; it
    /// waits for [`GO_LINE`].
    Hello { protocol: u32 },
    /// The child will not run the turn, and ran nothing.
    Refused { reason: String },
    /// An agent event of the turn, in order. `TurnFinished` comes last, and
    /// only once the turn is on disk.
    Event(Box<AgentEvent>),
    /// The turn is on disk and every event and steer report was written.
    Persisted,
    /// A thread-control tool call of a persistent-profile turn, for the
    /// coordinator to run; answered by a [`ToolReply`] with the same `id`.
    ToolCall {
        id: u64,
        tool: String,
        input: serde_json::Value,
    },
}

/// The coordinator's answer to a [`ChildLine::ToolCall`], one line on the
/// child's stdin.
#[derive(Debug, Serialize, Deserialize)]
pub struct ToolReply {
    pub id: u64,
    pub output: ToolOutput,
}

/// What a runner reads from its input file. `config_root` is the
/// coordinator's value as is, so config layers resolve the same; `client`
/// picks the instruction layer and the surface, as in the engine service; so
/// does `route`, which only a Telegram turn of the bot has. A rerun has no
/// text or images. `profile` marks a persistent-profile turn, with the
/// thread's workers as the coordinator held them when the turn started. A
/// field this build does not know refuses the turn: it could change what
/// the turn means.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ChildInput {
    text: String,
    route: Option<Route>,
    images: Vec<InputImage>,
    rerun: bool,
    config_root: PathBuf,
    client: OrdinaryClient,
    profile: Option<Vec<WorkerSnapshot>>,
    /// The thread controls a profile turn may offer its model (a Go
    /// coordinator serves only some); absent: every one of the profile's.
    #[serde(default)]
    thread_controls: Option<Vec<String>>,
    /// A profile turn: the worker exec contract the coordinator runs its
    /// workers with (`coordinator_ops::WORKER_EXEC`). Another number, or
    /// none, refuses the turn before anything runs, as a build from before
    /// the field does (an unknown field).
    #[serde(default)]
    worker_exec: Option<u32>,
}

fn thread_file(thread_id: &str) -> PathBuf {
    crate::core::thread_persistence::Thread::with_id(thread_id.to_string())
        .map(|thread| thread.path().clone())
        .unwrap_or_default()
}

/// `zdx engine chat-turn`: what the coordinator handed it.
pub struct ChildTurnArgs {
    pub thread_id: String,
    pub input: PathBuf,
    pub steer_file: PathBuf,
    pub run_lease_fd: i32,
    /// The protocol the coordinator speaks.
    pub protocol: u32,
}

/// The child side: runs the chat turn with the inherited lease and writes
/// its events as [`ChildLine`]s to stdout. `SIGINT` interrupts the turn.
/// Returns once the turn is saved and the lease is closed; the caller then
/// waits for background commands.
///
/// # Errors
/// When the lease, the input, or stdout cannot be used. A failed turn is a
/// `TurnFinished` event, not an error.
#[cfg(unix)]
pub async fn serve_child_turn(args: ChildTurnArgs) -> Result<()> {
    let lease = Arc::new(ThreadRunLease::adopt_inherited(
        &args.thread_id,
        args.run_lease_fd,
    )?);
    let bytes =
        std::fs::read(&args.input).with_context(|| format!("read {}", args.input.display()));
    let input = match bytes.and_then(|bytes| check_input(args.protocol, &bytes)) {
        Ok(input) => input,
        Err(err) => {
            write_line(&ChildLine::Refused {
                reason: format!("{err:#}"),
            })?;
            return Ok(());
        }
    };
    write_line(&ChildLine::Hello {
        protocol: CHILD_PROTOCOL,
    })?;
    if !wait_for_go().await {
        return Ok(());
    }
    // A profile turn's thread-control reader watches stdin itself.
    if input.profile.is_none() {
        std::thread::spawn(|| {
            use std::io::BufRead as _;
            for line in std::io::stdin().lock().lines() {
                let Ok(line) = line else { break };
                note_stdin_line(&line);
            }
            coordinator_gone();
        });
    }

    let cancel = CancellationToken::new();
    let on_interrupt = cancel.clone();
    let interrupt = tokio::spawn(async move {
        crate::core::interrupt::wait_for_interrupt().await;
        on_interrupt.cancel();
    });
    let (events, mut rx) = create_event_channel();
    // `TurnFinished` is held back until the turn is on disk, so the coordinator
    // can take a received one as the saved outcome.
    let printer = tokio::spawn(async move {
        let mut ok = true;
        let mut finished = None;
        while let Some(event) = rx.recv().await {
            let Some(line) = child_line(&event) else {
                continue;
            };
            if matches!(event.as_ref(), AgentEvent::TurnFinished { .. }) {
                finished = Some(line);
                continue;
            }
            ok &= write_line(&line).is_ok();
        }
        (ok, finished)
    });
    run_child(&args, input, events, cancel, Arc::clone(&lease)).await;
    TURN_SAVED.store(true, std::sync::atomic::Ordering::SeqCst);
    let (events_written, finished) = printer.await.unwrap_or((false, None));
    interrupt.abort();
    drop(lease);
    anyhow::ensure!(events_written, "write the chat turn events");
    if let Some(finished) = finished {
        write_line(&finished)?;
    }
    write_line(&ChildLine::Persisted)?;
    Ok(())
}

/// Set once the runner's turn is on disk: stdin closing after that is the
/// coordinator's normal end of the channel, unless it holds it
/// ([`STDIN_HELD`]).
static TURN_SAVED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Set once the coordinator wrote [`STDIN_HELD_LINE`].
static STDIN_HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Notes [`STDIN_HELD_LINE`] among the lines read from stdin after the go.
fn note_stdin_line(line: &str) -> bool {
    let held = line.trim() == STDIN_HELD_LINE;
    if held {
        STDIN_HELD.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    held
}

/// The runner's stdin closed (the coordinator holds its end for the whole
/// turn). Before the turn is saved, that means the coordinator is gone:
/// stop now, without saving, so the thread's run lease is free again.
/// After it, only a coordinator that holds stdin until the runner exits
/// ([`STDIN_HELD_LINE`]) is gone: stop waiting for background commands.
/// Exiting closes the supervision leases of the moved commands, so they
/// stop; `background: true` commands are not this process's and keep
/// running.
fn coordinator_gone() {
    use std::io::Write as _;
    use std::sync::atomic::Ordering;
    // Never `eprintln!`: with the coordinator gone, stderr is a broken pipe, and
    // a failed print would panic this thread instead of stopping.
    if !TURN_SAVED.load(Ordering::SeqCst) {
        let _ = writeln!(
            std::io::stderr(),
            "zdx engine chat-turn: the coordinator closed the turn's channel before the turn was saved; stopping"
        );
        std::process::exit(3);
    }
    if STDIN_HELD.load(Ordering::SeqCst) {
        let _ = writeln!(
            std::io::stderr(),
            "zdx engine chat-turn: the coordinator is gone; stopping the wait for background commands"
        );
        std::process::exit(3);
    }
}

/// The input of a coordinator that speaks `protocol`, when this build can run
/// it exactly.
fn check_input(protocol: u32, bytes: &[u8]) -> Result<ChildInput> {
    anyhow::ensure!(
        protocol == CHILD_PROTOCOL,
        "this build speaks child protocol {CHILD_PROTOCOL}, the coordinator {protocol}"
    );
    let input: ChildInput = serde_json::from_slice(bytes).context("parse the chat turn input")?;
    // A coordinator that does not name its worker exec contract cannot run
    // this build's workers.
    if input.profile.is_some() || input.worker_exec.is_some() || input.thread_controls.is_some() {
        super::coordinator_ops::check_worker_exec(input.worker_exec)?;
    }
    Ok(input)
}

/// Whether the coordinator wrote the go as the first line of stdin; `false`
/// when stdin ends or starts with anything else. Reads through the
/// process's one stdin buffer, which the thread-control replies use next.
#[cfg(unix)]
async fn wait_for_go() -> bool {
    tokio::task::spawn_blocking(|| {
        use std::io::BufRead as _;
        let mut line = Vec::new();
        std::io::stdin().lock().read_until(b'\n', &mut line).is_ok() && line == GO_LINE
    })
    .await
    .unwrap_or(false)
}

/// What `zdx engine reconcile-turn` was handed: a runner's turn that
/// ended without a saved outcome, found after the thread file's first
/// `since_lines` lines (counted as [`line_count`] counts them).
pub struct ReconcileArgs {
    pub thread_id: String,
    pub input: PathBuf,
    pub since_lines: usize,
    pub run_lease_fd: i32,
    pub protocol: u32,
}

/// How a turn looks in its thread after its runner stopped. `last_user`:
/// no user message follows the turn's own, so a rerun answers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Reconciled {
    pub protocol: u32,
    pub state: ReconciledState,
    /// This call saved the turn's failure.
    pub wrote_failure: bool,
    pub last_user: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReconciledState {
    /// The turn's message is not in the thread, and nothing of a turn is:
    /// the runner stopped before it recorded the message, so no model
    /// request or tool ran.
    NotRecorded,
    /// The message is saved and the turn ended failed (its `turn_failed`
    /// notice), or this call saved that failure.
    Failed,
    /// The message is saved and the turn ended interrupted.
    Interrupted,
    /// The message is saved, its turn has no outcome, and a later user
    /// message follows it: nothing is written.
    Superseded,
    /// The thread does not say (a cut last line, an unreadable line, turn
    /// events without the message, another message where it should be, or
    /// an assistant message as the turn's last line: a completed turn has
    /// no end line, and a tool round cut while it was written looks the
    /// same, so it is no evidence the turn finished).
    Unknown,
}

/// The failure a reconciled turn without an outcome gets.
const RECONCILED_FAILURE: &str =
    "The turn's runner stopped before it saved the turn; part of it may have run";

/// The service-free side of a turn whose runner stopped (a coordinator's
/// recovery): under the inherited run lease, reads the thread after
/// `since_lines` and finds the turn's message (the input's `text`; with
/// `rerun`, the message the rerun answered). A saved message whose turn has
/// no outcome gets a `turn_failed` notice, so a rerun answers it; calling
/// it again writes nothing more. It never runs a turn.
///
/// # Errors
/// When the lease or the input cannot be used, or the failure cannot be
/// saved.
#[cfg(unix)]
pub fn reconcile_turn(args: &ReconcileArgs) -> Result<Reconciled> {
    let lease = ThreadRunLease::adopt_inherited(&args.thread_id, args.run_lease_fd)?;
    let input = check_input(
        args.protocol,
        &std::fs::read(&args.input).with_context(|| format!("read {}", args.input.display()))?,
    )?;
    // A message of images alone is saved with empty text: it is found by
    // that text, as the first user message after `since_lines`.
    anyhow::ensure!(
        !input.text.is_empty() || !input.images.is_empty(),
        "the turn's message is empty"
    );
    let path = thread_file(&args.thread_id);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(err) => return Err(err).with_context(|| format!("read {}", path.display())),
    };
    let mut found = classify(&bytes, args.since_lines, &input.text);
    if found.state == ReconciledState::Failed && found.reason.as_deref() == Some(NO_OUTCOME) {
        let mut thread = crate::core::thread_persistence::Thread::with_id(args.thread_id.clone())?;
        thread
            .append(&ThreadEvent::turn_failed(RECONCILED_FAILURE))
            .context("save the turn's failure")?;
        found.wrote_failure = true;
        found.reason = None;
    }
    drop(lease);
    Ok(found)
}

/// The thread's last user message and the number of lines before it: the
/// `text` and `since_lines` of a rerun input for a thread a coordinator
/// kept no input for (a failure saved by another run). The rerun then
/// checks it with [`reconcile_turn`] under the lease, as any rerun.
///
/// # Errors
/// `not_found` when the thread does not exist; `invalid` when it has no
/// user message with text, or a line cannot be read.
pub fn last_user_message(thread_id: &str) -> Result<(usize, String)> {
    use super::protocol::ErrorCode;
    use super::thread_ops::coded;
    super::thread_ops::validate_thread_id(thread_id)?;
    let path = thread_file(thread_id);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(coded(
                ErrorCode::NotFound,
                "`rerun` needs an existing thread",
            ));
        }
        Err(err) => return Err(err).with_context(|| format!("read {}", path.display())),
    };
    let mut found = None;
    for (index, line) in bytes.split_inclusive(|byte| *byte == b'\n').enumerate() {
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        match serde_json::from_slice::<ThreadEvent>(line) {
            Ok(ThreadEvent::Message { role, text, .. }) if role == "user" => {
                found = Some((index, text));
            }
            Ok(_) => {}
            Err(_) => {
                return Err(coded(
                    ErrorCode::Invalid,
                    format!("line {} of thread '{thread_id}' cannot be read", index + 1),
                ));
            }
        }
    }
    match found {
        Some((since, text)) if !text.is_empty() => Ok((since, text)),
        _ => Err(coded(
            ErrorCode::Invalid,
            format!("thread '{thread_id}' has no user message with text to answer again"),
        )),
    }
}

/// Marks a turn [`classify`] found without an outcome, for
/// [`reconcile_turn`] to save its failure.
const NO_OUTCOME: &str = "no outcome";

/// Reads a thread file's bytes after `since` lines for the turn whose
/// message is `text`. Pure: [`reconcile_turn`] writes.
fn classify(bytes: &[u8], since: usize, text: &str) -> Reconciled {
    let result = |state, last_user, reason: Option<&str>| Reconciled {
        protocol: CHILD_PROTOCOL,
        state,
        wrote_failure: false,
        last_user,
        reason: reason.map(str::to_string),
    };
    let unknown = |reason: &str| result(ReconciledState::Unknown, false, Some(reason));
    if bytes.last().is_some_and(|last| *last != b'\n') {
        return unknown("the thread file ends in a cut line");
    }
    let lines: Vec<&[u8]> = bytes.split_inclusive(|byte| *byte == b'\n').collect();
    if lines.len() < since {
        return unknown("the thread file is shorter than when the turn started");
    }
    let mut events = Vec::new();
    for line in &lines[since..] {
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        match serde_json::from_slice::<ThreadEvent>(line) {
            Ok(event) => events.push(event),
            Err(_) => return unknown("a line of the turn cannot be read"),
        }
    }
    // Lines other runs may append while a turn holds the lease, and the
    // thread's meta line: not part of a turn.
    let turn: Vec<&ThreadEvent> = events
        .iter()
        .filter(|event| {
            !matches!(
                event,
                ThreadEvent::Meta { .. }
                    | ThreadEvent::Delivery { .. }
                    | ThreadEvent::Posted { .. }
            )
        })
        .collect();
    let is_user =
        |event: &ThreadEvent| matches!(event, ThreadEvent::Message { role, .. } if role == "user");
    let Some(start) = turn.iter().position(|event| is_user(event)) else {
        return if turn.is_empty() {
            result(ReconciledState::NotRecorded, true, None)
        } else {
            unknown("turn events without the turn's message")
        };
    };
    if start > 0 {
        return unknown("turn events before the turn's message");
    }
    if !matches!(turn[0], ThreadEvent::Message { text: saved, .. } if saved == text) {
        return unknown("another message is where the turn's message should be");
    }
    let end = turn[1..]
        .iter()
        .position(|event| is_user(event))
        .map_or(turn.len(), |at| at + 1);
    let last_user = end == turn.len();
    let outcome = turn[1..end].last().copied();
    match outcome {
        // Not evidence the turn finished: a completed turn writes no end
        // line, and a runner killed between the text and the tool calls of
        // one round leaves the same last line.
        Some(ThreadEvent::Message { role, .. }) if role == "assistant" => result(
            ReconciledState::Unknown,
            last_user,
            Some(
                "the turn's last line is an assistant message, which does not show the turn finished (a tool round cut while it was written looks the same)",
            ),
        ),
        Some(ThreadEvent::Notice { kind, .. }) if *kind == zdx_types::NoticeKind::TurnFailed => {
            result(ReconciledState::Failed, last_user, None)
        }
        Some(ThreadEvent::Interrupted { .. }) => {
            result(ReconciledState::Interrupted, last_user, None)
        }
        _ if last_user => result(ReconciledState::Failed, true, Some(NO_OUTCOME)),
        _ => result(ReconciledState::Superseded, false, None),
    }
}

fn write_line(line: &ChildLine) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut out = std::io::stdout().lock();
    serde_json::to_writer(&mut out, line)?;
    out.write_all(b"\n")?;
    out.flush()
}

#[cfg(unix)]
async fn run_child(
    args: &ChildTurnArgs,
    input: ChildInput,
    events: AgentEventTx,
    cancel: CancellationToken,
    lease: Arc<ThreadRunLease>,
) {
    let steer = Arc::new(SteerFile::new(args.steer_file.clone()));
    if let Some(workers) = input.profile {
        let controls: Arc<dyn RemoteThreadControls> = ServiceControls::start();
        let mut registry = crate::tools::ToolRegistry::builtins();
        for tool in OrchestratorTool::remote(&controls) {
            registry.register_boxed(Arc::new(tool));
        }
        run_profile(ProfileTurn {
            thread_id: args.thread_id.clone(),
            config_root: input.config_root,
            route: input.route,
            text: input.text,
            images: input.images,
            events,
            cancel,
            registry,
            workers,
            thread_controls: input.thread_controls,
            steer,
            run_lease: Some(lease),
        })
        .await;
        return;
    }
    run_ordinary(OrdinaryTurn {
        thread_id: args.thread_id.clone(),
        client: input.client,
        rerun: input.rerun,
        config_root: input.config_root,
        route: input.route,
        text: input.text,
        images: input.images,
        events,
        cancel,
        steer,
        run_lease: Some(lease),
    })
    .await;
}

/// The child side of the thread-control channel: calls go out as
/// [`ChildLine::ToolCall`] on stdout, replies come back on stdin. Once stdin
/// ends (the coordinator closed the channel), every call fails.
#[cfg(unix)]
struct ServiceControls {
    next_id: std::sync::atomic::AtomicU64,
    waiting: std::sync::Mutex<
        Option<std::collections::HashMap<u64, tokio::sync::oneshot::Sender<ToolOutput>>>,
    >,
}

#[cfg(unix)]
impl ServiceControls {
    /// Stdin closing before the turn is saved means the coordinator is gone
    /// ([`coordinator_gone`]).
    fn start() -> Arc<Self> {
        let controls = Arc::new(Self {
            next_id: std::sync::atomic::AtomicU64::new(1),
            waiting: std::sync::Mutex::new(Some(std::collections::HashMap::new())),
        });
        let reader = Arc::clone(&controls);
        // A plain thread: the read blocks until the coordinator closes the
        // channel, and must not hold up the runtime's shutdown.
        std::thread::spawn(move || {
            use std::io::BufRead as _;
            for line in std::io::stdin().lock().lines() {
                let Ok(line) = line else { break };
                if note_stdin_line(&line) {
                    continue;
                }
                let Ok(reply) = serde_json::from_str::<ToolReply>(&line) else {
                    continue;
                };
                let sender = reader
                    .lock()
                    .as_mut()
                    .and_then(|waiting| waiting.remove(&reply.id));
                if let Some(sender) = sender {
                    let _ = sender.send(reply.output);
                }
            }
            // Dropping the senders fails the calls still waiting.
            reader.lock().take();
            coordinator_gone();
        });
        controls
    }

    fn lock(
        &self,
    ) -> std::sync::MutexGuard<
        '_,
        Option<std::collections::HashMap<u64, tokio::sync::oneshot::Sender<ToolOutput>>>,
    > {
        self.waiting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(unix)]
impl RemoteThreadControls for ServiceControls {
    fn call(&self, tool: String, input: serde_json::Value) -> crate::tools::ToolFuture {
        let closed = || {
            ToolOutput::failure(
                "turn_ended",
                "The coordinator closed this turn's thread controls",
                None,
            )
        };
        let id = self
            .next_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (tx, rx) = tokio::sync::oneshot::channel();
        let registered = self
            .lock()
            .as_mut()
            .map(|waiting| waiting.insert(id, tx))
            .is_some();
        let written = registered && write_line(&ChildLine::ToolCall { id, tool, input }).is_ok();
        Box::pin(async move {
            if !written {
                return closed();
            }
            rx.await.unwrap_or_else(|_| closed())
        })
    }
}

/// The line the runner writes for `event`. The coordinator ignores checkpoints
/// and drops the history `TurnFinished` carries, so neither crosses.
fn child_line(event: &AgentEvent) -> Option<ChildLine> {
    match event {
        AgentEvent::TurnCheckpoint { .. } => None,
        AgentEvent::TurnFinished {
            status, final_text, ..
        } => Some(ChildLine::Event(Box::new(AgentEvent::TurnFinished {
            status: status.clone(),
            final_text: final_text.clone(),
            messages: Vec::new(),
            prior_message_count: 0,
        }))),
        other => Some(ChildLine::Event(Box::new(other.clone()))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::events::TurnStatus;

    /// A line of an event this build does not know is not a [`ChildLine`]
    /// (the coordinator skips it), and known lines round-trip.
    #[test]
    fn child_lines_round_trip_and_unknown_events_do_not_parse() {
        let line = ChildLine::Event(Box::new(AgentEvent::AssistantDelta {
            text: "hi".to_string(),
        }));
        let json = serde_json::to_string(&line).unwrap();
        assert!(matches!(
            serde_json::from_str::<ChildLine>(&json).unwrap(),
            ChildLine::Event(event) if matches!(*event, AgentEvent::AssistantDelta { .. })
        ));
        let persisted = serde_json::to_string(&ChildLine::Persisted).unwrap();
        assert!(matches!(
            serde_json::from_str::<ChildLine>(&persisted).unwrap(),
            ChildLine::Persisted
        ));
        assert!(
            serde_json::from_str::<ChildLine>(r#"{"event":{"type":"from_the_future"}}"#).is_err()
        );
    }

    #[test]
    fn checkpoints_stay_in_the_child_and_turn_finished_drops_its_history() {
        assert!(
            child_line(&AgentEvent::TurnCheckpoint {
                messages: Vec::new(),
                prior_message_count: 0,
            })
            .is_none()
        );
        let finished = child_line(&AgentEvent::TurnFinished {
            status: TurnStatus::Completed,
            final_text: "done".to_string(),
            messages: vec![crate::providers::ChatMessage::user("x")],
            prior_message_count: 3,
        });
        let Some(ChildLine::Event(event)) = finished else {
            panic!("turn finished");
        };
        let AgentEvent::TurnFinished {
            messages,
            prior_message_count,
            final_text,
            ..
        } = *event
        else {
            panic!("turn finished");
        };
        assert!(messages.is_empty());
        assert_eq!(prior_message_count, 0);
        assert_eq!(final_text, "done");
    }

    /// Protocol 2 on the wire, byte for byte: the input the coordinator
    /// writes, the check lines, and the go. The Go coordinator relies on
    /// them; a change here needs a new [`CHILD_PROTOCOL`].
    #[test]
    fn protocol_wire_shape() {
        assert_eq!(CHILD_PROTOCOL, 2);
        let route = Route {
            chat: -100,
            topic: Some(5),
        };
        let image = InputImage {
            mime_type: "image/png".to_string(),
            data: "AAAA".to_string(),
        };
        // The input as the Go coordinator writes it (apps/coordinator
        // childInput), here for a profile turn with no workers yet.
        let json = format!(
            r#"{{"text":"hi","route":{{"chat":-100,"topic":5}},"images":[{{"mime_type":"image/png","data":"AAAA"}}],"rerun":false,"config_root":"/r","client":"service","profile":[],"worker_exec":{}}}"#,
            super::super::coordinator_ops::WORKER_EXEC
        );
        let read = check_input(2, json.as_bytes()).unwrap();
        assert_eq!(read.text, "hi");
        assert_eq!(read.route, Some(route));
        assert_eq!(read.images.len(), 1);
        assert_eq!(
            (
                read.images[0].mime_type.as_str(),
                read.images[0].data.as_str()
            ),
            (image.mime_type.as_str(), image.data.as_str())
        );
        assert_eq!(read.client, OrdinaryClient::Service);
        assert!(read.profile.is_some_and(|workers| workers.is_empty()));
        assert_eq!(
            serde_json::to_string(&ChildLine::Hello { protocol: 2 }).unwrap(),
            r#"{"hello":{"protocol":2}}"#
        );
        assert_eq!(
            serde_json::to_string(&ChildLine::Refused {
                reason: "x".to_string()
            })
            .unwrap(),
            r#"{"refused":{"reason":"x"}}"#
        );
        assert_eq!(
            serde_json::to_string(&ChildLine::ToolCall {
                id: 1,
                tool: "Get_Thread_Status".to_string(),
                input: serde_json::json!({}),
            })
            .unwrap(),
            r#"{"tool_call":{"id":1,"tool":"Get_Thread_Status","input":{}}}"#
        );
        assert_eq!(GO_LINE, b"\"go\"\n");
        assert_eq!(STDIN_HELD_LINE, r#""stdin_held""#);
    }

    /// A child refuses what it cannot run exactly: another protocol, a field
    /// it does not know, or a missing one.
    #[test]
    fn a_child_refuses_an_input_it_cannot_run_exactly() {
        let good = r#"{"text":"hi","route":null,"images":[],"rerun":false,"config_root":"/r","client":"chat","profile":null}"#;
        assert!(check_input(2, good.as_bytes()).is_ok());
        let other = check_input(1, good.as_bytes()).unwrap_err().to_string();
        assert!(other.contains("protocol 2, the coordinator 1"), "{other}");
        let unknown = good.replace(r#""profile":null"#, r#""profile":null,"selections":[]"#);
        assert!(check_input(2, unknown.as_bytes()).is_err());
        let missing = good.replace(r#""images":[],"#, "");
        assert!(check_input(2, missing.as_bytes()).is_err());
        let zdit = good.replace(r#""client":"chat""#, r#""client":"zdit""#);
        assert!(check_input(2, zdit.as_bytes()).is_ok());
        // The removed editor client is a client it does not know.
        let acp = good.replace(r#""client":"chat""#, r#""client":"acp""#);
        assert!(check_input(2, acp.as_bytes()).is_err());
        // A Go coordinator's profile turn names the worker exec contract
        // it runs its workers with: only this build's runs.
        let with = |n: u32| {
            good.replace(
                r#""profile":null"#,
                &format!(r#""profile":[],"worker_exec":{n}"#),
            )
        };
        let ours = super::super::coordinator_ops::WORKER_EXEC;
        assert!(check_input(2, with(ours).as_bytes()).is_ok());
        let other = check_input(2, with(ours + 1).as_bytes())
            .unwrap_err()
            .to_string();
        assert!(other.contains("worker exec"), "{other}");
        // A profile turn that does not name the contract is refused, with
        // or without thread controls.
        let unpaired = good.replace(r#""profile":null"#, r#""profile":[],"thread_controls":[]"#);
        assert!(check_input(2, unpaired.as_bytes()).is_err());
        let unnamed = good.replace(r#""profile":null"#, r#""profile":[]"#);
        assert!(check_input(2, unnamed.as_bytes()).is_err());
    }

    fn lines(events: &[serde_json::Value]) -> Vec<u8> {
        let mut out = Vec::new();
        for event in events {
            out.extend(serde_json::to_vec(event).unwrap());
            out.push(b'\n');
        }
        out
    }

    fn message(role: &str, text: &str) -> serde_json::Value {
        serde_json::json!({"type": "message", "role": role, "text": text, "ts": "t"})
    }

    /// How a stopped runner's turn reads, for each place the runner can
    /// stop: before the message, after it, after its answer, after a
    /// failure or interruption it saved, and around later lines.
    #[test]
    #[allow(clippy::too_many_lines)] // one table of stop points
    fn classify_finds_the_turns_outcome() {
        use ReconciledState::{Failed, Interrupted, NotRecorded, Superseded, Unknown};
        let meta = serde_json::json!({"type": "meta", "schema_version": 1, "ts": "t"});
        let usage = serde_json::json!({"type": "usage", "input_tokens": 1, "output_tokens": 0, "cache_read_tokens": 0, "cache_write_tokens": 0, "ts": "t"});
        let tool_use = serde_json::json!({"type": "tool_use", "id": "a", "name": "Bash", "input": {}, "ts": "t"});
        let failed =
            serde_json::json!({"type": "notice", "kind": "turn_failed", "message": "x", "ts": "t"});
        let interrupted = serde_json::json!({"type": "interrupted", "ts": "t"});
        let before = lines(&[
            meta.clone(),
            message("user", "OLD"),
            message("assistant", "OLD-ANSWER"),
        ]);
        let state = |after: &[serde_json::Value], text: &str| {
            let mut bytes = before.clone();
            bytes.extend(lines(after));
            classify(&bytes, 3, text)
        };
        assert_eq!(state(&[], "NEW").state, NotRecorded);
        assert_eq!(classify(&[], 0, "NEW").state, NotRecorded);
        assert_eq!(
            classify(&lines(std::slice::from_ref(&meta)), 0, "NEW").state,
            NotRecorded
        );
        let saved = state(&[message("user", "NEW")], "NEW");
        assert_eq!(
            (saved.state, saved.reason.as_deref(), saved.last_user),
            (Failed, Some(NO_OUTCOME), true)
        );
        for partial in [usage.clone(), tool_use.clone()] {
            assert_eq!(
                state(&[message("user", "NEW"), partial], "NEW")
                    .reason
                    .as_deref(),
                Some(NO_OUTCOME)
            );
        }
        // An assistant message last is no evidence of a final answer: the
        // same lines are left by a round cut between its text and its tool
        // calls. A round whose tool calls were written has no outcome.
        for last in [
            vec![
                message("user", "NEW"),
                usage.clone(),
                message("assistant", "NEW-ANSWER"),
            ],
            vec![
                message("user", "NEW"),
                message("assistant", "NEW-ANSWER"),
                message("user", "LATER"),
            ],
        ] {
            let found = state(&last, "NEW");
            assert_eq!(found.state, Unknown, "{last:?}");
            assert!(found.reason.unwrap().contains("assistant message"));
        }
        let with_call = state(
            &[
                message("user", "NEW"),
                message("assistant", "LOOKING"),
                tool_use.clone(),
            ],
            "NEW",
        );
        assert_eq!(with_call.reason.as_deref(), Some(NO_OUTCOME));
        let done = state(&[message("user", "NEW"), failed.clone()], "NEW");
        assert_eq!((done.state, done.reason), (Failed, None));
        assert_eq!(
            state(&[message("user", "NEW"), interrupted], "NEW").state,
            Interrupted
        );
        // A rerun after a saved failure that wrote nothing yet: the failure
        // is still the last outcome; one that wrote a partial round has none.
        assert_eq!(
            state(&[message("user", "NEW"), failed.clone()], "NEW").reason,
            None
        );
        assert_eq!(
            state(
                &[message("user", "NEW"), failed.clone(), usage.clone()],
                "NEW"
            )
            .reason
            .as_deref(),
            Some(NO_OUTCOME)
        );
        let later = state(
            &[
                message("user", "NEW"),
                failed.clone(),
                message("user", "LATER"),
            ],
            "NEW",
        );
        assert_eq!((later.state, later.last_user), (Failed, false));
        let superseded = state(&[message("user", "NEW"), message("user", "LATER")], "NEW");
        assert_eq!(
            (superseded.state, superseded.last_user),
            (Superseded, false)
        );
        // Lines of other runs and meta lines are not part of a turn.
        let delivery = serde_json::json!({"type": "delivery", "id": "d", "surface": "telegram", "items": [], "ts": "t"});
        assert_eq!(
            state(&[delivery, message("user", "NEW"), failed], "NEW").state,
            Failed
        );
        for (after, why) in [
            (vec![usage.clone()], "without"),
            (vec![message("user", "OTHER")], "another message"),
            (vec![usage, message("user", "NEW")], "before"),
        ] {
            let found = state(&after, "NEW");
            assert_eq!(found.state, Unknown, "{after:?}");
            assert!(found.reason.unwrap().contains(why));
        }
        let mut cut = before.clone();
        cut.extend(b"{\"type\":\"message\",\"role\":\"user\"");
        assert_eq!(classify(&cut, 3, "NEW").state, Unknown);
        let mut garbage = before.clone();
        garbage.extend(b"not json\n");
        assert_eq!(classify(&garbage, 3, "NEW").state, Unknown);
        assert_eq!(classify(&before, 9, "NEW").state, Unknown);
    }
}
