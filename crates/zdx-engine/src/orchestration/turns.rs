//! One turn of an ordinary or persistent-profile thread, run by
//! `zdx engine chat-turn` for the Go coordinator ([`super::child_turn`]).
//! Also what a thread is opened with, and a persistent-profile turn's thread
//! controls ([`ThreadControlScope`]).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use tokio_util::sync::CancellationToken;

use super::prompt::{OrdinaryLayer, prepare_turn, turn_config};
use super::protocol::{ErrorCode, Route};
use super::thread_ops::{coded, validate_thread_id};
use super::updates::{InputImage, record_user_input};
use crate::config::{Config, TextVerbosity, paths};
use crate::core::agent::{
    self, AgentEventRx, AgentEventTx, AgentOptions, ToolConfig, ToolSelection, create_event_channel,
};
use crate::core::events::{AgentEvent, ErrorKind, ToolOutput, TurnStatus};
use crate::core::steer::SteerFile;
use crate::core::thread_lease::ThreadRunLease;
use crate::core::thread_persistence::{self, Thread};
use crate::core::workers::WorkerSnapshot;
use crate::subagents::{self, ORCHESTRATOR_SUBAGENT_NAME};
use crate::tools::ToolRegistry;

/// `activity_kind` of turns run here. The agent loop refuses turns on a
/// persistent-profile thread from any other run, so this service is the one
/// writer of those threads.
pub const ACTIVITY_KIND: &str = "orchestrator";
/// Surface and activity kind of an interactive terminal chat's turns
/// ([`Submit::chat`](super::protocol::Submit::chat)).
pub const CHAT_ACTIVITY_KIND: &str = "chat";
/// Surface and activity kind of zdit's chat turns
/// ([`Submit::zdit`](super::protocol::Submit::zdit)).
pub const ZDIT_ACTIVITY_KIND: &str = "zdit";

/// The client an unrouted ordinary turn is for, from its submit
/// ([`Submit::chat`](super::protocol::Submit::chat),
/// [`Submit::zdit`](super::protocol::Submit::zdit)); it picks the instruction
/// layer and the surface. A routed turn is the bot's whatever this says.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrdinaryClient {
    /// No interactive client: the non-interactive layer.
    #[default]
    Service,
    /// The terminal chat.
    Chat,
    /// zdit's chat pane.
    Zdit,
}

/// Opens (or creates) an ordinary agent thread and returns its id. A new
/// thread is written with its root (and `model`), so it groups by project and
/// no submit of another kind can claim the id.
/// Opens an ordinary thread for a submit, creating it (with `model`) when
/// it does not exist.
///
/// # Errors
/// `conflict` for a persistent-profile thread or a lease another run
/// holds while it is created; `invalid` for a model on an existing thread
/// or an undefined mode.
pub fn open_ordinary_thread(
    thread_id: Option<&str>,
    root: &Path,
    model: Option<&str>,
) -> Result<String> {
    if let Some(id) = thread_id {
        validate_thread_id(id)?;
        if thread_persistence::thread_exists(id) {
            if let Some(profile) = thread_persistence::read_persistent_profile(id)? {
                return Err(coded(
                    ErrorCode::Conflict,
                    format!(
                        "thread '{id}' runs the '{profile}' persistent profile; submit it without `ordinary`"
                    ),
                ));
            }
            if model.is_some() {
                return Err(coded(
                    ErrorCode::Invalid,
                    format!("--model applies only when a thread is created; thread '{id}' exists"),
                ));
            }
            return Ok(id.to_string());
        }
    }
    if let Some(model) = model {
        check_new_thread_model(root, model)?;
    }
    let _lease = thread_id.map(lease_for_create).transpose()?;
    let mut thread = match thread_id {
        Some(id) => Thread::with_id(id.to_string())?,
        None => Thread::new_with_root(root)?,
    };
    thread.set_root_path(root)?;
    if let Some(model) = model {
        thread.set_model_override(Some(model.to_string()))?;
    }
    Ok(thread.id.clone())
}

