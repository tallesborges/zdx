//! `zdx share setup` from the installed binary: its help, prerequisites,
//! `--dry-run`, and the refusals that happen before anything changes. Every
//! test uses a temp home, an empty or fake PATH, and a fake wrangler
//! (`ZDX_WRANGLER`) that records its arguments; none reaches Cloudflare.
//! The setup flow itself (fresh setups, reruns, failures, recovery, live
//! checks) is tested in `zdx-engine` (`share_setup::tests`).

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use tempfile::{TempDir, tempdir};

struct Sandbox {
    _dir: TempDir,
    home: PathBuf,
    zdx_home: PathBuf,
    bin: PathBuf,
    calls: PathBuf,
}

fn sandbox() -> Sandbox {
    let dir = tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let home = base.join("home");
    let zdx_home = base.join("zdx-home");
    let bin = base.join("bin");
    for path in [&home, &zdx_home, &bin] {
        std::fs::create_dir_all(path).unwrap();
    }
    Sandbox {
        calls: base.join("calls.log"),
        _dir: dir,
        home,
        zdx_home,
        bin,
    }
}

/// A wrangler that records each call; `whoami` answers with `accounts`.
fn fake_wrangler(sb: &Sandbox, accounts: &str) -> PathBuf {
    let path = sb.bin.join("fake-wrangler");
    let body = format!(
        r#"#!/bin/sh
echo "$*" >> '{calls}'
case "$1" in
--version) echo 4.174.0 ;;
whoami) echo '{{"loggedIn":true,"authType":"OAuth Token","email":"user@example.test","accounts":{accounts}}}' ;;
deploy) mkdir -p "$6"; echo bundle > "$6/index.js" ;;
*) echo "unexpected" >&2; exit 1 ;;
esac
"#,
        calls = sb.calls.display()
    );
    std::fs::write(&path, body).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// With no wrangler, PATH is an empty folder (no node or npx); a fake
/// wrangler also gets the system tools its script uses.
fn zdx(sb: &Sandbox, wrangler: Option<&Path>, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_zdx"));
    cmd.env_clear()
        .env("HOME", &sb.home)
        .env("ZDX_HOME", &sb.zdx_home)
        .args(["share", "setup"])
        .args(args)
        .stdin(Stdio::null());
    match wrangler {
        Some(wrangler) => {
            cmd.env("PATH", format!("{}:/usr/bin:/bin", sb.bin.display()))
                .env("ZDX_WRANGLER", wrangler);
        }
        None => {
            cmd.env("PATH", &sb.bin);
        }
    }
    cmd
}

fn calls(sb: &Sandbox) -> Vec<String> {
    std::fs::read_to_string(&sb.calls)
        .unwrap_or_default()
        .lines()
        .map(ToString::to_string)
        .collect()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn help_names_flags_prerequisites_and_activation() {
    let sb = sandbox();
    let out = zdx(&sb, None, &["--help"]).output().unwrap();
    assert!(out.status.success());
    let help = text(&out.stdout);
    for needle in [
        "--domain <HOSTNAME>",
        "--workers-dev",
        "--account <ID>",
        "--dry-run",
        "--replace-config",
        "--rotate-token",
        "Node.js 22.19",
        "R2 turned on",
        "zdx service restart bot --queue",
    ] {
        assert!(help.contains(needle), "missing {needle:?} in:\n{help}");
    }
}

#[test]
fn missing_node_is_a_prerequisite_error() {
    let sb = sandbox();
    let out = zdx(&sb, None, &["--dry-run"]).output().unwrap();
    assert!(!out.status.success());
    let err = text(&out.stderr);
    assert!(err.contains("Node.js 22.19.0 or newer with npx"), "{err}");
    assert!(err.contains("ZDX_WRANGLER"), "{err}");
}

#[test]
fn zdx_wrangler_must_be_an_absolute_executable() {
    let sb = sandbox();
    let out = zdx(&sb, Some(Path::new("wrangler")), &["--dry-run"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("must be an absolute path"),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn dry_run_builds_the_worker_and_changes_nothing() {
    let sb = sandbox();
    let wrangler = fake_wrangler(&sb, "[]");
    let out = zdx(
        &sb,
        Some(&wrangler),
        &["--dry-run", "--workers-dev", "--worker", "my-share"],
    )
    .output()
    .unwrap();
    let stdout = text(&out.stdout);
    assert!(out.status.success(), "{stdout}\n{}", text(&out.stderr));
    assert!(
        stdout.contains("nothing was sent to Cloudflare"),
        "{stdout}"
    );
    assert!(
        stdout.contains("https://my-share.<your workers.dev subdomain>.workers.dev"),
        "{stdout}"
    );
    let calls = calls(&sb);
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert_eq!(calls[0], "--version");
    assert!(
        calls[1].starts_with("deploy --dry-run --config "),
        "{calls:?}"
    );
    assert!(!sb.zdx_home.join("config.toml").exists());
    assert!(!sb.zdx_home.join("state").exists());
}

#[test]
fn existing_share_config_is_left_alone() {
    let sb = sandbox();
    let wrangler = fake_wrangler(&sb, "[]");
    let config = "[telegram.share]\nenabled = true\nadmin_token = \"existing-token-0123456789abcdef0123456789\"\n";
    std::fs::write(sb.zdx_home.join("config.toml"), config).unwrap();
    let out = zdx(&sb, Some(&wrangler), &["--yes"]).output().unwrap();
    assert!(!out.status.success());
    let err = text(&out.stderr);
    assert!(err.contains("already has [telegram.share]"), "{err}");
    assert!(err.contains("--replace-config"), "{err}");
    assert!(!err.contains("existing-token"), "{err}");
    assert_eq!(
        std::fs::read_to_string(sb.zdx_home.join("config.toml")).unwrap(),
        config
    );
    assert!(calls(&sb).is_empty(), "{:?}", calls(&sb));
}

#[test]
fn without_a_terminal_a_needed_answer_names_its_flag() {
    let sb = sandbox();
    let wrangler = fake_wrangler(
        &sb,
        r#"[{"id":"aaaa","name":"First"},{"id":"bbbb","name":"Second"}]"#,
    );
    let out = zdx(&sb, Some(&wrangler), &[]).output().unwrap();
    assert!(!out.status.success());
    let err = text(&out.stderr);
    assert!(err.contains("Pass --account <ID>"), "{err}");
    assert_eq!(calls(&sb), vec!["--version", "whoami --json"]);
    assert!(!sb.zdx_home.join("state").join("share-setup.json").exists());
}

#[test]
fn bad_names_are_refused_before_anything_runs() {
    let sb = sandbox();
    let wrangler = fake_wrangler(&sb, "[]");
    for args in [
        &["--worker", "Bad_Name"][..],
        &["--bucket", "ab"][..],
        &["--domain", "x.workers.dev"][..],
        &["--domain", "localhost"][..],
    ] {
        let out = zdx(&sb, Some(&wrangler), args).output().unwrap();
        assert!(!out.status.success(), "{args:?}");
    }
    assert!(calls(&sb).is_empty(), "{:?}", calls(&sb));
}
