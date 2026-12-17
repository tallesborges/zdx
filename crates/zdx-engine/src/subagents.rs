//! Named subagent discovery and parsing.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::config::{ThinkingLevel, paths};
use crate::core::context::{
    LoadedSkillContent, PromptContextInclusion, StandalonePromptSkillContext,
};
use crate::skills::{
    LoadSkillsOptions, Skill, SkillScope, load_skills, read_skill_content, skill_access_path,
};

pub const EXPLORER_SUBAGENT_NAME: &str = "explorer";
pub const ORACLE_SUBAGENT_NAME: &str = "oracle";
pub const ORCHESTRATOR_SUBAGENT_NAME: &str = "orchestrator";

/// Curated capability metadata surfaced in the main system prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityDescriptor {
    pub name: String,
    pub title: String,
    pub description: String,
    /// Named standalone subagent backing this capability.
    pub subagent: String,
}

/// Source location for a subagent definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubagentSource {
    /// Built into the binary.
    BuiltIn,
    /// `<ZDX_HOME>/subagents/*.md`
    User,
    /// `<root>/.zdx/subagents/*.md`
    Project,
}

impl SubagentSource {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BuiltIn => "builtin",
            Self::User => "user",
            Self::Project => "project",
        }
    }
}

/// Parsed subagent definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentDefinition {
    pub name: String,
    pub description: String,
    pub path: PathBuf,
    pub source: SubagentSource,
    pub model: Option<String>,
    pub thinking_level: Option<ThinkingLevel>,
    pub tools: Option<Vec<String>>,
    /// Restricts which subagents this agent may reach via `invoke_subagent`.
    ///
    /// `None` means unrestricted (the full discovered catalog plus the `task`
    /// alias). `Some(list)` is enforced both in the tool schema and at execute
    /// time, and suppresses the implicit `task` fallback for an omitted
    /// `subagent` argument.
    pub allowed_subagents: Option<Vec<String>>,
    pub skills: Option<Vec<String>>,
    pub auto_loaded_skills: Option<Vec<String>>,
    /// Whether runs of this subagent may use background execution in `Bash`
    /// (`background: true`, the auto-background handoff, and the
    /// `background_output`/`background_kill` tools). Off unless the
    /// definition sets `background_commands: true`.
    pub background_commands: bool,
    /// Standalone prompt body used as the child subagent system prompt.
    pub prompt_body: String,
}

impl SubagentDefinition {
    /// Whether the definition declares `skills` or `auto_loaded_skills`.
    #[must_use]
    pub fn declares_skills(&self) -> bool {
        self.skills.is_some() || self.auto_loaded_skills.is_some()
    }

    /// Skills the `skill` and `skill_exec` tools may reach in a run of this
    /// definition: its declared `skills` plus `auto_loaded_skills`. Without
    /// declared skills, a persistent profile (`lists_catalog`) reaches the
    /// discovered catalog its prompt lists, and any other run reaches none,
    /// since its prompt lists none.
    #[must_use]
    pub fn skill_scope(&self, lists_catalog: bool) -> SkillScope {
        if !self.declares_skills() {
            return if lists_catalog {
                SkillScope::Discovered
            } else {
                SkillScope::Named(Vec::new())
            };
        }
        let mut names: Vec<String> = Vec::new();
        for name in self
            .skills
            .iter()
            .flatten()
            .chain(self.auto_loaded_skills.iter().flatten())
        {
            if !names.contains(name) {
                names.push(name.clone());
            }
        }
        SkillScope::Named(names)
    }
}

/// Lightweight summary for listings and tool descriptions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentSummary {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct SubagentFrontmatter {
    name: Option<String>,
    description: Option<String>,
    model: Option<String>,
    tools: Option<Vec<String>>,
    allowed_subagents: Option<Vec<String>>,
    skills: Option<Vec<String>>,
    auto_loaded_skills: Option<Vec<String>>,
    background_commands: Option<bool>,
}

/// Discovers built-in, global, and project subagents.
///
/// Precedence is: project > user > built-in.
///
/// # Errors
/// Returns an error if parsing fails or files cannot be read.
pub fn discover(root: &Path) -> Result<Vec<SubagentDefinition>> {
    discover_in(Some(root))
}

/// Discovers built-in and global subagents only, without any project.
///
/// # Errors
/// Returns an error if parsing fails or files cannot be read.
pub fn discover_global() -> Result<Vec<SubagentDefinition>> {
    discover_in(None)
}

fn discover_in(root: Option<&Path>) -> Result<Vec<SubagentDefinition>> {
    let mut by_name: BTreeMap<String, SubagentDefinition> = BTreeMap::new();

    for definition in built_in_definitions()? {
        by_name.insert(definition.name.clone(), definition);
    }

    let mut entries: Vec<(PathBuf, SubagentSource)> = Vec::new();
    collect_markdown_files(
        &paths::profile_home().join("subagents"),
        SubagentSource::User,
        &mut entries,
    )?;
    if let Some(root) = root {
        collect_markdown_files(
            &root.join(".zdx").join("subagents"),
            SubagentSource::Project,
            &mut entries,
        )?;
    }

    for (path, source) in entries {
        let definition = parse_subagent_file(&path, source)
            .with_context(|| format!("parse subagent {}", path.display()))?;
        by_name.insert(definition.name.clone(), definition);
    }

    Ok(by_name.into_values().collect())
}

/// Lists discovered subagent summaries.
///
/// # Errors
/// Returns an error if discovery fails.
pub fn list_summaries(root: &Path) -> Result<Vec<SubagentSummary>> {
    discover(root).map(|defs| {
        defs.into_iter()
            .filter(|definition| definition.name != ORCHESTRATOR_SUBAGENT_NAME)
            .map(|definition| SubagentSummary {
                name: definition.name,
                description: definition.description,
            })
            .collect()
    })
}

/// Resolves a named subagent for a caller, enforcing `allowed` when set.
///
/// # Errors
/// Returns an error if the name is empty, missing, invalid, or not permitted
/// for this caller.
pub fn resolve_named(
    root: &Path,
    requested: &str,
    allowed: Option<&[String]>,
) -> Result<SubagentDefinition> {
    let name = requested.trim();
    if name.is_empty() {
        bail!("Subagent name cannot be empty");
    }
    if let Some(allowed) = allowed
        && !allowed
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(name))
    {
        let listed = allowed.join(", ");
        bail!("Subagent '{name}' is not permitted for this agent; allowed subagent(s): {listed}");
    }
    load_by_name(root, name)
}

/// Builds the curated specialized capability catalog for the main system prompt.
///
/// # Errors
/// Returns an error if a required named subagent capability cannot be resolved.
pub fn capability_catalog(
    root: &Path,
    delegation_enabled: bool,
) -> Result<Vec<CapabilityDescriptor>> {
    let mut capabilities = Vec::new();

    if delegation_enabled {
        capabilities.push(explorer_capability(root)?);
        capabilities.push(oracle_capability(root)?);
    }

    Ok(capabilities)
}

/// The subagents an orchestrator worker can run as in every root: the
/// built-in and user-level ones, by [`discover_global`], without the
/// reserved `orchestrator`. A root's own subagents are listed per workspace
/// ([`project_summaries`]). Not gated by `[subagents] enabled`, which turns
/// off `invoke_subagent` only.
///
/// # Errors
/// Returns an error if discovery fails.
pub fn worker_catalog() -> Result<Vec<SubagentSummary>> {
    discover_global().map(|definitions| {
        definitions
            .into_iter()
            .filter(|definition| definition.name != ORCHESTRATOR_SUBAGENT_NAME)
            .map(|definition| SubagentSummary {
                name: definition.name,
                description: definition.description,
            })
            .collect()
    })
}

/// The subagents `root` defines itself (`<root>/.zdx/subagents`), as
/// [`discover`] resolves them there: a project file that replaces a
/// built-in or user subagent of the same name is listed too.
///
/// # Errors
/// Returns an error if discovery fails.
pub fn project_summaries(root: &Path) -> Result<Vec<SubagentSummary>> {
    discover(root).map(|definitions| {
        definitions
            .into_iter()
            .filter(|definition| {
                definition.source == SubagentSource::Project
                    && definition.name != ORCHESTRATOR_SUBAGENT_NAME
            })
            .map(|definition| SubagentSummary {
                name: definition.name,
                description: definition.description,
            })
            .collect()
    })
}

