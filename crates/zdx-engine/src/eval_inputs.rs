//! Read-only inputs for Eval (`zdx eval-prepare`).
//!
//! Eval compares models and instructions on the input a ZDX feature really
//! sends. Everything here reuses the production builders: the helper
//! templates and transcript formatters, the role resolution and prompt
//! rendering, and the orchestrator's turn preparation. The profile it reads
//! is `ZDX_EVAL_PROFILE`; `ZDX_HOME` is Eval's private scratch folder, so
//! anything a builder writes (bundled skills) lands there, never in the
//! profile. Threads are read by path, one explicitly selected file at a
//! time, without a lock or the index. The caller (`apps/eval`) freezes what
//! it gets into its private store.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::config::{Config, ThinkingLevel, paths};
use crate::core::context::PromptContextInclusion;
use crate::core::handoff_generation::render_handoff_prompt;
use crate::core::thread_persistence as tp;
use crate::core::tldr_generation::render_tldr_prompt;
use crate::helper_capabilities::build_helper_capabilities_with;
use crate::models::ModelSpec;
use crate::providers::anthropic::cli::CLAUDE_CODE_SYSTEM_PROMPT;
use crate::subagents::{self, SubagentSource};
use crate::tools::read_thread::render_read_thread_prompt;

/// One request line from Eval.
#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    /// The resolved settings each preset starts from.
    Baseline { root: Option<PathBuf> },
    /// One explicitly selected saved thread.
    Thread { thread_id: String },
    /// A helper's input from a template and frozen parts.
    Render {
        kind: HelperKind,
        template: String,
        #[serde(default)]
        transcript: String,
        #[serde(default)]
        goal: String,
        #[serde(default)]
        capabilities: String,
    },
    /// A role's rendered system prompt and tools. For the orchestrator,
    /// `thread_id` names the replayed thread: its chat picks the profile and
    /// its saved folder the root.
    Role {
        name: String,
        root: Option<PathBuf>,
        #[serde(default)]
        surface: Option<String>,
        #[serde(default)]
        thread_id: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HelperKind {
    ReadThread,
    Tldr,
    Handoff,
}

/// Answers one request.
///
/// # Errors
/// Fails on an unknown thread, an invalid id, or a config that does not load.
pub fn answer(request: Request) -> Result<Value> {
    match request {
        Request::Baseline { root } => baseline(root.as_deref()),
        Request::Thread { thread_id } => inspect_thread(&thread_id),
        Request::Render {
            kind,
            template,
            transcript,
            goal,
            capabilities,
        } => Ok(json!({ "prompt": render(kind, &template, &transcript, &goal, &capabilities) })),
        Request::Role {
            name,
            root,
            surface,
            thread_id,
        } => role(
            &name,
            root.as_deref(),
            surface.as_deref(),
            thread_id.as_deref(),
        ),
    }
}

/// What a run's first request carries, before the provider route formats it.
pub struct RequestParts<'a> {
    pub model: &'a str,
    pub provider: &'a str,
    /// Named OAuth account (`None`: the provider's default account).
    pub account: Option<&'a str>,
    /// The base URL the built client sends to
    /// (`StreamingProvider::destination`).
    pub destination: &'a str,
    pub thinking: ThinkingLevel,
    pub system_prompt: Option<&'a str>,
    pub tools: &'a [crate::tools::ToolDefinition],
    pub messages: &'a [crate::providers::ChatMessage],
}

/// A resolved request input: its digest and the report Eval shows.
pub struct RequestInput {
    pub digest: String,
    pub report: Value,
}

/// The values that differ between a reviewed preview and the trial that
/// runs it (the trial's own root, home, and thread), each with the
/// placeholder that stands for it in the digest and the report.
#[must_use]
pub fn run_placeholders(root: &Path, thread_id: Option<&str>) -> Vec<(String, &'static str)> {
    let mut out = vec![(paths::zdx_home().display().to_string(), "<run home>")];
    out.push((root.display().to_string(), "<root>"));
    if let Ok(canonical) = root.canonicalize() {
        out.push((canonical.display().to_string(), "<root>"));
    }
    if let Some(thread) = thread_id {
        out.push((thread.to_string(), "<thread>"));
    }
    // Longest first, so a path inside another is replaced after it; a
    // short value (such as `/`) would rewrite unrelated text.
    out.retain(|(value, _)| value.len() >= 4);
    out.sort_by_key(|(value, _)| std::cmp::Reverse(value.len()));
    out.dedup_by(|a, b| a.0 == b.0);
    out
}

