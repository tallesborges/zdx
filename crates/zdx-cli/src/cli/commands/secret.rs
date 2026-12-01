//! `zdx secret fill`: types a one-time value the user enters in the Mini App
//! into a browser field, without the value reaching the agent, a thread, or
//! a log (`zdx-go secret`, `apps/shared/secret`). This command only starts
//! it in its own place (see `go_program`).

use std::ffi::OsString;
use std::path::Path;

use anyhow::Result;

use super::go_program::{self, GoProgram};

/// The secret helper `zdx secret` starts: `zdx-go secret`.
pub const SECRET: GoProgram = GoProgram {
    command: "secret",
    why: "`zdx secret` runs the Go secret helper",
};

/// Replaces this process with `zdx-go secret --root ROOT ARGS`.
///
/// # Errors
/// Returns an error, before anything runs, when `zdx-go` is missing, is not
/// an absolute path, or is this binary; or when the exec fails.
pub fn run(root: &Path, args: Vec<OsString>) -> Result<()> {
    let (mut command, program) = SECRET.command(root)?;
    command.args(args);
    go_program::exec(command, &program)
}
