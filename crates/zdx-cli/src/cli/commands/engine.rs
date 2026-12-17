//! `zdx engine`: the command-line client of the engine service (`send`,
//! `status`, `cancel`), its launcher (`launch`), and the internal commands
//! the Go coordinator runs (`chat-turn`, `thread-op`). Thin wrappers over
//! `zdx_engine::orchestration`.

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use zdx_engine::core::interrupt;
use zdx_engine::orchestration::client::{EngineClient, ok};
use zdx_engine::orchestration::protocol::{
    Event, Follow, Reply, Request, Route, StatusReport, Submit,
};
use zdx_engine::orchestration::updates::InputImage;

/// `zdx engine chat-turn` (internal): one chat turn for a Go coordinator,
/// then its background commands (moved and `background: true`). Contract:
/// `zdx_engine::orchestration::child_turn`.
///
/// # Errors
/// When the lease or the input cannot be used, or the events cannot be
/// written.
pub async fn chat_turn(
    thread_id: String,
    input: PathBuf,
    steer_file: PathBuf,
    run_lease_fd: i32,
    protocol: u32,
) -> Result<()> {
    #[cfg(unix)]
    {
        let result = Box::pin(zdx_engine::orchestration::child_turn::serve_child_turn(
            zdx_engine::orchestration::child_turn::ChildTurnArgs {
                thread_id,
                input,
                steer_file,
                run_lease_fd,
                protocol,
            },
        ))
        .await;
        // Same rule as `zdx exec`: a command moved to the background belongs
        // to this process, which waits for it, on every exit path.
        zdx_engine::tools::background::drain_adopted_jobs().await;
        // Unlike `zdx exec`, also wait for `background: true` commands, so
        // their exits are recorded as when the engine service runs a turn.
        zdx_engine::tools::background::wait_detached_exits().await;
        result
    }
    #[cfg(not(unix))]
    {
        let _ = (thread_id, input, steer_file, run_lease_fd, protocol);
        bail!("chat turns for a coordinator need Unix")
    }
}

