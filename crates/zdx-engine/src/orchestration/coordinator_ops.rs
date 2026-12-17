//! The operations a Go coordinator (`zdx-go coordinator serve`) asks the
//! Rust runner for, through `zdx engine thread-op`, for persistent-profile
//! (orchestrator) threads: open one, run one of its thread controls (or a
//! worker control of the bot: cancel, a mirror topic's message) against the
//! coordinator's workers, with the worker events the call causes, write a
//! worker's `[worker update]` text, and list the workers' legacy mirror
//! topics.
//! The coordinator owns the workers (their queue and processes); Rust keeps
//! every thread write and the tools' own rules (SPEC §18 Go coordinator).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::ThinkingLevel;
use crate::core::workers::{
    CompletionEvent, QueuedPrompt, SteerOutcome, SteerQueueReason, SteerReceipt, SteerState,
    WorkerEvent, WorkerMirror, WorkerSnapshot, WorkerStatus,
};
use crate::tools::orchestrator::WorkerControl;

/// A request line only a coordinator sends.
#[derive(Debug, Deserialize)]
#[serde(tag = "op")]
enum CoordinatorOp {
    /// Opens (or creates) a persistent-profile thread.
    #[serde(rename = "coordinator_open_profile_thread")]
    OpenProfileThread {
        thread_id: String,
        root: PathBuf,
        #[serde(default)]
        profile: Option<String>,
        /// The model a new thread is created with (`--model`); refused
        /// for an existing one, as the engine service refuses it.
        #[serde(default)]
        model: Option<String>,
    },
    /// Creates an ordinary thread with a model (a submit's `model`), as the
    /// engine service does when it accepts that submit. Refused for an
    /// existing thread.
    #[serde(rename = "coordinator_open_ordinary_thread")]
    OpenOrdinaryThread {
        thread_id: String,
        root: PathBuf,
        model: String,
    },
    /// The thread's last user message and the line count before it, for a
    /// rerun of a thread this coordinator kept no input for
    /// ([`super::child_turn::last_user_message`]).
    #[serde(rename = "coordinator_last_user_message")]
    LastUserMessage { thread_id: String },
    /// Runs one thread control of `owner_thread_id`'s profile turn, with the
    /// coordinator's workers of that thread as they are now. A worker it
    /// creates is written (its thread), and returned for the coordinator to
    /// run as `created`.
    #[serde(rename = "coordinator_thread_control")]
    ThreadControl {
        owner_thread_id: String,
        config_root: PathBuf,
        tool: String,
        input: Value,
        /// Every worker the coordinator runs, as it holds them now (it
        /// changes none of them until it applied this call's answer).
        #[serde(default)]
        workers: Vec<WorkerSnapshot>,
        /// Workers whose running turn is being cancelled.
        #[serde(default)]
        cancelling: Vec<String>,
        /// The steer file of each worker whose running turn takes steers
        /// (its steer file open, the turn not being cancelled).
        #[serde(default)]
        steer_files: std::collections::HashMap<String, PathBuf>,
        /// The legacy mirror topic of each worker that has one, managed or
        /// not (a thread re-attached here gets its own).
        #[serde(default)]
        mirrors: std::collections::HashMap<String, WorkerMirror>,
        /// The first prompt (and steer) id this call may use.
        next_prompt_id: u64,
        /// Where the calling turn's input came from
        /// (`Send_Orchestrator_Message` decides with it).
        #[serde(default)]
        turn_origin: Option<super::peers::TurnOrigin>,
    },
    /// The `[worker update]` text of a finished worker prompt.
    #[serde(rename = "coordinator_worker_update")]
    WorkerUpdate {
        event: CompletionEvent,
        config_root: PathBuf,
    },
    /// A worker control of the bot (the engine socket's `cancel_worker` and
    /// `enqueue_from_topic`), with the coordinator's workers as for
    /// [`Self::ThreadControl`].
    #[serde(rename = "coordinator_worker_control")]
    WorkerControl {
        action: WorkerAction,
        worker_thread_id: String,
        #[serde(default)]
        prompt: String,
        #[serde(default)]
        workers: Vec<WorkerSnapshot>,
        #[serde(default)]
        cancelling: Vec<String>,
        #[serde(default)]
        mirrors: std::collections::HashMap<String, WorkerMirror>,
        next_prompt_id: u64,
    },
    /// The legacy mirror topics of workers (the engine service reads them
    /// when it starts, `recover_mirrors`).
    #[serde(rename = "coordinator_worker_mirrors")]
    WorkerMirrors,
    /// The settings of `root`'s config the engine service reads when it
    /// starts and a coordinator applies itself: `[workers] update_delivery`.
    #[serde(rename = "coordinator_service_config")]
    ServiceConfig { root: PathBuf },
    /// Checks, saves, and composes Mini App feedback, up to the queue step
    /// ([`super::feedback::prepare_feedback`]); the coordinator queues it.
    #[serde(rename = "coordinator_feedback_prepare")]
    FeedbackPrepare(super::feedback::FeedbackSubmit),
    /// Writes or removes a saved feedback bundle's queued marker.
    #[serde(rename = "coordinator_feedback_mark")]
    FeedbackMark {
        thread_id: String,
        submission_id: String,
        queued: bool,
    },
}

