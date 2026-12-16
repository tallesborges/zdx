//! Embedded asset content (prompts, default TOMLs, bundled skills and commands,
//! built-in subagents), registered once by the binary at startup.
//!
//! The engine does not depend on `zdx-assets`, so an edit to an asset rebuilds
//! only `zdx-assets` and the binary. The binary registers the content before it
//! calls into the engine:
//!
//! ```ignore
//! static ASSETS: zdx_engine::assets::BundledAssets = zdx_engine::bundled_assets!(zdx_assets);
//! zdx_engine::assets::register(&ASSETS);
//! ```

use std::sync::OnceLock;

/// One embedded file: its path relative to the asset root, and its bytes.
pub type BundledFile = (&'static str, &'static [u8]);

/// All asset content the engine reads. Build it with [`bundled_assets!`].
///
/// [`bundled_assets!`]: crate::bundled_assets
pub struct BundledAssets {
    pub identity_prompt_template: &'static str,
    pub handoff_prompt_template: &'static str,
    pub prompt_builder_prompt_template: &'static str,
    pub thread_title_prompt_template: &'static str,
    pub thread_tldr_prompt_template: &'static str,
    pub system_prompt_template: &'static str,
    /// Named `MiniJinja` partials: `(name, source)`.
    pub prompt_partials: &'static [(&'static str, &'static str)],
    pub non_interactive_subagent_suffix_template: &'static str,
    pub read_thread_prompt_template: &'static str,
    pub job_instruction_layer: &'static str,
    pub exec_instruction_layer: &'static str,
    pub worker_instruction_layer: &'static str,
    pub chat_instruction_layer: &'static str,
    pub zdit_instruction_layer: &'static str,
    pub telegram_instruction_layer: &'static str,
    pub telegram_writing: &'static str,
    pub job_telegram_layer: &'static str,
    pub default_config_toml: &'static str,
    pub default_models_toml: &'static str,
    pub model_overrides_toml: &'static str,
    pub audio_providers_toml: &'static str,
    pub explorer_subagent: &'static str,
    pub oracle_subagent: &'static str,
    pub html_artifact_specialist_subagent: &'static str,
    pub orchestrator_subagent: &'static str,
    pub bundled_skills: &'static [BundledFile],
    pub bundled_commands: &'static [BundledFile],
}

/// Builds a [`BundledAssets`] from the `zdx-assets` crate, named by its crate
/// identifier (`zdx_assets`). It expands in the calling crate, so only that
/// crate depends on `zdx-assets`.
#[macro_export]
macro_rules! bundled_assets {
    ($assets:ident) => {
        $crate::assets::BundledAssets {
            identity_prompt_template: $assets::IDENTITY_PROMPT_TEMPLATE,
            handoff_prompt_template: $assets::HANDOFF_PROMPT_TEMPLATE,
            prompt_builder_prompt_template: $assets::PROMPT_BUILDER_PROMPT_TEMPLATE,
            thread_title_prompt_template: $assets::THREAD_TITLE_PROMPT_TEMPLATE,
            thread_tldr_prompt_template: $assets::THREAD_TLDR_PROMPT_TEMPLATE,
            system_prompt_template: $assets::SYSTEM_PROMPT_TEMPLATE,
            prompt_partials: $assets::PROMPT_PARTIALS,
            non_interactive_subagent_suffix_template:
                $assets::NON_INTERACTIVE_SUBAGENT_SUFFIX_TEMPLATE,
            read_thread_prompt_template: $assets::READ_THREAD_PROMPT_TEMPLATE,
            job_instruction_layer: $assets::JOB_INSTRUCTION_LAYER,
            exec_instruction_layer: $assets::EXEC_INSTRUCTION_LAYER,
            worker_instruction_layer: $assets::WORKER_INSTRUCTION_LAYER,
            chat_instruction_layer: $assets::CHAT_INSTRUCTION_LAYER,
            zdit_instruction_layer: $assets::ZDIT_INSTRUCTION_LAYER,
            telegram_instruction_layer: $assets::TELEGRAM_INSTRUCTION_LAYER,
            telegram_writing: $assets::TELEGRAM_WRITING,
            job_telegram_layer: $assets::JOB_TELEGRAM_LAYER,
            default_config_toml: $assets::DEFAULT_CONFIG_TOML,
            default_models_toml: $assets::DEFAULT_MODELS_TOML,
            model_overrides_toml: $assets::MODEL_OVERRIDES_TOML,
            audio_providers_toml: $assets::AUDIO_PROVIDERS_TOML,
            explorer_subagent: $assets::EXPLORER_SUBAGENT,
            oracle_subagent: $assets::ORACLE_SUBAGENT,
            html_artifact_specialist_subagent: $assets::HTML_ARTIFACT_SPECIALIST_SUBAGENT,
            orchestrator_subagent: $assets::ORCHESTRATOR_SUBAGENT,
            bundled_skills: $assets::BUNDLED_SKILL_FILES,
            bundled_commands: $assets::BUNDLED_COMMAND_FILES,
        }
    };
}

static REGISTERED: OnceLock<&'static BundledAssets> = OnceLock::new();

/// Registers the asset content. The first call wins; later calls do nothing.
pub fn register(assets: &'static BundledAssets) {
    let _ = REGISTERED.set(assets);
}

/// Returns the registered asset content.
///
/// # Panics
/// Panics when no binary entry point called [`register`] first. Test builds
/// register the `zdx-assets` content on first use instead.
pub fn bundled() -> &'static BundledAssets {
    #[cfg(any(test, feature = "testing"))]
    {
        static TEST_ASSETS: BundledAssets = crate::bundled_assets!(zdx_assets);
        REGISTERED.get_or_init(|| &TEST_ASSETS)
    }
    #[cfg(not(any(test, feature = "testing")))]
    {
        REGISTERED.get().copied().expect(
            "bundled assets are not registered: call zdx_engine::assets::register at startup",
        )
    }
}