/// `zdx engine thread-op` (internal): one `catalog`, `update_thread`,
/// `reset_thread`, `set_chat_model`, `topic_start`, `btw_seed`, `generate`
/// (helper text through the chat root's helper models), thread view
/// (`thread_views`: `threads_list`, `thread_view`, `thread_trajectory`,
/// `thread_workers`; `thread_root`; `artifact_views` and `monitor_views`),
/// `resolve_thread`,
/// `compose_user_text`, `reply_parts`, a media operation, or
/// `record_delivery` request line on stdin, answered here as the engine
/// service answers it (the same functions), never through a running
/// service; prints the reply line, an `error` reply included. A
/// `reset_thread` takes the thread's run lease itself (`conflict` while any
/// run holds it); the coordinator refuses it first while it has work for
/// the thread, as the service does. A `record_delivery` writes the record to the
/// thread file; the coordinator checks the hold's turn and holder first, and
/// passes the thread's run lease (`run_lease_fd`, checked to be that
/// thread's) while it holds the thread for the delivery. `interrupted` writes
/// the record with its pending items `unknown`. Catalogs and views read as in the service, keeping the thread
/// index (a derived cache) in sync, so a thread written since is seen; they
/// write no thread. Views are built for `views_root` from files on disk,
/// with the live workers the request carries (`workers`: the coordinator's,
/// as `WorkerSnapshot`s; none without it), and the service's in-process view state (the usage
/// cache, the image-read permits, the artifact version hashes) starts empty
/// on each call: the coordinator holds the usage cache and the image-read
/// limit. An update makes a thread a persistent
/// profile only with this build's `worker_exec` (a coordinator that runs profile turns and their workers).
///
/// # Errors
/// When the protocol is not this build's or stdin cannot be read.
#[allow(clippy::too_many_lines)] // one match over the operations it answers
pub async fn thread_op(
    views_root: &Path,
    protocol: u32,
    run_lease_fd: Option<i32>,
    interrupted: bool,
    worker_exec: Option<u32>,
) -> Result<()> {
    use zdx_engine::orchestration::child_turn::CHILD_PROTOCOL;
    use zdx_engine::orchestration::protocol::{ErrorCode, Reply, Request};
    use zdx_engine::orchestration::views::{EngineViews, ViewRequest};
    use zdx_engine::orchestration::{catalog, helpers, thread_ops};

    anyhow::ensure!(
        protocol == CHILD_PROTOCOL,
        "this build speaks child protocol {CHILD_PROTOCOL}, the coordinator {protocol}"
    );
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .context("read the request")?;
    // A coordinator's live workers for the catalog and the thread views,
    // never part of the engine-service request itself (a coordinator's own
    // requests, such as a thread control, carry their `workers` as their own
    // field).
    let mut live_workers = None;
    if let Ok(mut request) = serde_json::from_str::<serde_json::Value>(&line)
        && matches!(
            request["op"].as_str(),
            Some("catalog" | "threads_list" | "thread_view" | "thread_workers")
        )
        && let Some(workers) = request.as_object_mut().and_then(|r| r.remove("workers"))
    {
        live_workers = Some(
            serde_json::from_value::<Vec<zdx_engine::core::workers::WorkerSnapshot>>(workers)
                .context("read the coordinator's workers")?,
        );
        line = request.to_string();
    }
    let views = || match live_workers.clone() {
        Some(workers) => EngineViews::provided(views_root.to_path_buf(), workers),
        None => EngineViews::local(views_root.to_path_buf()),
    };
    if serde_json::from_str::<serde_json::Value>(&line)
        .is_ok_and(|request| request["op"] == "coordinator_runner_ops")
    {
        println!(
            "{}",
            serde_json::json!({"reply": "runner_ops", "ops": THREAD_OP_ANSWERS})
        );
        return Ok(());
    }
    if let Some(reply) =
        zdx_engine::orchestration::coordinator_ops::answer(&line, worker_exec).await
    {
        println!("{}", serde_json::to_string(&reply)?);
        return Ok(());
    }
    let error = |code: ErrorCode, message: String| Reply::Error {
        message,
        code: Some(code),
    };
    let reply = match serde_json::from_str::<Request>(&line) {
        Ok(Request::Catalog(query)) => match catalog::catalog(query, live_workers.as_deref()) {
            Ok(body) => Reply::Catalog { body },
            Err(err) => coded_reply(&err),
        },
        // Only a coordinator that runs profile turns and their workers
        // (this build's worker exec) may make a thread a persistent profile.
        Ok(Request::UpdateThread(update))
            if update.persistent_profile.is_some()
                && worker_exec != Some(zdx_engine::orchestration::coordinator_ops::WORKER_EXEC) =>
        {
            error(
                ErrorCode::Invalid,
                "persistent profiles are not served here; this thread runs as an ordinary thread"
                    .to_string(),
            )
        }
        Ok(Request::UpdateThread(update)) => match thread_ops::update_thread(&update) {
            Ok(updated) => Reply::ThreadUpdated(updated),
            Err(err) => coded_reply(&err),
        },
        Ok(Request::ResetThread { thread_id }) => {
            match tokio::task::spawn_blocking(move || thread_ops::reset_thread(&thread_id)).await {
                Ok(Ok(())) => Reply::Ok,
                Ok(Err(err)) => coded_reply(&err),
                Err(err) => coded_reply(&anyhow::anyhow!("reset thread: {err}")),
            }
        }
        Ok(Request::SetChatModel { root, model }) => {
            match tokio::task::spawn_blocking(move || catalog::set_chat_model(&root, &model)).await
            {
                Ok(Ok(selection)) => Reply::ChatModel { selection },
                Ok(Err(err)) => coded_reply(&err),
                Err(err) => coded_reply(&anyhow::anyhow!("set chat model: {err}")),
            }
        }
        Ok(Request::TopicStart(request)) => {
            match tokio::task::spawn_blocking(move || helpers::topic_start(&request)).await {
                Ok(Ok(reply)) => Reply::TopicStart(reply),
                Ok(Err(err)) => coded_reply(&err),
                Err(err) => coded_reply(&anyhow::anyhow!("topic start: {err}")),
            }
        }
        Ok(Request::Generate(request)) => match helpers::generate(request).await {
            Ok(text) => Reply::Generated { text },
            Err(err) => coded_reply(&err),
        },
        Ok(Request::BtwSeed {
            thread_id,
            question,
        }) => match helpers::btw_seed(&thread_id, &question) {
            Ok(text) => Reply::Text { text },
            Err(err) => coded_reply(&err),
        },
        Ok(Request::View(
            request @ (ViewRequest::ThreadsList { .. }
            | ViewRequest::ThreadView { .. }
            | ViewRequest::ThreadTrajectory { .. }
            | ViewRequest::ThreadWorkers { .. }
            | ViewRequest::ThreadContext { .. }
            | ViewRequest::ThreadRoot { .. }
            | ViewRequest::ArtifactsList { .. }
            | ViewRequest::ArtifactResolve { .. }
            | ViewRequest::ArtifactVersion { .. }
            | ViewRequest::ArtifactCanonical { .. }
            | ViewRequest::MonitorSnapshot
            | ViewRequest::ActiveAgents
            | ViewRequest::Workspaces
            | ViewRequest::UsageReport { .. }
            | ViewRequest::UsageRequest { .. }),
        )) => match views().view(request).await {
            Ok(output) => Reply::View(output),
            Err(err) => Reply::Error {
                message: err.message,
                code: Some(err.code),
            },
        },
        Ok(Request::ResolveThread { chat_id, topic_id }) => {
            match tokio::task::spawn_blocking(move || thread_ops::resolve_thread(chat_id, topic_id))
                .await
            {
                Ok(Ok(route)) => Reply::ThreadRoute(route),
                Ok(Err(err)) => coded_reply(&err),
                Err(err) => coded_reply(&anyhow::anyhow!("resolve thread: {err}")),
            }
        }
        Ok(Request::ComposeUserText(input)) => Reply::Text {
            text: zdx_engine::core::chat_turn::compose_user_text(&input),
        },
        Ok(Request::ReplyParts { final_text }) => {
            Reply::ReplyParts(zdx_engine::core::chat_turn::reply_parts(&final_text))
        }
        Ok(Request::PrepareImage { path }) => {
            zdx_engine::orchestration::media::prepare_image_reply(path).await
        }
        Ok(Request::TranscribeAudio {
            path,
            file_name,
            mime_type,
            root,
        }) => {
            zdx_engine::orchestration::media::transcribe_audio_reply(
                &path,
                &file_name,
                mime_type.as_deref(),
                &root,
            )
            .await
        }
        Ok(Request::RecordDelivery {
            thread_id, record, ..
        }) => match record_delivery(&thread_id, record, run_lease_fd, interrupted) {
            Ok(user_summary) => Reply::DeliveryRecorded { user_summary },
            Err(err) => coded_reply(&err),
        },
        Ok(_) => error(
            ErrorCode::Invalid,
            "thread-op answers catalog, update_thread, reset_thread, set_chat_model, \
             topic_start, btw_seed, generate, the thread views, thread_root, resolve_thread, \
             compose_user_text, reply_parts, prepare_image, transcribe_audio, \
             and record_delivery only"
                .to_string(),
        ),
        Err(err) => error(ErrorCode::Invalid, format!("parse the request: {err}")),
    };
    println!("{}", serde_json::to_string(&reply)?);
    Ok(())
}