/// A worker control of [`CoordinatorOp::WorkerControl`].
#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WorkerAction {
    /// Stops the running turn and clears the queue.
    Cancel,
    /// A message typed in the worker's
    /// mirror topic. A managed worker keeps its owner; an unmanaged thread is
    /// re-attached owning itself.
    EnqueueFromTopic,
}

/// What the coordinator must do after a thread control, besides taking
/// each changed worker as described (`workers` of the answer).
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "effect", rename_all = "snake_case")]
enum Effect {
    /// Start running a worker it does not run yet (created, or an existing
    /// thread re-attached): its root and the `-m` it runs with.
    Spawn {
        thread_id: String,
        root: PathBuf,
        exec_model: Option<String>,
    },
    /// Stop the worker's running turn (a cancel); it ends `cancelled`.
    Stop { thread_id: String },
    /// A steer was appended to the running turn's steer file: settle it
    /// when the turn ends.
    SteerPending {
        thread_id: String,
        steer_id: u64,
        text: String,
        requester_thread_id: String,
    },
    /// Appending to the running turn's steer file failed (it may hold a
    /// partial line): write nothing more to it, so later steers queue.
    CloseSteer { thread_id: String },
    /// Queue a message as a turn of another orchestrator thread
    /// (`thread_id`), never a steer; the coordinator says whether it did.
    PeerMessage(crate::tools::orchestrator::PeerMessage),
}

/// The worker exec contract between a Go coordinator and this build: the
/// coordinator runs its workers' prompts as `zdx exec --worker-exec N` of
/// this binary and reads their `worker_activity` lines, and asks this
/// build to decide on those workers (`thread-op --worker-exec N`, a profile
/// turn's child input `worker_exec`). Every process it starts for workers
/// checks the number before it does anything, so a runner that cannot run
/// the coordinator's workers refuses at once: a build from before the
/// contract rejects the unknown argument or field, a build with another
/// number refuses here. Bump it with any change a coordinator's workers
/// depend on: the exec arguments or lines, the worker operations' requests
/// and answers, or what a worker run is allowed to be. 3: a worker thread
/// can record the subagent it runs as (`Create_Thread`'s `subagent`), and
/// every exec of it must run as that subagent; a runner from before would
/// run it as a general worker.
pub const WORKER_EXEC: u32 = 3;

/// Refuses a worker exec contract that is not this build's
/// ([`WORKER_EXEC`]), and none where one is required.
///
/// # Errors
/// When `version` is not this build's.
pub fn check_worker_exec(version: Option<u32>) -> Result<()> {
    match version {
        Some(WORKER_EXEC) => Ok(()),
        Some(other) => bail!(
            "this build runs a Go coordinator's workers with worker exec {WORKER_EXEC}, the coordinator {other}"
        ),
        None => bail!(
            "this request decides on a Go coordinator's workers: pass its worker exec contract (--worker-exec {WORKER_EXEC})"
        ),
    }
}

