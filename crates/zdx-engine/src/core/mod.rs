//! Core module: UI-agnostic domain and runtime.
//!
//! This module contains:
//! - `events`: Agent event types for streaming
//! - `fts_query`: shared FTS5 MATCH expression builder for the search indexes
//! - `context`: Project context loading (AGENTS.md files)
//! - `interrupt`: Signal handling for graceful interruption
//! - `agent`: Agent loop and event channels
//! - `artifacts`: Shared thread artifact model (generated + sent files, preview kinds)
//! - `artifact_feedback`: User annotations on an artifact → validated bundle + agent prompt
//! - `delivery`: Delivery records for replies sent to chat surfaces (sent/failed/unknown)
//! - `posted`: Messages another run posted into a chat conversation (replayed as a note)
//! - `handoff_generation`: LLM-based handoff context generation
//! - `prompt_builder_generation`: LLM-based prompt-builder generation
//! - `recency`: shared recency decay applied to search relevance scores
//! - `request_merge`: how usage fragments become model requests (trajectory and usage index)
//! - `media_fallback`: image-to-`ask-media` fallback for models without image input
//! - `native_memory`: native SQLite-backed memory index/search
//! - `steer`: Messages added to a running turn at a safe point (in-memory inbox, worker steer file)
//! - `subagent`: Child `zdx exec` subagent runner
//! - `thread_export`: Thread transcript exports
//! - `thread_lease`: run lease, one writer of a thread's turns across processes
//! - `thread_index`: derived `threads.sqlite` cache (metadata, FTS, tool rows, export dirty state)
//! - `thread_persistence`: Thread persistence
//! - `thread_trajectory`: Shared per-thread trajectory projection and formatting
//! - `title_generation`: LLM-based title generation
//! - `topic_start`: the starting model of a seeded (`/handoff`, `/btw`) topic
//! - `tldr_generation`: LLM-based thread TLDR/recap generation
//! - `usage_stats`: Usage/cost aggregation over saved threads
//! - `usage_report`: Usage in a day window split by project and run kind
//! - `usage_request`: one model request's prompt facts for Usage (sizes only, no content)
//! - `worktree`: Git worktree management helpers

pub mod agent;
pub mod artifact_feedback;
pub mod artifacts;
pub mod chat_turn;
pub mod context;
pub mod delivery;
pub mod events;
#[cfg(unix)]
pub mod fts_query;
pub mod handoff_generation;
pub mod interrupt;
pub mod media_fallback;
pub mod native_memory;
pub mod posted;
pub mod prompt_builder_generation;
pub mod recency;
pub(crate) mod request_merge;
pub mod steer;
pub mod subagent;
pub mod thread_export;
pub mod thread_index;
pub mod thread_lease;
pub mod thread_persistence;
pub mod thread_trajectory;
pub mod title_generation;
pub mod tldr_generation;
pub mod topic_start;
pub mod usage_report;
pub mod usage_request;
pub mod usage_stats;
pub mod workers;
pub mod worktree;