/// The requests `thread-op` answers, as their `op` (engine-service ones,
/// and the coordinator's own that a relayed operation needs), in the
/// reply to `{"op":"coordinator_runner_ops"}` (no model call, no write). A
/// Go coordinator checks at start that its runner answers every operation
/// it relays, so it never reports a capability its runner refuses. Keep it
/// equal to the arms of [`thread_op`].
pub const THREAD_OP_ANSWERS: &[&str] = &[
    "catalog",
    "update_thread",
    "reset_thread",
    "set_chat_model",
    "topic_start",
    "btw_seed",
    "generate",
    "threads_list",
    "thread_view",
    "thread_trajectory",
    "thread_workers",
    "thread_context",
    "thread_root",
    "artifacts_list",
    "artifact_resolve",
    "artifact_version",
    "artifact_canonical",
    "monitor_snapshot",
    "active_agents",
    "workspaces",
    "usage_report",
    "usage_request",
    "resolve_thread",
    "compose_user_text",
    "reply_parts",
    "prepare_image",
    "transcribe_audio",
    "record_delivery",
    "coordinator_feedback_prepare",
    "coordinator_feedback_mark",
    "coordinator_open_ordinary_thread",
    "coordinator_last_user_message",
    "coordinator_service_config",
];

/// A coordinator's `record_delivery`, under the thread's run lease when it
/// passes one.
fn record_delivery(
    thread_id: &str,
    record: zdx_engine::core::delivery::DeliveryRecord,
    run_lease_fd: Option<i32>,
    interrupted: bool,
) -> Result<Option<String>> {
    #[cfg(unix)]
    let _lease = run_lease_fd
        .map(|fd| zdx_engine::core::thread_lease::ThreadRunLease::adopt_inherited(thread_id, fd))
        .transpose()?;
    #[cfg(not(unix))]
    anyhow::ensure!(run_lease_fd.is_none(), "run leases need Unix");
    let record = if interrupted {
        record.interrupted()
    } else {
        record
    };
    zdx_engine::orchestration::thread_ops::record_delivery(thread_id, record)
}

