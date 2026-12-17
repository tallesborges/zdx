//! Embedded assets for ZDX: prompts, default configs, bundled skills, and subagents.
//!
//! This crate owns raw asset content and exposes them as `&'static str` / `&'static [u8]`
//! constants so the runtime crates can reference them without pulling in their own
//! include paths.

// ---------------------------------------------------------------------------
// Prompt templates
// ---------------------------------------------------------------------------

/// Shared identity prompt for ZDX-coded agent surfaces.
pub const IDENTITY_PROMPT_TEMPLATE: &str = include_str!("../prompts/identity_prompt.md");

/// Prompt template for handoff generation (shared with TUI).
pub const HANDOFF_PROMPT_TEMPLATE: &str = include_str!("../prompts/handoff_prompt.md");

/// Prompt template for the `/prompt-builder` slash command (shared with TUI).
pub const PROMPT_BUILDER_PROMPT_TEMPLATE: &str =
    include_str!("../prompts/prompt_builder_prompt.md");

/// Prompt template for auto thread-title generation (shared with TUI).
pub const THREAD_TITLE_PROMPT_TEMPLATE: &str = include_str!("../prompts/thread_title_prompt.md");

/// Prompt template for thread TLDR/recap generation (shared with TUI).
pub const THREAD_TLDR_PROMPT_TEMPLATE: &str = include_str!("../prompts/thread_tldr_prompt.md");

/// Prompt template for system prompt assembly (`MiniJinja`).
pub const SYSTEM_PROMPT_TEMPLATE: &str = include_str!("../prompts/system_prompt_template.md");

/// Named `MiniJinja` partials shared by the system prompt template and the
/// non-interactive subagent suffix (`{% include "<name>" %}`), so each block has
/// one source.
pub const PROMPT_PARTIALS: &[(&str, &str)] = &[
    (
        "project_instructions",
        include_str!("../prompts/partials/project_instructions.md"),
    ),
    (
        "runtime_layers",
        include_str!("../prompts/partials/runtime_layers.md"),
    ),
    (
        "safety_rules",
        include_str!("../prompts/partials/safety_rules.md"),
    ),
];

/// Appended to a named subagent's prompt when it runs non-interactively (job
/// `subagent:`): project instructions, Safety/Git rules, and runtime layers.
pub const NON_INTERACTIVE_SUBAGENT_SUFFIX_TEMPLATE: &str =
    include_str!("../prompts/non_interactive_subagent_suffix.md");

/// Built-in instruction layer for headless job behavior.
pub const JOB_INSTRUCTION_LAYER: &str =
    include_str!("../instruction_layers/job_instruction_layer.md");

/// Instruction layer for non-interactive exec mode.
pub const EXEC_INSTRUCTION_LAYER: &str =
    include_str!("../instruction_layers/exec_instruction_layer.md");

/// Instruction layer for an orchestrator worker's exec runs, on top of the
/// exec layer.
pub const WORKER_INSTRUCTION_LAYER: &str =
    include_str!("../instruction_layers/worker_instruction_layer.md");

/// Instruction layer for interactive TUI chat.
pub const CHAT_INSTRUCTION_LAYER: &str =
    include_str!("../instruction_layers/chat_instruction_layer.md");

/// Instruction layer for zdit's chat pane.
pub const ZDIT_INSTRUCTION_LAYER: &str =
    include_str!("../instruction_layers/zdit_instruction_layer.md");

/// Instruction layer for Telegram bot: the reply rules, then the writing
/// guide shared with outbound posts ([`TELEGRAM_WRITING`]), once.
pub const TELEGRAM_INSTRUCTION_LAYER: &str = concat!(
    include_str!("../instruction_layers/telegram_instruction_layer.md"),
    "\n",
    include_str!("../instruction_layers/telegram_writing.md"),
);

