//! Single-binary harness for `zdx-cli` integration tests.
//!
//! All integration tests are aggregated here so cargo builds and links one
//! test binary instead of one per file. This dramatically cuts compile time
//! after edits to `zdx-cli` or its dependencies.

mod fixtures;

mod ask_media_audio;
mod background_subagent;
mod blocked_config;
mod blocked_config_views;
mod bot_gateway;
mod claude_cli_cache_ttl;
mod claude_thinking_replay;
mod cli_help;
mod config_path;
mod custom_provider_api;
mod engine;
mod engine_launch;
mod eval_prepare;
mod exec_subagent;
mod exec_worker;
mod git_go;
mod github_copilot;
mod helper_context;
mod imagine;
mod jobs_go;
mod jobs_run;
mod login_logout;
mod memory_coverage;
mod memory_embed;
mod memory_relevance;
mod memory_search_modes;
mod model_selection;
mod monitor_go;
mod observe_views;
mod opencode_go_headers;
mod peer_orchestrators;
mod quota;
mod responses_usage;
mod service;
mod share_setup;
mod stream_stall;
mod subagent_continuation;
#[cfg(unix)]
mod thread_op_commands;
mod thread_op_live;
mod thread_op_media;
mod thread_schema;
mod threads_export;
mod threads_list_show;
mod tool_bash;
mod tool_use_loop;
mod transcribe;
mod turn_failed_notice;
mod zdit_submit;