/// The canonical input of a first request: model, provider, the route it
/// takes (account and destination), effective effort, system prompt, tool
/// definitions, and messages as projected for the wire, with run-specific
/// values replaced. Its digest is what `zdx exec --eval-expect` compares
/// before sending.
#[must_use]
pub fn request_input(parts: &RequestParts<'_>, replace: &[(String, &'static str)]) -> RequestInput {
    use sha2::{Digest, Sha256};

    let messages: Vec<crate::providers::ChatMessage> = parts
        .messages
        .iter()
        .map(crate::providers::ChatMessage::with_runtime_context_projected)
        .collect();
    let body = json!({
        "model": parts.model,
        "provider": parts.provider,
        "route": route(parts),
        "thinking": level_name(parts.thinking),
        "system": parts.system_prompt,
        "tools": parts.tools,
        "messages": messages,
    });
    let mut text = body.to_string();
    for (value, placeholder) in replace {
        let escaped = Value::String(value.clone()).to_string();
        text = text.replace(&escaped[1..escaped.len() - 1], placeholder);
    }
    let digest = format!("{:x}", Sha256::digest(text.as_bytes()));
    let mut report: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if let Value::Object(map) = &mut report {
        map.insert("digest".into(), json!(digest));
        map.insert(
            "added_by_route".into(),
            json!(added_by_route(parts.provider, parts.system_prompt)),
        );
    }
    RequestInput { digest, report }
}

/// Where a request goes: the account-qualified model and its destination.
/// The destination is shown without a path, query, or user info, which can
/// hold an account id or a credential; `destination_id` fingerprints the
/// whole URL, so any change to it changes the digest without the URL being
/// shown or stored.
fn route(parts: &RequestParts<'_>) -> Value {
    use sha2::{Digest, Sha256};

    let provider = match parts.account {
        Some(account) => format!(
            "{}{}{account}",
            parts.provider,
            crate::providers::oauth::ACCOUNT_SEPARATOR
        ),
        None => parts.provider.to_string(),
    };
    let id = format!("{:x}", Sha256::digest(parts.destination.as_bytes()));
    json!({
        "model": format!("{provider}:{}", parts.model),
        "provider": parts.provider,
        "account": parts.account,
        "destination": shown_destination(parts.destination)
            .unwrap_or_else(|| "an address that is not a URL".to_string()),
        "destination_id": &id[..16],
    })
}

/// A URL as Eval shows it: scheme, host and port. A path, query, fragment,
/// or user info becomes `/…`. `None` when `url` is not a URL with a host.
#[must_use]
pub fn shown_destination(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url.trim()).ok()?;
    let host = parsed.host_str()?;
    let port = parsed
        .port()
        .map(|port| format!(":{port}"))
        .unwrap_or_default();
    let mut shown = format!("{}://{host}{port}", parsed.scheme());
    let private = !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || !matches!(parsed.path(), "" | "/");
    if private {
        shown.push_str("/…");
    }
    Some(shown)
}

/// `text` with every `http://` or `https://` URL in its shown form, for
/// error text an Eval run stores: the host stays, a path, query, or
/// credential does not.
#[must_use]
pub fn redact_urls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = [rest.find("http://"), rest.find("https://")]
        .into_iter()
        .flatten()
        .min()
    {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        let end = tail
            .find(|c: char| c.is_whitespace() || "()<>\"'`,".contains(c))
            .unwrap_or(tail.len());
        let url = tail[..end].trim_end_matches(['.', ':', ';']);
        out.push_str(&shown_destination(url).unwrap_or_else(|| "[url]".to_string()));
        rest = &tail[url.len()..];
    }
    out.push_str(rest);
    out
}

/// Text a provider route adds to every request it sends. Routes also
/// reshape the input into their own API format; only captured requests show
/// that body.
fn added_by_route(provider: &str, system: Option<&str>) -> Vec<Value> {
    match provider {
        "claude-cli" => vec![json!({
            "label": "Claude Code prelude, sent before the system prompt",
            "text": CLAUDE_CODE_SYSTEM_PROMPT,
        })],
        "openai-codex" if system.is_none_or(|text| text.trim().is_empty()) => vec![json!({
            "label": "Default instructions this route sends when there is no system prompt",
            "text": crate::prompts::identity_prompt(),
        })],
        _ => Vec::new(),
    }
}