/// How to write a Telegram message (Markdown, formatting, length), whoever
/// sends it: a chat reply or an outbound post. Part of the Telegram layer and
/// the job Telegram layer, and the long help of `zdx telegram post`.
pub const TELEGRAM_WRITING: &str = include_str!("../instruction_layers/telegram_writing.md");

/// Layer for a job whose prompt mentions Telegram: how its posts go out,
/// then the writing guide. No chat-reply rules: a job's final output is not
/// posted.
pub const JOB_TELEGRAM_LAYER: &str = concat!(
    include_str!("../instruction_layers/job_telegram_layer.md"),
    "\n",
    include_str!("../instruction_layers/telegram_writing.md"),
);

/// Prompt template for read thread tool (shared with tool execution).
pub const READ_THREAD_PROMPT_TEMPLATE: &str = include_str!("../prompts/read_thread_prompt.md");

// ---------------------------------------------------------------------------
// Default TOML configs
// ---------------------------------------------------------------------------

/// Embedded `default_config.toml`.
pub const DEFAULT_CONFIG_TOML: &str = include_str!("../default_config.toml");

/// Embedded `default_models.toml`.
pub const DEFAULT_MODELS_TOML: &str = include_str!("../default_models.toml");

/// Embedded `model_overrides.toml`: post-fetch overrides for `zdx models update`.
pub const MODEL_OVERRIDES_TOML: &str = include_str!("../model_overrides.toml");

/// Embedded `audio_providers.toml`: shipped `ask_media` audio request settings
/// for built-in providers, keyed by config section name.
pub const AUDIO_PROVIDERS_TOML: &str = include_str!("../audio_providers.toml");

// ---------------------------------------------------------------------------
// Built-in subagent definitions
// ---------------------------------------------------------------------------

/// Built-in `explorer` subagent definition.
pub const EXPLORER_SUBAGENT: &str = include_str!("../subagents/explorer.md");

/// Built-in `oracle` subagent definition.
pub const ORACLE_SUBAGENT: &str = include_str!("../subagents/oracle.md");

/// Built-in `html-artifact-specialist` subagent definition (writes one HTML
/// artifact).
pub const HTML_ARTIFACT_SPECIALIST_SUBAGENT: &str = concat!(
    include_str!("../subagents/html-artifact-specialist.md"),
    "\n",
    include_str!("../bundled_skills/html-artifacts/references/diagrams.md"),
);

/// Built-in reserved `orchestrator` profile definition (persistent home base).
pub const ORCHESTRATOR_SUBAGENT: &str = include_str!("../subagents/orchestrator.md");

// ---------------------------------------------------------------------------
// Share Worker
// ---------------------------------------------------------------------------

/// The share Worker's source, `apps/share/src/index.ts`, unchanged:
/// `zdx share setup` writes it next to a generated wrangler config and
/// deploys it to the user's own Cloudflare account.
pub const SHARE_WORKER_SOURCE: &str = include_str!("../../../apps/share/src/index.ts");

// ---------------------------------------------------------------------------
// Bundled skills (materialized into `$ZDX_HOME/bundled-skills` at runtime)
// ---------------------------------------------------------------------------

/// Embedded bundled-skill files: `(path relative to bundled_skills/, bytes)`.
pub const BUNDLED_SKILL_FILES: &[(&str, &[u8])] =
    include!(concat!(env!("OUT_DIR"), "/bundled_skills_manifest.rs"));

// ---------------------------------------------------------------------------
// Bundled custom slash commands (loaded in-memory at runtime)
// ---------------------------------------------------------------------------

/// Embedded bundled-command files: `(path relative to bundled_commands/,
/// bytes)`. The file stem becomes the slash command name; the bytes are the raw
/// Markdown body (with optional `description` frontmatter).
pub const BUNDLED_COMMAND_FILES: &[(&str, &[u8])] =
    include!(concat!(env!("OUT_DIR"), "/bundled_commands_manifest.rs"));
