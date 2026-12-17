//! CLI entry and dispatch.

use std::ffi::OsString;
use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::Parser;
use zdx_engine::config;
use zdx_engine::core::thread_persistence::ThreadPersistenceOptions;
use zdx_engine::core::{interrupt, worktree};

mod commands;

const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "+", env!("ZDX_BUILD_ID"));

#[derive(Parser)]
#[command(name = "zdx")]
#[command(version = VERSION)]
#[command(author = "Talles Borges <example@example.com>")]
#[command(about = "ZDX Agentic CLI Tool")]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,

    /// Root directory for file operations (default: current directory)
    #[arg(long, default_value = ".")]
    root: String,

    /// Use a git worktree for this ID (auto-create if missing)
    #[arg(long, value_name = "ID")]
    worktree: Option<String>,

    /// Override the system prompt from config
    #[arg(long)]
    system_prompt: Option<String>,

    /// Override the model from config (`provider:model[@thinking]`)
    #[arg(long)]
    model: Option<String>,

    /// Capture raw request/response traces (optional path)
    #[arg(
        long,
        value_name = "DIR",
        num_args = 0..=1,
        default_missing_value = "1"
    )]
    debug_trace: Option<String>,

    #[command(flatten)]
    thread_args: ThreadArgs,
}

/// Common thread arguments for commands that support thread persistence.
#[derive(clap::Args, Debug, Clone, Default)]
struct ThreadArgs {
    /// Append to an existing thread by ID
    #[arg(long, value_name = "ID")]
    thread: Option<String>,

    /// Do not save the thread
    #[arg(long = "no-thread")]
    no_save: bool,

    /// Internal: origin kind recorded in a new thread's meta (e.g. `subagent`,
    /// `helper:title`). Set by parent agent runs that spawn child execs.
    #[arg(long = "thread-origin-kind", hide = true, value_name = "KIND")]
    thread_origin_kind: Option<String>,

    /// Internal: parent thread id recorded in a new thread's meta.
    #[arg(long = "thread-parent-id", hide = true, value_name = "ID")]
    thread_parent_id: Option<String>,

    /// Internal: named subagent recorded in a new thread's meta.
    #[arg(long = "thread-subagent-name", hide = true, value_name = "NAME")]
    thread_subagent_name: Option<String>,
}

impl From<&ThreadArgs> for ThreadPersistenceOptions {
    fn from(args: &ThreadArgs) -> Self {
        ThreadPersistenceOptions {
            thread_id: args.thread.clone(),
            no_save: args.no_save,
            origin_kind: args.thread_origin_kind.clone(),
            parent_thread_id: args.thread_parent_id.clone(),
            subagent_name: args.thread_subagent_name.clone(),
        }
    }
}