/// Opens (or creates) a persistent-profile thread and returns its id.
/// Opens (or creates) a persistent-profile thread and returns its id: an
/// existing one must run `profile` (when given) and takes no `model`; a new
/// one is written with its root, its profile (default `orchestrator`), and
/// `model`. A Go coordinator opens its profile threads with this
/// (`zdx engine thread-op`).
///
/// # Errors
/// When the id is invalid, the thread is of another kind, or the profile
/// cannot run.
pub fn open_profile_thread(
    thread_id: Option<&str>,
    root: &Path,
    profile: Option<&str>,
    model: Option<&str>,
) -> Result<String> {
    if let Some(id) = thread_id {
        validate_thread_id(id)?;
        if thread_persistence::thread_exists(id) {
            let existing = thread_persistence::read_persistent_profile(id)?.ok_or_else(|| {
                coded(
                    ErrorCode::Conflict,
                    format!("thread '{id}' is not a persistent-profile (orchestrator) thread"),
                )
            })?;
            if let Some(requested) = profile
                && requested != existing
            {
                bail!("thread '{id}' runs profile '{existing}', not '{requested}'");
            }
            if model.is_some() {
                bail!("--model applies only when a thread is created; thread '{id}' exists");
            }
            return Ok(id.to_string());
        }
    }

    let profile = profile.unwrap_or(ORCHESTRATOR_SUBAGENT_NAME);
    // Fail before anything is written when the profile cannot run.
    subagents::load_persistent_profile(root, profile)?;
    if let Some(model) = model {
        check_new_thread_model(root, model)?;
    }
    let _lease = thread_id.map(lease_for_create).transpose()?;
    let mut thread = match thread_id {
        Some(id) => Thread::with_id(id.to_string())?,
        None => Thread::new_with_root(root)?,
    };
    thread.set_persistent_profile(profile)?;
    thread.set_root_path(root)?;
    if let Some(model) = model {
        thread.set_model_override(Some(model.to_string()))?;
    }
    Ok(thread.id.clone())
}

/// Refuses a new thread's model before anything is written, instead of
/// failing every later turn: a mode the thread's root does not define, or
/// the removed `@fast` modifier (`invalid`).
fn check_new_thread_model(root: &Path, model: &str) -> Result<()> {
    if crate::config::mode_ref_name(model).is_some() {
        let mut config = load_config(root)?;
        return config
            .apply_model_selection(model)
            .map_err(|err| match err {
                crate::config::ModelSelectionError::RemovedFastModifier(message) => {
                    coded(ErrorCode::Invalid, message)
                }
                err @ crate::config::ModelSelectionError::UnknownMode(_) => anyhow::Error::new(err),
            });
    }
    crate::models::reject_removed_fast_modifier(model)
        .map_err(|message| coded(ErrorCode::Invalid, message))
}

/// The run lease while a new thread with a chosen id is created, so its
/// first write cannot interleave with another run creating it. `conflict`
/// when another holder has it.
pub(super) fn lease_for_create(thread_id: &str) -> Result<Option<ThreadRunLease>> {
    if ThreadRunLease::held_here(thread_id) {
        return Ok(None);
    }
    ThreadRunLease::try_acquire(thread_id)
        .map(Some)
        .map_err(|err| {
            if crate::core::thread_lease::is_busy(&err) {
                coded(ErrorCode::Conflict, err.to_string())
            } else {
                err
            }
        })
}

pub(super) fn load_config(root: &Path) -> Result<Config> {
    Config::load_layered(&paths::config_layer_paths_for(root)).context("load config")
}

pub(super) fn failed(message: String) -> AgentEvent {
    AgentEvent::TurnFinished {
        status: TurnStatus::Failed {
            kind: ErrorKind::Internal,
            message,
            details: None,
        },
        final_text: String::new(),
        messages: Vec::new(),
        prior_message_count: 0,
    }
}

/// One persistent-profile turn, in whichever process runs it: the engine
/// service itself, or `zdx engine chat-turn` for a Go coordinator
/// ([`super::child_turn`]), whose `registry` passes thread-control calls to
/// the coordinator.
pub struct ProfileTurn {
    pub thread_id: String,
    pub config_root: PathBuf,
    pub route: Option<Route>,
    pub text: String,
    pub images: Vec<InputImage>,
    pub events: AgentEventTx,
    pub cancel: CancellationToken,
    /// Builtins with the thread-control tools of the process that runs it.
    pub registry: ToolRegistry,
    /// The thread's workers as the service held them when the turn started.
    pub workers: Vec<WorkerSnapshot>,
    /// The thread controls the model is offered, when not every one of the
    /// profile's (a Go coordinator's).
    pub thread_controls: Option<Vec<String>>,
    pub steer: Arc<SteerFile>,
    pub run_lease: Option<Arc<ThreadRunLease>>,
}