/// The subagent a specialist worker thread runs as (`worker_subagent` in its
/// meta), resolved in `root`, the thread's run root, as every run of the
/// thread resolves it: `zdx exec`, and an interactive or routed turn of the
/// engine service. `None` for any other thread.
///
/// # Errors
/// When the meta line cannot be read, or the recorded name no longer
/// resolves in `root`: the run must fail, never run as another agent.
pub fn thread_worker_subagent(thread_id: &str, root: &Path) -> Result<Option<SubagentDefinition>> {
    let Some(name) = crate::core::thread_persistence::read_thread_worker_subagent(thread_id)
        .context("read the thread's worker subagent")?
    else {
        return Ok(None);
    };
    load_by_name(root, &name)
        .with_context(|| format!("thread '{thread_id}' runs as subagent '{name}'"))
        .map(Some)
}

/// Checks that a run of `definition` can start with `config` (a root's
/// config) in `root`: its model and `[subagents.overrides.<name>]` model
/// resolve, and its declared skills exist. The same steps a run takes
/// first, so a worker is refused when it is created instead of failing on
/// every turn.
///
/// # Errors
/// The first step that fails.
pub fn check_runnable(
    config: &crate::config::Config,
    root: &Path,
    definition: &SubagentDefinition,
) -> Result<()> {
    let mut config = config.clone();
    apply_persistent_profile_model(&mut config, definition)?;
    resolve_subagent_skills(&config, root, definition)?;
    Ok(())
}

/// Returns a built-in fallback specialized capability catalog.
#[must_use]
pub fn fallback_capability_catalog(delegation_enabled: bool) -> Vec<CapabilityDescriptor> {
    let mut capabilities = Vec::new();

    if delegation_enabled {
        capabilities.push(fallback_explorer_capability());
        capabilities.push(fallback_oracle_capability());
    }

    capabilities
}

/// Loads a single subagent by name.
///
/// The reserved `orchestrator` profile is not loadable here: it is a
/// persistent home-base profile, not a delegable subagent, and is resolved
/// only through [`load_builtin_orchestrator`]. Rejecting it at this chokepoint
/// makes it uninvokable through `invoke_subagent`, `zdx exec --subagent`, and
/// job `subagent:` frontmatter alike, rather than merely hidden from
/// the advertised catalog.
///
/// # Errors
/// Returns an error if the named subagent is missing, reserved, or invalid.
pub fn load_by_name(root: &Path, name: &str) -> Result<SubagentDefinition> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        bail!("Subagent name cannot be empty");
    }
    if trimmed.eq_ignore_ascii_case(ORCHESTRATOR_SUBAGENT_NAME) {
        bail!(
            "Subagent '{trimmed}' is a reserved persistent profile and cannot be invoked as a subagent"
        );
    }

    discover(root)?
        .into_iter()
        .find(|definition| definition.name == trimmed)
        .ok_or_else(|| anyhow::anyhow!("Subagent '{trimmed}' not found"))
}

/// Renders a subagent prompt body as the standalone system prompt for the child run.
///
/// # Errors
/// Returns an error if rendering fails or produces an empty prompt.
pub fn render_prompt(
    config: &crate::config::Config,
    root: &Path,
    definition: &SubagentDefinition,
    model: &str,
    inclusion: PromptContextInclusion,
) -> Result<String> {
    let mut inclusion = inclusion;
    inclusion.skills = false;
    render_prompt_inner(config, root, definition, model, inclusion, None).map(|(prompt, _)| prompt)
}

/// Renders a subagent prompt for a non-interactive run (jobs), plus the
/// runtime-context snapshot for the first user turn.
///
/// The subagent body replaces the default system prompt, so the canonical
/// project instructions, Safety/Git rules, and `instruction_layers` are
/// appended to it (see
/// [`crate::core::context::render_non_interactive_standalone_prompt`]). Tools and
/// skills stay as the profile declares: skills are not added to the catalog,
/// and the delegation catalog is dropped when the profile's tool list has no
/// `invoke_subagent`.
///
/// # Errors
/// Returns an error if rendering fails or produces an empty prompt.
pub fn render_prompt_with_layers(
    config: &crate::config::Config,
    root: &Path,
    definition: &SubagentDefinition,
    model: &str,
    inclusion: PromptContextInclusion,
    instruction_layers: &[&str],
) -> Result<(String, Option<crate::core::context::RuntimeContext>)> {
    let mut inclusion = inclusion;
    inclusion.skills = false;
    let mut config = config.clone();
    if definition.tools.as_ref().is_some_and(|tools| {
        !tools
            .iter()
            .any(|tool| tool.eq_ignore_ascii_case("invoke_subagent"))
    }) {
        config.subagents.enabled = false;
    }
    let subagent_skills = resolve_subagent_skills(&config, root, definition)?;
    crate::core::context::render_non_interactive_standalone_prompt(
        &config,
        root,
        model,
        &definition.prompt_body,
        inclusion,
        &StandalonePromptSkillContext {
            available_skills: subagent_skills.allowed,
            auto_loaded_skill_contents: subagent_skills.auto_loaded,
            catalog_is_available_skills: false,
        },
        instruction_layers,
    )
    .with_context(|| format!("render subagent '{}'", definition.name))
}

/// Renders a subagent prompt with a skills catalog exposed as the
/// `skills_list` template var, instead of forcing skills off.
///
/// Used by persistent profiles. A profile without declared skills (the
/// reserved orchestrator) sees every enabled skill; a profile that declares
/// `skills` or `auto_loaded_skills` sees only those, the same set its `skill`
/// and `skill_exec` tools may reach.
///
/// # Errors
/// Returns an error if rendering fails or produces an empty prompt.
pub fn render_prompt_with_discovered_skills(
    config: &crate::config::Config,
    root: &Path,
    definition: &SubagentDefinition,
    model: &str,
    inclusion: PromptContextInclusion,
) -> Result<String> {
    render_prompt_with_discovered_skills_and_context(
        config, root, definition, model, inclusion, None,
    )
    .map(|(prompt, _)| prompt)
}

/// Like [`render_prompt_with_discovered_skills`], but also returns the advisory
/// `<runtime_context>` snapshot block and accepts an extra observational
/// section (e.g. the Telegram workspaces catalog for the orchestrator).
///
/// # Errors
/// Returns an error if rendering fails or produces an empty prompt.
pub fn render_prompt_with_discovered_skills_and_context(
    config: &crate::config::Config,
    root: &Path,
    definition: &SubagentDefinition,
    model: &str,
    inclusion: PromptContextInclusion,
    extra_context: Option<&str>,
) -> Result<(String, Option<crate::core::context::RuntimeContext>)> {
    render_prompt_inner(config, root, definition, model, inclusion, extra_context)
}

fn render_prompt_inner(
    config: &crate::config::Config,
    root: &Path,
    definition: &SubagentDefinition,
    model: &str,
    inclusion: PromptContextInclusion,
    extra_context: Option<&str>,
) -> Result<(String, Option<crate::core::context::RuntimeContext>)> {
    let subagent_skills = resolve_subagent_skills(config, root, definition)?;

    // Check the exact definition and bytes about to be rendered. Repeating
    // discovery in a preview or inspecting a trace after submission is too late.
    if std::env::var_os("ZDX_EVAL_PROFILE").is_some() {
        verify_eval_inputs(config, root, definition, &subagent_skills)?;
    }

    crate::core::context::render_standalone_prompt_template_with_context(
        config,
        root,
        model,
        &definition.prompt_body,
        inclusion,
        &StandalonePromptSkillContext {
            available_skills: subagent_skills.allowed,
            auto_loaded_skill_contents: subagent_skills.auto_loaded,
            catalog_is_available_skills: definition.declares_skills(),
        },
        extra_context,
        if definition.name == ORCHESTRATOR_SUBAGENT_NAME {
            crate::core::context::CapabilityAccess::Workers
        } else {
            crate::core::context::CapabilityAccess::Direct
        },
    )
    .with_context(|| format!("render subagent '{}'", definition.name))
}

#[derive(Debug, Default)]
struct ResolvedSubagentSkills {
    allowed: Vec<Skill>,
    auto_loaded: Vec<LoadedSkillContent>,
}