#[derive(clap::Subcommand)]
enum Commands {
    /// Run or configure the global Telegram bot (running it starts the Go
    /// gateway, `zdx-go gateway`)
    #[command(args_conflicts_with_subcommands = true)]
    Bot {
        #[command(subcommand)]
        command: Option<BotCommands>,

        /// Extra arguments for `zdx-go gateway --root ROOT bot` (after `--`),
        /// for example `-- --web-dist apps/web/dist`
        #[arg(last = true, value_name = "GATEWAY_ARGS")]
        gateway_args: Vec<String>,
    },
    /// Executes a command with a prompt
    Exec {
        /// The prompt to send to the agent
        #[arg(
            short,
            long,
            conflicts_with = "prompt_file",
            required_unless_present = "prompt_file"
        )]
        prompt: Option<String>,

        /// Internal: read the prompt from a file and use it as the run prompt.
        #[arg(long = "prompt-file", hide = true, conflicts_with = "prompt")]
        prompt_file: Option<PathBuf>,

        /// Internal: images sent inline with the prompt, as a JSON list of
        /// `{mime_type, data}` (base64), already prepared by the caller.
        #[arg(long = "images-file", hide = true, value_name = "FILE")]
        images_file: Option<PathBuf>,

        /// Comma-separated list of event types to emit
        #[arg(long, value_name = "EVENTS")]
        filter: Option<String>,

        /// Emit incremental `assistant_delta` events as text is generated
        #[arg(long)]
        stream: bool,

        /// Disable all system prompt/context composition (system prompt, AGENTS.md/CLAUDE.md, memory, skills)
        #[arg(long = "no-system-prompt")]
        no_system_prompt: bool,

        /// Skip skill discovery, keeping the rest of the system prompt (memory, project context, tools)
        #[arg(long = "no-skills")]
        no_skills: bool,

        /// Internal: read this already-rendered system prompt file and use it as the final prompt for the run.
        #[arg(long = "effective-system-prompt-file", hide = true)]
        effective_system_prompt_file: Option<PathBuf>,

        /// Override the model from config (`provider:model[@thinking]`)
        #[arg(short, long)]
        model: Option<String>,

        /// Comma-separated list of tools to enable (full override)
        #[arg(long, value_name = "TOOLS")]
        tools: Option<String>,

        /// Disable all tools
        #[arg(long = "no-tools", conflicts_with = "tools")]
        no_tools: bool,

        /// Run without background execution: no `background: true`, no
        /// `background_output` or `background_kill`, nothing moved to the
        /// background, and a normal `invoke_subagent` call blocks. Bash
        /// commands run in the foreground until they finish
        #[arg(long = "no-background-commands")]
        no_background_commands: bool,

        /// Run with a named subagent's prompt, model spec, and tools
        /// (e.g. `explorer`, `oracle`); explicit flags still win
        #[arg(
            long = "subagent",
            value_name = "NAME",
            conflicts_with_all = ["no_system_prompt", "effective_system_prompt_file"]
        )]
        subagent: Option<String>,

        /// Internal: logical role for this run in the active-agents registry
        /// (e.g. `subagent`, `exec`).
        #[arg(long = "activity-kind", hide = true, value_name = "KIND")]
        activity_kind: Option<String>,

        /// Internal: parent thread id when this run was spawned by another agent.
        #[arg(long = "activity-parent-thread-id", hide = true, value_name = "ID")]
        activity_parent_thread_id: Option<String>,

        /// Internal: named subagent invoked (e.g. `explorer`, `oracle`).
        #[arg(long = "activity-subagent-name", hide = true, value_name = "NAME")]
        activity_subagent_name: Option<String>,

        /// Internal: file the worker manager appends steers to; the run reads
        /// new lines at safe points (after each tool round).
        #[arg(long = "steer-file", hide = true, value_name = "PATH")]
        steer_file: Option<PathBuf>,

        /// Internal: run as a Go coordinator's worker with this worker exec
        /// contract (`coordinator_ops::WORKER_EXEC`): refuse any other
        /// before running anything, and write each tool call's activity as
        /// a `{"type":"worker_activity",...}` line.
        #[arg(long = "worker-exec", hide = true, value_name = "N")]
        worker_exec: Option<u32>,

        /// Internal: byte sizes of the parts a helper assembled the prompt
        /// from, as JSON (`PromptBytes` helper fields). Recorded per request
        /// as sizes only.
        #[arg(long = "helper-prompt-parts", hide = true, value_name = "JSON")]
        helper_prompt_parts: Option<String>,

        /// Internal: end at the first response that asks for tools, without
        /// running them (Eval decision runs; the calls are still reported).
        #[arg(long = "stop-at-tool-calls", hide = true, conflicts_with_all = ["no_tools", "worker_exec"])]
        stop_at_tool_calls: bool,

        /// Internal (Eval): write what the first request would carry to this
        /// file and end without contacting the provider.
        #[arg(long = "eval-resolve", hide = true, value_name = "FILE", conflicts_with_all = ["worker_exec", "eval_expect"])]
        eval_resolve: Option<PathBuf>,

        /// Internal (Eval): send only when the first request's input has
        /// this digest (from `--eval-resolve`); otherwise fail before sending.
        #[arg(
            long = "eval-expect",
            hide = true,
            value_name = "SHA256",
            conflicts_with = "worker_exec"
        )]
        eval_expect: Option<String>,
    },

    /// Generate images with Gemini, `OpenAI`, or `OpenAI` Codex image models
    Imagine {
        /// The prompt to generate an image from
        #[arg(short, long)]
        prompt: String,

        /// Output image path (writes multiple files when model returns multiple images)
        #[arg(short, long, value_name = "PATH")]
        out: Option<String>,

        /// Model to use (Gemini API model, openai:gpt-image-2.6-flare, openai:gpt-image-2.6-sunburst, alibaba:qwen-image-3.0-pro, or openai-codex:gpt-image-2; Codex picks the image model, size, and quality itself)
        #[arg(long, value_name = "MODEL")]
        model: Option<String>,

        /// Aspect ratio (1:1, 3:4, 4:3, 9:16, 16:9)
        #[arg(long, value_name = "RATIO", value_parser = parse_aspect_ratio)]
        aspect: Option<String>,

        /// Output size preset (512px, 1K, 2K, 4K, 8K)
        #[arg(long, value_name = "SIZE", value_parser = parse_image_size)]
        size: Option<String>,

        /// Source image(s) for editing (can be repeated for multi-image composition)
        #[arg(short = 's', long, value_name = "IMAGE")]
        source: Vec<String>,

        /// Output format (openai: only; svg is generation-only; gif and svg may need API preview access)
        #[arg(long, value_name = "FORMAT", value_parser = ["png", "jpeg", "webp", "gif", "svg"])]
        format: Option<String>,

        /// Rendering quality (openai: only)
        #[arg(long, value_name = "QUALITY", value_parser = ["low", "medium", "high", "xhigh", "max", "auto"])]
        quality: Option<String>,

        /// Planning effort before rendering (openai: only; API default high, low suits quick edits)
        #[arg(long, value_name = "LEVEL", value_parser = ["low", "medium", "high"])]
        complexity: Option<String>,

        /// GIF frame count, 2-64 (openai: only, needs --format gif; the API reference documents 2-16)
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(2..=64))]
        frames: Option<u32>,

        /// GIF delay per frame in milliseconds (openai: only, needs --format gif)
        #[arg(long = "frame-ms", value_name = "MS", value_parser = clap::value_parser!(u32).range(20..=2000))]
        frame_ms: Option<u32>,

        /// Transparent PNG annotation layer that marks where to edit the first --source image (openai: only)
        #[arg(long, value_name = "PNG", requires = "source")]
        markup: Option<String>,
    },

    /// Synthesize speech audio from text with `OpenAI` or Mistral TTS
    Speak {
        /// The text to synthesize into speech
        text: String,

        /// Output audio path (defaults to `$ZDX_HOME/artifacts/speech/`)
        #[arg(short, long, value_name = "PATH")]
        out: Option<String>,

        /// Model to use (provider-prefixed, e.g. `openai:gpt-4o-mini-tts`, `mistral:voxtral-mini-tts-latest`, `gemini:gemini-3.1-flash-tts-preview`)
        #[arg(long, value_name = "MODEL")]
        model: Option<String>,

        /// Voice to use (provider-specific, e.g. `coral` for `OpenAI`, `en_paul_neutral` for Mistral, `Kore` for Gemini, `eve` for xAI)
        #[arg(long, value_name = "VOICE")]
        voice: Option<String>,

        /// Output audio format (mp3, opus, aac, flac, wav, pcm)
        #[arg(long, value_name = "FORMAT")]
        format: Option<String>,
    },

    /// Transcribe an audio file to text with `OpenAI`, Mistral, xAI, or `ElevenLabs`
    Transcribe {
        /// Path to the audio file to transcribe
        #[arg(required_unless_present = "list_models")]
        file: Option<String>,

        /// Model: a `provider:model` id (e.g. `elevenlabs:scribe_v2`) or a bare
        /// provider name (e.g. `mistral`) for that provider's default model
        #[arg(long, value_name = "MODEL")]
        model: Option<String>,

        /// Language hint (ISO 639-1 code, e.g. `en`, `pt`)
        #[arg(long, value_name = "LANG")]
        language: Option<String>,

        /// Extra vocabulary file for this run, added before the global
        /// `$ZDX_HOME/vocabulary.txt` (repeatable)
        #[arg(long, value_name = "FILE")]
        vocabulary: Vec<PathBuf>,

        /// Label speakers in the transcript (Mistral/Voxtral or `ElevenLabs` only)
        #[arg(long)]
        diarize: bool,

        /// Emit JSON (text plus diarized segments) instead of plain text
        #[arg(long)]
        json: bool,

        /// List the supported transcription models and exit
        #[arg(long)]
        list_models: bool,
    },

    /// Ask a model about a local audio/video/PDF/image file (one-shot)
    AskMedia {
        /// Path to the media file (PDF, image, audio, or video)
        file: Option<String>,

        /// The question/instruction to run against the file
        #[arg(short, long)]
        prompt: String,

        /// Model: a Gemini `provider:model` id for any media, or, for audio files, another provider's model with audio input declared in `model_overrides.toml` (default: `gemini:gemini-3.5-flash-lite`)
        #[arg(short, long, value_name = "MODEL")]
        model: Option<String>,

        /// Emit JSON ({file, model, answer}) instead of plain text
        #[arg(long)]
        json: bool,
    },

    /// Manage saved conversation threads
    Threads {
        #[command(subcommand)]
        command: ThreadCommands,
    },
    /// Show recorded usage per provider, model, project, and run kind
    Stats {
        /// Only the last N days (today included, UTC). Default: all time
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
        days: Option<u32>,
        /// Emit machine-readable JSON instead of a text summary
        #[arg(long)]
        json: bool,
    },
    /// List or stop background processes started by the agent (`background: true`)
    Bg {
        #[command(subcommand)]
        command: BgCommands,
    },
    /// Manage on-demand Eval and the `bot`, `scheduler`, and `engine` services
    /// under launchd (macOS). Runs `zdx-go service`; `zdx service --help` lists
    /// its commands and flags
    #[command(disable_help_flag = true)]
    Service {
        #[arg(
            trailing_var_arg = true,
            allow_hyphen_values = true,
            value_name = "ARGS"
        )]
        args: Vec<OsString>,
    },
    /// Show live subscription quota (session/weekly limits) for OAuth
    /// providers. Runs `zdx-go quota`; `zdx quota --help` lists its flags
    #[command(disable_help_flag = true)]
    Quota {
        #[arg(
            trailing_var_arg = true,
            allow_hyphen_values = true,
            value_name = "ARGS"
        )]
        args: Vec<OsString>,
    },
    /// Search and index ZDX memory collections
    Memory {
        #[command(subcommand)]
        command: MemoryCommands,
    },
    /// Manage jobs. `list`, `validate`, `scheduler`, `runs`, `set-model`,
    /// and `run` are the Go jobs program (`zdx-go jobs`): `zdx jobs <command>
    /// --help` lists their flags
    Jobs {
        #[command(subcommand)]
        command: JobCommands,
    },
    /// Run the engine service, or send to and inspect its threads
    Engine {
        #[command(subcommand)]
        command: EngineCommands,
    },
    /// Manage configuration
    Config {
        #[command(subcommand)]
        command: ConfigCommands,
    },

    /// Log in to a provider (authenticate)
    Login {
        /// Provider to log in to
        #[arg(long)]
        anthropic: bool,
        /// Provider to log in to (Claude CLI OAuth)
        #[arg(long = "claude-cli")]
        claude_cli: bool,
        /// Provider to log in to
        #[arg(long = "openai-codex")]
        openai_codex: bool,
        /// Provider to log in to (Google Antigravity)
        #[arg(long = "antigravity")]
        antigravity: bool,
        /// Provider to log in to (Grok Build / xAI subscription OAuth)
        #[arg(long = "grok-build")]
        grok_build: bool,
        /// Provider to log in to (Muse Code / Meta subscription device login)
        #[arg(long = "muse-code")]
        muse_code: bool,
        /// Provider to log in to (GitHub Copilot device login)
        #[arg(long = "github-copilot")]
        github_copilot: bool,
        /// Named OAuth account to log in as (omit for the default account)
        #[arg(long)]
        account: Option<String>,
    },

    /// Log out from a provider (clear cached token)
    Logout {
        /// Provider to log out from
        #[arg(long)]
        anthropic: bool,
        /// Provider to log out from (Claude CLI OAuth)
        #[arg(long = "claude-cli")]
        claude_cli: bool,
        /// Provider to log out from
        #[arg(long = "openai-codex")]
        openai_codex: bool,
        /// Provider to log out from (Google Antigravity)
        #[arg(long = "antigravity")]
        antigravity: bool,
        /// Provider to log out from (Grok Build / xAI subscription OAuth)
        #[arg(long = "grok-build")]
        grok_build: bool,
        /// Provider to log out from (Muse Code / Meta subscription device login)
        #[arg(long = "muse-code")]
        muse_code: bool,
        /// Provider to log out from (GitHub Copilot device login)
        #[arg(long = "github-copilot")]
        github_copilot: bool,
        /// Named OAuth account to log out from (omit for the default account)
        #[arg(long)]
        account: Option<String>,
    },

    /// Manage model registry
    Models {
        #[command(subcommand)]
        command: ModelsCommands,
    },

    /// Telegram utility commands
    Telegram {
        #[command(subcommand)]
        command: TelegramCommands,
    },
    /// Print, as JSON, the answer to one helper request (the socket op JSON:
    /// `generate`, `btw_seed`, `topic_start`, `catalog`, or `set_chat_model`)
    Helper {
        /// JSON file, or `-` for stdin
        #[arg(long, value_name = "FILE", default_value = "-")]
        file: PathBuf,
        /// Answer a `catalog` request here, never through the engine
        /// service, and change nothing (as `views --local`)
        #[arg(long)]
        local: bool,
    },
    /// Print, as JSON, one read-only view (the Mini App's API bodies): the
    /// request is the socket view op JSON, e.g. `{"op":"thread_view","thread_id":"…"}`
    Views {
        /// JSON file, or `-` for stdin
        #[arg(long, value_name = "FILE", default_value = "-")]
        file: PathBuf,
        /// Build the view here from files on disk, even while the engine
        /// service runs, and change nothing: never waits on its socket, reads
        /// no live worker state, and does not sync the thread index, write the
        /// usage cache, or clean up stale markers
        #[arg(long)]
        local: bool,
    },

    /// Start private Eval on loopback and open it in your browser (Bun required; Ctrl+C stops it)
    Eval {
        /// Local port (0 selects a free port)
        #[arg(long, default_value_t = 0)]
        port: u16,
        /// Do not open a browser. Open ~/.zdx-eval/open.html manually instead
        #[arg(long)]
        no_open: bool,
    },

    /// Internal: answer one Eval input request from stdin (JSON), read-only
    #[command(name = "eval-prepare", hide = true)]
    EvalPrepare,

    /// Dashboard: agents, threads, services (including Eval), jobs, usage, logs,
    /// config (starts the Go monitor, `zdx-go monitor`)
    Monitor {
        /// Extra arguments for `zdx-go monitor --root ROOT` (after `--`), for
        /// example `-- --cli-fallback`
        #[arg(last = true, value_name = "MONITOR_ARGS")]
        monitor_args: Vec<String>,
    },

    /// Git views of a repository as JSON, the bodies of the Mini App Git
    /// routes. Runs `zdx-go git`; `zdx git --help` lists its commands
    #[command(disable_help_flag = true)]
    Git {
        #[arg(
            trailing_var_arg = true,
            allow_hyphen_values = true,
            value_name = "ARGS"
        )]
        args: Vec<OsString>,
    },

    /// Fill a browser field with a value the user types in the Telegram
    /// Mini App, without the value reaching the agent. Runs `zdx-go secret`;
    /// `zdx secret --help` lists its commands
    #[command(disable_help_flag = true)]
    Secret {
        #[arg(
            trailing_var_arg = true,
            allow_hyphen_values = true,
            value_name = "ARGS"
        )]
        args: Vec<OsString>,
    },

    /// Public links for HTML artifacts, served from your own Cloudflare
    /// account
    Share {
        #[command(subcommand)]
        command: ShareCommands,
    },

    /// Manage git worktrees
    Worktree {
        #[command(subcommand)]
        command: WorktreeCommands,
    },
}