/// The reply the engine service sends for `err`: its code when it has one.
fn coded_reply(err: &anyhow::Error) -> zdx_engine::orchestration::protocol::Reply {
    zdx_engine::orchestration::protocol::Reply::Error {
        message: format!("{err:#}"),
        code: zdx_engine::orchestration::thread_ops::error_code(err),
    }
}

/// `zdx engine reconcile-turn` (internal): prints one
/// `{"reconciled": …}` line. Contract:
/// `zdx_engine::orchestration::child_turn::reconcile_turn`.
///
/// # Errors
/// When the lease or the input cannot be used, or the failure cannot be
/// saved.
pub fn reconcile_turn(
    thread_id: String,
    input: PathBuf,
    since_lines: usize,
    run_lease_fd: i32,
    protocol: u32,
) -> Result<()> {
    #[cfg(unix)]
    {
        let found = zdx_engine::orchestration::child_turn::reconcile_turn(
            &zdx_engine::orchestration::child_turn::ReconcileArgs {
                thread_id,
                input,
                since_lines,
                run_lease_fd,
                protocol,
            },
        )?;
        println!("{}", serde_json::json!({ "reconciled": found }));
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = (thread_id, input, since_lines, run_lease_fd, protocol);
        bail!("reconciling chat turns needs Unix")
    }
}

pub struct SendOptions<'a> {
    pub root: PathBuf,
    pub thread_id: Option<&'a str>,
    pub profile: Option<&'a str>,
    pub ordinary: bool,
    pub rerun: bool,
    pub route: Option<Route>,
    pub images: &'a [PathBuf],
    pub model: Option<&'a str>,
    pub prompt: String,
    pub wait: bool,
    pub delivery: zdx_engine::orchestration::protocol::Delivery,
}