fn verify_eval_inputs(
    config: &crate::config::Config,
    root: &Path,
    definition: &SubagentDefinition,
    skills: &ResolvedSubagentSkills,
) -> Result<()> {
    use sha2::{Digest, Sha256};

    use crate::skills::SkillSource;

    if definition.source != SubagentSource::BuiltIn {
        bail!("Eval requires the built-in role. A custom role takes precedence.");
    }
    let expected = std::env::var_os("ZDX_EVAL_SKILL_SHA256");
    // Explorer, Oracle, and the orchestrator profile carry no skill to check;
    // instruction variants exist only for the HTML specialist.
    if definition.name != "html-artifact-specialist" && expected.is_none() {
        return Ok(());
    }
    let ([skill], [loaded]) = (skills.allowed.as_slice(), skills.auto_loaded.as_slice()) else {
        bail!("Eval requires the native HTML skill");
    };
    if !config.skills.enabled
        || definition.name != "html-artifact-specialist"
        || skill.name != "html-artifacts"
        || skill.name != loaded.name
    {
        bail!("Eval requires the native HTML specialist and its enabled skill");
    }
    if let Some(expected) = expected {
        let dir = root.join(".zdx/skills/html-artifacts");
        if skill.source != SkillSource::ZdxProject || skill.file_path != dir.join("SKILL.md") {
            bail!(
                "Eval did not resolve the staged HTML skill. Check user overrides and project skill discovery."
            );
        }
        let mut digest = Sha256::new();
        digest.update(loaded.content.as_bytes());
        for file in ["references/charts.md", "references/diagrams.md"] {
            digest.update([0]);
            digest.update(fs::read(dir.join(file))?);
        }
        if expected.to_str() != Some(format!("{:x}", digest.finalize()).as_str()) {
            bail!("Eval instructions or references changed after review");
        }
    } else if skill.source != SkillSource::BuiltIn {
        bail!("Eval requires the bundled HTML skill. Another source takes precedence.");
    }
    Ok(())
}

fn resolve_subagent_skills(
    config: &crate::config::Config,
    root: &Path,
    definition: &SubagentDefinition,
) -> Result<ResolvedSubagentSkills> {
    let allowed_names = definition
        .skills
        .clone()
        .or_else(|| definition.auto_loaded_skills.clone())
        .unwrap_or_default();
    let auto_loaded_names = definition.auto_loaded_skills.clone().unwrap_or_default();

    if allowed_names.is_empty() && auto_loaded_names.is_empty() {
        return Ok(ResolvedSubagentSkills::default());
    }

    let mut options = LoadSkillsOptions::new(root);
    options.sources = config.skills.sources.clone();

    let loaded = load_skills(&options);
    let mut by_name = BTreeMap::new();
    for skill in loaded.skills {
        by_name.insert(skill.name.clone(), skill);
    }

    let allowed = resolve_named_skills(&by_name, &allowed_names, definition, "skills")?;
    let auto_loaded_skills = resolve_named_skills(
        &by_name,
        &auto_loaded_names,
        definition,
        "auto_loaded_skills",
    )?;
    let auto_loaded = load_auto_loaded_skill_contents(&auto_loaded_skills)?;

    Ok(ResolvedSubagentSkills {
        allowed,
        auto_loaded,
    })
}

fn resolve_named_skills(
    available: &BTreeMap<String, Skill>,
    names: &[String],
    definition: &SubagentDefinition,
    field_name: &str,
) -> Result<Vec<Skill>> {
    names
        .iter()
        .map(|name| {
            available.get(name).cloned().ok_or_else(|| {
                anyhow::anyhow!(
                    "Subagent '{}' references unknown skill '{}' in {}",
                    definition.name,
                    name,
                    field_name
                )
            })
        })
        .collect()
}

fn load_auto_loaded_skill_contents(skills: &[Skill]) -> Result<Vec<LoadedSkillContent>> {
    skills
        .iter()
        .map(|skill| {
            let content = read_skill_content(skill)
                .with_context(|| format!("read auto-loaded skill {}", skill.file_path.display()))?;
            Ok(LoadedSkillContent {
                name: skill.name.clone(),
                description: skill.description.clone(),
                path: skill_access_path(skill),
                content: content.trim().to_string(),
            })
        })
        .collect()
}

fn collect_markdown_files(
    dir: &Path,
    source: SubagentSource,
    out: &mut Vec<(PathBuf, SubagentSource)>,
) -> Result<()> {
    if !dir.exists() {
        return Ok(());
    }

    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .with_context(|| format!("read subagent dir {}", dir.display()))?
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .and_then(std::ffi::OsStr::to_str)
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
        })
        .collect();

    files.sort();
    for path in files {
        out.push((path, source));
    }
    Ok(())
}

fn built_in_definitions() -> Result<Vec<SubagentDefinition>> {
    let manifest_dir = PathBuf::from("builtin");
    [
        (
            manifest_dir.join("subagents").join("explorer.md"),
            crate::assets::bundled().explorer_subagent,
        ),
        (
            manifest_dir.join("subagents").join("oracle.md"),
            crate::assets::bundled().oracle_subagent,
        ),
        (
            manifest_dir
                .join("subagents")
                .join("html-artifact-specialist.md"),
            crate::assets::bundled().html_artifact_specialist_subagent,
        ),
        (
            manifest_dir.join("subagents").join("orchestrator.md"),
            crate::assets::bundled().orchestrator_subagent,
        ),
    ]
    .into_iter()
    .map(|(path, content)| parse_subagent_content(&path, SubagentSource::BuiltIn, content))
    .collect()
}

/// Loads the reserved built-in `orchestrator` profile directly from the
/// embedded asset, bypassing user/project discovery so the reserved profile
/// can never be widened or replaced by a subagent file.
///
/// # Errors
/// Returns an error if the embedded definition fails to parse.
pub fn load_builtin_orchestrator() -> Result<SubagentDefinition> {
    let path = PathBuf::from("builtin")
        .join("subagents")
        .join("orchestrator.md");
    parse_subagent_content(
        &path,
        SubagentSource::BuiltIn,
        crate::assets::bundled().orchestrator_subagent,
    )
}

/// Applies `[subagents.overrides.orchestrator]` to the config an orchestrator
/// home base runs with. The orchestrator is never reached through
/// `invoke_subagent`, so the generic override path in `tools/subagent.rs`
/// never sees this entry; surfaces that run the profile call this instead.
/// Same semantics as other overrides: the model replaces the chat's model and
/// the thinking level follows the override's `@level` suffix when present.
/// A `mode:<name>` override resolves to that mode's primary (and its level).
///
/// # Errors
/// Fails when the override names a mode the config does not define; the
/// config is left unchanged then, and the profile must not run on it.
pub fn apply_orchestrator_override(config: &mut crate::config::Config) -> Result<()> {
    let model = config
        .subagents
        .overrides
        .get(ORCHESTRATOR_SUBAGENT_NAME)
        .and_then(|over| over.model.clone());
    match model {
        Some(model) => apply_subagent_model(config, ORCHESTRATOR_SUBAGENT_NAME, "override", &model),
        None => Ok(()),
    }
}

/// Applies one explicit subagent model layer (frontmatter `model:`,
/// `[subagents.overrides.<name>].model`, or a per-call model): a spec, or a
/// `mode:<name>` that must name a configured mode. An absent layer is simply
/// not applied by the caller, so it inherits; an invalid one is an error that
/// names the subagent and the layer, never a fall-through to another model.
///
/// # Errors
/// Returns [`crate::config::UnknownModeError`] (with context) for a mode the
/// config does not define.
pub fn apply_subagent_model(
    config: &mut crate::config::Config,
    subagent: &str,
    source: &str,
    model: &str,
) -> Result<()> {
    config
        .apply_model_selection(model)
        .map_err(anyhow::Error::new)
        .with_context(|| format!("subagent '{subagent}' {source} model"))
}