#[derive(clap::Subcommand)]
enum EngineCommands {
    /// Internal: run one chat turn for a Go coordinator, with the lease it
    /// passes as a descriptor (SPEC §18 Chat turn runner)
    #[command(hide = true)]
    ChatTurn {
        #[arg(long, value_name = "ID")]
        thread: String,
        /// The turn's input file (message text and images or rerun, config
        /// root, client, and route)
        #[arg(long, value_name = "FILE")]
        input: PathBuf,
        /// Steers the coordinator passes while the turn runs
        #[arg(long, value_name = "FILE")]
        steer_file: PathBuf,
        /// The thread's locked run-lease file, inherited from the coordinator
        #[arg(long, value_name = "FD")]
        run_lease_fd: i32,
        /// The child protocol the coordinator speaks; the turn starts only
        /// once the coordinator writes the go on stdin
        #[arg(long, value_name = "N")]
        protocol: u32,
    },
    /// Answers one `catalog`, `update_thread`, thread view,
    /// `resolve_thread`, `compose_user_text`, `reply_parts`, or
    /// `record_delivery` request line on stdin here, never through an engine
    /// service (internal: a coordinator's thread operations, SPEC §18 Go
    /// coordinator), and prints the reply line; views are built for `--root`
    #[command(hide = true)]
    ThreadOp {
        /// The child protocol the coordinator speaks
        #[arg(long, value_name = "N")]
        protocol: u32,
        /// A `record_delivery`'s thread run lease, passed as this
        /// descriptor (the coordinator holds the thread for the delivery)
        #[arg(long, value_name = "FD")]
        run_lease_fd: Option<i32>,
        /// Write the `record_delivery` record with every pending item
        /// `unknown` (its deliverer went away mid-delivery)
        #[arg(long)]
        interrupted: bool,
        /// The worker exec contract the coordinator runs its workers with
        /// (`coordinator_ops::WORKER_EXEC`); required by the requests that
        /// decide on workers, and refused when it is not this build's
        #[arg(long, value_name = "N")]
        worker_exec: Option<u32>,
    },
    /// Internal: the engine service on the Go coordinator (`zdx service
    /// install engine --coordinator`). Resolves `GENERATIONS/current` once
    /// and runs that generation's `zdx-go coordinator serve` with the same
    /// generation's `zdx` as its runner, as a child: this process stays the
    /// launchd job, so macOS privacy grants keep naming this binary
    #[command(hide = true)]
    Launch {
        /// The install root: `generations/<id>/{zdx-go,zdx}` and `current`
        #[arg(long, value_name = "DIR")]
        generations: PathBuf,
    },
    /// Reconciles a chat turn whose runner stopped without a saved
    /// outcome (internal: a coordinator's recovery, SPEC §18 Go
    /// coordinator), under the lease it passes as a descriptor
    #[command(hide = true)]
    ReconcileTurn {
        #[arg(long, value_name = "ID")]
        thread: String,
        /// The turn's input file (child protocol); `text` names the message
        #[arg(long, value_name = "FILE")]
        input: PathBuf,
        /// Lines the thread file had when the turn started
        #[arg(long, value_name = "N")]
        since_lines: usize,
        /// The thread's locked run-lease file
        #[arg(long, value_name = "FD")]
        run_lease_fd: i32,
        /// The child protocol of the input
        #[arg(long, value_name = "N")]
        protocol: u32,
    },
    /// Send a message to a persistent-profile thread, or with `--ordinary` an
    /// ordinary agent thread (created when missing)
    Send {
        /// Thread to continue or create (default: a new thread)
        #[arg(long, value_name = "ID")]
        thread: Option<String>,

        /// Run an ordinary agent thread (the agent the bot runs in a topic),
        /// not a persistent profile
        #[arg(long, conflicts_with = "profile")]
        ordinary: bool,

        /// Telegram chat the thread answers in (Telegram instruction layer;
        /// the turn is held for delivery, released here at once)
        #[arg(long, value_name = "CHAT_ID", allow_hyphen_values = true)]
        route_chat: Option<i64>,

        /// Telegram topic within `--route-chat`
        #[arg(long, value_name = "TOPIC_ID", requires = "route_chat")]
        route_topic: Option<i64>,

        /// Image sent inline with the message (repeatable)
        #[arg(long = "image", value_name = "FILE")]
        images: Vec<PathBuf>,

        /// Run the ordinary thread again on its saved history, recording no
        /// new message (a retry); takes no prompt
        #[arg(long, requires = "ordinary", conflicts_with_all = ["prompt", "prompt_file", "images"])]
        rerun: bool,

        /// The message
        #[arg(
            short,
            long,
            conflicts_with = "prompt_file",
            required_unless_present_any = ["prompt_file", "rerun"]
        )]
        prompt: Option<String>,

        /// Read the message from a file
        #[arg(long = "prompt-file", conflicts_with = "prompt")]
        prompt_file: Option<PathBuf>,

        /// Profile of a new thread: `orchestrator` (default) or a subagent file
        /// in `<root>/.zdx/subagents` or `$ZDX_HOME/subagents`
        #[arg(long, value_name = "NAME")]
        profile: Option<String>,

        /// Model of a new thread (`provider:model[@thinking]`), kept for
        /// every later turn
        #[arg(short, long)]
        model: Option<String>,

        /// Print the thread's events as JSON lines until it settles: no turn
        /// queued or running and no worker still working for it
        #[arg(long)]
        wait: bool,

        /// `queue` (default): a new turn after the running and queued ones.
        /// `steer`: added to the running turn after its current tool calls,
        /// else queued; the receipt's `in_turn` says which
        #[arg(long, value_enum, default_value = "queue")]
        delivery: DeliveryArg,
    },
    /// Show threads, queues, and workers of the running service
    Status {
        /// Only this thread
        #[arg(long, value_name = "ID")]
        thread: Option<String>,

        /// Emit JSON instead of text
        #[arg(long)]
        json: bool,
    },
    /// Stop a thread's running turn and drop its waiting messages, or stop one worker
    Cancel {
        /// Thread to cancel
        #[arg(
            long,
            value_name = "ID",
            conflicts_with = "worker",
            required_unless_present = "worker"
        )]
        thread: Option<String>,

        /// Worker thread to cancel
        #[arg(long, value_name = "ID")]
        worker: Option<String>,

        /// Keep the thread's waiting messages
        #[arg(long, requires = "thread")]
        keep_queue: bool,

        /// Only this input: the turn that holds it, or the waiting input
        #[arg(long, value_name = "INPUT_ID", requires = "thread", conflicts_with_all = ["turn", "keep_queue"])]
        input: Option<u64>,

        /// Only this running turn
        #[arg(
            long,
            value_name = "TURN_ID",
            requires = "thread",
            conflicts_with = "keep_queue"
        )]
        turn: Option<u64>,
    },
    /// Save Mini App artifact feedback and queue it as a turn in the chat that
    /// owns the thread (the service must run). Prints the JSON receipt
    Feedback {
        /// Thread the feedback is on (a chat conversation id)
        #[arg(long, value_name = "ID")]
        thread: String,

        /// Telegram user who sends it
        #[arg(long, value_name = "USER_ID")]
        user_id: i64,

        /// Submission body (JSON), or `-` for stdin
        #[arg(long, value_name = "FILE", default_value = "-")]
        file: std::path::PathBuf,
    },
    /// Release a turn held for delivery, so the thread runs its next turn
    Release {
        /// Thread whose turn is held
        #[arg(long, value_name = "ID")]
        thread: String,

        /// The held turn
        #[arg(long, value_name = "TURN_ID")]
        turn: u64,

        /// Token of the hold's owner (from its `submitted` or `subscribed` reply)
        #[arg(long, value_name = "TOKEN", required_unless_present = "force")]
        holder: Option<String>,

        /// Release without the owner's token (manual override, logged)
        #[arg(long, conflicts_with = "holder")]
        force: bool,
    },
}

#[derive(clap::Subcommand)]
enum BgCommands {
    /// List background processes (running + recently exited)
    List {
        /// Emit machine-readable JSON instead of a text summary
        #[arg(long)]
        json: bool,
    },
    /// Stop a background process by its `bg_id`
    Kill {
        /// The `bg_id` of the process to stop
        #[arg(value_name = "BG_ID")]
        bg_id: String,
    },
}