/// Queues a message. Without `wait`, prints the receipt as one JSON object.
/// With `wait`, prints the receipt and then every event of the thread as
/// JSON lines until the thread settles; exits non-zero when the message was
/// dropped, its turn did not complete, or the service went away first. A
/// routed turn held for delivery is released at once: nothing here delivers.
///
/// # Errors
/// Returns an error when the service is unreachable or refuses the message.
pub async fn send(options: SendOptions<'_>) -> Result<()> {
    let root = options
        .root
        .canonicalize()
        .with_context(|| format!("resolve root {}", options.root.display()))?;
    let images = options
        .images
        .iter()
        .map(|path| InputImage::from_file(path))
        .collect::<Result<Vec<_>>>()?;
    let submit = Submit {
        thread_id: options.thread_id.map(str::to_string),
        root,
        profile: options.profile.map(str::to_string),
        ordinary: options.ordinary,
        rerun: options.rerun,
        chat: false,
        zdit: false,
        model: options.model.map(str::to_string),
        route: options.route,
        text: options.prompt,
        images,
        follow: if options.wait {
            Follow::Settled
        } else {
            Follow::None
        },
        delivery: options.delivery,
        replay: false,
    };
    let client = EngineClient::new();
    let mut stream = client.open(&Request::Submit(submit)).await?;
    let receipt = ok(stream
        .next()
        .await?
        .context("the engine service closed the connection")?)?;
    print_json(&receipt)?;
    if !options.wait {
        return Ok(());
    }
    // This connection owns the holds of its routed turns; it releases them.
    let holder = match &receipt {
        Reply::Submitted { holder, .. } => holder.clone(),
        _ => None,
    };

    let mut last_turn_ok = None;
    loop {
        let reply = tokio::select! {
            reply = stream.next() => reply?,
            () = interrupt::wait_for_interrupt() => {
                bail!("interrupted; the thread keeps running in the service");
            }
        };
        let Some(reply) = reply else {
            bail!("the engine service closed the connection before the thread settled");
        };
        print_json(&reply)?;
        let Reply::Event { event } = reply else {
            continue;
        };
        match event {
            Event::TurnEnded {
                thread_id,
                turn_id,
                held: true,
                ..
            } => {
                ok(client
                    .call(&Request::Release {
                        thread_id,
                        turn_id,
                        holder: holder.clone(),
                        force: holder.is_none(),
                    })
                    .await?)?;
            }
            Event::Agent {
                event: zdx_engine::core::events::AgentEvent::TurnFinished { status, .. },
                ..
            } => {
                last_turn_ok = Some(matches!(
                    status,
                    zdx_engine::core::events::TurnStatus::Completed
                ));
            }
            Event::InputsDropped { .. } => bail!("the message was dropped before it ran"),
            Event::Settled { .. } => break,
            _ => {}
        }
    }
    if last_turn_ok == Some(false) {
        bail!("the last turn did not complete");
    }
    Ok(())
}

/// Prints the service status: one thread or all of them.
///
/// # Errors
/// Returns an error when the service is unreachable.
pub async fn status(thread_id: Option<&str>, json: bool) -> Result<()> {
    let reply = ok(EngineClient::new()
        .call(&Request::Status {
            thread_id: thread_id.map(str::to_string),
        })
        .await?)?;
    let Reply::Status { report } = reply else {
        bail!("unexpected reply from the engine service");
    };
    if json {
        return print_json(&report);
    }
    print!("{}", format_status(&report));
    Ok(())
}

fn format_status(report: &StatusReport) -> String {
    use std::fmt::Write as _;

    let mut out = String::new();
    let _ = writeln!(
        out,
        "Settled: {}",
        if report.settled { "yes" } else { "no" }
    );
    if report.threads.is_empty() {
        out.push_str("No threads in this service run.\n");
    }
    for thread in &report.threads {
        let running = thread
            .workers
            .iter()
            .filter(|worker| !worker.is_idle())
            .count();
        let _ = writeln!(
            out,
            "{}  {}  profile={}  queued={}  workers={} ({} busy)  settled={}",
            thread.thread_id,
            serde_json::to_value(thread.state)
                .ok()
                .and_then(|value| value.as_str().map(str::to_string))
                .unwrap_or_default(),
            thread.profile.as_deref().unwrap_or("-"),
            thread.queued_inputs,
            thread.workers.len(),
            running,
            if thread.settled { "yes" } else { "no" },
        );
        for worker in &thread.workers {
            let _ = writeln!(
                out,
                "  worker {}  {}  queued={}{}",
                worker.thread_id,
                worker.status.as_str(),
                worker.queue_depth,
                worker
                    .current_tool
                    .as_deref()
                    .map(|tool| format!("  tool={tool}"))
                    .unwrap_or_default(),
            );
        }
    }
    out
}

pub struct CancelOptions<'a> {
    pub thread_id: Option<&'a str>,
    pub worker: Option<&'a str>,
    pub keep_queue: bool,
    pub input: Option<u64>,
    pub turn: Option<u64>,
}

/// Cancels a thread's running turn (and, unless `keep_queue`, its waiting
/// messages), only one input or turn of it, or one worker's turn and queue.
///
/// # Errors
/// Returns an error when the service is unreachable or refuses.
pub async fn cancel(options: CancelOptions<'_>) -> Result<()> {
    let request = match (options.thread_id, options.worker) {
        (Some(thread_id), None) => Request::Cancel {
            thread_id: thread_id.to_string(),
            input_id: options.input,
            turn_id: options.turn,
            clear_queue: !options.keep_queue && options.input.is_none() && options.turn.is_none(),
        },
        (None, Some(worker)) => Request::CancelWorker {
            thread_id: worker.to_string(),
        },
        _ => bail!("pass exactly one of --thread or --worker"),
    };
    let reply = ok(EngineClient::new().call(&request).await?)?;
    print_json(&reply)
}