/// The answer to a coordinator's request line, or `None` when the line is
/// not one (the caller then reads it as an engine-service request).
/// `worker_exec` is the thread-op's `--worker-exec`: the requests that
/// decide on workers need this build's.
pub async fn answer(line: &str, worker_exec: Option<u32>) -> Option<Value> {
    let op = serde_json::from_str::<CoordinatorOp>(line).ok()?;
    let checked = match op {
        CoordinatorOp::ThreadControl { .. } | CoordinatorOp::WorkerControl { .. } => {
            check_worker_exec(worker_exec)
        }
        _ => Ok(()),
    };
    if let Err(err) = checked {
        return Some(json!({"reply": "error", "message": format!("{err:#}"), "code": null}));
    }
    Some(match run(op).await {
        Ok(reply) => reply,
        Err(err) => json!({
            "reply": "error",
            "message": format!("{err:#}"),
            "code": super::thread_ops::error_code(&err),
        }),
    })
}

/// The thread operations of [`run`] that a submit's input needs: a new
/// ordinary thread with a model, and the last user message of a rerun.
async fn thread_input(op: CoordinatorOp) -> Result<Value> {
    match op {
        CoordinatorOp::OpenOrdinaryThread {
            thread_id,
            root,
            model,
        } => {
            let root = root
                .canonicalize()
                .with_context(|| format!("project root does not exist: {}", root.display()))?;
            let id = tokio::task::spawn_blocking(move || {
                super::turns::open_ordinary_thread(Some(&thread_id), &root, Some(&model))
            })
            .await
            .context("open the thread")??;
            Ok(json!({"reply": "thread_opened", "thread_id": id}))
        }
        CoordinatorOp::LastUserMessage { thread_id } => {
            let found = tokio::task::spawn_blocking(move || {
                super::child_turn::last_user_message(&thread_id)
            })
            .await
            .context("read the thread")??;
            Ok(json!({"reply": "last_user_message", "since_lines": found.0, "text": found.1}))
        }
        _ => bail!("not a thread input operation"),
    }
}

/// The feedback operations of [`run`].
async fn feedback(op: CoordinatorOp) -> Result<Value> {
    match op {
        CoordinatorOp::FeedbackPrepare(request) => {
            let prepared = super::feedback::prepare_feedback(request).await?;
            let mut reply = serde_json::to_value(prepared)?;
            reply["reply"] = json!("feedback_prepared");
            Ok(reply)
        }
        CoordinatorOp::FeedbackMark {
            thread_id,
            submission_id,
            queued,
        } => {
            tokio::task::spawn_blocking(move || {
                super::feedback::mark_feedback(&thread_id, &submission_id, queued)
            })
            .await
            .context("feedback marker task")??;
            Ok(json!({"reply": "feedback_marked"}))
        }
        _ => bail!("not a feedback operation"),
    }
}

#[allow(clippy::too_many_lines)] // one match over the coordinator operations
async fn run(op: CoordinatorOp) -> Result<Value> {
    match op {
        op @ (CoordinatorOp::FeedbackPrepare(_) | CoordinatorOp::FeedbackMark { .. }) => {
            feedback(op).await
        }
        CoordinatorOp::OpenProfileThread {
            thread_id,
            root,
            profile,
            model,
        } => {
            let root = root
                .canonicalize()
                .with_context(|| format!("project root does not exist: {}", root.display()))?;
            let (id, profile) = tokio::task::spawn_blocking(move || {
                let id = super::turns::open_profile_thread(
                    Some(&thread_id),
                    &root,
                    profile.as_deref(),
                    model.as_deref(),
                )?;
                let profile = crate::core::thread_persistence::read_persistent_profile(&id)?;
                anyhow::Ok((id, profile))
            })
            .await
            .context("open the thread")??;
            Ok(json!({"reply": "thread_opened", "thread_id": id, "profile": profile}))
        }
        op @ (CoordinatorOp::OpenOrdinaryThread { .. } | CoordinatorOp::LastUserMessage { .. }) => {
            thread_input(op).await
        }
        CoordinatorOp::ThreadControl {
            owner_thread_id,
            config_root,
            tool,
            input,
            workers,
            cancelling,
            steer_files,
            mirrors,
            next_prompt_id,
            turn_origin,
        } => {
            let scope = super::turns::ThreadControlScope::load(&owner_thread_id, &config_root)?;
            let planned = Arc::new(PlannedWorkers {
                state: Mutex::new(Planned {
                    workers,
                    cancelling,
                    steer_files,
                    mirrors,
                    next_id: next_prompt_id,
                    changed: Vec::new(),
                    effects: Vec::new(),
                    events: Vec::new(),
                    touched: Vec::new(),
                    origin: turn_origin,
                }),
            });
            let control: Arc<dyn WorkerControl> = Arc::<PlannedWorkers>::clone(&planned);
            let output = scope.call_control(control, &tool, &input).await;
            let planned = planned.lock();
            let mut reply = planned.answer("thread_control");
            reply["output"] = json!(output);
            Ok(reply)
        }
        CoordinatorOp::WorkerControl {
            action,
            worker_thread_id,
            prompt,
            workers,
            cancelling,
            mirrors,
            next_prompt_id,
        } => Ok(worker_control(
            &action,
            &worker_thread_id,
            &prompt,
            Planned::new(workers, cancelling, mirrors, next_prompt_id),
        )),
        CoordinatorOp::WorkerMirrors => worker_mirrors().await,
        CoordinatorOp::ServiceConfig { root } => {
            let config = crate::config::Config::load_layered(
                &crate::config::paths::config_layer_paths_for(&root),
            )
            .context("load config")?;
            Ok(json!({
                "reply": "service_config",
                "update_delivery": config.workers.update_delivery,
            }))
        }
        CoordinatorOp::WorkerUpdate { event, config_root } => {
            let config = crate::config::Config::load_layered(
                &crate::config::paths::config_layer_paths_for(&config_root),
            )
            .ok();
            let context = crate::tools::orchestrator::thread_context_json(
                &event.worker_thread_id,
                config.as_ref(),
            );
            Ok(
                json!({"reply": "text", "text": super::updates::worker_update_prompt(&event, &context)}),
            )
        }
    }
}