#[derive(clap::Subcommand)]
enum ThreadCommands {
    /// Lists saved threads
    List {
        /// Include child runs (subagents/helpers) normally hidden from the list
        #[arg(long, conflicts_with = "workers")]
        all: bool,
        /// List only orchestrator worker threads
        #[arg(long)]
        workers: bool,
    },
    /// Shows a specific thread
    Show {
        /// The ID of the thread to show
        #[arg(value_name = "THREAD_ID")]
        id: String,
    },
    /// Inspect client-observed request and tool timings for a thread
    Inspect {
        /// The ID of the thread to inspect
        #[arg(value_name = "THREAD_ID")]
        id: String,

        /// Emit the shared trajectory projection as machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Resume a previous thread
    Resume {
        /// The ID of the thread to resume (uses latest if not provided)
        #[arg(value_name = "THREAD_ID")]
        id: Option<String>,
    },
    /// Rename a thread
    Rename {
        /// The ID of the thread to rename
        #[arg(value_name = "THREAD_ID")]
        id: String,
        /// New title for the thread
        #[arg(value_name = "TITLE")]
        title: String,
    },
    /// Append a message to an existing thread
    Append {
        /// The thread ID to append to
        #[arg(value_name = "THREAD_ID")]
        id: String,
        /// Message role (user or assistant)
        #[arg(long, default_value = "assistant")]
        role: String,
        /// Message text
        #[arg(long)]
        text: String,
    },
    /// Change thread metadata from a JSON object (the `update_thread`
    /// fields; absent keeps, `null` clears) and print the result as JSON
    Update {
        #[arg(value_name = "THREAD_ID")]
        id: String,
        /// JSON file, or `-` for stdin
        #[arg(long, value_name = "FILE", default_value = "-")]
        file: PathBuf,
    },
    /// Append a delivery record (JSON) to the thread that holds the turn
    RecordDelivery {
        #[arg(value_name = "THREAD_ID")]
        id: String,
        /// JSON file, or `-` for stdin
        #[arg(long, value_name = "FILE", default_value = "-")]
        file: PathBuf,
        /// The held turn the record belongs to (required while the thread is
        /// held in the service)
        #[arg(long, value_name = "TURN_ID", requires = "holder")]
        turn: Option<u64>,
        /// Token of that hold's owner
        #[arg(long, value_name = "TOKEN", requires = "turn")]
        holder: Option<String>,
    },
    /// Print, as JSON, which thread a Telegram chat or topic runs as and how
    /// (ordinary, persistent profile, or a worker's mirror topic)
    Resolve {
        #[arg(long, value_name = "CHAT_ID", allow_hyphen_values = true)]
        chat: i64,
        #[arg(long, value_name = "TOPIC_ID")]
        topic: Option<i64>,
    },
    /// Delete a thread's history (refused while a turn runs on it)
    Reset {
        #[arg(value_name = "THREAD_ID")]
        id: String,
    },
    /// Bring the thread index up to date (thread metadata only, no exports)
    Reindex,
    /// Export saved threads to Markdown transcripts
    Export {
        /// Regenerate exports even when they are up to date
        #[arg(long)]
        force: bool,

        /// Show what would change without writing files
        #[arg(long = "dry-run")]
        dry_run: bool,
    },
    /// Search threads by date and/or query text
    Search {
        /// Optional query text to match in titles and thread content
        #[arg(value_name = "QUERY")]
        query: Option<String>,

        /// Filter to threads active on this date (YYYY-MM-DD)
        #[arg(long, value_name = "YYYY-MM-DD")]
        date: Option<String>,

        /// Filter to threads active on/after this date (YYYY-MM-DD)
        #[arg(long = "date-start", value_name = "YYYY-MM-DD")]
        date_start: Option<String>,

        /// Filter to threads active on/before this date (YYYY-MM-DD)
        #[arg(long = "date-end", value_name = "YYYY-MM-DD")]
        date_end: Option<String>,

        /// Maximum number of results to return
        #[arg(long, default_value_t = 20)]
        limit: usize,

        /// Output as JSON for automation/script usage
        #[arg(long)]
        json: bool,
    },
    /// Inspect tool calls captured inside saved threads
    Tools {
        /// Optional exact tool name filter
        #[arg(value_name = "TOOL")]
        tool: Option<String>,

        /// Only return failed tool calls
        #[arg(long)]
        failed: bool,

        /// Filter tool calls on this date (YYYY-MM-DD)
        #[arg(long, value_name = "YYYY-MM-DD")]
        date: Option<String>,

        /// Filter tool calls on/after this date (YYYY-MM-DD)
        #[arg(long = "date-start", value_name = "YYYY-MM-DD")]
        date_start: Option<String>,

        /// Filter tool calls on/before this date (YYYY-MM-DD)
        #[arg(long = "date-end", value_name = "YYYY-MM-DD")]
        date_end: Option<String>,

        /// Maximum number of results to return
        #[arg(long, default_value_t = 20)]
        limit: usize,

        /// Output as JSON for automation/script usage
        #[arg(long)]
        json: bool,
    },
}

#[derive(clap::Subcommand)]
enum MemoryCommands {
    /// Export saved threads and build the native memory index
    Index {
        /// Regenerate thread exports and re-read every source file, even unchanged ones
        #[arg(long)]
        force: bool,

        /// Re-read every source file and rebuild all chunks and search rows; files that
        /// cannot be read keep their last indexed content
        #[arg(long)]
        rebuild: bool,

        /// Apply deletions the mass-deletion guard held for this source (thread or note);
        /// repeat for both. Only files confirmed gone are removed
        #[arg(long = "confirm-deletions", value_name = "SOURCE", value_parser = ["thread", "note"])]
        confirm_deletions: Vec<String>,

        /// Show what would be indexed without writing exports or databases
        #[arg(long = "dry-run")]
        dry_run: bool,

        /// Also embed note chunks with the configured provider (uploads note text); threads
        /// are never embedded, and agent searches never run this
        #[arg(long)]
        embed: bool,

        /// Output as JSON for automation/script usage
        #[arg(long)]
        json: bool,
    },
    /// Show native memory index, export, and embedding state
    Status {
        /// Output as JSON for automation/script usage
        #[arg(long)]
        json: bool,
    },
    /// Search notes (default) or older thread content in the native memory index
    Search {
        /// Words to find in indexed memory content
        #[arg(value_name = "QUERY")]
        query: String,

        /// Maximum number of results to return
        #[arg(long, default_value_t = 10)]
        limit: usize,

        /// keyword (default, fully local) or vector (notes only; sends the query to the
        /// configured embedding provider)
        #[arg(long, default_value = "keyword", value_parser = ["keyword", "vector"])]
        strategy: String,

        /// Source to search: note (default) or thread (keyword only)
        #[arg(long, default_value = "note", value_parser = ["note", "thread"])]
        source: String,

        /// Output as JSON for automation/script usage
        #[arg(long)]
        json: bool,
    },
}

#[derive(clap::Subcommand)]
enum JobCommands {
    /// Show a job's recent runs, newest first: retries grouped into one
    /// run, with each run's thread and what it posted to chats. This is the
    /// list a job run gets in its runtime context
    History {
        /// Job name (file stem)
        #[arg(value_name = "NAME")]
        name: String,

        /// How many runs to show
        #[arg(long, default_value_t = zdx_engine::jobs::history::DEFAULT_RECENT_RUNS)]
        limit: usize,

        /// Output JSON
        #[arg(long)]
        json: bool,
    },
    /// Internal: run one attempt's agent for the jobs program (`zdx-go jobs`),
    /// with the job on stdin
    #[command(hide = true)]
    Attempt {
        /// File the attempt's result JSON is written to
        #[arg(long, value_name = "PATH")]
        result: PathBuf,

        /// The job's locked descriptor, kept out of child processes
        #[arg(long, value_name = "FD")]
        lock_fd: Option<i32>,
    },
    /// Internal: resolve the settings of the jobs on stdin for the jobs
    /// program (`zdx-go jobs`)
    #[command(hide = true)]
    Resolve {
        /// Resolve the way the scheduler does
        #[arg(long)]
        scheduler: bool,

        /// Also render each run's prompt, as an attempt does
        #[arg(long)]
        prepare: bool,

        /// With `--scheduler`: change nothing (as `service status --observe`)
        #[arg(long, requires = "scheduler", conflicts_with = "prepare")]
        observe: bool,
    },
    /// Any other subcommand, with its arguments: the Go jobs program
    #[command(external_subcommand)]
    Program(Vec<OsString>),
}

#[derive(clap::Subcommand)]
enum ConfigCommands {
    /// Show the path to the config file
    Path,
    /// Initialize a default config file (if not present)
    Init,
    /// Generate a fresh config from Rust defaults (for xtask)
    Generate,
    /// Get a config value or dump full config
    Get {
        /// Configuration key (e.g. `model`, `memory.root`, `model_modes`)
        key: Option<String>,
        /// Emit JSON instead of TOML/plain value
        #[arg(long)]
        json: bool,
    },
    /// Set a configuration value (persists to ~/.zdx/config.toml, or workspace with --local)
    Set {
        /// Configuration key (e.g. `model`, `max_tokens`)
        key: String,
        /// New value
        #[arg(allow_hyphen_values = true)]
        value: String,
        /// Write to workspace `.zdx/config.toml` instead of global config
        #[arg(long)]
        local: bool,
        /// Force value to be treated as a string, avoiding type inference (e.g. "true", "123")
        #[arg(long = "string")]
        force_string: bool,
    },
    /// List workspaces (Telegram bindings + current directory) with their
    /// model settings and the layer that supplies each value
    Workspaces {
        /// Emit JSON instead of text
        #[arg(long)]
        json: bool,
    },
    /// Set one model setting (as `config workspaces` lists them) in the
    /// global config or a workspace's own overlay, checking that the config
    /// still loads first
    SetSetting {
        /// Setting key (`model`, `title_model`, `transcription.model`,
        /// `subagents.enabled`, `subagents.overrides.<name>.model`,
        /// `model_modes`)
        key: String,
        /// New value: a model spec or `mode:<name>`, `on`/`off`, or for
        /// `model_modes` a JSON array of `{name, description, primary,
        /// alternatives}`
        #[arg(allow_hyphen_values = true)]
        value: String,
        #[command(flatten)]
        target: SettingTarget,
    },
    /// Remove one model setting from the global config or a workspace's own
    /// overlay, so it falls back to the layers below
    ResetSetting {
        /// Setting key, as for `set-setting`
        key: String,
        #[command(flatten)]
        target: SettingTarget,
    },
    /// Unset/remove a configuration key
    Unset {
        /// Configuration key to remove
        key: String,
        /// Remove from workspace `.zdx/config.toml` instead of global config
        #[arg(long)]
        local: bool,
    },
}

#[derive(clap::Args)]
struct SettingTarget {
    /// Write the global config file
    #[arg(long, conflicts_with = "workspace")]
    global: bool,
    /// Write the own overlay of the workspace at DIR (default: the current
    /// directory's workspace)
    #[arg(long, value_name = "DIR")]
    workspace: Option<std::path::PathBuf>,
    /// Check the change and report where it applies, without writing
    #[arg(long)]
    dry_run: bool,
    /// Emit JSON
    #[arg(long)]
    json: bool,
}

#[derive(clap::Subcommand)]
enum BotCommands {
    /// Initialize or update the global Telegram bot settings in config.toml
    Init {
        /// Telegram bot token
        #[arg(long, value_name = "TOKEN")]
        bot_token: Option<String>,

        /// Allowlisted Telegram user ID
        #[arg(long, value_name = "USER_ID")]
        user_id: Option<i64>,
    },
    /// Manage per-chat project profiles for the Telegram bot
    Profile {
        #[command(subcommand)]
        command: BotProfileCommands,
    },
}

#[derive(clap::Subcommand)]
enum BotProfileCommands {
    /// Add a chat-to-cwd project profile to `telegram.profiles`
    Add {
        /// Profile name
        #[arg(value_name = "NAME")]
        name: String,

        /// Telegram group/supergroup chat ID
        #[arg(value_name = "CHAT_ID", allow_hyphen_values = true)]
        chat_id: i64,

        /// Working directory for this chat
        #[arg(value_name = "CWD")]
        cwd: PathBuf,
    },
}

#[derive(clap::Subcommand)]
enum ModelsCommands {
    /// Fetch and update the models registry from models.dev
    Update,
    /// List available models with the exact id to pass to `-m`
    List {
        /// Only show models from this provider (e.g. `claude-cli`, `openai`)
        #[arg(long)]
        provider: Option<String>,
        /// Include models from disabled providers (default: enabled only)
        #[arg(long)]
        all: bool,
        /// Only show models on providers covered by a subscription plan
        #[arg(long)]
        plan_only: bool,
        /// Output as JSON instead of a table
        #[arg(long)]
        json: bool,
    },
}

#[derive(clap::Subcommand)]
enum TelegramCommands {
    /// Print, as JSON, the user text a chat turn records for one incoming
    /// message (JSON `compose_user_text` fields)
    ComposeText {
        /// JSON file, or `-` for stdin
        #[arg(long, value_name = "FILE", default_value = "-")]
        file: PathBuf,
    },
    /// Print, as JSON, a final answer split into chat text, follow-ups, and
    /// media files
    ReplyParts {
        /// File holding the final answer text, or `-` for stdin
        #[arg(long, value_name = "FILE", default_value = "-")]
        file: PathBuf,
    },
    /// Print, as JSON, an incoming image made ready for a turn (inline copy,
    /// or why the model cannot see it)
    PrepareImage {
        #[arg(value_name = "FILE")]
        path: PathBuf,
    },
    /// Print, as JSON, the transcript of an incoming audio file with the
    /// transcription config of `--root` (null when none is configured)
    TranscribeAudio {
        #[arg(value_name = "FILE")]
        path: PathBuf,
        /// File name the provider sees (default: the file's own)
        #[arg(long)]
        file_name: Option<String>,
        #[arg(long)]
        mime_type: Option<String>,
    },
    /// Print, as JSON, what a Telegram gateway needs to serve this bot:
    /// allowlists, profile chats and roots, and the Mini App server
    Settings {
        /// Include the bot token. Read it through a pipe; never log it
        #[arg(long)]
        include_token: bool,
    },
    /// Create a forum topic in a supergroup with topics enabled
    CreateTopic {
        /// Telegram chat ID (supergroup)
        #[arg(long, value_name = "CHAT_ID", allow_hyphen_values = true)]
        chat_id: i64,

        /// Forum topic name
        #[arg(long, value_name = "NAME")]
        name: String,

        /// Bot token override
        #[arg(long, value_name = "TOKEN")]
        bot_token: Option<String>,
    },

