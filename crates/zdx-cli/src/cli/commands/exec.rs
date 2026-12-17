//! Exec command handler.

use std::path::PathBuf;

use anyhow::{Context, Result};
use zdx_engine::config;
use zdx_engine::core::agent::{ToolConfig, ToolSelection};
use zdx_engine::core::context::{EffectivePrompt, PromptContextInclusion};
use zdx_engine::core::thread_persistence::{self, ThreadPersistenceOptions};
use zdx_engine::skills::SkillScope;
use zdx_engine::subagents::{self, SubagentDefinition};
use zdx_engine::tools::ToolRegistry;

use crate::modes;

// Mirrors the `exec` clap flags one-to-one; grouping them into enums would
// only add indirection over what the CLI already exposes as separate switches.
#[allow(clippy::struct_excessive_bools)]
pub struct ExecRunOptions<'a> {
    pub root: &'a str,
    pub thread_opts: &'a ThreadPersistenceOptions,
    pub prompt: &'a str,
    /// Images sent inline with the prompt (`--images-file`).
    pub images: &'a [zdx_engine::orchestration::updates::InputImage],
    pub config: &'a config::Config,
    pub model_override: Option<&'a str>,
    /// Prebuilt prompt (system prompt plus runtime-context snapshot). Ignored
    /// when a subagent runs (`subagent`, or the thread's worker subagent).
    pub effective_prompt_override: Option<&'a EffectivePrompt>,
    pub tool_timeout_override: Option<u32>,
    pub event_filter_override: Option<&'a str>,
    pub stream: bool,
    pub tools_override: Option<&'a str>,
    pub no_tools: bool,
    /// Forces the run off background execution. A `subagent` definition
    /// that does not opt in turns it off as well.
    pub no_background_commands: bool,
    pub no_system_prompt: bool,
    pub no_skills: bool,
    pub subagent: Option<&'a str>,
    /// Skills the `skill` and `skill_exec` tools may reach. `None` derives it
    /// from `subagent` (its declared skills, else none) or, without one, the
    /// configured catalog.
    pub skill_scope: Option<SkillScope>,
    pub activity_kind: Option<&'a str>,
    pub activity_parent_thread_id: Option<&'a str>,
    pub activity_subagent_name: Option<&'a str>,
    /// Worker steer file (`--steer-file`), read at safe points.
    pub steer_file: Option<PathBuf>,
    /// An orchestrator worker's run (`--worker-exec`): the worker
    /// instruction layer and worker activity lines.
    pub worker: bool,
    /// Parts a helper assembled the prompt from (`--helper-prompt-parts`).
    pub helper_prompt_parts: Option<zdx_engine::core::usage_request::PromptBytes>,
    /// End at the first response that asks for tools without running them.
    pub stop_at_tool_calls: bool,
    /// Eval's check of the first request (`--eval-resolve`/`--eval-expect`).
    pub eval_input: Option<zdx_engine::core::agent::EvalInputCheck>,
}

/// The config this run uses: the loaded layers, then the subagent's model and
/// override, then the resumed thread's stored selection, then `-m`.
fn run_config(
    options: &ExecRunOptions<'_>,
    subagent: Option<&SubagentDefinition>,
) -> Result<config::Config> {
    let mut c = options.config.clone();
    // The config was loaded from the process cwd; a mode means what the
    // workspace this run's `--root` defines.
    let cwd = std::env::current_dir().context("determine current directory")?;
    c.use_modes_of(&cwd, std::path::Path::new(options.root))?;
    // An explicit subagent layer naming an undefined mode fails the run; an
    // absent one inherits.
    if let Some(definition) = subagent {
        if let Some(model) = definition.model.as_deref() {
            subagents::apply_subagent_model(&mut c, &definition.name, "definition", model)?;
        }
        if let Some(model) = c
            .subagents
            .overrides
            .get(&definition.name)
            .and_then(|over| over.model.clone())
        {
            subagents::apply_subagent_model(&mut c, &definition.name, "override", &model)?;
        }
    }
    // A resumed thread runs the selection stored on it (a concrete pin, or a
    // `mode:<name>` resolved against this root's config now), the same as the
    // bot, TUI, and workers; `-m` still wins for this run.
    if options.model_override.is_none()
        && let Some(thread_id) = options.thread_opts.thread_id.as_deref()
    {
        let model = thread_persistence::read_thread_model_override(thread_id)
            .context("read thread model override")?;
        let thinking = thread_persistence::read_thread_thinking_override(thread_id)
            .context("read thread thinking override")?;
        c.apply_thread_model_override(model.as_deref(), thinking)
            .with_context(|| format!("thread {thread_id} model"))?;
    }
    // An explicit `-m mode:<name>` that names no mode here fails rather than
    // running the default (a worker's stored mode arrives this way too).
    if let Some(model) = options.model_override {
        c.apply_model_selection(model).context("-m")?;
    }
    if options.no_skills {
        c.skills.enabled = false;
    }
    Ok(c)
}