/// `zdx engine feedback`: the CLI twin of `feedback_submit`. The body
/// goes to the service unchanged.
///
/// # Errors
/// Returns an error when the body cannot be read, the service is
/// unreachable, or it refuses (nothing is queued then).
pub async fn feedback(
    thread_id: &str,
    user_id: i64,
    root: &std::path::Path,
    file: &std::path::Path,
) -> Result<()> {
    use std::io::Read as _;
    let mut submission = String::new();
    if file == std::path::Path::new("-") {
        std::io::stdin()
            .read_to_string(&mut submission)
            .context("read stdin")?;
    } else {
        submission =
            std::fs::read_to_string(file).with_context(|| format!("read {}", file.display()))?;
    }
    let request = Request::FeedbackSubmit(zdx_engine::orchestration::feedback::FeedbackSubmit {
        thread_id: thread_id.to_string(),
        user_id,
        root: root.to_path_buf(),
        submission,
    });
    let reply = ok(EngineClient::new().call(&request).await?)?;
    print_json(&reply)
}

/// Releases a turn held for delivery: as its holder (`holder`, the token the
/// service gave the holding connection), or by `force`.
///
/// # Errors
/// Returns an error when the service is unreachable or refuses.
pub async fn release(
    thread_id: &str,
    turn_id: u64,
    holder: Option<String>,
    force: bool,
) -> Result<()> {
    let reply = ok(EngineClient::new()
        .call(&Request::Release {
            thread_id: thread_id.to_string(),
            turn_id,
            holder,
            force,
        })
        .await?)?;
    print_json(&reply)
}

fn print_json(value: &impl serde::Serialize) -> Result<()> {
    let mut out = std::io::stdout().lock();
    serde_json::to_writer(&mut out, value).context("write output")?;
    writeln!(out).context("write output")?;
    out.flush().context("write output")
}

/// `zdx views`: one view request (JSON, as on the socket), answered by the
/// running service when it runs, else here; prints the reply JSON. With
/// `local` it is always built here from files on disk and never waits on the
/// service: live worker state is not read, and the process only observes
/// (`zdx_engine::observe`): no index sync, cache write, or marker cleanup.
///
/// # Errors
/// Returns an error when the request is not a view or is refused.
pub async fn view(root: &Path, file: &Path, local: bool) -> Result<()> {
    use zdx_engine::orchestration::views::EngineViews;

    let text = if file.as_os_str() == "-" {
        std::io::read_to_string(std::io::stdin()).context("read stdin")?
    } else {
        std::fs::read_to_string(file).with_context(|| format!("read {}", file.display()))?
    };
    let request: zdx_engine::orchestration::views::ViewRequest =
        serde_json::from_str(&text).context("parse view request")?;
    if local {
        zdx_engine::observe::enable();
    }
    let running = if local { None } else { EngineClient::running() };
    let reply = if let Some(client) = running {
        ok(client.call(&Request::View(request)).await?)?
    } else {
        let views = if local {
            EngineViews::local(root.to_path_buf())
        } else {
            EngineViews::client(root.to_path_buf())
        };
        match views.view(request).await {
            Ok(output) => Reply::View(output),
            Err(err) => bail!("{}", err.message),
        }
    };
    print_json(&reply)
}

