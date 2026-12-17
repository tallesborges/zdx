# zdx-assets development guide

Scope: embedded asset content (prompts, instruction layers, default TOMLs, bundled skills, bundled commands, built-in subagents). No runtime logic.

## Where things are

- `src/lib.rs`: `&'static str` constants + `BUNDLED_SKILL_FILES` / `BUNDLED_COMMAND_FILES` (`(relative path, bytes)` slices)
- `build.rs`: generates the bundled-skill and bundled-command file slices from `bundled_skills/` and `bundled_commands/`
- `prompts/`: shared prompt templates (identity, system, handoff, thread title, read_thread)
- `prompts/partials/*.md`: named MiniJinja partials (`project_instructions`, `runtime_layers`, `safety_rules`) registered by the engine renderer and pulled into templates with `{% include "<name>" %}`. The default system prompt and `prompts/non_interactive_subagent_suffix.md` (appended to a subagent prompt when a job runs it) both use them, so edit these blocks only in the partials. Register a new partial in `PROMPT_PARTIALS` in `src/lib.rs`.
- `instruction_layers/job_instruction_layer.md`: job-specific rules, applied on top of the exec layer (keep shared one-shot rules in the exec layer only)
- `instruction_layers/exec_instruction_layer.md`: non-interactive `zdx exec` run rules (direct CLI, orchestrator workers, zbar)
- `instruction_layers/worker_instruction_layer.md`: orchestrator worker rules (who the orchestrator is, how to read its prompts, who reads the final message), applied on top of the exec layer only on `zdx exec --worker-exec` runs
- `instruction_layers/chat_instruction_layer.md`: interactive chat output rules (the service's `chat` submits, i.e. the Go chat TUI)
- `instruction_layers/zdit_instruction_layer.md`: zdit chat-pane rules (the service's `zdit` submits): zdit's code chips and `<zdit-selection>` blocks (format owned by zdit's `navcore/selection_text.odin`), excerpts vs files on disk, Markdown for a narrow pane, project-path file references, next steps as plain text (no `<followups>`)
- `instruction_layers/telegram_instruction_layer.md`: Telegram chat-reply rules only (the final answer is the message, `<followups>`, `<media>`, attachments). `TELEGRAM_INSTRUCTION_LAYER` is this file followed by `telegram_writing.md`
- `instruction_layers/telegram_writing.md`: the one Telegram writing guide (Markdown, formatting, length), sender-neutral: part of the Telegram layer, of `JOB_TELEGRAM_LAYER`, and `zdx telegram post --help` (`TELEGRAM_WRITING`). Keep chat-reply rules out of it; it must stay free of MiniJinja syntax, since some layers are rendered
- `instruction_layers/job_telegram_layer.md`: how a job's Telegram posts go out (`zdx telegram post`, the tool's `post`); `JOB_TELEGRAM_LAYER` is this file followed by `telegram_writing.md`, added only for jobs whose prompt mentions Telegram
- `default_config.toml`: default configuration template (generated output; do not edit by hand)
- `default_models.toml`: default model registry fallback
- `model_overrides.toml`: pinned post-fetch overrides applied by `zdx models update` (corrects stale/promo upstream pricing and limits). Exception: `input_audio`/`audio_formats` entries are shipped `ask_media` audio defaults, read at runtime and ignored by the updater (contract: `docs/SPEC.md` §Models registry)
- `audio_providers.toml`: shipped `ask_media` audio request settings per built-in provider (payload shape, formats, limits), the only source of those defaults; loaded by `zdx-engine` `config::shipped_provider_audio`
- `bundled_skills/*/`: built-in bundled skill fallbacks; `build.rs` embeds every file under this tree
- `bundled_skills/model-dispatch/`: named-model dispatch, fan-out, and reasoning-level comparisons
- `bundled_skills/frontend-design/`: product-UI design skill adapted from `anthropics/skills` (Apache-2.0; keep `LICENSE.txt` with its modification notice there, not in `SKILL.md`). Not loaded by `html-artifact-specialist`, whose prompt carries its own design guidance
- `bundled_skills/html-artifacts/`: `html-artifact-specialist` auto-loads `SKILL.md`. `src/lib.rs` includes `references/diagrams.md` directly in the specialist prompt. The specialist reads `references/charts.md` only for charts and numerical displays.
- `bundled_commands/*.md`: built-in bundled custom slash commands; `build.rs` embeds every file under this tree
- `subagents/*.md`: built-in standalone subagent prompts (`explorer`, `oracle`, and the write-capable `html-artifact-specialist`, registered in `zdx-engine` `built_in_definitions`) plus the reserved persistent `orchestrator` profile (Telegram home base; cannot be overridden by user/project subagent files)
- `SHARE_WORKER_SOURCE`: `apps/share/src/index.ts`, included from outside this crate so the Worker has one source; `zdx share setup` deploys it (passed in by `zdx-cli`)

## Conventions

- This crate must not depend on any other local crate.
- Keep this crate free of runtime logic, I/O, config parsing, and providers/tools dependencies.
- New bundled skills or prompts go here. Only the `zdx` binary depends on this crate: it registers the content with `zdx_engine::bundled_assets!(zdx_assets)`, so an asset edit does not rebuild the engine or providers. A new constant the engine reads needs a field in `zdx-engine/src/assets.rs` (`BundledAssets` and the `bundled_assets!` macro).

## Checks

- `cargo check -p zdx-assets`. For changes that touch runtime consumers, follow the root verification rules.