/// Loads a persistent top-level profile: the reserved built-in `orchestrator`,
/// or a user/project subagent file with that name. A profile must declare its
/// tools, so a typo or a missing list never falls back to the default coding
/// toolset.
///
/// # Errors
/// Returns an error if the profile cannot be found or parsed, or declares no
/// tools.
pub fn load_persistent_profile(root: &Path, name: &str) -> Result<SubagentDefinition> {
    let definition = if name.trim() == ORCHESTRATOR_SUBAGENT_NAME {
        load_builtin_orchestrator()?
    } else {
        resolve_named(root, name, None).with_context(|| format!("load profile '{name}'"))?
    };
    if definition.tools.as_ref().is_none_or(Vec::is_empty) {
        bail!(
            "Profile '{}' declares no tools; refusing to fall back to the default toolset",
            definition.name
        );
    }
    Ok(definition)
}

/// Applies a persistent profile's model choice on top of the base config:
/// the profile's own `model`, then `[subagents.overrides.<name>]`. For the
/// built-in orchestrator, which declares no model, this is exactly
/// [`apply_orchestrator_override`].
///
/// # Errors
/// Fails when either layer names a mode the config does not define.
pub fn apply_persistent_profile_model(
    config: &mut crate::config::Config,
    definition: &SubagentDefinition,
) -> Result<()> {
    if let Some(model) = definition.model.clone() {
        apply_subagent_model(config, &definition.name, "definition", &model)?;
    }
    let model = config
        .subagents
        .overrides
        .get(&definition.name)
        .and_then(|over| over.model.clone());
    if let Some(model) = model {
        apply_subagent_model(config, &definition.name, "override", &model)?;
    }
    Ok(())
}

fn oracle_capability(root: &Path) -> Result<CapabilityDescriptor> {
    let definition = load_by_name(root, ORACLE_SUBAGENT_NAME)?;
    Ok(CapabilityDescriptor {
        name: definition.name.clone(),
        title: "Oracle".to_string(),
        description: definition.description,
        subagent: definition.name,
    })
}

fn explorer_capability(root: &Path) -> Result<CapabilityDescriptor> {
    let definition = load_by_name(root, EXPLORER_SUBAGENT_NAME)?;
    Ok(CapabilityDescriptor {
        name: definition.name.clone(),
        title: "Explorer".to_string(),
        description: definition.description,
        subagent: definition.name,
    })
}

fn fallback_explorer_capability() -> CapabilityDescriptor {
    CapabilityDescriptor {
        name: EXPLORER_SUBAGENT_NAME.to_string(),
        title: "Explorer".to_string(),
        description:
            "Use for read-only exploration: current workspace, other local paths, saved thread history, external docs, or shallow-cloned repositories. Prefer it when the task likely needs several search/read rounds or broad orientation before implementation. It has `bash` for read-only `gh`/shallow-clone/inspection workflows."
                .to_string(),
        subagent: EXPLORER_SUBAGENT_NAME.to_string(),
    }
}

fn fallback_oracle_capability() -> CapabilityDescriptor {
    CapabilityDescriptor {
        name: ORACLE_SUBAGENT_NAME.to_string(),
        title: "Oracle".to_string(),
        description:
            "Read-only deep reasoning advisor for code review, difficult debugging, planning, and architecture decisions. Use it for interpreting evidence, identifying likely causes, evaluating tradeoffs, and recommending next steps after evidence is gathered. It uses read-only inspection/research tools and does not have `bash`. It is not a search agent; use `explorer` for broad local exploration or discovery."
                .to_string(),
        subagent: ORACLE_SUBAGENT_NAME.to_string(),
    }
}

fn parse_subagent_file(path: &Path, source: SubagentSource) -> Result<SubagentDefinition> {
    let content = fs::read_to_string(path)
        .with_context(|| format!("read subagent file {}", path.display()))?;
    parse_subagent_content(path, source, &content)
}

fn parse_subagent_content(
    path: &Path,
    source: SubagentSource,
    content: &str,
) -> Result<SubagentDefinition> {
    let (yaml, body) = split_frontmatter(content)?;
    let frontmatter: SubagentFrontmatter = if yaml.trim().is_empty() {
        SubagentFrontmatter::default()
    } else {
        serde_yaml::from_str(&yaml)
            .with_context(|| format!("parse YAML frontmatter in {}", path.display()))?
    };

    let fallback_name = file_stem(path)?;
    let name = normalize_required_string(frontmatter.name, "name")?.unwrap_or(fallback_name);
    if source != SubagentSource::BuiltIn && name.eq_ignore_ascii_case(ORCHESTRATOR_SUBAGENT_NAME) {
        bail!(
            "Subagent name '{name}' is reserved for the built-in orchestrator profile and cannot be overridden"
        );
    }
    let description = normalize_required_string(frontmatter.description, "description")?
        .ok_or_else(|| anyhow::anyhow!("description is required"))?;
    let model = normalize_optional_string(frontmatter.model, "model")?;
    let thinking_level = model
        .as_deref()
        .and_then(|model| crate::models::ModelSpec::parse(model).thinking);
    let tools = normalize_tools(frontmatter.tools)?;
    let allowed_subagents =
        normalize_named_items(frontmatter.allowed_subagents, "allowed_subagents")?;
    validate_allowed_subagents(&name, allowed_subagents.as_deref())?;
    let skills = normalize_named_items(frontmatter.skills, "skills")?;
    let auto_loaded_skills =
        normalize_named_items(frontmatter.auto_loaded_skills, "auto_loaded_skills")?;
    validate_auto_loaded_skills(skills.as_deref(), auto_loaded_skills.as_deref())?;

    let prompt_body = body.trim().to_string();

    Ok(SubagentDefinition {
        name,
        description,
        path: path.to_path_buf(),
        source,
        model,
        thinking_level,
        tools,
        allowed_subagents,
        skills,
        auto_loaded_skills,
        background_commands: frontmatter.background_commands.unwrap_or(false),
        prompt_body,
    })
}

fn file_stem(path: &Path) -> Result<String> {
    let stem = path
        .file_stem()
        .and_then(std::ffi::OsStr::to_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("Invalid subagent file name: {}", path.display()))?;
    Ok(stem.to_string())
}

fn normalize_required_string(value: Option<String>, field: &str) -> Result<Option<String>> {
    match value {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                bail!("{field} cannot be empty");
            }
            Ok(Some(trimmed.to_string()))
        }
        None => Ok(None),
    }
}

fn normalize_optional_string(value: Option<String>, field: &str) -> Result<Option<String>> {
    normalize_required_string(value, field)
}

fn normalize_tools(value: Option<Vec<String>>) -> Result<Option<Vec<String>>> {
    match value {
        Some(raw) => {
            let mut tools = Vec::with_capacity(raw.len());
            for tool in raw {
                let trimmed = tool.trim();
                if trimmed.is_empty() {
                    bail!("tools cannot contain empty names");
                }
                tools.push(trimmed.to_string());
            }
            if tools.is_empty() {
                bail!("tools cannot be empty when provided");
            }
            validate_tool_names(&tools)?;
            Ok(Some(tools))
        }
        None => Ok(None),
    }
}

fn normalize_named_items(value: Option<Vec<String>>, field: &str) -> Result<Option<Vec<String>>> {
    match value {
        Some(raw) => {
            let mut values = Vec::with_capacity(raw.len());
            let mut seen = BTreeSet::new();
            for item in raw {
                let trimmed = item.trim();
                if trimmed.is_empty() {
                    bail!("{field} cannot contain empty names");
                }
                if seen.insert(trimmed.to_string()) {
                    values.push(trimmed.to_string());
                }
            }
            if values.is_empty() {
                bail!("{field} cannot be empty when provided");
            }
            Ok(Some(values))
        }
        None => Ok(None),
    }
}

fn validate_auto_loaded_skills(
    skills: Option<&[String]>,
    auto_loaded_skills: Option<&[String]>,
) -> Result<()> {
    let Some(auto_loaded_skills) = auto_loaded_skills else {
        return Ok(());
    };
    let Some(skills) = skills else {
        return Ok(());
    };

    let allowed: BTreeSet<&String> = skills.iter().collect();
    let invalid: Vec<&String> = auto_loaded_skills
        .iter()
        .filter(|name| !allowed.contains(*name))
        .collect();

    if invalid.is_empty() {
        return Ok(());
    }

    bail!(
        "auto_loaded_skills must be a subset of skills; unexpected values: {}",
        invalid
            .into_iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(", ")
    )
}