/// A bot worker control against the coordinator's workers; a refusal is
/// the answer's `error` (the effects and events still apply).
fn worker_control(
    action: &WorkerAction,
    worker_thread_id: &str,
    prompt: &str,
    planned: Planned,
) -> Value {
    let planned = PlannedWorkers {
        state: Mutex::new(planned),
    };
    let worker = match action {
        WorkerAction::Cancel => planned.cancel(worker_thread_id),
        WorkerAction::EnqueueFromTopic => planned.enqueue_from_topic(worker_thread_id, prompt),
    };
    let planned = planned.lock();
    let mut reply = planned.answer("worker_control");
    match worker {
        Ok(worker) => reply["worker"] = json!(worker),
        Err(err) => {
            reply["error"] = json!({
                "message": format!("{err:#}"),
                "code": super::thread_ops::error_code(&err),
            });
        }
    }
    reply
}

/// The workers' legacy mirror topics, with their links.
async fn worker_mirrors() -> Result<Value> {
    let pairs = tokio::task::spawn_blocking(crate::core::thread_persistence::list_worker_topics)
        .await
        .context("list the worker mirror topics")??;
    let mirrors: Vec<Value> = pairs
        .into_iter()
        .filter_map(|(topic_thread_id, worker_thread_id)| {
            let mirror = WorkerMirror::from_topic_thread(&topic_thread_id)?;
            Some(json!({
                "worker_thread_id": worker_thread_id,
                "mirror_url": mirror.url(),
                "mirror": mirror,
            }))
        })
        .collect();
    Ok(json!({"reply": "worker_mirrors", "mirrors": mirrors}))
}

/// A coordinator's workers, as it described them, changed by one thread
/// control call: the coordinator then applies the changed
/// workers and the effects, under the same lock it held while it asked.
pub(crate) struct PlannedWorkers {
    state: Mutex<Planned>,
}

struct Planned {
    workers: Vec<WorkerSnapshot>,
    cancelling: Vec<String>,
    steer_files: std::collections::HashMap<String, PathBuf>,
    mirrors: std::collections::HashMap<String, WorkerMirror>,
    next_id: u64,
    changed: Vec<String>,
    effects: Vec<Effect>,
    /// Workers the call touched (Rust `touched_at`: created, re-attached,
    /// or steered), newest last.
    touched: Vec<String>,
    /// The worker events of the call, in order: `created`, `prompted`,
    /// `queue_changed`
    /// (the coordinator emits `activity` and `completed` itself).
    events: Vec<WorkerEvent>,
    /// The calling turn's origin (thread controls only).
    origin: Option<super::peers::TurnOrigin>,
}

