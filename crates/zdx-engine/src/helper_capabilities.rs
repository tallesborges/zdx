//! `{{CAPABILITIES}}` block for the handoff and prompt-builder helpers.
//!
//! These helpers run with `no_system_prompt: true` and no tools, and they
//! name subagents and skills for another run. This block gives them the real
//! names: the subagents and skills a run at `root` can use, each with the
//! first line of its description. It carries no instruction files, memory
//! index, or skill bodies: the run that does the work loads its own.
//! `Read_Thread` and TLDR get no such block, because the transcript is their
//! only evidence.
//!
//! Custom commands are excluded: they expand client-side into a user
//! message, so the assistant cannot invoke them.

use std::fmt::Write as _;
use std::path::Path;

use crate::config::Config;
use crate::config::paths::config_layer_paths_for;
use crate::skills::load_configured_skills;
use crate::subagents;

/// Returns the capability list for a run at `root`, or an empty string when
/// the config there does not load or nothing is available.
///
/// Subagents are the ones `invoke_subagent` offers there (none when
/// delegation is off; never the reserved `orchestrator` profile). Skills are
/// the run's configured catalog: enabled sources and the include/ignore
/// filters.
#[must_use]
pub fn build_helper_capabilities(root: &Path) -> String {
    let Ok(config) = Config::load_layered(&config_layer_paths_for(root)) else {
        return String::new();
    };
    build_helper_capabilities_with(&config, root)
}

/// [`build_helper_capabilities`] with the config already loaded for `root`
/// (Eval loads it from the profile it reads).
#[must_use]
pub fn build_helper_capabilities_with(config: &Config, root: &Path) -> String {
    let subagents = if config.subagents.enabled {
        subagents::list_summaries(root).unwrap_or_default()
    } else {
        Vec::new()
    };
    let skills = load_configured_skills(config, root).skills;

    let mut sections: Vec<String> = Vec::new();
    if let Some(section) = render_list(
        "Subagents",
        subagents
            .iter()
            .map(|sub| (sub.name.as_str(), sub.description.as_str())),
    ) {
        sections.push(section);
    }
    if let Some(section) = render_list(
        "Skills",
        skills
            .iter()
            .map(|skill| (skill.name.as_str(), skill.description.as_str())),
    ) {
        sections.push(section);
    }
    sections.join("\n\n")
}

fn render_list<'a>(
    heading: &str,
    entries: impl Iterator<Item = (&'a str, &'a str)>,
) -> Option<String> {
    let mut out = format!("{heading}:\n");
    let mut any = false;
    for (name, description) in entries {
        any = true;
        let _ = writeln!(out, "- {name}: {}", first_line(description));
    }
    any.then(|| out.trim_end().to_string())
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or("").trim()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::*;

    fn write(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn write_skill(root: &Path, name: &str) {
        write(
            &root.join(".zdx/skills").join(name).join("SKILL.md"),
            &format!(
                "---\nname: {name}\ndescription: Synthetic {name} description.\n---\nSKILL-BODY-SENTINEL\n"
            ),
        );
    }

    #[test]
    fn first_line_handles_multiline() {
        assert_eq!(first_line("hello\nworld"), "hello");
        assert_eq!(first_line("  spaced  \nrest"), "spaced");
        assert_eq!(first_line(""), "");
    }

    /// Only names and one-line descriptions a run at the root can use; no
    /// instruction file, memory index, or skill body.
    #[test]
    fn lists_only_capabilities_a_run_at_root_can_use() {
        let home = crate::test_support::temp_zdx_home();
        let root = tempfile::tempdir().unwrap();
        let root = root.path();

        write(&home.path().join("AGENTS.md"), "GLOBAL-RULE-SENTINEL");
        write(
            &home.path().join("memory/Notes/MEMORY.md"),
            "MEMORY-INDEX-SENTINEL",
        );
        write(&root.join("AGENTS.md"), "ROOT-RULE-SENTINEL");
        write(
            &root.join("crates/big/AGENTS.md"),
            &"NESTED-GUIDE-SENTINEL\n".repeat(4096),
        );
        write_skill(root, "fixture-skill");
        write_skill(root, "ignored-skill");
        write(
            &root.join(".zdx/config.toml"),
            "[skills]\nignored_skills = [\"ignored-skill\"]\n",
        );
        write(
            &root.join(".zdx/subagents/fixture-agent.md"),
            "---\ndescription: Synthetic fixture agent.\n---\nAGENT-BODY-SENTINEL\n",
        );

        let block = build_helper_capabilities(root);

        assert!(block.starts_with("Subagents:\n"), "{block}");
        assert!(block.contains("- fixture-agent: Synthetic fixture agent."));
        assert!(block.contains("- explorer: "));
        assert!(block.contains("- fixture-skill: Synthetic fixture-skill description."));
        assert!(
            !block.contains("- orchestrator:"),
            "reserved profile listed"
        );
        assert!(!block.contains("ignored-skill"), "ignored skill listed");
        for sentinel in [
            "GLOBAL-RULE-SENTINEL",
            "MEMORY-INDEX-SENTINEL",
            "ROOT-RULE-SENTINEL",
            "NESTED-GUIDE-SENTINEL",
            "SKILL-BODY-SENTINEL",
            "AGENT-BODY-SENTINEL",
        ] {
            assert!(!block.contains(sentinel), "{sentinel} leaked");
        }
    }

    #[test]
    fn lists_no_subagents_when_delegation_is_off() {
        let _home = crate::test_support::temp_zdx_home();
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        write_skill(root, "fixture-skill");
        write(
            &root.join(".zdx/config.toml"),
            "[subagents]\nenabled = false\n",
        );

        let block = build_helper_capabilities(root);

        assert!(!block.contains("Subagents:"), "{block}");
        assert!(block.contains("- fixture-skill: "));
    }
}