/// The helper input production would send for these parts: the builder's
/// prompt as the child run receives it.
#[must_use]
pub fn render(
    kind: HelperKind,
    template: &str,
    transcript: &str,
    goal: &str,
    capabilities: &str,
) -> String {
    let prompt = match kind {
        HelperKind::ReadThread => render_read_thread_prompt(template, transcript, goal),
        // `generate_tldr` sends the trimmed transcript.
        HelperKind::Tldr => render_tldr_prompt(template, transcript.trim()),
        HelperKind::Handoff => render_handoff_prompt(template, transcript, goal, capabilities),
    };
    crate::core::subagent::child_prompt(&prompt).to_string()
}

/// The profile's config plus, with a root, that workspace's layers: what a
/// production run at `root` loads. Memory defaults to the profile's folder.
fn load_config(root: Option<&Path>) -> Result<Config> {
    let profile = paths::profile_home();
    let mut layers = vec![profile.join("config.toml")];
    if let Some(root) = root {
        let scratch = paths::config_path();
        for layer in paths::config_layer_paths_for(root) {
            if layer != scratch && !layers.contains(&layer) {
                layers.push(layer);
            }
        }
    }
    let mut config = Config::load_layered(&layers).context("load config")?;
    if config.memory.root.is_none() {
        config.memory.root = Some(profile.join("memory").display().to_string());
    }
    Ok(config)
}

/// The config an Eval trial runs with (`Config::load` under
/// `ZDX_EVAL_PROFILE`): the profile's file only, without memory or Telegram.
fn trial_config() -> Result<Config> {
    let mut config = Config::load_layered(&[paths::profile_home().join("config.toml")])
        .context("load config")?;
    config.memory = crate::config::MemoryConfig::default();
    config.telegram = crate::config::TelegramConfig::default();
    Ok(config)
}

fn level_name(level: ThinkingLevel) -> &'static str {
    level.display_name()
}

fn helper_baseline(
    kind: &str,
    key: &str,
    spec: &str,
    template: &str,
    default_rule: &str,
    caller: ThinkingLevel,
) -> Value {
    let parsed = ModelSpec::parse(spec);
    let (thinking, source) = match (parsed.thinking, default_rule) {
        (Some(level), _) => (level, "explicit suffix"),
        (None, "inherit") => (caller, "inherits the caller's level (your default here)"),
        (None, _) => (ThinkingLevel::Low, "helper default (low)"),
    };
    json!({
        "kind": kind,
        "config_key": key,
        "spec": spec,
        "model": parsed.without_thinking(),
        "thinking": level_name(thinking),
        "thinking_source": source,
        "explicit_thinking": parsed.thinking.map(level_name),
        // Effort when a spec has no suffix: `low`, or the caller's level.
        "default_rule": default_rule,
        "caller_thinking": level_name(caller),
        "template": template,
        "system_prompt": false,
        "tools": false,
    })
}

fn role_baseline(config: &Config, root: &Path, name: &str) -> Value {
    let resolved = (|| -> Result<Value> {
        let definition = if name == subagents::ORCHESTRATOR_SUBAGENT_NAME {
            subagents::load_persistent_profile(root, name)?
        } else {
            subagents::load_by_name(root, name)?
        };
        let mut config = config.clone();
        if name == subagents::ORCHESTRATOR_SUBAGENT_NAME {
            subagents::apply_persistent_profile_model(&mut config, &definition)?;
        } else {
            if let Some(model) = definition.model.as_deref() {
                subagents::apply_subagent_model(&mut config, name, "definition", model)?;
            }
            if let Some(model) = config
                .subagents
                .overrides
                .get(name)
                .and_then(|over| over.model.clone())
            {
                subagents::apply_subagent_model(&mut config, name, "override", &model)?;
            }
        }
        Ok(json!({
            "name": name,
            "model": ModelSpec::parse(&config.model).without_thinking(),
            "thinking": level_name(config.thinking_level),
            "definition_model": definition.model,
            "override_model": config.subagents.overrides.get(name).and_then(|over| over.model.clone()),
            "source": source_name(definition.source),
            "tools": definition.tools,
        }))
    })();
    resolved.unwrap_or_else(|err| json!({ "name": name, "error": format!("{err:#}") }))
}