impl Planned {
    fn new(
        workers: Vec<WorkerSnapshot>,
        cancelling: Vec<String>,
        mirrors: std::collections::HashMap<String, WorkerMirror>,
        next_id: u64,
    ) -> Self {
        Self {
            workers,
            cancelling,
            steer_files: std::collections::HashMap::new(),
            mirrors,
            next_id,
            changed: Vec::new(),
            effects: Vec::new(),
            events: Vec::new(),
            touched: Vec::new(),
            origin: None,
        }
    }

    /// The answer to the call: the changed workers, effects, events, and the
    /// next prompt id.
    fn answer(&self, reply: &str) -> Value {
        let changed: Vec<&WorkerSnapshot> = self
            .workers
            .iter()
            .filter(|worker| self.changed.contains(&worker.thread_id))
            .collect();
        json!({
            "reply": reply,
            "workers": changed,
            "effects": self.effects,
            "events": self.events,
            "touched": self.touched,
            "next_prompt_id": self.next_id,
        })
    }

    fn prompted(&mut self, worker_thread_id: &str, prompt: &str) {
        self.events.push(WorkerEvent::Prompted {
            worker_thread_id: worker_thread_id.to_string(),
            prompt: prompt.to_string(),
        });
    }

    fn queue_changed(&mut self, worker_thread_id: &str) {
        self.events.push(WorkerEvent::QueueChanged {
            worker_thread_id: worker_thread_id.to_string(),
        });
    }

    fn next_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn worker(&mut self, thread_id: &str) -> Option<&mut WorkerSnapshot> {
        if !self.changed.iter().any(|id| id == thread_id)
            && self
                .workers
                .iter()
                .any(|worker| worker.thread_id == thread_id)
        {
            self.changed.push(thread_id.to_string());
        }
        self.workers
            .iter_mut()
            .find(|worker| worker.thread_id == thread_id)
    }

    fn managed(&self, thread_id: &str) -> Option<&WorkerSnapshot> {
        self.workers
            .iter()
            .find(|worker| worker.thread_id == thread_id)
    }

    /// A new worker, owned by `owner`, with one waiting prompt.
    fn add(
        &mut self,
        thread_id: &str,
        owner: &str,
        root: PathBuf,
        prompt: QueuedPrompt,
        exec_model: Option<String>,
    ) {
        let mut worker = queued_worker(thread_id, owner, root.clone());
        worker.queue.push(prompt);
        worker.queue_depth = 1;
        worker.mirror = self.mirrors.get(thread_id).cloned();
        worker.mirror_url = worker.mirror.as_ref().and_then(WorkerMirror::url);
        self.workers.push(worker);
        self.changed.push(thread_id.to_string());
        self.touched.push(thread_id.to_string());
        self.effects.push(Effect::Spawn {
            thread_id: thread_id.to_string(),
            root,
            exec_model,
        });
    }

    /// Re-attaches an existing thread the coordinator does not run (its
    /// persisted root and model), owned by `owner`, with `text` waiting.
    fn attach(
        &mut self,
        owner: &str,
        thread_id: &str,
        text: &str,
        steer_id: Option<u64>,
    ) -> Result<WorkerSnapshot> {
        let root = local_root(&crate::core::workers::persisted_root(thread_id)?)?;
        let model = crate::core::workers::resolve_persisted_model(thread_id);
        let prompt_id = self.next_id();
        let prompt = QueuedPrompt {
            id: prompt_id,
            text: text.to_string(),
            requester_thread_id: owner.to_string(),
            steer_id,
        };
        self.add(thread_id, owner, root, prompt, model);
        let worker = self.worker(thread_id).expect("just added");
        if let Some(steer_id) = steer_id {
            worker
                .steers
                .push(crate::core::workers::not_managed_receipt(
                    steer_id, prompt_id,
                ));
        }
        Ok(worker.clone())
    }

    fn enqueue(&mut self, owner: &str, thread_id: &str, text: &str, steer_id: Option<u64>) -> u64 {
        let id = self.next_id();
        let worker = self.worker(thread_id).expect("managed");
        worker.owner_thread_id = owner.to_string();
        worker.queue.push(QueuedPrompt {
            id,
            text: text.to_string(),
            requester_thread_id: owner.to_string(),
            steer_id,
        });
        worker.queue_depth = worker.queue.len();
        if worker.status != WorkerStatus::Running {
            worker.status = WorkerStatus::Queued;
        }
        id
    }
}