/// Runs the engine service on the Go coordinator of the install root
/// `generations` (`zdx service install engine --coordinator`): resolves
/// `current` once, then runs that generation's `zdx-go coordinator serve`
/// with the same generation's `zdx` as its pinned runner, until it exits.
///
/// The coordinator is a child, not an exec: this process stays the launchd
/// job, so macOS privacy (TCC) grants keep naming this binary's stable path
/// for every turn the coordinator runs. A new
/// generation's path never becomes the responsible process. SIGTERM,
/// SIGINT, and SIGHUP are passed on to the coordinator; its exit status is
/// this process's.
///
/// # Errors
/// Returns an error, before anything starts, when `current` is not a
/// complete generation under `generations`, or when the coordinator cannot
/// be started.
pub fn launch(root: &Path, generations: &Path) -> Result<()> {
    let generation = launch_generation(generations)?;
    let coordinator = generation.join("zdx-go");
    let runner = generation.join("zdx");
    eprintln!(
        "zdx engine launch: generation {} (coordinator {}, runner {})",
        generation.file_name().unwrap_or_default().to_string_lossy(),
        coordinator.display(),
        runner.display()
    );
    let mut command = std::process::Command::new(&coordinator);
    command
        .arg("coordinator")
        .arg("--root")
        .arg(root)
        .arg("serve")
        .arg("--runner")
        .arg(&runner);
    #[cfg(unix)]
    return launch_unix::run(command);
    #[cfg(not(unix))]
    bail!(
        "`zdx engine launch` is unix-only ({})",
        command.get_program().display()
    );
}

/// The generation `generations/current` names, resolved once: a directory
/// directly under `generations/generations` with an executable `zdx-go`
/// and `zdx`.
///
/// # Errors
/// Returns an error when the root is relative, `current` is missing or
/// points elsewhere, or the generation is incomplete.
pub fn launch_generation(generations: &Path) -> Result<PathBuf> {
    if !generations.is_absolute() {
        bail!(
            "the install root {} is not an absolute path",
            generations.display()
        );
    }
    let dir = std::fs::canonicalize(generations.join("generations"))
        .with_context(|| format!("no generations under {}", generations.display()))?;
    let current = generations.join("current");
    let generation = std::fs::canonicalize(&current)
        .with_context(|| format!("resolve {}", current.display()))?;
    if generation.parent() != Some(dir.as_path()) {
        bail!(
            "{} names {}, which is not a generation under {}",
            current.display(),
            generation.display(),
            dir.display()
        );
    }
    for name in ["zdx-go", "zdx"] {
        let path = generation.join(name);
        let meta = std::fs::metadata(&path)
            .with_context(|| format!("generation {} has no {name}", generation.display()))?;
        #[cfg(unix)]
        let executable = {
            use std::os::unix::fs::PermissionsExt;
            meta.permissions().mode() & 0o111 != 0
        };
        #[cfg(not(unix))]
        let executable = true;
        if !meta.is_file() || !executable {
            bail!("{} is not an executable file", path.display());
        }
    }
    Ok(generation)
}

#[cfg(unix)]
mod launch_unix {
    use std::process::Command;
    use std::sync::atomic::{AtomicI32, Ordering};

    use anyhow::{Context, Result};

    static CHILD: AtomicI32 = AtomicI32::new(0);
    static PENDING: AtomicI32 = AtomicI32::new(0);

    extern "C" fn forward(signal: libc::c_int) {
        let pid = CHILD.load(Ordering::SeqCst);
        if pid > 0 {
            // SAFETY: kill is async-signal-safe.
            unsafe {
                libc::kill(pid, signal);
            }
        } else {
            PENDING.store(signal, Ordering::SeqCst);
        }
    }

    pub(super) fn run(mut command: Command) -> Result<()> {
        for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            // SAFETY: the handler only touches atomics and calls kill; the
            // zeroed sigaction has an empty mask.
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = forward as extern "C" fn(libc::c_int) as libc::sighandler_t;
                action.sa_flags = libc::SA_RESTART;
                libc::sigaction(signal, &raw const action, std::ptr::null_mut());
            }
        }
        let mut child = command.spawn().context("start the coordinator")?;
        let pid = i32::try_from(child.id()).context("coordinator PID")?;
        CHILD.store(pid, Ordering::SeqCst);
        let pending = PENDING.swap(0, Ordering::SeqCst);
        if pending != 0 {
            // SAFETY: plain kill of our own child.
            unsafe {
                libc::kill(pid, pending);
            }
        }
        let status = child.wait().context("wait for the coordinator")?;
        let code = status.code().unwrap_or_else(|| {
            use std::os::unix::process::ExitStatusExt;
            128 + status.signal().unwrap_or(0)
        });
        std::process::exit(code);
    }
}