fn source_name(source: SubagentSource) -> &'static str {
    match source {
        SubagentSource::BuiltIn => "built-in",
        SubagentSource::User => "user",
        SubagentSource::Project => "project",
    }
}

fn baseline(root: Option<&Path>) -> Result<Value> {
    let config = load_config(root)?;
    let assets = crate::assets::bundled();
    let caller = config.thinking_level;
    let role_root = root.map_or_else(paths::profile_home, Path::to_path_buf);
    let roles: Vec<Value> = [
        "explorer",
        "oracle",
        "html-artifact-specialist",
        "orchestrator",
    ]
    .into_iter()
    .map(|name| role_baseline(&config, &role_root, name))
    .collect();
    Ok(json!({
        "default_model": config.model,
        "default_thinking": level_name(caller),
        "helpers": [
            helper_baseline("read_thread", "read_thread_model", &config.read_thread_model,
                assets.read_thread_prompt_template, "inherit", caller),
            helper_baseline("tldr", "tldr_model", &config.tldr_model,
                assets.thread_tldr_prompt_template, "low", caller),
            helper_baseline("handoff", "handoff_model", &config.handoff_model,
                assets.handoff_prompt_template, "low", caller),
        ],
        "roles": roles,
        "tools": crate::tools::ToolRegistry::builtins().tool_names(),
        "workspace_layers": root.is_some(),
    }))
}

/// Saved-thread ids are file stems under the threads folder.
fn check_thread_id(id: &str) -> Result<()> {
    let valid = !id.is_empty()
        && id.len() <= 200
        && !id.starts_with('.')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'));
    if !valid {
        bail!("Not a thread id");
    }
    Ok(())
}