/// Prepares, runs, and persists one persistent-profile turn; resolves once
/// it is on disk.
pub async fn run_profile(turn: ProfileTurn) {
    let ProfileTurn {
        thread_id,
        config_root,
        route,
        text,
        images,
        events,
        cancel,
        registry,
        workers,
        thread_controls,
        steer,
        run_lease,
    } = turn;
    let prepared = match prepare_profile_turn(
        &thread_id,
        &config_root,
        route,
        text,
        &images,
        &workers,
        run_lease,
    ) {
        Ok(prepared) => prepared,
        Err(err) => {
            tracing::error!(thread = %thread_id, err = %format!("{err:#}"), "Failed to prepare orchestrator turn");
            let _ = events.send(Arc::new(failed(format!("{err:#}"))));
            return;
        }
    };
    let ReadyTurn {
        run_lease,
        config,
        run_root,
        system_prompt,
        mut tools,
        allowed_subagents,
        skill_scope,
        thread,
        messages,
    } = prepared;
    if let Some(served) = &thread_controls {
        // A thread control the coordinator does not serve is not offered.
        tools.retain(|tool| {
            !crate::tools::orchestrator::is_thread_control(tool)
                || served.iter().any(|name| name.eq_ignore_ascii_case(tool))
        });
    }

    let options = AgentOptions {
        conversation_id: None,
        root: run_root,
        tool_config: ToolConfig {
            registry,
            selection: ToolSelection::Explicit(tools),
            allowed_subagents,
            background_commands: true,
            skill_scope,
        },
        surface: Some(
            if route.is_some() {
                "telegram"
            } else {
                "orchestrator"
            }
            .to_string(),
        ),
        text_verbosity: route.map(|_| TextVerbosity::Low),
        activity_kind: Some(ACTIVITY_KIND.to_string()),
        activity_parent_thread_id: None,
        activity_subagent_name: None,
        tool_timeout: None,
        steer: Some(steer),
        run_lease: Some(run_lease),
        helper_prompt_parts: None,
        stop_at_tool_calls: false,
        eval_input: None,
    };
    run_and_persist(
        &thread_id,
        thread,
        messages,
        &config,
        &options,
        Some(&system_prompt),
        events,
        cancel,
    )
    .await;
}

/// Runs the agent and resolves once every event of the turn is persisted.
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_and_persist(
    thread_id: &str,
    thread: Thread,
    messages: Vec<crate::providers::ChatMessage>,
    config: &Config,
    options: &AgentOptions,
    system_prompt: Option<&str>,
    events: AgentEventTx,
    cancel: CancellationToken,
) {
    let (agent_tx, agent_rx) = create_event_channel();
    let (persist_tx, persist_rx): (AgentEventTx, AgentEventRx) = create_event_channel();
    let broadcaster = agent::spawn_broadcaster(agent_rx, vec![events, persist_tx]);
    let persist = thread_persistence::spawn_thread_persist_task(thread, persist_rx);
    let _ = agent::run_turn_with_cancel(
        messages,
        config,
        options,
        system_prompt,
        Some(thread_id),
        agent_tx,
        Some(cancel),
    )
    .await;
    let _ = broadcaster.await;
    if let Err(err) = persist.await {
        tracing::warn!(thread = %thread_id, %err, "Thread persistence task failed");
    }
}

/// One ordinary turn, in whichever process runs it: the engine service
/// itself, or `zdx engine chat-turn` for a Go coordinator
/// ([`super::child_turn`]).
pub struct OrdinaryTurn {
    pub thread_id: String,
    pub client: OrdinaryClient,
    pub rerun: bool,
    pub config_root: PathBuf,
    pub route: Option<Route>,
    pub text: String,
    pub images: Vec<InputImage>,
    /// Agent events of the turn, the last one `TurnFinished`; the turn is
    /// on disk once this returns.
    pub events: AgentEventTx,
    pub cancel: CancellationToken,
    pub steer: Arc<SteerFile>,
    pub run_lease: Option<Arc<ThreadRunLease>>,
}