fn record_receipt(worker: &mut WorkerSnapshot, receipt: SteerReceipt) {
    if let Some(existing) = worker
        .steers
        .iter_mut()
        .find(|existing| existing.steer_id == receipt.steer_id)
    {
        *existing = receipt;
        return;
    }
    worker.steers.push(receipt);
    while worker.steers.len() > crate::core::workers::MAX_STEER_RECEIPTS {
        worker.steers.remove(0);
    }
}

/// A coordinator runs local workers: the root is a directory here.
fn local_root(root: &Path) -> Result<PathBuf> {
    let root = root
        .canonicalize()
        .with_context(|| format!("Project root does not exist: {}", root.display()))?;
    ensure!(
        root.is_dir(),
        "Project root is not a directory: {}",
        root.display()
    );
    Ok(root)
}

fn queued_worker(thread_id: &str, owner: &str, root: PathBuf) -> WorkerSnapshot {
    WorkerSnapshot {
        thread_id: thread_id.to_string(),
        owner_thread_id: owner.to_string(),
        root,
        status: WorkerStatus::Queued,
        queue_depth: 0,
        queue: Vec::new(),
        latest_final_text: None,
        last_error: None,
        mirror_url: None,
        mirror: None,
        current_tool: None,
        current_tool_input: None,
        seconds_since_last_activity: None,
        turn_elapsed_seconds: None,
        steers: Vec::new(),
    }
}

impl PlannedWorkers {
    /// The coordinator's worker control over `workers`, for tests of the
    /// thread-control tools; `steer_files` are the running turns that take
    /// steers.
    #[cfg(test)]
    pub(crate) fn for_test(
        workers: Vec<WorkerSnapshot>,
        steer_files: std::collections::HashMap<String, PathBuf>,
    ) -> Arc<dyn WorkerControl> {
        Self::for_test_with_origin(workers, steer_files, None)
    }

    /// [`Self::for_test`] for a turn of `origin`.
    #[cfg(test)]
    pub(crate) fn for_test_with_origin(
        workers: Vec<WorkerSnapshot>,
        steer_files: std::collections::HashMap<String, PathBuf>,
        origin: Option<super::peers::TurnOrigin>,
    ) -> Arc<Self> {
        let mut planned = Planned::new(workers, Vec::new(), std::collections::HashMap::new(), 1);
        planned.steer_files = steer_files;
        planned.origin = origin;
        Arc::new(Self {
            state: Mutex::new(planned),
        })
    }