    /// Post a message written in Markdown to a chat (optionally to a forum
    /// topic), rendered the way the bot renders a chat reply; prints the
    /// posted message id and, in a supergroup, its message link
    #[command(after_long_help = zdx_engine::assets::bundled().telegram_writing.trim())]
    Post {
        /// Telegram chat ID
        #[arg(long, value_name = "CHAT_ID", allow_hyphen_values = true)]
        chat_id: i64,

        /// Message body in Markdown (see below). In a shell, pass it from a
        /// file (`--text "$(cat FILE)"`): backticks inside a double-quoted
        /// argument run as commands
        #[arg(long, value_name = "MARKDOWN")]
        text: String,

        /// Optional forum topic thread ID
        #[arg(long, value_name = "THREAD_ID")]
        message_thread_id: Option<i64>,

        /// Send without sound (Telegram's `disable_notification`); recipients
        /// still get a notification
        #[arg(long)]
        silent: bool,

        /// Background recorded with the message in the destination chat's
        /// thread (not posted), for when the user answers there
        #[arg(long, value_name = "TEXT")]
        context: Option<String>,

        /// Bot token override
        #[arg(long, value_name = "TOKEN")]
        bot_token: Option<String>,

        /// Print the receipt as one JSON object instead of text
        #[arg(long)]
        json: bool,
    },

    /// Send a message to a chat (optionally to a forum topic) raw, in the
    /// given parse mode (`post` renders Markdown instead); prints the posted
    /// message id and, in a supergroup, its message link
    SendMessage {
        /// Telegram chat ID
        #[arg(long, value_name = "CHAT_ID", allow_hyphen_values = true)]
        chat_id: i64,

        /// Message body
        #[arg(long, value_name = "TEXT")]
        text: String,

        /// Optional forum topic thread ID
        #[arg(long, value_name = "THREAD_ID")]
        message_thread_id: Option<i64>,

        /// Message parse mode
        #[arg(
            long,
            value_name = "MODE",
            default_value = "html",
            value_parser = ["markdown", "markdown-v2", "html", "plain"]
        )]
        parse_mode: String,

        /// Send without sound (Telegram's `disable_notification`); recipients
        /// still get a notification
        #[arg(long)]
        silent: bool,

        /// Background recorded with the message in the destination chat's
        /// thread (not posted), for when the user answers there
        #[arg(long, value_name = "TEXT")]
        context: Option<String>,

        /// Bot token override
        #[arg(long, value_name = "TOKEN")]
        bot_token: Option<String>,

        /// Print the receipt as one JSON object instead of text
        #[arg(long)]
        json: bool,
    },
    /// Send a document (file) to a chat (optionally to a forum topic); prints
    /// the posted message id and, in a supergroup, its message link
    SendDocument {
        /// Telegram chat ID
        #[arg(long, value_name = "CHAT_ID", allow_hyphen_values = true)]
        chat_id: i64,

        /// Path to the file to send
        #[arg(long, value_name = "PATH")]
        path: String,

        /// Optional caption
        #[arg(long, value_name = "CAPTION")]
        caption: Option<String>,

        /// Optional forum topic thread ID
        #[arg(long, value_name = "THREAD_ID")]
        message_thread_id: Option<i64>,

        /// Send without sound (Telegram's `disable_notification`); recipients
        /// still get a notification
        #[arg(long)]
        silent: bool,

        /// Background recorded with the document in the destination chat's
        /// thread (not posted), for when the user answers there
        #[arg(long, value_name = "TEXT")]
        context: Option<String>,

        /// Bot token override
        #[arg(long, value_name = "TOKEN")]
        bot_token: Option<String>,

        /// Print the receipt as one JSON object instead of text
        #[arg(long)]
        json: bool,
    },
}

#[derive(clap::Subcommand)]
enum WorktreeCommands {
    /// Ensure a worktree exists for an ID
    Ensure {
        /// Stable identifier
        #[arg(value_name = "ID")]
        id: String,
    },
    /// Remove a worktree and its branch
    Remove {
        /// Path of the worktree to remove (default: current directory)
        #[arg(value_name = "PATH")]
        path: Option<String>,
    },
}

#[derive(clap::Subcommand)]
enum ShareCommands {
    /// Set up artifact sharing in your own Cloudflare account: a private R2
    /// bucket, the share Worker, an admin token, and `[telegram.share]` in
    /// the global config. Asks before it changes anything
    #[command(after_long_help = commands::share::SETUP_AFTER_HELP)]
    Setup(commands::share::SetupArgs),
}

/// Returns true when the command will start an alternate-screen Go program
/// (the chat TUI, the monitor), so tracing stderr output must be suppressed
/// to avoid painting over it. Keep this in sync with the dispatch paths
/// that exec them.
fn cli_enters_alt_screen(cli: &Cli) -> bool {
    matches!(
        &cli.command,
        None | Some(
            Commands::Monitor { .. }
                | Commands::Threads {
                    command: ThreadCommands::Resume { .. },
                }
        )
    )
}

pub fn run() -> Result<()> {
    let cli = Cli::parse();
    check_worker_exec_arg(&cli)?;

    // Eval must not even initialize the ordinary home's log or runtime.
    if let Some(Commands::Eval { port, no_open }) = &cli.command {
        return commands::eval::run(*port, *no_open);
    }
    if let Some(Commands::EvalPrepare) = &cli.command {
        return commands::eval::prepare();
    }

    if let Some(value) = cli.debug_trace.as_deref() {
        // set_var is unsafe in Rust 2024 (process-global mutation)
        unsafe {
            std::env::set_var("ZDX_DEBUG_TRACE", value);
        }
    }

    interrupt::init();

    // Initialize tracing. Disable the stderr layer when we're about to take
    // over the terminal with an alternate-screen TUI (chat, monitor, or
    // `threads resume`), so warn-level logs don't bleed onto the rendered UI.
    let is_tui = cli_enters_alt_screen(&cli);
    let _tracing_guards =
        zdx_engine::tracing_init::init(&zdx_engine::tracing_init::TracingOptions {
            stderr: !is_tui,
        });

    // one tokio runtime for everything
    let rt = tokio::runtime::Runtime::new().context("create tokio runtime")?;

    rt.block_on(dispatch(cli))
}

/// A Go coordinator's worker exec contract (`--worker-exec`), checked
/// before anything else runs (logs, config, the thread): a mismatch is the
/// whole answer.
fn check_worker_exec_arg(cli: &Cli) -> Result<()> {
    let version = match &cli.command {
        Some(
            Commands::Exec { worker_exec, .. }
            | Commands::Engine {
                command: EngineCommands::ThreadOp { worker_exec, .. },
            },
        ) => *worker_exec,
        _ => None,
    };
    if version.is_some() {
        zdx_engine::orchestration::coordinator_ops::check_worker_exec(version)?;
    }
    Ok(())
}

async fn dispatch(cli: Cli) -> Result<()> {
    // Share setup reads and writes only the global config file, so a broken
    // workspace layer does not block it.
    if let Some(Commands::Share {
        command: ShareCommands::Setup(args),
    }) = cli.command
    {
        return commands::share::setup(args).await;
    }
    // These commands read no merged config, so they run before it loads: an
    // unreadable, broken, or stalled config layer must not block repairing it,
    // the monitor, or the service state the monitor shows.
    match &cli.command {
        Some(Commands::Config { command }) => return dispatch_config(command),
        Some(Commands::Monitor { monitor_args }) => {
            let root = resolve_root(&cli.root, cli.worktree.as_deref())?;
            return commands::monitor::run(&root, monitor_args);
        }
        Some(Commands::Service { args }) => {
            return dispatch_service(args, &cli.root, cli.worktree.as_deref());
        }
        Some(Commands::Engine {
            command: EngineCommands::Launch { generations },
        }) => {
            let root = resolve_root(&cli.root, cli.worktree.as_deref())?;
            return commands::engine::launch(&root, generations);
        }
        _ => {}
    }

    let mut config = if cli.command.as_ref().is_some_and(reads_no_caller_config) {
        config::Config::default()
    } else {
        config::Config::load().context("load config")?
    };
    apply_system_prompt_override(&mut config, cli.system_prompt.as_deref());

    let Cli {
        command,
        root,
        system_prompt,
        model,
        thread_args,
        worktree,
        ..
    } = cli;

    let Some(command) = command else {
        return run_chat_command(
            &root,
            worktree.as_deref(),
            &thread_args,
            &config,
            model.as_deref(),
        )
        .await;
    };

    let context = DispatchContext {
        root: &root,
        worktree_id: worktree.as_deref(),
        thread_args: &thread_args,
        config: &config,
        model: model.as_deref(),
        system_prompt: system_prompt.as_deref(),
    };

    Box::pin(dispatch_command(command, &context)).await
}