pub async fn run(options: ExecRunOptions<'_>) -> Result<()> {
    if let Some(thread_id) = options.thread_opts.thread_id.as_deref() {
        zdx_engine::orchestration::ensure_direct_run_allowed(thread_id)?;
    }
    let root_path = PathBuf::from(options.root);
    let thread = options
        .thread_opts
        .resolve(&root_path)
        .context("resolve thread")?;

    // A worker thread created as a specialist runs as that subagent on every
    // exec: its worker runs and direct runs alike.
    let recorded = match options.thread_opts.thread_id.as_deref() {
        Some(thread_id) => subagents::thread_worker_subagent(thread_id, &root_path)?,
        None => None,
    };
    let specialist = recorded.is_some();
    let subagent = match recorded {
        Some(definition) => {
            keep_recorded_role(&options, &definition.name)?;
            Some(definition)
        }
        None => resolve_subagent(&root_path, options.subagent)?,
    };

    let config = run_config(&options, subagent.as_ref())?;

    let effective_prompt = match subagent.as_ref() {
        Some(definition) => Some(subagent_prompt(
            &config,
            &root_path,
            definition,
            specialist,
            options.worker,
        )?),
        None => options.effective_prompt_override.cloned(),
    };

    let subagent_tools = subagent
        .as_ref()
        .and_then(|definition| definition.tools.clone())
        .map(|tools| tools.join(","));
    let tools_override = options.tools_override.or(subagent_tools.as_deref());

    let tool_registry = ToolRegistry::builtins();
    let available_tool_names = tool_registry.tool_names();
    let background_commands = !options.no_background_commands
        && subagent
            .as_ref()
            .is_none_or(|definition| definition.background_commands);

    let exec_opts = modes::exec::ExecOptions {
        root: root_path,
        tool_config: ToolConfig::new(
            tool_registry,
            if options.no_tools {
                ToolSelection::Explicit(Vec::new())
            } else if let Some(raw) = tools_override {
                ToolSelection::Explicit(parse_tools_override(raw, &available_tool_names)?)
            } else {
                ToolSelection::default()
            },
        )
        .with_background_commands(background_commands)
        .with_skill_scope(run_skill_scope(&options, subagent.as_ref()))
        .with_allowed_subagents(
            subagent
                .as_ref()
                .filter(|_| specialist)
                .and_then(|definition| definition.allowed_subagents.clone()),
        ),
        event_filter: options
            .event_filter_override
            .map(parse_event_filter)
            .transpose()?
            .unwrap_or_default(),
        stream: options.stream,
        effective_prompt,
        no_system_prompt: options.no_system_prompt,
        activity_kind: options.activity_kind.map(std::string::ToString::to_string),
        activity_parent_thread_id: options
            .activity_parent_thread_id
            .map(std::string::ToString::to_string),
        activity_subagent_name: options
            .activity_subagent_name
            .or(subagent.as_ref().map(|definition| definition.name.as_str()))
            .map(std::string::ToString::to_string),
        tool_timeout: options
            .tool_timeout_override
            .map(|secs| std::time::Duration::from_secs(u64::from(secs))),
        steer_file: options.steer_file.clone(),
        worker: options.worker,
        helper_prompt_parts: options.helper_prompt_parts,
        stop_at_tool_calls: options.stop_at_tool_calls,
        eval_input: options.eval_input.clone(),
    };

    // Use streaming variant - response is printed incrementally, final newline added at end
    let result =
        modes::exec::run_exec(options.prompt, options.images, &config, thread, &exec_opts).await;

    // A foreground command that outran its bound was moved to the background
    // rather than killed; this process owns its lease, so it must wait for the
    // job to finish before exiting. Draining runs on every exit path, including
    // a failed turn, and must complete inside the runtime: dropping the runtime
    // would drop the task holding the lease and kill the job.
    zdx_engine::tools::background::drain_adopted_jobs().await;

    result.context("execute prompt")?;

    Ok(())
}

