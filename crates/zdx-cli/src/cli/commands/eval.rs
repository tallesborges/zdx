//! `zdx eval`: an on-demand, private Bun app, not a gateway route.

use anyhow::Result;

#[cfg(unix)]
macro_rules! files {
    ($($path:literal),+ $(,)?) => {
        &[$(($path, include_bytes!(concat!("../../../../../apps/eval/", $path)) as &[u8])),+]
    };
}

#[cfg(unix)]
const APP: &[(&str, &[u8])] = files![
    "public/index.html",
    "public/app.js",
    "public/compose.js",
    "public/markdown.js",
    "public/styles.css",
    "public/theme.js",
    "src/artifacts.ts",
    "src/backend.ts",
    "src/cli.ts",
    "src/explorer.ts",
    "src/importer.ts",
    "src/instructions.ts",
    "src/judge.ts",
    "src/loader.ts",
    "src/picker.ts",
    "src/prepare.ts",
    "src/runner.ts",
    "src/schema.ts",
    "src/server.ts",
    "src/setups.ts",
    "src/task.ts",
    "src/trace.ts",
    "src/workspace.ts",
];

#[cfg(unix)]
pub fn run(port: u16, no_open: bool) -> Result<()> {
    use std::fs::{self, File};
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    use std::os::unix::process::CommandExt;
    use std::path::PathBuf;
    use std::process::Command;

    use anyhow::{Context, ensure};
    use zdx_engine::config::paths;

    let home = PathBuf::from(std::env::var_os("HOME").context("Eval requires HOME")?);
    ensure!(home.is_absolute(), "Eval needs an absolute HOME");
    let home = home.canonicalize()?;
    let profile = paths::zdx_home();
    ensure!(profile.is_absolute(), "Eval needs an absolute ZDX_HOME");
    let store = home.join(".zdx-eval");
    let profile = profile.canonicalize().unwrap_or(profile);
    ensure!(
        !store.starts_with(&profile) && !profile.starts_with(&store),
        "Eval storage must be separate from ZDX_HOME"
    );
    for dir in store.ancestors() {
        ensure!(
            !dir.join(".git").try_exists()?,
            "Refusing Eval storage in a repository"
        );
    }
    for dir in [&store, &store.join("cases")] {
        if !dir.try_exists()? {
            fs::DirBuilder::new().mode(0o700).create(dir)?;
        }
        let meta = dir.symlink_metadata()?;
        // SAFETY: geteuid takes no arguments and has no preconditions.
        let uid = unsafe { libc::geteuid() };
        ensure!(
            meta.is_dir() && meta.uid() == uid && meta.mode() & 0o777 == 0o700,
            "Eval requires owner-only directories (0700), not links"
        );
    }
    // Lock the directory itself. stdin survives exec and is also inherited by
    // active trials, so recovery cannot race an orphan after a server crash.
    let lock = File::open(&store)?;
    lock.try_lock()
        .context("Eval store is busy; wait for the other session or trial to stop")?;
    let app = tempfile::Builder::new()
        .prefix(".app-")
        .tempdir_in(&store)?;
    for &(name, bytes) in APP {
        let file = app.path().join(name);
        fs::create_dir_all(file.parent().context("Eval file path")?)?;
        fs::write(file, bytes)?;
    }
    for &(name, bytes) in zdx_engine::assets::bundled().bundled_skills {
        if name.starts_with("html-artifacts/") {
            let file = app.path().join("bundled-skills").join(name);
            fs::create_dir_all(file.parent().context("Eval skill path")?)?;
            fs::write(file, bytes)?;
        }
    }
    let exe = std::env::current_exe()?.canonicalize()?;
    let err = Command::new("bun")
        .args(["--no-env-file", "--no-install", "run", "./src/cli.ts"])
        .arg(port.to_string())
        .args(no_open.then_some("--no-open"))
        .current_dir(app.path())
        .stdin(lock)
        .env("ZDX_HOME", app.path())
        .env("ZDX_EVAL_PROFILE", profile)
        .env("ZDX_BIN", exe)
        .env("ZDX_LOG", "off")
        .env("DO_NOT_TRACK", "1")
        .env_remove("ZDX_DEBUG_TRACE")
        .env_remove("ZDX_DEBUG_STREAM")
        .env_remove("ZDX_EVAL_SKILL_SHA256")
        .env_remove("ZDX_THREAD_ID")
        .env_remove("ZDX_ARTIFACT_DIR")
        .env_remove("ZDX_MEMORY_ROOT")
        .env_remove("ZBENCH_ZDX_BIN")
        .env_remove("BUN_OPTIONS")
        .env_remove("NODE_OPTIONS")
        .exec();
    Err(err).context("start Eval: install Bun and make it available on PATH")
}

#[cfg(not(unix))]
pub fn run(_: u16, _: bool) -> Result<()> {
    anyhow::bail!("Eval requires Unix")
}

/// `zdx eval-prepare`: one JSON request on stdin, one JSON reply on stdout.
/// Eval runs it with `ZDX_HOME` set to the profile it reads. Nothing is
/// logged or written; a failure is `{"error": ...}` with exit status 1.
pub fn prepare() -> Result<()> {
    use std::io::Read;

    let mut input = String::new();
    std::io::stdin().take(16 << 20).read_to_string(&mut input)?;
    let reply = serde_json::from_str(&input)
        .map_err(anyhow::Error::new)
        .and_then(zdx_engine::eval_inputs::answer);
    match reply {
        Ok(value) => {
            println!("{value}");
            Ok(())
        }
        Err(err) => {
            println!("{}", serde_json::json!({ "error": format!("{err:#}") }));
            std::process::exit(1);
        }
    }
}