/// The Go jobs program, run history, and the scheduler's settings read job
/// files, run records, and the scheduler's own config, never the caller's
/// (the Go program asks `zdx jobs resolve` itself). The monitor runs them
/// from its own working directory, whose config may not load. `views` and `helper` load the config of the root a request names,
/// never the caller's.
fn reads_no_caller_config(command: &Commands) -> bool {
    matches!(
        command,
        Commands::Jobs {
            command: JobCommands::Program(_)
                | JobCommands::History { .. }
                | JobCommands::Resolve {
                    scheduler: true,
                    prepare: false,
                    ..
                }
        } | Commands::Views { .. }
            | Commands::Helper { .. }
    )
}

pub(crate) fn apply_system_prompt_override(
    config: &mut config::Config,
    system_prompt: Option<&str>,
) {
    let Some(sp) = system_prompt else {
        return;
    };

    let trimmed = sp.trim();
    if trimmed.is_empty() {
        config.system_prompt = None;
        config.system_prompt_file = None;
    } else {
        config.system_prompt = Some(trimmed.to_string());
        config.system_prompt_file = None;
    }
}

fn resolve_root(root: &str, worktree_id: Option<&str>) -> Result<PathBuf> {
    let root_path = PathBuf::from(root);
    if let Some(id) = worktree_id {
        worktree::ensure_worktree(&root_path, id)
            .with_context(|| format!("ensure worktree for '{id}'"))
    } else {
        Ok(root_path)
    }
}

async fn run_chat_command(
    root: &str,
    worktree_id: Option<&str>,
    thread_args: &ThreadArgs,
    config: &config::Config,
    model_override: Option<&str>,
) -> Result<()> {
    let thread_opts: ThreadPersistenceOptions = thread_args.into();
    let root_path = resolve_root(root, worktree_id)?;
    let root_string = root_path.to_string_lossy().to_string();
    commands::chat::run(&root_string, &thread_opts, config, model_override).await
}

struct DispatchContext<'a> {
    root: &'a str,
    worktree_id: Option<&'a str>,
    thread_args: &'a ThreadArgs,
    config: &'a config::Config,
    /// Global `--model`; only interactive chat reads it.
    model: Option<&'a str>,
    /// Global `--system-prompt`, already applied to `config`. Kept so a run
    /// that reloads config for another root can apply it again.
    system_prompt: Option<&'a str>,
}

/// `zdx engine send --delivery`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum DeliveryArg {
    Queue,
    Steer,
}

#[allow(clippy::struct_excessive_bools)]
struct ExecCommandInput {
    prompt: Option<String>,
    prompt_file: Option<PathBuf>,
    images_file: Option<PathBuf>,
    filter: Option<String>,
    stream: bool,
    effective_system_prompt_file: Option<PathBuf>,
    model: Option<String>,
    tools: Option<String>,
    no_tools: bool,
    no_background_commands: bool,
    no_system_prompt: bool,
    no_skills: bool,
    subagent: Option<String>,
    activity_kind: Option<String>,
    activity_parent_thread_id: Option<String>,
    activity_subagent_name: Option<String>,
    steer_file: Option<PathBuf>,
    worker_exec: Option<u32>,
    helper_prompt_parts: Option<String>,
    stop_at_tool_calls: bool,
    eval_input: Option<zdx_engine::core::agent::EvalInputCheck>,
}

struct ImagineCommandInput {
    prompt: String,
    out: Option<String>,
    model: Option<String>,
    aspect: Option<String>,
    size: Option<String>,
    source: Vec<String>,
    format: Option<String>,
    quality: Option<String>,
    complexity: Option<String>,
    frames: Option<u32>,
    frame_ms: Option<u32>,
    markup: Option<String>,
}

struct SpeakCommandInput {
    text: String,
    out: Option<String>,
    model: Option<String>,
    voice: Option<String>,
    format: Option<String>,
}

fn read_exec_input_file(path: &std::path::Path, description: &str) -> Result<String> {
    std::fs::read_to_string(path).with_context(|| format!("read {description} {}", path.display()))
}

fn resolve_exec_prompt(
    prompt: Option<String>,
    prompt_file: Option<&std::path::Path>,
) -> Result<String> {
    match (prompt, prompt_file) {
        (Some(prompt), None) => Ok(prompt),
        (None, Some(path)) => read_exec_input_file(path, "prompt file"),
        (Some(_), Some(_)) => anyhow::bail!(
            "exec prompt must be provided either via --prompt or --prompt-file, not both"
        ),
        (None, None) => anyhow::bail!("exec prompt is required"),
    }
}

async fn run_exec_command(context: &DispatchContext<'_>, input: ExecCommandInput) -> Result<()> {
    let thread_opts: ThreadPersistenceOptions = context.thread_args.into();
    let root_path = resolve_root(context.root, context.worktree_id)?;
    let root_string = root_path.to_string_lossy().to_string();
    let prompt = resolve_exec_prompt(input.prompt, input.prompt_file.as_deref())?;
    let images: Vec<zdx_engine::orchestration::updates::InputImage> = input
        .images_file
        .as_deref()
        .map(|path| read_exec_input_file(path, "images file"))
        .transpose()?
        .map(|json| serde_json::from_str(&json))
        .transpose()
        .context("parse --images-file")?
        .unwrap_or_default();
    let helper_prompt_parts = input
        .helper_prompt_parts
        .as_deref()
        .map(serde_json::from_str::<zdx_engine::core::usage_request::PromptBytes>)
        .transpose()
        .context("parse --helper-prompt-parts")?
        .map(|parts| parts.helper_parts());
    let effective_prompt = input
        .effective_system_prompt_file
        .as_deref()
        .map(|path| read_exec_input_file(path, "effective system prompt file"))
        .transpose()?
        .map(|prompt| zdx_engine::core::context::EffectivePrompt {
            prompt: Some(prompt),
            ..Default::default()
        });
    commands::exec::run(commands::exec::ExecRunOptions {
        root: &root_string,
        thread_opts: &thread_opts,
        prompt: &prompt,
        images: &images,
        config: context.config,
        model_override: input.model.as_deref(),
        effective_prompt_override: effective_prompt.as_ref(),
        tool_timeout_override: None,
        event_filter_override: input.filter.as_deref(),
        stream: input.stream,
        tools_override: input.tools.as_deref(),
        no_tools: input.no_tools,
        no_background_commands: input.no_background_commands,
        no_system_prompt: input.no_system_prompt,
        no_skills: input.no_skills,
        subagent: input.subagent.as_deref(),
        skill_scope: None,
        activity_kind: input.activity_kind.as_deref(),
        activity_parent_thread_id: input.activity_parent_thread_id.as_deref(),
        activity_subagent_name: input.activity_subagent_name.as_deref(),
        steer_file: input.steer_file,
        worker: input.worker_exec.is_some(),
        helper_prompt_parts,
        stop_at_tool_calls: input.stop_at_tool_calls,
        eval_input: input.eval_input,
    })
    .await
}

async fn run_imagine_command(
    context: &DispatchContext<'_>,
    input: ImagineCommandInput,
) -> Result<()> {
    let root_path = resolve_root(context.root, context.worktree_id)?;
    commands::imagine::run(commands::imagine::ImagineRunOptions {
        root: &root_path,
        prompt: &input.prompt,
        out: input.out.as_deref(),
        model_override: input.model.as_deref(),
        aspect: input.aspect.as_deref(),
        size: input.size.as_deref(),
        source: &input.source,
        format: input.format.as_deref(),
        quality: input.quality.as_deref(),
        complexity: input.complexity.as_deref(),
        frames: input.frames,
        frame_ms: input.frame_ms,
        markup: input.markup.as_deref(),
        config: context.config,
    })
    .await
}

async fn run_speak_command(context: &DispatchContext<'_>, input: SpeakCommandInput) -> Result<()> {
    let root_path = resolve_root(context.root, context.worktree_id)?;
    commands::speak::run(commands::speak::SpeakRunOptions {
        root: &root_path,
        text: &input.text,
        out: input.out.as_deref(),
        model: input.model.as_deref(),
        voice: input.voice.as_deref(),
        format: input.format.as_deref(),
        config: context.config,
    })
    .await
}