    /// The effects planned so far, for tests.
    #[cfg(test)]
    pub(crate) fn effects_json(&self) -> Value {
        json!(self.lock().effects)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Planned> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl WorkerControl for PlannedWorkers {
    fn create_worker(
        &self,
        owner_thread_id: &str,
        root: &Path,
        prompt: &str,
        title: Option<&str>,
        model: Option<String>,
        thinking_level: Option<ThinkingLevel>,
        subagent: Option<&str>,
    ) -> Result<String> {
        ensure!(!prompt.trim().is_empty(), "Worker prompt cannot be empty");
        let root = local_root(root)?;
        let thread_id = crate::core::workers::write_worker_thread(
            owner_thread_id,
            &root,
            title,
            model.as_deref(),
            thinking_level,
            subagent,
        )?;
        let exec_model = model.map(|model| {
            thinking_level.map_or_else(
                || model.clone(),
                |level| crate::models::format_model_thinking(&model, level),
            )
        });
        let mut planned = self.lock();
        planned.events.push(WorkerEvent::Created {
            owner_thread_id: owner_thread_id.to_string(),
            worker_thread_id: thread_id.clone(),
        });
        let id = planned.next_id();
        let first = QueuedPrompt {
            id,
            text: prompt.to_string(),
            requester_thread_id: owner_thread_id.to_string(),
            steer_id: None,
        };
        planned.add(&thread_id, owner_thread_id, root, first, exec_model);
        Ok(thread_id)
    }

    fn snapshot(&self, worker_thread_id: &str) -> Option<WorkerSnapshot> {
        self.lock().managed(worker_thread_id).cloned()
    }

    fn list_for_owner(&self, owner_thread_id: &str) -> Vec<WorkerSnapshot> {
        self.lock()
            .workers
            .iter()
            .filter(|worker| worker.owner_thread_id == owner_thread_id)
            .cloned()
            .collect()
    }

    fn send_message(
        &self,
        owner_thread_id: &str,
        worker_thread_id: &str,
        message: &str,
    ) -> Result<WorkerSnapshot> {
        ensure!(!message.trim().is_empty(), "Worker message cannot be empty");
        let mut planned = self.lock();
        planned.prompted(worker_thread_id, message);
        if planned.managed(worker_thread_id).is_none() {
            return planned.attach(owner_thread_id, worker_thread_id, message, None);
        }
        planned.enqueue(owner_thread_id, worker_thread_id, message, None);
        Ok(planned.managed(worker_thread_id).cloned().expect("managed"))
    }

    fn steer(
        &self,
        owner_thread_id: &str,
        worker_thread_id: &str,
        message: &str,
    ) -> Result<(SteerOutcome, WorkerSnapshot)> {
        ensure!(!message.trim().is_empty(), "Worker message cannot be empty");
        let mut planned = self.lock();
        planned.prompted(worker_thread_id, message);
        let steer_id = planned.next_id();
        let Some(worker) = planned.managed(worker_thread_id) else {
            let snapshot =
                planned.attach(owner_thread_id, worker_thread_id, message, Some(steer_id))?;
            let prompt_id = snapshot.queue.last().map_or(0, |prompt| prompt.id);
            let reason = SteerQueueReason::NotManaged;
            return Ok((
                SteerOutcome::Queued {
                    steer_id,
                    prompt_id,
                    reason,
                },
                snapshot,
            ));
        };
        // The rules for a local worker: the caller owns the worker from now on,
        // whatever happens next; a running turn whose steer file is open
        // takes the steer at its next safe point; otherwise it is queued.
        let running = worker.status == WorkerStatus::Running;
        planned
            .worker(worker_thread_id)
            .expect("managed")
            .owner_thread_id = owner_thread_id.to_string();
        planned.touched.push(worker_thread_id.to_string());
        let reason = if !running {
            SteerQueueReason::NotRunning
        } else if planned.cancelling.iter().any(|id| id == worker_thread_id) {
            SteerQueueReason::Cancelling
        } else if let Some(path) = planned.steer_files.get(worker_thread_id).cloned() {
            if let Err(err) = crate::core::steer::append_steer_line(&path, steer_id, message) {
                planned.effects.push(Effect::CloseSteer {
                    thread_id: worker_thread_id.to_string(),
                });
                return Err(anyhow::Error::new(err)
                    .context("Failed to write the steer for the running turn"));
            }
            planned.effects.push(Effect::SteerPending {
                thread_id: worker_thread_id.to_string(),
                steer_id,
                text: message.to_string(),
                requester_thread_id: owner_thread_id.to_string(),
            });
            let worker = planned.worker(worker_thread_id).expect("managed");
            worker.owner_thread_id = owner_thread_id.to_string();
            record_receipt(
                worker,
                SteerReceipt {
                    steer_id,
                    state: SteerState::Pending,
                    prompt_id: None,
                    reason: None,
                },
            );
            return Ok((SteerOutcome::InTurn { steer_id }, worker.clone()));
        } else {
            SteerQueueReason::SteerClosed
        };
        let prompt_id = planned.enqueue(owner_thread_id, worker_thread_id, message, Some(steer_id));
        let worker = planned.worker(worker_thread_id).expect("managed");
        record_receipt(
            worker,
            SteerReceipt {
                steer_id,
                state: SteerState::Queued,
                prompt_id: Some(prompt_id),
                reason: Some(reason),
            },
        );
        Ok((
            SteerOutcome::Queued {
                steer_id,
                prompt_id,
                reason,
            },
            worker.clone(),
        ))
    }

    fn update_title(&self, thread_id: &str, title: &str) -> Result<Option<String>> {
        if let Some(worker) = self.lock().managed(thread_id) {
            ensure!(
                worker.status != WorkerStatus::Running,
                "Worker '{thread_id}' is running; retry the title update when it is idle"
            );
        }
        crate::core::thread_persistence::set_thread_title(thread_id, Some(title.to_string()))
    }

    fn remove_queued_prompt(
        &self,
        worker_thread_id: &str,
        prompt_id: u64,
    ) -> Result<(QueuedPrompt, WorkerSnapshot)> {
        let mut planned = self.lock();
        if planned.managed(worker_thread_id).is_none() {
            bail!("Worker '{worker_thread_id}' is not managed");
        }
        let worker = planned.worker(worker_thread_id).expect("managed");
        let Some(index) = worker.queue.iter().position(|p| p.id == prompt_id) else {
            bail!(
                "Worker '{worker_thread_id}' has no queued prompt {prompt_id}; it may already be running or finished"
            );
        };
        let prompt = worker.queue.remove(index);
        worker.queue_depth = worker.queue.len();
        if let Some(steer_id) = prompt.steer_id {
            record_receipt(
                worker,
                SteerReceipt {
                    steer_id,
                    state: SteerState::Discarded,
                    prompt_id: Some(prompt.id),
                    reason: None,
                },
            );
        }
        let snapshot = worker.clone();
        planned.queue_changed(worker_thread_id);
        Ok((prompt, snapshot))
    }

    fn cancel(&self, worker_thread_id: &str) -> Result<WorkerSnapshot> {
        let mut planned = self.lock();
        if planned.managed(worker_thread_id).is_none() {
            bail!("Worker '{worker_thread_id}' is not managed");
        }
        let worker = planned.worker(worker_thread_id).expect("managed");
        let cleared: Vec<QueuedPrompt> = std::mem::take(&mut worker.queue);
        worker.queue_depth = 0;
        for steer_id in cleared.iter().filter_map(|prompt| prompt.steer_id) {
            record_receipt(
                worker,
                SteerReceipt {
                    steer_id,
                    state: SteerState::Discarded,
                    prompt_id: None,
                    reason: None,
                },
            );
        }
        let running = worker.status == WorkerStatus::Running;
        if !running {
            worker.status = WorkerStatus::Cancelled;
        }
        let snapshot = worker.clone();
        if running {
            // Status flips to cancelled when the run returns.
            planned.effects.push(Effect::Stop {
                thread_id: worker_thread_id.to_string(),
            });
        }
        planned.queue_changed(worker_thread_id);
        Ok(snapshot)
    }

    fn turn_origin(&self) -> Option<super::peers::TurnOrigin> {
        self.lock().origin.clone()
    }

    fn queue_peer_message(&self, message: crate::tools::orchestrator::PeerMessage) -> Result<()> {
        ensure!(
            !message.message.trim().is_empty(),
            "The message cannot be empty"
        );
        self.lock().effects.push(Effect::PeerMessage(message));
        Ok(())
    }
}

impl PlannedWorkers {
    /// A message typed in the worker's mirror topic: no `prompted` event (the
    /// user's message is already in the topic).
    fn enqueue_from_topic(&self, worker_thread_id: &str, message: &str) -> Result<WorkerSnapshot> {
        ensure!(!message.trim().is_empty(), "Worker message cannot be empty");
        let mut planned = self.lock();
        let Some(owner) = planned
            .managed(worker_thread_id)
            .map(|worker| worker.owner_thread_id.clone())
        else {
            return planned.attach(worker_thread_id, worker_thread_id, message, None);
        };
        planned.enqueue(&owner, worker_thread_id, message, None);
        Ok(planned.managed(worker_thread_id).cloned().expect("managed"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The requests that decide on a coordinator's workers run only with
    /// this build's worker exec contract: none or another number is an
    /// error answer before anything runs (the thread is never loaded).
    #[tokio::test]
    async fn worker_decisions_need_this_builds_worker_exec() {
        let control = json!({"op": "coordinator_thread_control", "owner_thread_id": "no-such-thread",
            "config_root": "/nonexistent", "tool": "Create_Thread", "input": {}, "next_prompt_id": 1})
        .to_string();
        let cancel = json!({"op": "coordinator_worker_control", "action": "cancel",
            "worker_thread_id": "w", "next_prompt_id": 1})
        .to_string();
        for line in [&control, &cancel] {
            for version in [None, Some(WORKER_EXEC + 1)] {
                let reply = answer(line, version).await.expect("a coordinator op");
                assert_eq!(reply["reply"], "error", "{reply}");
                assert!(
                    reply["message"].as_str().unwrap().contains("worker exec"),
                    "{reply}"
                );
            }
        }
        assert!(check_worker_exec(Some(WORKER_EXEC)).is_ok());
    }
}