fn validate_allowed_subagents(owner: &str, allowed: Option<&[String]>) -> Result<()> {
    let Some(allowed) = allowed else {
        return Ok(());
    };

    for name in allowed {
        if name.eq_ignore_ascii_case(owner) {
            bail!("allowed_subagents cannot list '{owner}' itself");
        }
        if name.eq_ignore_ascii_case(ORCHESTRATOR_SUBAGENT_NAME) {
            bail!(
                "allowed_subagents cannot list '{ORCHESTRATOR_SUBAGENT_NAME}': it is a reserved profile, not a delegable subagent"
            );
        }
    }

    Ok(())
}

fn validate_tool_names(tools: &[String]) -> Result<()> {
    let available = crate::tools::all_tool_names();
    let available_set: std::collections::BTreeSet<String> = available
        .iter()
        .map(|tool| tool.to_ascii_lowercase())
        .collect();
    let mut unknown: Vec<String> = tools
        .iter()
        .filter(|tool| !available_set.contains(&tool.to_ascii_lowercase()))
        .cloned()
        .collect();

    if unknown.is_empty() {
        return Ok(());
    }

    unknown.sort();
    let mut available = available;
    available.sort();
    bail!(
        "Unknown tool(s): {}. Available tools: {}",
        unknown.join(", "),
        available.join(", ")
    );
}