/// Prepares, runs, and persists one ordinary turn; resolves once it is on
/// disk.
pub async fn run_ordinary(turn: OrdinaryTurn) {
    let OrdinaryTurn {
        thread_id,
        client,
        rerun,
        config_root,
        route,
        text,
        images,
        events,
        cancel,
        steer,
        run_lease,
    } = turn;
    let input = (!rerun).then_some((text, images.as_slice()));
    let layer = ordinary_layer(route.is_some(), client);
    let prepared = match prepare_ordinary_turn(&thread_id, &config_root, layer, input, run_lease) {
        Ok(prepared) => prepared,
        Err(err) => {
            tracing::error!(thread = %thread_id, err = %format!("{err:#}"), "Failed to prepare ordinary turn");
            let _ = events.send(Arc::new(failed(format!("{err:#}"))));
            return;
        }
    };
    // Routed turns are the bot's topics and keep its surface and activity
    // kind, chat and zdit turns their client's; others run as this
    // service's.
    let surface = match layer {
        OrdinaryLayer::Telegram => "telegram",
        OrdinaryLayer::Chat => CHAT_ACTIVITY_KIND,
        OrdinaryLayer::Zdit => ZDIT_ACTIVITY_KIND,
        OrdinaryLayer::Exec => ACTIVITY_KIND,
    };
    // A specialist worker thread keeps its subagent's tools, skills,
    // background policy, and reachable subagents on every surface.
    let tool_config = match &prepared.specialist {
        Some(definition) => ToolConfig::for_subagent(ToolRegistry::builtins(), definition),
        None => ToolConfig::new(ToolRegistry::builtins(), ToolSelection::default()),
    };
    let options = AgentOptions {
        conversation_id: None,
        root: prepared.run_root,
        tool_config,
        surface: Some(surface.to_string()),
        text_verbosity: route.map(|_| TextVerbosity::Low),
        activity_kind: Some(surface.to_string()),
        activity_parent_thread_id: None,
        activity_subagent_name: prepared
            .specialist
            .as_ref()
            .map(|definition| definition.name.clone()),
        tool_timeout: None,
        steer: Some(steer),
        run_lease: Some(prepared.run_lease),
        helper_prompt_parts: None,
        stop_at_tool_calls: false,
        eval_input: None,
    };
    run_and_persist(
        &thread_id,
        prepared.thread,
        prepared.messages,
        &prepared.config,
        &options,
        prepared.system_prompt.as_deref(),
        events,
        cancel,
    )
    .await;
}

pub(super) fn ordinary_layer(routed: bool, client: OrdinaryClient) -> OrdinaryLayer {
    match (routed, client) {
        (true, _) => OrdinaryLayer::Telegram,
        (false, OrdinaryClient::Chat) => OrdinaryLayer::Chat,
        (false, OrdinaryClient::Zdit) => OrdinaryLayer::Zdit,
        (false, OrdinaryClient::Service) => OrdinaryLayer::Exec,
    }
}

pub(super) struct ReadyOrdinaryTurn {
    run_lease: Arc<ThreadRunLease>,
    config: Config,
    run_root: PathBuf,
    system_prompt: Option<String>,
    /// The subagent a specialist worker thread runs as.
    specialist: Option<subagents::SubagentDefinition>,
    thread: Thread,
    messages: Vec<crate::providers::ChatMessage>,
}

