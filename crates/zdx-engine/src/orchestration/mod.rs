//! Shared orchestration: persistent-profile threads that delegate to worker
//! threads and continue when a worker finishes.
//!
//! The engine service is the Go coordinator (`zdx-go coordinator`): it owns
//! the workers, the per-thread queues, and every turn. It runs each turn in a
//! Rust child (`zdx engine chat-turn`, [`child_turn`]) and asks Rust for
//! thread operations (`zdx engine thread-op`, [`coordinator_ops`]). The CLI
//! and the Telegram bot are clients over the Unix socket in [`protocol`].
//! Overview: `docs/ARCHITECTURE.md`, Engine Service.

pub(crate) mod bounded;
pub mod catalog;
pub mod child_turn;
pub mod client;
pub mod coordinator_ops;
pub mod feedback;
pub mod helpers;
pub mod media;
pub mod peers;
pub mod prompt;
pub mod protocol;
pub mod thread_ops;
pub mod turns;
pub mod updates;
pub mod view_bodies;
pub mod views;

use anyhow::{Result, bail};
pub use client::EngineClient;
pub use turns::ACTIVITY_KIND;

/// Refuses a direct run (exec, chat, resume) on a persistent-profile thread:
/// its turns run only in the engine service, the one writer of the
/// thread.
///
/// # Errors
/// Returns an error naming the command to use instead.
pub fn ensure_direct_run_allowed(thread_id: &str) -> Result<()> {
    let profile = crate::core::thread_persistence::read_persistent_profile(thread_id)
        .ok()
        .flatten();
    if let Some(profile) = profile {
        bail!(
            "thread '{thread_id}' runs the '{profile}' profile in the engine service, which is its only writer; send to it with `zdx engine send --thread {thread_id} -p <text>`"
        );
    }
    Ok(())
}