/// Skills the run's `skill` and `skill_exec` tools may reach: the caller's
/// explicit scope, else the subagent's declared skills (none when it declares
/// none, matching its prompt), else the configured catalog.
fn run_skill_scope(
    options: &ExecRunOptions<'_>,
    subagent: Option<&SubagentDefinition>,
) -> SkillScope {
    options
        .skill_scope
        .clone()
        .or_else(|| subagent.map(|definition| definition.skill_scope(false)))
        .unwrap_or_default()
}

/// The prompt of a subagent run. A thread's recorded worker subagent keeps
/// the project's instructions, the safety rules, the exec (and worker)
/// layers, and the runtime context under its own prompt, as a job with
/// `subagent:` does; an `invoke_subagent` child (`--subagent`) gets the
/// profile prompt alone.
fn subagent_prompt(
    config: &config::Config,
    root: &std::path::Path,
    definition: &SubagentDefinition,
    recorded: bool,
    worker: bool,
) -> Result<EffectivePrompt> {
    if recorded {
        let (prompt, runtime_context) = subagents::render_prompt_with_layers(
            config,
            root,
            definition,
            &config.model,
            PromptContextInclusion::default(),
            &modes::exec::exec_instruction_layers(worker),
        )?;
        return Ok(EffectivePrompt {
            prompt: Some(prompt),
            runtime_context,
            ..EffectivePrompt::default()
        });
    }
    let prompt = subagents::render_prompt(
        config,
        root,
        definition,
        &config.model,
        PromptContextInclusion::default(),
    )
    .with_context(|| format!("render subagent '{}'", definition.name))?;
    Ok(EffectivePrompt {
        prompt: Some(prompt),
        ..EffectivePrompt::default()
    })
}

/// A thread that records a worker subagent keeps its role: another
/// `--subagent`, `--tools`, or `--no-system-prompt` is refused rather than
/// run with other tools or without the profile's prompt.
fn keep_recorded_role(options: &ExecRunOptions<'_>, recorded: &str) -> Result<()> {
    if options.subagent.is_some_and(|name| name.trim() != recorded) {
        anyhow::bail!(
            "this thread runs as subagent '{recorded}'; --subagent cannot run it as another"
        );
    }
    if options.tools_override.is_some() || options.no_system_prompt {
        anyhow::bail!(
            "this thread runs as subagent '{recorded}' with its own prompt and tools; --tools and --no-system-prompt do not apply"
        );
    }
    Ok(())
}

/// Resolves an explicit `--subagent` name into a definition. A name that
/// does not resolve in `root` fails the run: it never falls back to the
/// default agent.
fn resolve_subagent(
    root: &std::path::Path,
    requested: Option<&str>,
) -> Result<Option<SubagentDefinition>> {
    let Some(name) = requested else {
        return Ok(None);
    };

    subagents::resolve_named(root, name, None)
        .with_context(|| format!("load subagent '{name}'"))
        .map(Some)
}

fn parse_tools_override(raw: &str, available: &[String]) -> Result<Vec<String>> {
    let tools: Vec<String> = raw
        .split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(std::string::ToString::to_string)
        .collect();

    if tools.is_empty() {
        anyhow::bail!("--tools requires a comma-separated list of tool names");
    }

    let available_set: std::collections::HashSet<String> =
        available.iter().map(|t| t.to_ascii_lowercase()).collect();
    let mut unknown: Vec<String> = tools
        .iter()
        .filter(|t| !available_set.contains(&t.to_ascii_lowercase()))
        .cloned()
        .collect();

    if !unknown.is_empty() {
        unknown.sort();
        let mut available_sorted = available.to_vec();
        available_sorted.sort();
        anyhow::bail!(
            "Unknown tool(s): {}. Available tools: {}",
            unknown.join(", "),
            available_sorted.join(", ")
        );
    }

    Ok(tools)
}

fn parse_event_filter(raw: &str) -> Result<Vec<String>> {
    let filters: Vec<String> = raw
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(std::string::ToString::to_string)
        .collect();

    if filters.is_empty() {
        anyhow::bail!("--filter requires a comma-separated list of event names");
    }

    Ok(filters)
}