/// `input` is the user message to record; `None` reruns the persisted
/// history (the last message stays the one answered).
pub(super) fn prepare_ordinary_turn(
    thread_id: &str,
    config_root: &Path,
    layer: OrdinaryLayer,
    input: Option<(String, &[InputImage])>,
    run_lease: Option<Arc<ThreadRunLease>>,
) -> Result<ReadyOrdinaryTurn> {
    let run_lease = lease_for_turn(thread_id, run_lease)?;
    let replay = thread_persistence::load_thread_replay(thread_id).context("load thread")?;
    let mut thread = Thread::with_id(thread_id.to_string()).context("open thread")?;
    let mut messages = replay.messages;
    let stored_root = thread_persistence::read_thread_root_path(thread_id)?.map(PathBuf::from);
    let run_root = stored_root
        .clone()
        .unwrap_or_else(|| config_root.to_path_buf());

    let prepared = (|| {
        if let Some(profile) = thread_persistence::read_persistent_profile(thread_id)? {
            bail!(
                "thread '{thread_id}' runs the '{profile}' persistent profile, not as an ordinary thread"
            );
        }
        // A specialist worker thread runs as its subagent here too, as
        // every `zdx exec` of it does; a name that no longer resolves fails
        // the turn.
        let specialist = subagents::thread_worker_subagent(thread_id, &run_root)?;
        let mut config = load_config(config_root)?;
        // A thread stored in another project than the submitting root keeps
        // the modes of the root it runs in.
        if stored_root.is_some() {
            config.use_modes_of(config_root, &run_root)?;
        }
        if let Some(definition) = &specialist {
            subagents::apply_persistent_profile_model(&mut config, definition)?;
        }
        config
            .apply_thread_model_override(
                thread_persistence::read_thread_model_override(thread_id)?.as_deref(),
                thread_persistence::read_thread_thinking_override(thread_id)?,
            )
            .context("This topic's model selection cannot run; pick another with /model")?;
        // Tools get the run's ZDX_* values from their context; never the
        // process environment, which concurrent turns share.
        let _ = crate::skills::ensure_bundled_skills_materialized();
        let prompt = match &specialist {
            Some(definition) => {
                super::prompt::prepare_specialist_turn(&config, &run_root, definition, layer)?
            }
            None => super::prompt::prepare_ordinary_turn(&config, &run_root, layer)?,
        };
        Ok((config, prompt, specialist))
    })();
    if stored_root.is_none() {
        thread.set_root_path(&run_root)?;
    }
    // Recorded even when preparation failed, next to the error.
    if let Some((text, images)) = input {
        record_user_input(
            &mut thread,
            &mut messages,
            text,
            images,
            prepared
                .as_ref()
                .ok()
                .and_then(|(_, prompt, _)| prompt.runtime_context.as_ref()),
            replay.trailing_note.as_deref(),
            None,
        )?;
    }
    if let Err(err) = &prepared {
        record_failure(&mut thread, err);
    }
    let (config, prompt, specialist) = prepared?;
    Ok(ReadyOrdinaryTurn {
        run_lease,
        config,
        run_root,
        system_prompt: prompt.system_prompt,
        specialist,
        thread,
        messages,
    })
}

/// Saves why a turn that could not start failed, as the agent's own
/// failures are saved (a `turn_failed` notice).
pub(super) fn record_failure(thread: &mut Thread, err: &anyhow::Error) {
    let notice = thread_persistence::ThreadEvent::turn_failed(&format!("{err:#}"));
    if let Err(write_err) = thread.append(&notice) {
        tracing::warn!(thread = %thread.id, err = %format!("{write_err:#}"), "Failed to save the turn failure");
    }
}

/// The drain's lease for this thread, else a lease of the turn's own: this
/// service's turn is the thread's only writer from before the user message
/// is recorded until the turn is persisted.
pub(super) fn lease_for_turn(
    thread_id: &str,
    held: Option<Arc<ThreadRunLease>>,
) -> Result<Arc<ThreadRunLease>> {
    match held.filter(|lease| lease.thread_id() == thread_id) {
        Some(lease) => Ok(lease),
        None => Ok(Arc::new(ThreadRunLease::try_acquire(thread_id)?)),
    }
}

pub(super) struct ReadyTurn {
    run_lease: Arc<ThreadRunLease>,
    config: Config,
    run_root: PathBuf,
    system_prompt: String,
    tools: Vec<String>,
    allowed_subagents: Option<Vec<String>>,
    skill_scope: crate::skills::SkillScope,
    thread: Thread,
    pub(super) messages: Vec<crate::providers::ChatMessage>,
}

/// A persistent-profile turn's config and profile, as the turn loads them.
pub(super) fn profile_turn_config(
    thread_id: &str,
    config_root: &Path,
    run_root: &Path,
) -> Result<(Config, subagents::SubagentDefinition)> {
    let profile = thread_persistence::read_persistent_profile(thread_id)?
        .context("thread has no persistent profile")?;
    let definition = subagents::load_persistent_profile(run_root, &profile)?;
    // Modes mean what the thread's own run root defines, whichever root
    // submitted this turn.
    let mut config = load_config(config_root)?;
    config.use_modes_of(config_root, run_root)?;
    let config = turn_config(
        config,
        &definition,
        thread_persistence::read_thread_model_override(thread_id)?.as_deref(),
        thread_persistence::read_thread_thinking_override(thread_id)?,
    )?;
    Ok((config, definition))
}

/// What a persistent-profile turn the service runs in a child may do with
/// the service's workers: the thread-control tools of its profile, as its
/// thread, with the turn's config. Everything comes from the service's own
/// view of the thread, never from the child.
pub struct ThreadControlScope {
    pub thread_id: String,
    pub allowed: Vec<String>,
    pub ctx: crate::tools::ToolContext,
}