#[allow(clippy::too_many_lines)]
async fn dispatch_command(command: Commands, context: &DispatchContext<'_>) -> Result<()> {
    match command {
        Commands::Bot {
            command,
            gateway_args,
        } => dispatch_bot(command, &gateway_args, context),
        Commands::Exec {
            prompt,
            prompt_file,
            images_file,
            filter,
            stream,
            no_system_prompt,
            no_skills,
            effective_system_prompt_file,
            model,
            tools,
            no_tools,
            no_background_commands,
            subagent,
            activity_kind,
            activity_parent_thread_id,
            activity_subagent_name,
            steer_file,
            worker_exec,
            helper_prompt_parts,
            stop_at_tool_calls,
            eval_resolve,
            eval_expect,
        } => {
            use zdx_engine::core::agent::EvalInputCheck;
            run_exec_command(
                context,
                ExecCommandInput {
                    prompt,
                    prompt_file,
                    images_file,
                    filter,
                    stream,
                    effective_system_prompt_file,
                    model,
                    tools,
                    no_tools,
                    no_background_commands,
                    no_system_prompt,
                    no_skills,
                    subagent,
                    activity_kind,
                    activity_parent_thread_id,
                    activity_subagent_name,
                    steer_file,
                    worker_exec,
                    helper_prompt_parts,
                    stop_at_tool_calls,
                    eval_input: eval_resolve
                        .map(EvalInputCheck::Resolve)
                        .or(eval_expect.map(EvalInputCheck::Expect)),
                },
            )
            .await
        }
        Commands::Threads { command } => dispatch_threads(command, context).await,
        Commands::Stats { days, json } => commands::stats::run(context.config, days, json),
        Commands::Quota { args } => {
            let root = resolve_root(context.root, context.worktree_id)?;
            commands::quota::run(&root, args)
        }
        Commands::Bg { command } => dispatch_bg(command).await,
        Commands::Service { args } => dispatch_service(&args, context.root, context.worktree_id),
        Commands::Imagine {
            prompt,
            out,
            model,
            aspect,
            size,
            source,
            format,
            quality,
            complexity,
            frames,
            frame_ms,
            markup,
        } => {
            run_imagine_command(
                context,
                ImagineCommandInput {
                    prompt,
                    out,
                    model,
                    aspect,
                    size,
                    source,
                    format,
                    quality,
                    complexity,
                    frames,
                    frame_ms,
                    markup,
                },
            )
            .await
        }
        Commands::Speak {
            text,
            out,
            model,
            voice,
            format,
        } => {
            run_speak_command(
                context,
                SpeakCommandInput {
                    text,
                    out,
                    model,
                    voice,
                    format,
                },
            )
            .await
        }
        Commands::Transcribe {
            list_models: true,
            json,
            ..
        } => commands::transcribe::list_models(context.config, json),
        Commands::Transcribe {
            file,
            model,
            language,
            vocabulary,
            diarize,
            json,
            list_models: false,
        } => {
            commands::transcribe::run(commands::transcribe::TranscribeRunOptions {
                file: file.as_deref(),
                model: model.as_deref(),
                language: language.as_deref(),
                vocabulary: &vocabulary,
                diarize,
                json,
                config: context.config,
            })
            .await
        }
        Commands::AskMedia {
            file,
            prompt,
            model,
            json,
        } => {
            commands::ask_media::run(commands::ask_media::AskMediaRunOptions {
                file: file.as_deref(),
                prompt: &prompt,
                model: model.as_deref(),
                json,
                config: context.config,
            })
            .await
        }
        Commands::Memory { command } => dispatch_memory(command, context).await,
        Commands::Jobs { command } => Box::pin(dispatch_jobs(command, context)).await,
        Commands::Engine { command } => Box::pin(dispatch_engine(command, context)).await,
        Commands::Config { command } => dispatch_config(&command),
        Commands::Login {
            anthropic,
            claude_cli,
            openai_codex,
            antigravity,
            grok_build,
            muse_code,
            github_copilot,
            account,
        } => dispatch_auth(
            "login",
            [
                (anthropic, AuthProvider::Anthropic),
                (claude_cli, AuthProvider::ClaudeCli),
                (openai_codex, AuthProvider::OpenaiCodex),
                (antigravity, AuthProvider::Antigravity),
                (grok_build, AuthProvider::GrokBuild),
                (muse_code, AuthProvider::MuseCode),
                (github_copilot, AuthProvider::GithubCopilot),
            ],
            account.as_deref(),
            context,
        ),
        Commands::Logout {
            anthropic,
            claude_cli,
            openai_codex,
            antigravity,
            grok_build,
            muse_code,
            github_copilot,
            account,
        } => dispatch_auth(
            "logout",
            [
                (anthropic, AuthProvider::Anthropic),
                (claude_cli, AuthProvider::ClaudeCli),
                (openai_codex, AuthProvider::OpenaiCodex),
                (antigravity, AuthProvider::Antigravity),
                (grok_build, AuthProvider::GrokBuild),
                (muse_code, AuthProvider::MuseCode),
                (github_copilot, AuthProvider::GithubCopilot),
            ],
            account.as_deref(),
            context,
        ),
        Commands::Models { command } => dispatch_models(command, context).await,
        Commands::Eval { .. } | Commands::EvalPrepare => unreachable!("handled before logging"),
        Commands::Monitor { monitor_args } => dispatch_monitor(&monitor_args, context),
        Commands::Git { args } => {
            let root = resolve_root(context.root, context.worktree_id)?;
            commands::git::run(&root, args)
        }
        Commands::Secret { args } => {
            let root = resolve_root(context.root, context.worktree_id)?;
            commands::secret::run(&root, args)
        }
        Commands::Share {
            command: ShareCommands::Setup(args),
        } => commands::share::setup(args).await,
        Commands::Telegram { command } => dispatch_telegram(command, context).await,
        Commands::Helper { file, local } => commands::telegram::helper(&file, local).await,
        Commands::Views { file, local } => {
            let root = resolve_root(context.root, context.worktree_id)?;
            commands::engine::view(&root, &file, local).await
        }
        Commands::Worktree { command } => dispatch_worktree(command, context),
    }
}

fn parse_aspect_ratio(value: &str) -> std::result::Result<String, String> {
    let trimmed = value.trim();
    match trimmed {
        "1:1" | "2:3" | "3:2" | "3:4" | "4:3" | "4:5" | "5:4" | "9:16" | "16:9" | "21:9"
        | "1:4" | "4:1" | "1:8" | "8:1" => Ok(trimmed.to_string()),
        _ => Err(format!(
            "Invalid aspect ratio '{value}'. Valid values: 1:1, 2:3, 3:2, 3:4, 4:3, 4:5, 5:4, 9:16, 16:9, 21:9, 4:1, 1:4, 8:1, 1:8"
        )),
    }
}

fn parse_image_size(value: &str) -> std::result::Result<String, String> {
    let trimmed = value.trim();
    // 512px is case-sensitive per Gemini API docs
    if trimmed == "512px" {
        return Ok("512px".to_string());
    }
    let normalized = trimmed.to_ascii_uppercase();
    match normalized.as_str() {
        "1K" | "2K" | "4K" | "8K" => Ok(normalized),
        _ => Err(format!(
            "Invalid image size '{value}'. Valid values: 512px, 1K, 2K, 4K, 8K"
        )),
    }
}

fn dispatch_bot(
    command: Option<BotCommands>,
    gateway_args: &[String],
    context: &DispatchContext<'_>,
) -> Result<()> {
    match command {
        None => {
            let root_path = resolve_root(context.root, context.worktree_id)?;
            commands::bot::run_gateway(context.config, &root_path, gateway_args)
        }
        Some(BotCommands::Init { bot_token, user_id }) => commands::bot::init(
            context.config,
            commands::bot::BotInitOptions { bot_token, user_id },
        ),
        Some(BotCommands::Profile { command }) => match command {
            BotProfileCommands::Add { name, chat_id, cwd } => {
                commands::bot::add_profile(context.config, &name, chat_id, &cwd)
            }
        },
    }
}

async fn dispatch_bg(command: BgCommands) -> Result<()> {
    match command {
        BgCommands::List { json } => commands::bg::list(json),
        BgCommands::Kill { bg_id } => commands::bg::kill(&bg_id).await,
    }
}

/// Every `zdx service` subcommand is the Go lifecycle (`zdx-go service`),
/// with its flags, then `--` and its target, so a target is never read as a
/// flag. Only `install` reads the root (and so the worktree); the others get
/// `/`, which always resolves, so a `--root` that does not exist never blocks
/// them.
fn dispatch_service(args: &[OsString], root: &str, worktree_id: Option<&str>) -> Result<()> {
    // Only `install` reads the root (the services it installs run there).
    let root = if args.first().is_some_and(|command| command == "install") {
        resolve_root(root, worktree_id)?
    } else {
        PathBuf::from("/")
    };
    commands::service::delegate(&root, args)
}

async fn dispatch_threads(command: ThreadCommands, context: &DispatchContext<'_>) -> Result<()> {
    match command {
        ThreadCommands::List { all, workers } => commands::threads::list(all, workers),
        ThreadCommands::Show { id } => commands::threads::show(&id, context.config),
        ThreadCommands::Inspect { id, json } => commands::threads::inspect(&id, json),
        ThreadCommands::Resume { id } => {
            commands::threads::resume(id, &resolve_root(context.root, context.worktree_id)?)
        }
        ThreadCommands::Rename { id, title } => commands::threads::rename(&id, &title),
        ThreadCommands::Append { id, role, text } => commands::threads::append(&id, &role, &text),
        ThreadCommands::Update { id, file } => commands::threads::update(&id, &file).await,
        ThreadCommands::RecordDelivery {
            id,
            file,
            turn,
            holder,
        } => commands::threads::record_delivery(&id, &file, turn, holder).await,
        ThreadCommands::Reset { id } => commands::threads::reset(&id).await,
        ThreadCommands::Resolve { chat, topic } => commands::threads::resolve(chat, topic),
        ThreadCommands::Reindex => commands::threads::reindex(),
        ThreadCommands::Export { force, dry_run } => commands::threads::export(force, dry_run),
        ThreadCommands::Search {
            query,
            date,
            date_start,
            date_end,
            limit,
            json,
        } => commands::threads::search(commands::threads::SearchCommandOptions {
            query,
            date,
            date_start,
            date_end,
            limit,
            json,
        }),
        ThreadCommands::Tools {
            tool,
            failed,
            date,
            date_start,
            date_end,
            limit,
            json,
        } => commands::threads::tools(commands::threads::ToolsCommandOptions {
            tool,
            failed,
            date,
            date_start,
            date_end,
            limit,
            json,
        }),
    }
}

async fn dispatch_memory(command: MemoryCommands, context: &DispatchContext<'_>) -> Result<()> {
    match command {
        MemoryCommands::Index {
            force,
            rebuild,
            confirm_deletions,
            dry_run,
            embed,
            json,
        } => {
            commands::memory::index(
                context.config,
                commands::memory::IndexCommandOptions {
                    force,
                    rebuild,
                    dry_run,
                    embed,
                    json,
                    confirm_deletions,
                },
            )
            .await
        }
        MemoryCommands::Status { json } => commands::memory::status(context.config, json),
        MemoryCommands::Search {
            query,
            limit,
            strategy,
            source,
            json,
        } => {
            commands::memory::search(
                &commands::memory::SearchCommandOptions {
                    query,
                    limit,
                    strategy,
                    source,
                    json,
                },
                context.config,
            )
            .await
        }
    }
}