/// The user content a saved message sent: its runtime-context block, if any,
/// is projected the same way the provider request was built.
fn sent_user_text(text: &str, context: Option<&String>) -> String {
    let message = crate::providers::ChatMessage::user(text.to_string())
        .with_runtime_context(context.cloned(), None)
        .with_runtime_context_projected();
    match message.content {
        crate::providers::MessageContent::Text(text) => text,
        crate::providers::MessageContent::Blocks(blocks) => blocks
            .iter()
            .filter_map(|block| match block {
                crate::providers::ChatContentBlock::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n\n"),
    }
}

#[allow(clippy::too_many_lines)]
fn inspect_thread(id: &str) -> Result<Value> {
    check_thread_id(id)?;
    let path = paths::profile_home()
        .join("threads")
        .join(format!("{id}.jsonl"));
    if !path.is_file() {
        bail!("Thread not found");
    }
    let events = tp::read_thread_events(&path)?;
    let Some(tp::ThreadEvent::Meta {
        title,
        root_path,
        origin_kind,
        parent_thread_id,
        subagent_name,
        model_override,
        thinking_override,
        ..
    }) = events.first().cloned()
    else {
        bail!("Thread has no metadata line");
    };
    let mut user_messages: Vec<Value> = Vec::new();
    // What answered each user message: the last assistant text, the tool
    // calls, and the models used before the next user message.
    let mut turns: Vec<(Option<String>, Vec<String>, Vec<Value>)> = Vec::new();
    let mut assistant_messages = 0usize;
    let mut tool_calls = 0usize;
    let mut models: Vec<String> = Vec::new();
    let mut tokens_in = 0u64;
    let mut tokens_out = 0u64;
    let mut final_answer: Option<String> = None;
    // Whether each tool call has a saved result, and its status. A saved
    // result is all the thread proves: a missing one stays unknown.
    let results: std::collections::HashMap<&str, bool> = events
        .iter()
        .filter_map(|event| match event {
            tp::ThreadEvent::ToolResult {
                tool_use_id, ok, ..
            } => Some((tool_use_id.as_str(), *ok)),
            _ => None,
        })
        .collect();
    for event in &events {
        match event {
            tp::ThreadEvent::Message {
                role,
                text,
                context,
                input_note,
                ts,
                ..
            } if role == "user" => {
                turns.push((None, Vec::new(), Vec::new()));
                user_messages.push(json!({
                    "text": text,
                    "context": context,
                    "sent": sent_user_text(text, context.as_ref()),
                    "has_context": context.is_some(),
                    "has_input_note": input_note.is_some(),
                    "ts": ts,
                }));
            }
            tp::ThreadEvent::Message { role, text, .. } if role == "assistant" => {
                assistant_messages += 1;
                final_answer = Some(text.clone());
                if let Some(turn) = turns.last_mut() {
                    turn.0 = Some(text.clone());
                }
            }
            tp::ThreadEvent::ToolUse {
                id, name, input, ..
            } => {
                tool_calls += 1;
                if let Some(turn) = turns.last_mut() {
                    let result = results
                        .get(id.as_str())
                        .map(|ok| if *ok { "ok" } else { "error" });
                    turn.2
                        .push(json!({ "name": name, "input": input, "result": result }));
                }
            }
            tp::ThreadEvent::Usage {
                model,
                provider,
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_write_tokens,
                ..
            } => {
                let label = match (provider.as_deref(), model.as_deref()) {
                    (Some(p), Some(m)) if !p.is_empty() && !m.is_empty() => format!("{p}:{m}"),
                    (_, Some(m)) if !m.is_empty() => m.to_string(),
                    _ => String::new(),
                };
                if !label.is_empty() && !models.contains(&label) {
                    models.push(label.clone());
                }
                if let Some(turn) = turns.last_mut()
                    && !label.is_empty()
                    && !turn.1.contains(&label)
                {
                    turn.1.push(label);
                }
                tokens_in += input_tokens + cache_read_tokens + cache_write_tokens;
                tokens_out += output_tokens;
            }
            _ => {}
        }
    }
    for (message, (answer, turn_models, uses)) in user_messages.iter_mut().zip(turns) {
        if let Value::Object(map) = message {
            map.insert("answer".into(), json!(answer));
            map.insert("models".into(), json!(turn_models));
            map.insert("tool_uses".into(), json!(uses));
        }
    }
    // The persistent-profile encoding: a top-level thread's `subagent_name`.
    let profile = origin_kind
        .is_none()
        .then(|| subagent_name.clone())
        .flatten();
    let root = root_path.clone().map(PathBuf::from);
    let root_exists = root.as_deref().is_some_and(Path::is_dir);
    let capabilities = match root.as_deref().filter(|_| root_exists) {
        Some(root) => load_config(Some(root))
            .map(|config| build_helper_capabilities_with(&config, root))
            .unwrap_or_default(),
        None => String::new(),
    };
    let transcript = tp::format_transcript(&events);
    let handoff_transcript = tp::format_handoff_transcript(&events);
    Ok(json!({
        "id": id,
        "title": title.unwrap_or_else(|| id.to_string()),
        "origin_kind": origin_kind,
        "subagent_name": subagent_name,
        "parent_thread_id": parent_thread_id,
        "persistent_profile": profile,
        "root": root_path,
        "root_exists": root_exists,
        "user_messages": user_messages,
        "assistant_messages": assistant_messages,
        "tool_calls": tool_calls,
        "final_answer": final_answer,
        "models_used": models,
        "tokens_in": tokens_in,
        "tokens_out": tokens_out,
        "model_override": model_override,
        "thinking_override": thinking_override.map(level_name),
        "transcript": transcript,
        "handoff_transcript": handoff_transcript,
        "capabilities": capabilities,
        "event_count": events.len(),
    }))
}

fn role(
    name: &str,
    root: Option<&Path>,
    surface: Option<&str>,
    thread_id: Option<&str>,
) -> Result<Value> {
    if name == subagents::ORCHESTRATOR_SUBAGENT_NAME {
        return orchestrator(root, surface, thread_id);
    }
    let root = root.context("A role needs the folder it starts in")?;
    let config = trial_config()?;
    let definition = subagents::load_by_name(root, name)?;
    let prompt = subagents::render_prompt(
        &config,
        root,
        &definition,
        &config.model,
        PromptContextInclusion::default(),
    )?;
    Ok(json!({
        "name": name,
        "system_prompt": prompt,
        "tools": definition.tools,
        "source": source_name(definition.source),
        "runtime_context": Value::Null,
        "notes": [],
    }))
}

fn orchestrator(
    root: Option<&Path>,
    surface: Option<&str>,
    thread_id: Option<&str>,
) -> Result<Value> {
    let base = load_config(None)?;
    let profiles: Vec<(i64, PathBuf)> = base
        .telegram
        .profiles
        .values()
        .filter(|profile| profile.orchestrator)
        .map(|profile| (profile.chat_id, profile.cwd_path()))
        .collect();
    let mut notes: Vec<String> = [
        "Single turn: earlier messages in the topic are not sent.",
        "The live worker list and /handoff peers note are not attached.",
        "Tools are offered but never run: the turn ends at the first tool call.",
    ]
    .map(String::from)
    .to_vec();
    // A replay uses the thread's own chat and saved folder, never another
    // profile's: a thread whose chat has no orchestrator profile now is
    // rendered for the exec layer, and the note says so.
    let (route_parts, saved_root) = match thread_id {
        Some(id) => {
            check_thread_id(id)?;
            let route = id.strip_prefix("telegram-").and_then(|rest| {
                let (chat, topic) = match rest.rsplit_once("-topic-") {
                    Some((chat, topic)) => (chat, topic.parse().ok()),
                    None => (rest, None),
                };
                Some((chat.parse::<i64>().ok()?, topic))
            });
            (route, saved_thread_root(id)?)
        }
        None => (None, None),
    };
    let profile = match (thread_id, route_parts) {
        (Some(_), Some((chat, _))) => profiles.iter().find(|(c, _)| *c == chat).cloned(),
        (None, _) if profiles.len() == 1 => profiles.first().cloned(),
        _ => None,
    };
    notes.extend(profile_note(
        thread_id.is_some(),
        profile.as_ref(),
        profiles.len(),
    ));
    let telegram = surface == Some("telegram") && profile.is_some();
    let route = profile.as_ref().filter(|_| telegram).map(|(chat, _)| {
        crate::orchestration::protocol::Route {
            chat: *chat,
            topic: route_parts.and_then(|(_, topic)| topic),
        }
    });
    let run_root = match (&saved_root, root) {
        (Some(saved), _) if saved.is_dir() => saved.clone(),
        (_, Some(root)) => root.to_path_buf(),
        _ => profile
            .as_ref()
            .map_or_else(paths::profile_home, |(_, cwd)| cwd.clone()),
    };
    if let Some(saved) = saved_root.as_ref().filter(|saved| !saved.is_dir()) {
        notes.push(format!(
            "The thread's saved folder {} no longer exists; the prompt is rendered for {}.",
            saved.display(),
            run_root.display()
        ));
    } else if thread_id.is_some() && saved_root.is_none() {
        notes.push(format!(
            "The thread saved no folder; the prompt is rendered for {}.",
            run_root.display()
        ));
    }
    let mut config = if run_root == paths::profile_home() {
        base
    } else {
        load_config(Some(&run_root))?
    };
    let definition =
        subagents::load_persistent_profile(&run_root, subagents::ORCHESTRATOR_SUBAGENT_NAME)?;
    subagents::apply_persistent_profile_model(&mut config, &definition)?;
    let prepared =
        crate::orchestration::prompt::prepare_turn(&config, &run_root, &definition, route)?;
    let block =
        crate::core::context::resolve_context_to_attach(prepared.runtime_context.as_ref(), None)
            .map(|attach| attach.block);
    Ok(json!({
        "name": subagents::ORCHESTRATOR_SUBAGENT_NAME,
        "system_prompt": prepared.system_prompt,
        "tools": prepared.tools,
        "source": source_name(definition.source),
        "surface": if route.is_some() { "telegram" } else { "exec" },
        "chat_id": route.map(|route| route.chat),
        "root": run_root,
        "runtime_context": block,
        "model": ModelSpec::parse(&config.model).without_thinking(),
        "thinking": level_name(config.thinking_level),
        "notes": notes,
    }))
}

/// Which orchestrator profile a decision was rendered for, when the review
/// must say so.
fn profile_note(replay: bool, profile: Option<&(i64, PathBuf)>, count: usize) -> Option<String> {
    match (replay, profile) {
        (true, Some(_)) => None,
        (true, None) => Some(
            "This thread's chat has no orchestrator Telegram profile in your settings now, so the exec layer is used.".into(),
        ),
        (false, Some((chat, cwd))) => Some(format!(
            "Rendered for your orchestrator profile (chat {chat}, folder {}).",
            cwd.display()
        )),
        (false, None) if count > 1 => Some(
            "Several orchestrator profiles are configured, so the exec layer is used. Replay a thread to use its own profile.".into(),
        ),
        (false, None) => Some(
            "No orchestrator Telegram profile is configured, so the exec layer is used.".into(),
        ),
    }
}

/// The folder a saved thread recorded, read from its metadata line.
fn saved_thread_root(id: &str) -> Result<Option<PathBuf>> {
    let path = paths::profile_home()
        .join("threads")
        .join(format!("{id}.jsonl"));
    if !path.is_file() {
        bail!("Thread not found");
    }
    Ok(match tp::read_thread_events(&path)?.into_iter().next() {
        Some(tp::ThreadEvent::Meta { root_path, .. }) => root_path.map(PathBuf::from),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rendering_with_the_bundled_template_matches_production() {
        let assets = crate::assets::bundled();
        let built = render(
            HelperKind::Tldr,
            assets.thread_tldr_prompt_template,
            "  transcript body \n",
            "",
            "",
        );
        assert_eq!(
            built,
            assets
                .thread_tldr_prompt_template
                .replace("{{TRANSCRIPT}}", "transcript body")
                .trim()
        );
        let handoff = render(
            HelperKind::Handoff,
            "{{CAPABILITIES}}|{{THREAD_CONTENT}}|{{NEXT_MESSAGE}}",
            "t",
            "g",
            "c",
        );
        assert_eq!(handoff, "c|t|g");
        let read = render(
            HelperKind::ReadThread,
            "{{THREAD_CONTENT}}|{{GOAL}}",
            "t {{GOAL}}",
            "g",
            "",
        );
        assert_eq!(
            read, "t {{GOAL}}|g",
            "production fills the template in one pass: a placeholder quoted in the transcript stays text"
        );
    }

    #[test]
    fn destinations_are_shown_without_private_parts() {
        assert_eq!(
            shown_destination("https://api.example.test").as_deref(),
            Some("https://api.example.test")
        );
        assert_eq!(
            shown_destination("http://127.0.0.1:4000/").as_deref(),
            Some("http://127.0.0.1:4000")
        );
        for private in [
            "https://gateway.example.test/v1/acct-0000/route",
            "https://user:pass@gateway.example.test",
            "https://gateway.example.test/?key=synthetic",
        ] {
            let shown = shown_destination(private).unwrap();
            assert_eq!(shown, "https://gateway.example.test/…", "{private}");
        }
        assert_eq!(shown_destination("not a url"), None);
        let text = "error sending request for url (https://user:pw@gw.example.test/v1/acct-0000?key=k). Retry: http://127.0.0.1:9/v1.";
        assert_eq!(
            redact_urls(text),
            "error sending request for url (https://gw.example.test/…). Retry: http://127.0.0.1:9/…."
        );
    }

    #[test]
    fn the_route_names_the_account_and_fingerprints_the_whole_destination() {
        let input = |account: Option<&str>, destination: &str| {
            request_input(
                &RequestParts {
                    model: "model-a",
                    provider: "provider-a",
                    account,
                    destination,
                    thinking: ThinkingLevel::Low,
                    system_prompt: None,
                    tools: &[],
                    messages: &[crate::providers::ChatMessage::user("hi")],
                },
                &[],
            )
        };
        let work = input(Some("work"), "https://gw.example.test/v1/a");
        let home = input(Some("home"), "https://gw.example.test/v1/a");
        let moved = input(Some("work"), "https://gw.example.test/v1/b");
        assert_eq!(work.report["route"]["model"], "provider-a@work:model-a");
        assert_eq!(home.report["route"]["model"], "provider-a@home:model-a");
        assert_eq!(
            input(None, "https://gw.example.test").report["route"]["model"],
            "provider-a:model-a"
        );
        assert_eq!(
            work.report["route"]["destination"],
            moved.report["route"]["destination"]
        );
        let digests = [&work.digest, &home.digest, &moved.digest];
        assert!(digests[0] != digests[1] && digests[0] != digests[2]);
        assert!(!work.report.to_string().contains("/v1/a"));
    }

    #[test]
    fn thread_ids_cannot_leave_the_threads_folder() {
        for bad in ["", "../x", ".hidden", "a/b", "a\\b", "a b"] {
            assert!(check_thread_id(bad).is_err(), "{bad}");
        }
        for good in [
            "telegram--100-topic-7",
            "0b6e1c9e-aaaa-bbbb",
            "zbench-a.b_c",
        ] {
            assert!(check_thread_id(good).is_ok(), "{good}");
        }
    }
}