impl ThreadControlScope {
    /// The scope of `thread_id`'s persistent-profile turn.
    ///
    /// # Errors
    /// When the thread's profile or config cannot be loaded.
    pub fn load(thread_id: &str, config_root: &Path) -> Result<Self> {
        let run_root = thread_persistence::read_thread_root_path(thread_id)?
            .map_or_else(|| config_root.to_path_buf(), PathBuf::from);
        let (config, definition) = profile_turn_config(thread_id, config_root, &run_root)?;
        let ctx = crate::tools::ToolContext::new(run_root.canonicalize().unwrap_or(run_root), None)
            .with_current_thread_id(Some(thread_id))
            .with_config(&config);
        Ok(Self {
            thread_id: thread_id.to_string(),
            allowed: definition.tools.unwrap_or_default(),
            ctx,
        })
    }

    /// Whether the thread's profile has `tool`.
    #[must_use]
    pub fn allows(&self, tool: &str) -> bool {
        self.allowed
            .iter()
            .any(|name| name.eq_ignore_ascii_case(tool))
    }

    /// Runs `tool` for this scope's thread with a coordinator's `control`
    /// (only the tools it serves), or refuses it when it is not a
    /// thread-control tool of the profile.
    pub async fn call_control(
        &self,
        control: Arc<dyn crate::tools::orchestrator::WorkerControl>,
        tool: &str,
        input: &serde_json::Value,
    ) -> ToolOutput {
        if !self.allows(tool) || !crate::tools::orchestrator::is_thread_control(tool) {
            return ToolOutput::failure(
                "tool_not_allowed",
                format!(
                    "`{tool}` is not a thread-control tool of thread '{}'",
                    self.thread_id
                ),
                None,
            );
        }
        crate::tools::orchestrator::run_with_control(control, tool, input, &self.ctx).await
    }
}