#[allow(clippy::too_many_lines)] // one match over the engine subcommands
async fn dispatch_engine(command: EngineCommands, context: &DispatchContext<'_>) -> Result<()> {
    let root_path = resolve_root(context.root, context.worktree_id)?;
    match command {
        EngineCommands::Launch { generations } => {
            commands::engine::launch(&root_path, &generations)
        }
        EngineCommands::ChatTurn {
            thread,
            input,
            steer_file,
            run_lease_fd,
            protocol,
        } => {
            Box::pin(commands::engine::chat_turn(
                thread,
                input,
                steer_file,
                run_lease_fd,
                protocol,
            ))
            .await
        }
        EngineCommands::ThreadOp {
            protocol,
            run_lease_fd,
            interrupted,
            worker_exec,
        } => {
            commands::engine::thread_op(
                &root_path,
                protocol,
                run_lease_fd,
                interrupted,
                worker_exec,
            )
            .await
        }
        EngineCommands::ReconcileTurn {
            thread,
            input,
            since_lines,
            run_lease_fd,
            protocol,
        } => commands::engine::reconcile_turn(thread, input, since_lines, run_lease_fd, protocol),
        EngineCommands::Send {
            thread,
            ordinary,
            route_chat,
            route_topic,
            images,
            rerun,
            prompt,
            prompt_file,
            profile,
            model,
            wait,
            delivery,
        } => {
            let prompt = if rerun {
                String::new()
            } else {
                resolve_exec_prompt(prompt, prompt_file.as_deref())?
            };
            commands::engine::send(commands::engine::SendOptions {
                root: root_path,
                thread_id: thread.as_deref(),
                profile: profile.as_deref(),
                ordinary,
                rerun,
                route: route_chat.map(|chat| zdx_engine::orchestration::protocol::Route {
                    chat,
                    topic: route_topic,
                }),
                images: &images,
                model: model.as_deref(),
                prompt,
                wait,
                delivery: match delivery {
                    DeliveryArg::Queue => zdx_engine::orchestration::protocol::Delivery::Queue,
                    DeliveryArg::Steer => zdx_engine::orchestration::protocol::Delivery::Steer,
                },
            })
            .await
        }
        EngineCommands::Status { thread, json } => {
            commands::engine::status(thread.as_deref(), json).await
        }
        EngineCommands::Cancel {
            thread,
            worker,
            keep_queue,
            input,
            turn,
        } => {
            commands::engine::cancel(commands::engine::CancelOptions {
                thread_id: thread.as_deref(),
                worker: worker.as_deref(),
                keep_queue,
                input,
                turn,
            })
            .await
        }
        EngineCommands::Feedback {
            thread,
            user_id,
            file,
        } => commands::engine::feedback(&thread, user_id, &root_path, &file).await,
        EngineCommands::Release {
            thread,
            turn,
            holder,
            force,
        } => commands::engine::release(&thread, turn, holder, force).await,
    }
}

async fn dispatch_jobs(command: JobCommands, context: &DispatchContext<'_>) -> Result<()> {
    if context.model.is_some() {
        anyhow::bail!("--model is not supported for jobs; set `model:` in the job file");
    }
    let root_path = resolve_root(context.root, context.worktree_id)?;
    let caller = commands::jobs::Caller {
        root: &root_path,
        config: context.config,
        system_prompt_override: context.system_prompt,
    };
    match command {
        JobCommands::Attempt { result, lock_fd } => {
            Box::pin(commands::jobs::attempt(&caller, &result, lock_fd)).await
        }
        JobCommands::Resolve {
            scheduler,
            prepare,
            observe,
        } => {
            if observe {
                zdx_engine::observe::enable();
            }
            commands::jobs::resolve(&caller, scheduler, prepare)
        }
        JobCommands::History { name, limit, json } => commands::jobs::history(&name, limit, json),
        JobCommands::Program(args) => commands::jobs::delegate(
            &commands::jobs::Delegated {
                root: &root_path,
                system_prompt: context.system_prompt,
                no_thread: context.thread_args.no_save,
                thread: context.thread_args.thread.as_deref(),
            },
            args,
        ),
    }
}

fn dispatch_config(command: &ConfigCommands) -> Result<()> {
    match command {
        ConfigCommands::Path => {
            commands::config::path();
            Ok(())
        }
        ConfigCommands::Init => commands::config::init(),
        ConfigCommands::Generate => commands::config::generate(),
        ConfigCommands::Get { key, json } => commands::config::get(key.as_deref(), *json),
        ConfigCommands::Set {
            key,
            value,
            local,
            force_string,
        } => commands::config::set(key, value, *local, *force_string),
        ConfigCommands::Workspaces { json } => commands::config::workspaces(*json),
        ConfigCommands::Unset { key, local } => commands::config::unset(key, *local),
        ConfigCommands::SetSetting { key, value, target } => commands::config::change_setting(
            key,
            Some(value),
            &commands::config::Target {
                global: target.global,
                workspace: target.workspace.as_deref(),
                dry_run: target.dry_run,
                json: target.json,
            },
        ),
        ConfigCommands::ResetSetting { key, target } => commands::config::change_setting(
            key,
            None,
            &commands::config::Target {
                global: target.global,
                workspace: target.workspace.as_deref(),
                dry_run: target.dry_run,
                json: target.json,
            },
        ),
    }
}

fn dispatch_auth(
    action: &str,
    flags: [(bool, AuthProvider); 7],
    account: Option<&str>,
    context: &DispatchContext<'_>,
) -> Result<()> {
    let provider = select_auth_provider(flags)?;
    let root = resolve_root(context.root, context.worktree_id)?;
    commands::auth::run(&root, action, provider.key(), account)
}

async fn dispatch_models(command: ModelsCommands, context: &DispatchContext<'_>) -> Result<()> {
    match command {
        ModelsCommands::Update => commands::models::update(context.config).await,
        ModelsCommands::List {
            provider,
            all,
            plan_only,
            json,
        } => commands::models::list(context.config, provider.as_deref(), all, plan_only, json),
    }
}

async fn dispatch_telegram(command: TelegramCommands, context: &DispatchContext<'_>) -> Result<()> {
    match command {
        TelegramCommands::ComposeText { file } => commands::telegram::compose_text(&file),
        TelegramCommands::PrepareImage { path } => commands::telegram::prepare_image(&path),
        TelegramCommands::TranscribeAudio {
            path,
            file_name,
            mime_type,
        } => {
            let root = resolve_root(context.root, context.worktree_id)?;
            commands::telegram::transcribe_audio(&path, file_name, mime_type, &root).await
        }
        TelegramCommands::ReplyParts { file } => commands::telegram::reply_parts(&file),
        TelegramCommands::Settings { include_token } => {
            let root = resolve_root(context.root, context.worktree_id)?;
            commands::telegram::settings(context.config, &root, include_token)
        }
        TelegramCommands::CreateTopic {
            chat_id,
            name,
            bot_token,
        } => commands::telegram::create_topic(context.config, bot_token, chat_id, &name).await,
        TelegramCommands::Post {
            chat_id,
            text,
            message_thread_id,
            silent,
            context: post_context,
            bot_token,
            json,
        } => {
            commands::telegram::post(
                context.config,
                bot_token,
                chat_id,
                message_thread_id,
                &text,
                silent,
                post_context.as_deref(),
                json,
            )
            .await
        }
        TelegramCommands::SendMessage {
            chat_id,
            text,
            message_thread_id,
            parse_mode,
            silent,
            context: post_context,
            bot_token,
            json,
        } => {
            commands::telegram::send_message(
                context.config,
                bot_token,
                chat_id,
                message_thread_id,
                &text,
                &parse_mode,
                silent,
                post_context.as_deref(),
                json,
            )
            .await
        }
        TelegramCommands::SendDocument {
            chat_id,
            path,
            caption,
            message_thread_id,
            silent,
            context: post_context,
            bot_token,
            json,
        } => {
            commands::telegram::send_document(
                context.config,
                bot_token,
                chat_id,
                message_thread_id,
                &path,
                caption.as_deref(),
                silent,
                post_context.as_deref(),
                json,
            )
            .await
        }
    }
}

fn dispatch_monitor(args: &[String], context: &DispatchContext<'_>) -> Result<()> {
    let root_path = resolve_root(context.root, context.worktree_id)?;
    commands::monitor::run(&root_path, args)
}

fn dispatch_worktree(command: WorktreeCommands, context: &DispatchContext<'_>) -> Result<()> {
    match command {
        WorktreeCommands::Ensure { id } => commands::worktree::ensure(context.root, &id),
        WorktreeCommands::Remove { path } => commands::worktree::remove(path.as_deref()),
    }
}

#[derive(Clone, Copy)]
enum AuthProvider {
    Anthropic,
    ClaudeCli,
    OpenaiCodex,
    Antigravity,
    GrokBuild,
    MuseCode,
    GithubCopilot,
}

impl AuthProvider {
    /// The provider key `zdx-go auth` takes.
    fn key(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::ClaudeCli => "claude-cli",
            Self::OpenaiCodex => "openai-codex",
            Self::Antigravity => "google-antigravity",
            Self::GrokBuild => "grok-build",
            Self::MuseCode => "muse-code",
            Self::GithubCopilot => "github-copilot",
        }
    }
}

/// The one provider whose flag is set.
fn select_auth_provider(flags: [(bool, AuthProvider); 7]) -> Result<AuthProvider> {
    let mut selected = flags
        .into_iter()
        .filter_map(|(set, provider)| set.then_some(provider));
    match (selected.next(), selected.next()) {
        (Some(provider), None) => Ok(provider),
        _ => anyhow::bail!(
            "Please specify a provider: --anthropic, --claude-cli, --openai-codex, --antigravity, --grok-build, --muse-code, or --github-copilot"
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    use clap::Parser;

    use super::*;

    #[test]
    fn exec_accepts_prompt_file_without_prompt() {
        let cli = Cli::try_parse_from(["zdx", "exec", "--prompt-file", "/tmp/prompt.txt"])
            .expect("prompt-file should satisfy exec prompt requirement");

        match cli.command.expect("subcommand should parse") {
            Commands::Exec {
                prompt,
                prompt_file,
                ..
            } => {
                assert_eq!(prompt, None);
                assert_eq!(prompt_file, Some(PathBuf::from("/tmp/prompt.txt")));
            }
            _ => panic!("expected exec command"),
        }
    }

    #[test]
    fn exec_requires_prompt_or_prompt_file() {
        let message = match Cli::try_parse_from(["zdx", "exec"]) {
            Ok(_) => panic!("exec should require input"),
            Err(err) => err.to_string(),
        };

        assert!(message.contains("--prompt"));
    }

    #[test]
    fn resolve_exec_prompt_reads_prompt_file() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock should be after unix epoch")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "zdx-cli-prompt-file-test-{}-{unique}.txt",
            std::process::id()
        ));
        fs::write(&path, "prompt from file\n").expect("test should write prompt file");

        let resolved =
            resolve_exec_prompt(None, Some(path.as_path())).expect("prompt file should load");
        assert_eq!(resolved, "prompt from file\n");

        let _ = fs::remove_file(path);
    }
}
