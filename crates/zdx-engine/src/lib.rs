//! ZDX engine: runtime, config, agent orchestration, and engine-backed tools.

pub mod agent_activity;
pub mod assets;
pub mod audio;
pub mod background_activity;
pub mod config;
pub mod core;
pub mod custom_commands;
pub mod eval_inputs;
pub mod followups;
pub mod helper_capabilities;
pub mod job_scheduler;
pub mod jobs;
pub mod media;
pub mod models;
pub mod observe;
pub mod orchestration;
pub mod pidfile;
pub mod proc_liveness;
pub mod prompts;
pub mod providers;
pub mod service;
pub mod share_setup;
pub mod skills;
pub mod subagents;
pub mod telegram;
#[cfg(any(test, feature = "testing"))]
pub mod test_support;
pub mod tools;
pub mod tracing_init;
pub mod workspace_config;