pub(super) fn prepare_profile_turn(
    thread_id: &str,
    config_root: &Path,
    route: Option<Route>,
    text: String,
    images: &[InputImage],
    workers: &[WorkerSnapshot],
    run_lease: Option<Arc<ThreadRunLease>>,
) -> Result<ReadyTurn> {
    let run_lease = lease_for_turn(thread_id, run_lease)?;
    let replay = thread_persistence::load_thread_replay(thread_id).context("load thread")?;
    let mut thread = Thread::with_id(thread_id.to_string()).context("open thread")?;
    let mut messages = replay.messages;
    let stored_root = thread_persistence::read_thread_root_path(thread_id)?.map(PathBuf::from);
    let run_root = stored_root
        .clone()
        .unwrap_or_else(|| config_root.to_path_buf());

    let prepared = (|| {
        let (config, definition) = profile_turn_config(thread_id, config_root, &run_root)?;
        // Tools get the run's ZDX_* values from their context; never the
        // process environment, which concurrent turns share.
        let _ = crate::skills::ensure_bundled_skills_materialized();
        prepare_turn(&config, &run_root, &definition, route)
    })();
    if stored_root.is_none() {
        thread.set_root_path(&run_root)?;
    }
    // A turn that can start workers sees their live status with its input,
    // so it never answers from an older tool result. The note is saved with
    // the message: later turns send the same bytes, so the provider's prompt
    // cache still matches this turn's prefix.
    let live_workers = prepared
        .as_ref()
        .ok()
        .filter(|prepared| {
            prepared
                .tools
                .iter()
                .any(|tool| tool.eq_ignore_ascii_case("create_thread"))
        })
        .map(|_| {
            super::prompt::live_workers_note(
                workers,
                |id| thread_persistence::read_thread_title(id).ok().flatten(),
                &chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
            )
        });
    // A turn that can message other orchestrators sees its /handoff peers
    // next to the worker list, saved with the message the same way.
    let peers = prepared
        .as_ref()
        .ok()
        .filter(|prepared| {
            prepared
                .tools
                .iter()
                .any(|tool| tool.eq_ignore_ascii_case("send_orchestrator_message"))
        })
        .and_then(|_| super::peers::peers_note(&super::peers::handoff_peers(thread_id)));
    let input_note = match (live_workers, peers) {
        (Some(workers), Some(peers)) => Some(format!("{workers}\n\n{peers}")),
        (workers, peers) => workers.or(peers),
    };
    // The input is recorded even when preparation failed, so the message is
    // in the transcript next to the error.
    record_user_input(
        &mut thread,
        &mut messages,
        text,
        images,
        prepared
            .as_ref()
            .ok()
            .and_then(|prepared| prepared.runtime_context.as_ref()),
        replay.trailing_note.as_deref(),
        input_note.as_deref(),
    )?;
    if let Err(err) = &prepared {
        record_failure(&mut thread, err);
    }
    let prepared = prepared?;
    Ok(ReadyTurn {
        run_lease,
        config: prepared.config,
        run_root,
        system_prompt: prepared.system_prompt,
        tools: prepared.tools,
        allowed_subagents: prepared.allowed_subagents,
        skill_scope: prepared.skill_scope,
        thread,
        messages,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::super::prompt::OrdinaryLayer;
    use super::*;
    use crate::core::thread_persistence::{self, Thread};
    use crate::core::workers::WorkerSnapshot;
    use crate::subagents::ORCHESTRATOR_SUBAGENT_NAME;

    /// An orchestrator turn sees its workers' live status with its input. The
    /// thread file keeps the list next to the pure user text, and replay
    /// rebuilds the exact message the turn sent, so a later turn's prefix
    /// matches this one for the provider's prompt cache.
    #[test]
    fn an_orchestrator_turn_saves_the_live_worker_list_it_sent() {
        let home = crate::test_support::temp_zdx_home();
        let root = home.path().join("root");
        std::fs::create_dir_all(&root).unwrap();
        let mut thread = Thread::with_id("orch".to_string()).unwrap();
        thread
            .set_persistent_profile(ORCHESTRATOR_SUBAGENT_NAME)
            .unwrap();
        let live = vec![WorkerSnapshot {
            thread_id: "w-live".to_string(),
            owner_thread_id: "orch".to_string(),
            root: root.clone(),
            status: crate::core::workers::WorkerStatus::Running,
            queue_depth: 0,
            queue: Vec::new(),
            latest_final_text: None,
            last_error: None,
            mirror_url: None,
            mirror: None,
            current_tool: Some("bash".to_string()),
            current_tool_input: None,
            seconds_since_last_activity: Some(3),
            turn_elapsed_seconds: Some(70),
            steers: Vec::new(),
        }];

        let ready = prepare_profile_turn(
            "orch",
            &root,
            None,
            "is it running?".into(),
            &[],
            &live,
            None,
        )
        .unwrap_or_else(|err| panic!("prepare: {err:#}"));

        let crate::providers::MessageContent::Blocks(blocks) =
            &ready.messages.last().expect("input").content
        else {
            panic!("the input carries the note as a second block");
        };
        let texts: Vec<&str> = blocks
            .iter()
            .filter_map(|block| match block {
                crate::providers::ChatContentBlock::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(texts[0], "is it running?");
        assert!(texts[1].starts_with("<live_workers>"), "{}", texts[1]);
        assert!(
            texts[1].contains("- `w-live`: running for 1m, running tool `bash`"),
            "{}",
            texts[1]
        );

        let recorded: Vec<(String, Option<String>)> = Thread::with_id("orch".to_string())
            .unwrap()
            .read_events()
            .unwrap()
            .into_iter()
            .filter_map(|event| match event {
                thread_persistence::ThreadEvent::Message {
                    role,
                    text,
                    input_note,
                    ..
                } if role == "user" => Some((text, input_note)),
                _ => None,
            })
            .collect();
        assert_eq!(
            recorded,
            [("is it running?".to_string(), Some(texts[1].to_string()))]
        );

        let replayed = thread_persistence::load_thread_replay("orch").expect("replay");
        let sent = ready.messages.last().expect("sent input");
        let saved = replayed.messages.last().expect("replayed input");
        assert_eq!(
            format!("{:?}", saved.with_runtime_context_projected()),
            format!("{:?}", sent.with_runtime_context_projected()),
        );
        assert!(!texts[1].contains("<orchestrator_peers>"), "{}", texts[1]);
    }

    /// An orchestrator with a /handoff peer in its chat sees it after the
    /// worker list, in the same saved note; both directions list it.
    #[test]
    fn an_orchestrator_turn_lists_its_handoff_peers() {
        let home = crate::test_support::temp_zdx_home();
        let root = home.path().join("root");
        std::fs::create_dir_all(&root).unwrap();
        let source = "telegram--1001234567890-topic-1";
        let child = "telegram--1001234567890-topic-2";
        Thread::with_id(source.to_string())
            .unwrap()
            .set_persistent_profile(ORCHESTRATOR_SUBAGENT_NAME)
            .unwrap();
        let mut handed = Thread::with_id(child.to_string()).unwrap();
        handed.set_handoff_from(Some(source.to_string()));
        handed
            .set_persistent_profile(ORCHESTRATOR_SUBAGENT_NAME)
            .unwrap();
        crate::core::thread_index::index_thread_meta_now(child).unwrap();

        for (thread_id, peer, relation) in [
            (source, child, "handed off from this thread"),
            (child, source, "this thread was handed off from it"),
        ] {
            prepare_profile_turn(thread_id, &root, None, "hi".into(), &[], &[], None)
                .unwrap_or_else(|err| panic!("prepare: {err:#}"));
            let note = Thread::with_id(thread_id.to_string())
                .unwrap()
                .read_events()
                .unwrap()
                .into_iter()
                .find_map(|event| match event {
                    thread_persistence::ThreadEvent::Message {
                        role, input_note, ..
                    } if role == "user" => input_note,
                    _ => None,
                })
                .expect("a saved note");
            let (workers, peers) = note.split_once("\n\n<orchestrator_peers>").expect(&note);
            assert!(workers.starts_with("<live_workers>"), "{note}");
            assert!(peers.contains(&format!("- `{peer}`: {relation}")), "{note}");
        }
    }

    /// A turn that cannot start keeps the message and saves why, after it.
    #[test]
    fn a_turn_that_cannot_start_saves_a_turn_failed_notice() {
        let home = crate::test_support::temp_zdx_home();
        let root = home.path().join("root");
        std::fs::create_dir_all(&root).unwrap();
        let mut thread = Thread::with_id("broken".to_string()).unwrap();
        thread
            .set_model_override(Some("mode:gone".to_string()))
            .unwrap();
        let err = prepare_ordinary_turn(
            "broken",
            &root,
            OrdinaryLayer::Exec,
            Some(("hello".to_string(), &[])),
            None,
        )
        .err()
        .expect("a mode that does not exist cannot run");
        let events = thread_persistence::Thread::with_id("broken".to_string())
            .unwrap()
            .read_events()
            .unwrap();
        let user = events
            .iter()
            .position(|event| matches!(event, thread_persistence::ThreadEvent::Message { role, .. } if role == "user"))
            .expect("the message is recorded");
        match &events[user + 1..] {
            [thread_persistence::ThreadEvent::Notice { kind, message, .. }] => {
                assert_eq!(*kind, zdx_types::NoticeKind::TurnFailed);
                assert_eq!(*message, format!("{err:#}"));
            }
            other => panic!("expected one notice after the message: {other:?}"),
        }
    }

    /// A runner turn's thread-control call (a Go coordinator's
    /// `coordinator_thread_control`) runs as the scope's thread, and only
    /// for the scope's profile tools: a tool the profile lacks, or one that
    /// is not a thread control, is refused and touches no worker.
    #[tokio::test]
    async fn thread_control_calls_run_as_the_scope_thread_and_only_its_tools() {
        let _home = crate::test_support::temp_zdx_home_in_env();
        let root = tempfile::tempdir().unwrap();
        let control = super::super::coordinator_ops::PlannedWorkers::for_test(
            Vec::new(),
            std::collections::HashMap::new(),
        );
        let scope = ThreadControlScope {
            thread_id: "owner-1".to_string(),
            allowed: vec!["create_thread".to_string(), "get_thread_status".to_string()],
            ctx: crate::tools::ToolContext::new(root.path().to_path_buf(), None)
                .with_current_thread_id(Some("owner-1")),
        };
        let create = serde_json::json!({"prompt": "do it", "root": root.path()});
        for tool in ["Bash", "Cancel_Thread", "Invoke_Subagent"] {
            let out = scope
                .call_control(Arc::clone(&control), tool, &create)
                .await;
            assert!(
                serde_json::to_string(&out)
                    .unwrap()
                    .contains("tool_not_allowed"),
                "{tool}: {out:?}"
            );
        }
        assert!(control.list_for_owner("owner-1").is_empty());

        let out = scope
            .call_control(Arc::clone(&control), "create_THREAD", &create)
            .await;
        assert!(out.is_ok(), "{out:?}");
        let owned = control.list_for_owner("owner-1");
        assert_eq!(owned.len(), 1, "created for the scope's thread");
        let status = scope
            .call_control(
                Arc::clone(&control),
                "Get_Thread_Status",
                &serde_json::json!({}),
            )
            .await;
        assert!(status.is_ok(), "{status:?}");
        assert!(control.list_for_owner("other").is_empty());
    }
}