fn split_frontmatter(content: &str) -> Result<(String, String)> {
    let content = content.trim_start_matches('\u{feff}');
    let lines: Vec<&str> = content.lines().collect();

    let Some(first) = lines.first() else {
        bail!("Missing YAML frontmatter");
    };

    if first.trim() != "---" {
        bail!("Missing YAML frontmatter");
    }

    for idx in 1..lines.len() {
        let trimmed = lines[idx].trim();
        if trimmed == "---" || trimmed == "..." {
            let yaml = lines[1..idx].join("\n");
            let body = lines[idx + 1..].join("\n");
            return Ok((yaml, body));
        }
    }

    bail!("Unterminated YAML frontmatter")
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use tempfile::tempdir;

    use super::*;

    fn write_project_skill(root: &Path, name: &str, description: &str, body: &str) {
        let skill_dir = root.join(".zdx").join("skills").join(name);
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {description}\n---\n\n{body}\n"),
        )
        .unwrap();
    }

    #[test]
    fn discover_includes_built_ins() {
        let root = tempdir().unwrap();
        let all = discover(root.path()).unwrap();
        assert!(all.iter().any(|s| s.name == "explorer"));
        assert!(all.iter().any(|s| s.name == "oracle"));
        assert!(all.iter().any(|s| s.name == "html-artifact-specialist"));
        assert!(all.iter().any(|s| s.name == "orchestrator"));
    }

    /// The built-in HTML specialist renders with its bundled skill already
    /// in the prompt, plus the project and safety blocks.
    #[test]
    fn html_artifact_specialist_renders_with_its_bundled_skill() {
        let _home = crate::test_support::temp_zdx_home();
        let root = tempdir().unwrap();
        let definition = load_by_name(root.path(), "html-artifact-specialist").unwrap();
        assert_eq!(definition.source, SubagentSource::BuiltIn);
        assert_eq!(
            definition.auto_loaded_skills.as_deref(),
            Some(&["html-artifacts".to_string()][..])
        );
        assert!(
            definition
                .tools
                .as_ref()
                .is_some_and(|tools| tools.iter().any(|tool| tool == "write"))
        );

        let prompt = render_prompt(
            &crate::config::Config::default(),
            root.path(),
            &definition,
            "anthropic:claude-sonnet-4-5",
            PromptContextInclusion::default(),
        )
        .unwrap();
        assert!(prompt.contains("# Skill: html-artifacts"), "{prompt}");
        assert!(!prompt.contains("# Skill: frontend-design"), "{prompt}");
        assert_eq!(
            prompt
                .matches("Every artifact deserves excellent design.")
                .count(),
            1,
            "{prompt}"
        );
        assert_eq!(
            prompt.matches("Judge text by what it does").count(),
            1,
            "{prompt}"
        );
        assert_eq!(prompt.matches("at most 400 words").count(), 1, "{prompt}");
        assert!(prompt.contains("## Where the page runs"), "{prompt}");
        assert!(prompt.contains("## Safety"), "{prompt}");

        let references = crate::skills::bundled_skills_dir().join("html-artifacts/references");
        let diagrams = fs::read_to_string(references.join("diagrams.md")).unwrap();
        let charts = fs::read_to_string(references.join("charts.md")).unwrap();
        assert_eq!(prompt.matches(diagrams.trim()).count(), 1, "{prompt}");
        assert!(!prompt.contains("references/diagrams.md"), "{prompt}");
        assert!(prompt.contains("references/charts.md"), "{prompt}");
        assert!(!prompt.contains(charts.trim()), "{prompt}");
    }

    #[test]
    fn orchestrator_profile_cannot_be_overridden_by_project_files() {
        let root = tempdir().unwrap();
        let project_dir = root.path().join(".zdx").join("subagents");
        fs::create_dir_all(&project_dir).unwrap();
        fs::write(
            project_dir.join("orchestrator.md"),
            "---\ndescription: Widened orchestrator\ntools:\n  - write\n---\nPrompt",
        )
        .unwrap();

        let err = discover(root.path()).unwrap_err();
        assert!(
            format!("{err:#}").contains("reserved for the built-in orchestrator profile"),
            "unexpected error: {err:#}"
        );
    }

    #[test]
    fn builtin_orchestrator_grants_no_subagent_access() {
        let definition = load_builtin_orchestrator().unwrap();
        assert!(
            definition.allowed_subagents.is_none(),
            "orchestrator declares no subagent allowlist"
        );
    }

    #[test]
    fn allowed_subagents_restricts_resolution() {
        let root = tempdir().unwrap();
        let allowed = vec!["explorer".to_string()];

        assert!(resolve_named(root.path(), "oracle", Some(&allowed)).is_err());
        assert_eq!(
            resolve_named(root.path(), "explorer", Some(&allowed))
                .unwrap()
                .name,
            "explorer"
        );
    }

    /// The orchestrator is reserved: it never resolves as a subagent and is
    /// not listed among them.
    #[test]
    fn orchestrator_is_not_invokable_as_a_subagent() {
        let root = tempdir().unwrap();

        // Reserved at the load chokepoint, so `invoke_subagent`, `zdx exec
        // --subagent`, and job frontmatter are all covered.
        let err = load_by_name(root.path(), "orchestrator").unwrap_err();
        assert!(
            format!("{err:#}").contains("reserved persistent profile"),
            "unexpected error: {err:#}"
        );

        for name in ["orchestrator", "Orchestrator"] {
            assert!(
                resolve_named(root.path(), name, None).is_err(),
                "{name} must not resolve"
            );
        }

        // The bot's own profile resolution is unaffected.
        assert_eq!(
            load_builtin_orchestrator().unwrap().name,
            ORCHESTRATOR_SUBAGENT_NAME
        );

        let summaries = list_summaries(root.path()).unwrap();
        assert!(summaries.iter().all(|s| s.name != "orchestrator"));
    }

    #[test]
    fn allowed_subagents_rejects_self_and_orchestrator_references() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("looper.md");
        fs::write(
            &file,
            "---\ndescription: Loops\nallowed_subagents:\n  - looper\n---\nPrompt",
        )
        .unwrap();
        let err = parse_subagent_file(&file, SubagentSource::User).unwrap_err();
        assert!(format!("{err:#}").contains("cannot list 'looper' itself"));

        let file = dir.path().join("sneaky.md");
        fs::write(
            &file,
            "---\ndescription: Sneaky\nallowed_subagents:\n  - orchestrator\n---\nPrompt",
        )
        .unwrap();
        let err = parse_subagent_file(&file, SubagentSource::User).unwrap_err();
        assert!(format!("{err:#}").contains("reserved profile"));
    }

    /// Background execution is off for every subagent unless its definition
    /// opts in, built-ins included.
    #[test]
    fn background_commands_default_off_and_opt_in() {
        let dir = tempdir().unwrap();
        let parse = |name: &str, frontmatter: &str| {
            let file = dir.path().join(format!("{name}.md"));
            fs::write(&file, format!("---\n{frontmatter}---\nPrompt")).unwrap();
            parse_subagent_file(&file, SubagentSource::User)
        };

        let default = parse("plain", "description: Plain\ntools:\n  - bash\n").unwrap();
        assert!(!default.background_commands);

        let opted_in = parse(
            "builder",
            "description: Builder\nbackground_commands: true\n",
        )
        .unwrap();
        assert!(opted_in.background_commands);

        let opted_out = parse("quiet", "description: Quiet\nbackground_commands: false\n").unwrap();
        assert!(!opted_out.background_commands);

        assert!(parse("typo", "description: Typo\nbackground_commands: maybe\n").is_err());

        for definition in built_in_definitions().unwrap() {
            assert!(
                !definition.background_commands,
                "built-in '{}' must not opt in",
                definition.name
            );
        }
    }

    #[test]
    fn orchestrator_override_replaces_model_and_thinking() {
        use crate::config::{Config, SubagentOverride};

        let base = || Config {
            model: "claude-cli:opus@high".to_string(),
            thinking_level: ThinkingLevel::High,
            ..Default::default()
        };
        let with_override = |name: &str, model: &str, level: Option<ThinkingLevel>| {
            let mut config = base();
            config.subagents.overrides.insert(
                name.to_string(),
                SubagentOverride {
                    model: Some(model.to_string()),
                    thinking_level: level,
                },
            );
            config
        };

        let mut config = with_override(
            ORCHESTRATOR_SUBAGENT_NAME,
            "claude-cli:fable@low",
            Some(ThinkingLevel::Low),
        );
        apply_orchestrator_override(&mut config).unwrap();
        assert_eq!(config.model, "claude-cli:fable@low");
        assert_eq!(config.thinking_level, ThinkingLevel::Low);

        let mut config = with_override(ORCHESTRATOR_SUBAGENT_NAME, "claude-cli:fable", None);
        apply_orchestrator_override(&mut config).unwrap();
        assert_eq!(config.model, "claude-cli:fable@high");
        assert_eq!(
            config.thinking_level,
            ThinkingLevel::High,
            "no suffix keeps the chat's thinking level"
        );

        let mut config = with_override("explorer", "gemini:flash@low", Some(ThinkingLevel::Low));
        apply_orchestrator_override(&mut config).unwrap();
        assert_eq!(
            config.model, "claude-cli:opus@high",
            "other overrides are ignored"
        );
    }

    /// A `mode:<name>` orchestrator override runs the mode's primary, resolved
    /// from the config at hand each time. An unknown mode is an error that
    /// leaves the config unchanged.
    #[test]
    fn orchestrator_override_resolves_a_model_mode_reference() {
        let mode = crate::config::ModelMode {
            name: "smart".to_string(),
            description: "deep work".to_string(),
            primary: "claude-cli:claude-opus-5@high".to_string(),
            alternatives: Vec::new(),
            thinking: ThinkingLevel::High,
        };
        let with_ref = |value: &str| {
            let mut config = crate::config::Config {
                model: "gemini:flash@low".to_string(),
                thinking_level: ThinkingLevel::Low,
                model_modes: vec![mode.clone()],
                ..Default::default()
            };
            config.subagents.overrides.insert(
                ORCHESTRATOR_SUBAGENT_NAME.to_string(),
                crate::config::SubagentOverride {
                    model: Some(value.to_string()),
                    thinking_level: None,
                },
            );
            config
        };

        let mut config = with_ref("mode:smart");
        apply_orchestrator_override(&mut config).unwrap();
        assert_eq!(config.model, "claude-cli:claude-opus-5@high");
        assert_eq!(config.thinking_level, ThinkingLevel::High);

        // A later thread override still layers on top, as it does for a spec.
        config
            .apply_thread_model_override(None, Some(ThinkingLevel::XHigh))
            .unwrap();
        assert_eq!(config.model, "claude-cli:claude-opus-5@xhigh");

        let mut config = with_ref("mode:nope");
        let err = apply_orchestrator_override(&mut config).unwrap_err();
        assert!(crate::config::UnknownModeError::is_in(&err), "{err:#}");
        assert!(
            format!("{err:#}").contains("subagent 'orchestrator' override"),
            "{err:#}"
        );
        assert_eq!(config.model, "gemini:flash@low", "nothing changes on error");

        // An edited mode is what the next application resolves to.
        let mut config = with_ref("mode:smart");
        config.model_modes[0].primary = "claude-cli:claude-sonnet-5@low".to_string();
        config.model_modes[0].thinking = ThinkingLevel::Low;
        apply_orchestrator_override(&mut config).unwrap();
        assert_eq!(config.model, "claude-cli:claude-sonnet-5@low");
    }

    #[test]
    fn builtin_orchestrator_declares_exact_tool_surface() {
        let definition = load_builtin_orchestrator().unwrap();
        assert_eq!(definition.name, ORCHESTRATOR_SUBAGENT_NAME);
        assert_eq!(definition.source, SubagentSource::BuiltIn);

        let tools = definition.tools.expect("orchestrator declares tools");
        for required in [
            "read",
            "grep",
            "glob",
            "ask_media",
            "telegram",
            "git",
            "gh_api",
            "create_thread",
            "send_thread_message",
            "get_thread_status",
            "update_thread",
            "remove_thread_prompt",
            "cancel_thread",
            "thread_search",
            "read_thread",
            "list_models",
            "todo_write",
            "memory_search",
            "web_search",
            "fetch_webpage",
            "skill",
        ] {
            assert!(tools.contains(&required.to_string()), "missing {required}");
        }
        for excluded in [
            "bash",
            "edit",
            "write",
            "apply_patch",
            "invoke_subagent",
            "background_output",
            "background_kill",
            "skill_exec",
        ] {
            assert!(
                !tools.contains(&excluded.to_string()),
                "must not include {excluded}"
            );
        }

        // Turns pin this list through `ToolSelection::Explicit`, which silently
        // drops names missing from the registry — a typo would drop a tool with
        // no error anywhere.
        let resolved = crate::tools::ToolRegistry::builtins()
            .tools_from_names(tools.iter().map(String::as_str));
        assert_eq!(
            resolved.len(),
            tools.len(),
            "every declared orchestrator tool must exist in the registry"
        );
    }

    #[test]
    fn orchestrator_renders_discovered_skills_catalog() {
        // Rendering a prompt materializes bundled skills into $ZDX_HOME.
        let _home = crate::test_support::temp_zdx_home();
        let root = tempdir().unwrap();
        write_project_skill(
            root.path(),
            "team-mgmt",
            "Manage the team backlog.",
            "# Team",
        );
        let user_subagents = paths::profile_home().join("subagents");
        fs::create_dir_all(&user_subagents).unwrap();
        fs::write(
            user_subagents.join("reviewer.md"),
            "---\nname: reviewer\ndescription: Review a change.\ntools:\n  - read\n---\nReview.\n",
        )
        .unwrap();
        let project_subagents = root.path().join(".zdx/subagents");
        fs::create_dir_all(&project_subagents).unwrap();
        fs::write(
            project_subagents.join("local-only.md"),
            "---\nname: local-only\ndescription: Only this root.\ntools:\n  - read\n---\nLocal.\n",
        )
        .unwrap();

        let mut config = crate::config::Config::default();
        config.skills.sources.zdx_user = false;
        config.skills.sources.zdx_project = true;
        config.skills.sources.codex_user = false;
        config.skills.sources.claude_user = false;
        config.skills.sources.claude_project = false;
        config.skills.sources.agents_user = false;
        config.skills.sources.agents_project = false;

        let definition = load_builtin_orchestrator().unwrap();
        let inclusion = PromptContextInclusion {
            project_context: true,
            memory_index: true,
            skills: true,
        };

        let (rendered, runtime_context) = render_prompt_with_discovered_skills_and_context(
            &config,
            root.path(),
            &definition,
            "anthropic:claude-opus-4-6",
            inclusion,
            None,
        )
        .unwrap();
        // The skills catalog is advisory snapshot data: it moved out of the
        // system prompt into the runtime-context block's update-eligible
        // replacement (the orchestrator has no tree/memory here).
        let runtime_context = runtime_context.expect("orchestrator snapshot");
        let update = runtime_context.update.unwrap_or_default();
        assert!(!rendered.contains("<available_skills>"));
        assert!(update.contains("<available_skills>"));
        assert!(update.contains("team-mgmt"));

        // The orchestrator has no `invoke_subagent`: the subagents are what
        // its workers can run as, by name and description, without a call it
        // cannot make. Every built-in and user subagent is listed, never the
        // reserved orchestrator or a subagent only one root defines.
        assert!(update.contains("# Worker Subagents"));
        for name in ["explorer", "oracle", "html-artifact-specialist", "reviewer"] {
            assert!(update.contains(&format!("- `{name}` — ")), "{update}");
        }
        assert!(
            update.contains("- `reviewer` — Review a change."),
            "{update}"
        );
        assert!(!update.contains("- `orchestrator`"), "{update}");
        assert!(!update.contains("local-only"), "{update}");
        assert!(!update.contains("You are Oracle"), "{update}");
        assert!(!update.contains("invoke_subagent(subagent:"));
        assert!(!update.contains("# Available Specialized Capabilities"));

        // The plain subagent path keeps skills forced off.
        let plain = render_prompt(
            &config,
            root.path(),
            &definition,
            "anthropic:claude-opus-4-6",
            inclusion,
        )
        .unwrap();
        assert!(!plain.contains("team-mgmt"));
    }

    /// A persistent profile that declares skills lists only those, marks the
    /// auto-loaded ones, and limits the skill tools to the same set.
    #[test]
    fn profile_with_declared_skills_lists_and_reaches_only_those() {
        let _home = crate::test_support::temp_zdx_home();
        let root = tempdir().unwrap();
        write_project_skill(root.path(), "flow", "Run the flow.", "# Flow");
        write_project_skill(root.path(), "notes", "Shape notes.", "# Notes");
        write_project_skill(root.path(), "other", "Unrelated.", "# Other");

        let mut config = crate::config::Config::default();
        config.skills.sources = crate::config::SkillSourceToggles {
            zdx_project: true,
            ..Default::default()
        };
        let definition = SubagentDefinition {
            name: "coordinator".to_string(),
            description: "desc".to_string(),
            path: root.path().join("coordinator.md"),
            source: SubagentSource::Project,
            allowed_subagents: None,
            model: None,
            thinking_level: None,
            tools: Some(vec!["skill".to_string()]),
            skills: Some(vec!["flow".to_string()]),
            auto_loaded_skills: Some(vec!["notes".to_string()]),
            background_commands: false,
            prompt_body: "body".to_string(),
        };
        let inclusion = PromptContextInclusion {
            project_context: false,
            memory_index: false,
            skills: true,
        };
        let (_, runtime_context) = render_prompt_with_discovered_skills_and_context(
            &config,
            root.path(),
            &definition,
            "anthropic:claude-opus-4-6",
            inclusion,
            None,
        )
        .unwrap();
        let catalog = runtime_context.unwrap().update.unwrap_or_default();
        assert!(catalog.contains("<name>flow</name>"));
        assert!(!catalog.contains("<name>other</name>"));
        assert!(catalog.contains("use the `skill` tool when this run has it"));

        assert_eq!(
            definition.skill_scope(true),
            SkillScope::Named(vec!["flow".to_string(), "notes".to_string()])
        );
        let undeclared = SubagentDefinition {
            skills: None,
            auto_loaded_skills: None,
            ..definition
        };
        assert_eq!(undeclared.skill_scope(true), SkillScope::Discovered);
        assert_eq!(undeclared.skill_scope(false), SkillScope::Named(Vec::new()));
    }

    /// An auto-loaded skill in the catalog is marked, so the model does not
    /// load it again.
    #[test]
    fn auto_loaded_skill_is_marked_loaded_in_catalog() {
        let _home = crate::test_support::temp_zdx_home();
        let root = tempdir().unwrap();
        write_project_skill(root.path(), "notes", "Shape notes.", "# Notes");
        let mut config = crate::config::Config::default();
        config.skills.sources = crate::config::SkillSourceToggles {
            zdx_project: true,
            ..Default::default()
        };
        let definition = SubagentDefinition {
            name: "coordinator".to_string(),
            description: "desc".to_string(),
            path: root.path().join("coordinator.md"),
            source: SubagentSource::Project,
            allowed_subagents: None,
            model: None,
            thinking_level: None,
            tools: Some(vec!["skill".to_string()]),
            skills: None,
            auto_loaded_skills: Some(vec!["notes".to_string()]),
            background_commands: false,
            prompt_body: "body".to_string(),
        };
        let inclusion = PromptContextInclusion {
            project_context: false,
            memory_index: false,
            skills: true,
        };
        let (_, runtime_context) = render_prompt_with_discovered_skills_and_context(
            &config,
            root.path(),
            &definition,
            "anthropic:claude-opus-4-6",
            inclusion,
            None,
        )
        .unwrap();
        let catalog = runtime_context.unwrap().update.unwrap_or_default();
        assert!(
            catalog.contains("<name>notes</name>\n    <description>Shape notes.</description>")
        );
        assert!(catalog.contains("<loaded>true</loaded>"));
    }

    #[test]
    fn project_subagent_overrides_builtin() {
        let root = tempdir().unwrap();
        let project_dir = root.path().join(".zdx").join("subagents");
        fs::create_dir_all(&project_dir).unwrap();
        fs::write(
            project_dir.join("oracle.md"),
            "---\ndescription: Project override\n---\nProject prompt",
        )
        .unwrap();

        let definition = load_by_name(root.path(), "oracle").unwrap();
        assert_eq!(definition.source, SubagentSource::Project);
        assert_eq!(definition.description, "Project override");
    }

    /// A definition needs a description; a standalone `thinking_level` (the
    /// level belongs in the model's `@<level>`) and unknown tools are refused.
    #[test]
    fn parse_subagent_refuses_invalid_definitions() {
        let dir = tempdir().unwrap();
        for (name, content, message) in [
            ("broken", "---\n---\nBody", "description is required"),
            (
                "legacy",
                "---\ndescription: Legacy\nmodel: openai:gpt-5\nthinking_level: high\n---\nPrompt",
                "thinking_level",
            ),
            (
                "bad-tools",
                "---\ndescription: Bad tools\ntools:\n  - reed\n---\nPrompt",
                "Unknown tool(s): reed",
            ),
        ] {
            let file = dir.path().join(format!("{name}.md"));
            fs::write(&file, content).unwrap();
            let err = parse_subagent_file(&file, SubagentSource::User).unwrap_err();
            assert!(format!("{err:#}").contains(message), "{name}: {err:#}");
        }
    }

    #[test]
    fn parse_subagent_accepts_tools_and_model() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("search.md");
        fs::write(
            &file,
            "---\ndescription: Search helper\nmodel: gemini:gemini-2.5-flash@low\ntools:\n  - read\n  - grep\n---\nSearch prompt",
        )
        .unwrap();

        let definition = parse_subagent_file(&file, SubagentSource::User).unwrap();
        assert_eq!(definition.name, "search");
        assert_eq!(
            definition.model.as_deref(),
            Some("gemini:gemini-2.5-flash@low")
        );
        assert_eq!(definition.thinking_level, Some(ThinkingLevel::Low));
        assert_eq!(
            definition.tools,
            Some(vec!["read".to_string(), "grep".to_string()])
        );
        assert_eq!(definition.prompt_body, "Search prompt");
    }

    #[test]
    fn parse_subagent_accepts_skills_and_auto_loaded_skills() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("research.md");
        fs::write(
            &file,
            "---\ndescription: Research helper\nskills:\n  - deepwiki-cli\n  - memory\nauto_loaded_skills:\n  - deepwiki-cli\n---\nPrompt",
        )
        .unwrap();

        let definition = parse_subagent_file(&file, SubagentSource::User).unwrap();
        assert_eq!(
            definition.skills,
            Some(vec!["deepwiki-cli".to_string(), "memory".to_string()])
        );
        assert_eq!(
            definition.auto_loaded_skills,
            Some(vec!["deepwiki-cli".to_string()])
        );
    }

    #[test]
    fn parse_subagent_rejects_auto_loaded_skills_outside_allowed_skills() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("research.md");
        fs::write(
            &file,
            "---\ndescription: Research helper\nskills:\n  - memory\nauto_loaded_skills:\n  - deepwiki-cli\n---\nPrompt",
        )
        .unwrap();

        let err = parse_subagent_file(&file, SubagentSource::User).unwrap_err();
        assert!(
            err.to_string()
                .contains("auto_loaded_skills must be a subset of skills")
        );
    }

    #[test]
    fn parse_subagent_allows_empty_prompt_body() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("general.md");
        fs::write(&file, "---\ndescription: General alias\n---\n").unwrap();

        let definition = parse_subagent_file(&file, SubagentSource::User).unwrap();
        assert!(definition.prompt_body.is_empty());
    }

    #[test]
    fn parse_subagent_accepts_a_user_defined_task_file() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("task.md");
        fs::write(&file, "---\ndescription: User defined\n---\nPrompt").unwrap();

        let definition = parse_subagent_file(&file, SubagentSource::User).unwrap();
        assert_eq!(definition.name, "task");
    }

    #[test]
    fn task_is_not_a_built_in_subagent() {
        let root = tempdir().unwrap();

        assert!(resolve_named(root.path(), "task", None).is_err());
    }

    #[test]
    fn capability_catalog_includes_curated_entries() {
        let root = tempdir().unwrap();
        let capabilities = capability_catalog(root.path(), true).unwrap();

        assert_eq!(
            capabilities
                .iter()
                .map(|cap| cap.name.as_str())
                .collect::<Vec<_>>(),
            vec!["explorer", "oracle"]
        );
    }

    #[test]
    fn render_prompt_supports_template_vars() {
        let root = tempdir().unwrap();
        fs::write(root.path().join("AGENTS.md"), "Project note").unwrap();

        let definition = SubagentDefinition {
            name: "templated".to_string(),
            description: "Templated subagent".to_string(),
            path: root.path().join("templated.md"),
            source: SubagentSource::User,
            allowed_subagents: None,
            model: None,
            thinking_level: None,
            tools: None,
            skills: None,
            auto_loaded_skills: None,
            background_commands: false,
            prompt_body: "{% if project_context %}{{ project_context }}{% endif %}\n{{ cwd }}"
                .to_string(),
        };

        let mut config = crate::config::Config::default();
        config.skills.sources.zdx_user = false;
        config.skills.sources.codex_user = false;
        config.skills.sources.claude_user = false;
        config.skills.sources.claude_project = false;
        config.skills.sources.agents_user = false;
        config.skills.sources.agents_project = false;

        let rendered = render_prompt(
            &config,
            root.path(),
            &definition,
            "anthropic:claude-opus-4-6",
            PromptContextInclusion::default(),
        )
        .unwrap();

        assert!(rendered.contains("Project note"));
        assert!(rendered.contains(&root.path().display().to_string()));
    }

    /// The mode catalog is orchestrator-only: a worker subagent and the main
    /// prompt path never carry it, while the reserved orchestrator profile does.
    #[test]
    fn model_modes_render_for_the_orchestrator_only() {
        let _home = crate::test_support::temp_zdx_home();
        let root = tempdir().unwrap();

        let mut config = crate::config::Config::default();
        config.model_modes = vec![crate::config::ModelMode {
            name: "fast".to_string(),
            description: "quick checks".to_string(),
            primary: "gemini:flash@low".to_string(),
            alternatives: vec!["openai:mini@low".to_string()],
            thinking: crate::config::ThinkingLevel::Low,
        }];
        let model = "anthropic:claude-opus-4-6";

        let worker = SubagentDefinition {
            name: "explorer".to_string(),
            description: "desc".to_string(),
            path: root.path().join("explorer.md"),
            source: SubagentSource::BuiltIn,
            allowed_subagents: None,
            model: None,
            thinking_level: None,
            tools: Some(vec!["read".to_string()]),
            skills: None,
            auto_loaded_skills: None,
            background_commands: false,
            prompt_body: "body".to_string(),
        };
        let rendered_worker = render_prompt(
            &config,
            root.path(),
            &worker,
            model,
            PromptContextInclusion::default(),
        )
        .unwrap();
        assert!(
            !rendered_worker.contains("# Model Modes"),
            "worker prompts must not carry the mode catalog"
        );

        let orchestrator = render_prompt_with_discovered_skills(
            &config,
            root.path(),
            &load_builtin_orchestrator().unwrap(),
            model,
            PromptContextInclusion::default(),
        )
        .unwrap();
        assert!(orchestrator.contains("# Model Modes"));
        // Mode names and descriptions only: model ids belong to the worker's
        // own workspace, which resolves `mode:<name>` at create_thread time.
        assert!(orchestrator.contains("- `fast` — quick checks"));
        assert!(
            !orchestrator.contains("gemini:flash@low"),
            "the mode catalog must not name a model id"
        );
        assert!(
            !orchestrator.contains("openai:mini@low"),
            "alternatives stay in config, out of the prompt"
        );
        assert!(orchestrator.contains("workers inherit their project's model: omit `model`"));

        // Ids come from the `list_models` tool, not from a registry dump in the
        // prompt: home-base turns have no shell, and the prompt stays small.
        assert!(orchestrator.contains("`list_models`"));
        assert!(
            !orchestrator.contains("# Available Models"),
            "the prompt carries a pointer, not the catalog itself"
        );
        assert!(
            !orchestrator.contains("zdx models list --plan-only"),
            "the dead shell instruction is gone"
        );

        // The default (non-subagent) prompt path leaves the section out too.
        let main = crate::core::context::build_prompt_with_context_and_layers(
            &config,
            root.path(),
            model,
            &[],
            PromptContextInclusion::default(),
        )
        .unwrap()
        .prompt
        .unwrap_or_default();
        assert!(!main.contains("# Model Modes"));
    }

    #[test]
    fn render_prompt_includes_available_and_auto_loaded_skills() {
        // Rendering a prompt materializes bundled skills into $ZDX_HOME.
        let _home = crate::test_support::temp_zdx_home();
        let root = tempdir().unwrap();
        write_project_skill(
            root.path(),
            "deepwiki-cli",
            "Use DeepWiki CLI to inspect repositories.",
            "# DeepWiki",
        );
        write_project_skill(
            root.path(),
            "memory",
            "Use for memory-related tasks.",
            "# Memory\nUse this skill for memory-related tasks.",
        );

        let mut config = crate::config::Config::default();
        config.skills.sources.zdx_user = false;
        config.skills.sources.zdx_project = true;
        config.skills.sources.codex_user = false;
        config.skills.sources.claude_user = false;
        config.skills.sources.claude_project = false;
        config.skills.sources.agents_user = false;
        config.skills.sources.agents_project = false;

        let definition = SubagentDefinition {
            name: "researcher".to_string(),
            description: "Researcher".to_string(),
            path: root.path().join("researcher.md"),
            source: SubagentSource::User,
            allowed_subagents: None,
            model: None,
            thinking_level: None,
            tools: Some(vec!["read".to_string()]),
            skills: Some(vec!["deepwiki-cli".to_string(), "memory".to_string()]),
            auto_loaded_skills: Some(vec!["deepwiki-cli".to_string()]),
            background_commands: false,
            prompt_body: "{% if available_skills %}## Available Skills\n{% for skill in available_skills %}- {{ skill.name }} => {{ skill.path }}\n{% endfor %}{% endif %}\n{% if auto_loaded_skill_contents %}## Auto-loaded Skills\n{% for skill in auto_loaded_skill_contents %}Path: {{ skill.path }}\n{{ skill.content }}\n{% endfor %}{% endif %}".to_string(),
        };

        let rendered = render_prompt(
            &config,
            root.path(),
            &definition,
            "anthropic:claude-opus-4-6",
            PromptContextInclusion::default(),
        )
        .unwrap();

        assert!(rendered.contains("## Available Skills"));
        assert!(rendered.contains("deepwiki-cli"));
        assert!(rendered.contains("memory"));
        assert!(rendered.contains("## Auto-loaded Skills"));
        assert!(
            rendered.contains(
                &root
                    .path()
                    .join(".zdx")
                    .join("skills")
                    .join("deepwiki-cli")
                    .join("SKILL.md")
                    .display()
                    .to_string()
            )
        );
        assert!(rendered.contains("# DeepWiki"));
        assert!(!rendered.contains("# Memory\nUse this skill for memory-related tasks."));
    }
}
