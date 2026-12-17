//! `zdx views --local` and `zdx helper --local` only observe: the monitor
//! reads them while the engine service does not answer, and viewing must not
//! turn into maintenance. A seeded `$ZDX_HOME` (thread files, a thread index
//! and usage cache built by a normal read, then a changed and a new thread, a
//! dead run marker, a corrupt one, a dead background record, and a stale PID
//! file) has the same files, sizes, times, and contents after every local
//! read, except the tracing log. A normal `zdx views` on the same home does
//! its usual maintenance, which shows the fingerprint can see a write.

#![cfg(unix)]

use std::collections::BTreeMap;
use std::io::Write as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};
use tempfile::{TempDir, tempdir};

struct Seed {
    _dir: TempDir,
    home: PathBuf,
    zdx_home: PathBuf,
    root: PathBuf,
    /// The live owner of the seeded active run marker; killed on drop.
    live: Option<std::process::Child>,
}

impl Drop for Seed {
    fn drop(&mut self) {
        if let Some(child) = &mut self.live {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn zdx(h: &Seed, args: &[&str], stdin: &str) -> (bool, Value, String) {
    zdx_with(h, args, stdin, None)
}

/// [`zdx`] with `ZDX_GO` set to `go` when given.
fn zdx_with(
    h: &Seed,
    args: &[&str],
    stdin: &str,
    go: Option<&std::ffi::OsStr>,
) -> (bool, Value, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_zdx"));
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &h.home)
        .env("ZDX_HOME", &h.zdx_home)
        .current_dir(&h.root)
        .args(["--root", h.root.to_str().unwrap()])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(go) = go {
        cmd.env("ZDX_GO", go);
    }
    let mut child = cmd.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    (
        out.status.success(),
        value,
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn thread(h: &Seed, id: &str, title: &str, usage: &[(&str, &str, u64)]) {
    let mut lines = vec![
        json!({"type":"meta","schema_version":1,"ts":"2026-11-20T10:00:00Z","title":title}),
        json!({"type":"message","role":"user","text":"hello","ts":"2026-11-20T10:00:01Z"}),
    ];
    for (provider, model, input) in usage {
        lines.push(json!({"type":"usage","input_tokens":input,"output_tokens":1,"cache_read_tokens":0,"cache_write_tokens":0,"model":model,"provider":provider,"ts":chrono_now()}));
    }
    let text: String = lines.iter().map(|l| l.to_string() + "\n").collect();
    let dir = h.zdx_home.join("threads");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{id}.jsonl")), text).unwrap();
}

fn now_rfc3339() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let (y, m, d) = civil(i64::try_from(secs / 86_400).unwrap());
    let t = secs % 86_400;
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        t / 3600,
        t / 60 % 60,
        t % 60
    )
}

fn chrono_now() -> String {
    // Today, so a 7-day usage window counts it.
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let days = secs / 86_400;
    let (y, m, d) = civil(i64::try_from(days).unwrap());
    format!("{y:04}-{m:02}-{d:02}T00:00:01Z")
}

/// Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
fn civil(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = u32::try_from(doy - (153 * mp + 2) / 5 + 1).unwrap();
    let m = u32::try_from(if mp < 10 { mp + 3 } else { mp - 9 }).unwrap();
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// A PID with no process: a child that already exited.
fn dead_pid() -> u32 {
    let mut child = Command::new("/usr/bin/true").spawn().unwrap();
    let pid = child.id();
    child.wait().unwrap();
    pid
}

fn seeded() -> Seed {
    let dir = tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let mut h = Seed {
        home: base.join("home"),
        zdx_home: base.join("zh"),
        root: base.join("project"),
        _dir: dir,
        live: None,
    };
    for path in [&h.home, &h.zdx_home, &h.root] {
        std::fs::create_dir_all(path).unwrap();
    }
    thread(
        &h,
        "thread-a",
        "Alpha",
        &[
            ("anthropic", "claude-sonnet-5", 100),
            ("anthropic", "claude-sonnet-5", 0),
        ],
    );
    thread(&h, "thread-b", "Beta", &[("openai", "gpt-5", 50)]);
    // A normal read builds the thread index and the usage cache.
    for request in [
        r#"{"op":"threads_list","kind":"all"}"#,
        r#"{"op":"usage_report","days":7}"#,
    ] {
        let (ok, _, err) = zdx(&h, &["views", "--file", "-"], request);
        assert!(ok, "seed {request}: {err}");
    }
    assert!(h.zdx_home.join("cache/threads.sqlite").exists());
    assert!(h.zdx_home.join("cache/usage-v4.sqlite").exists());

    // Changed and new since that sync.
    thread(
        &h,
        "thread-b",
        "Beta",
        &[("openai", "gpt-5", 50), ("openai", "gpt-5", 7)],
    );
    thread(&h, "thread-c", "Gamma", &[("gemini", "gemini-3", 9)]);

    let run = h.zdx_home.join("run");
    let agents = run.join("agents");
    let background = run.join("background");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::create_dir_all(background.join("logs")).unwrap();
    let pid = dead_pid();
    std::fs::write(
        agents.join("dead.json"),
        json!({"pid":pid,"started_at":"2026-11-20T10:00:00Z","thread_id":"thread-a","surface":"exec","model":"m"}).to_string(),
    )
    .unwrap();
    std::fs::write(agents.join("corrupt.json"), "{").unwrap();
    let live = Command::new("/bin/sleep").arg("120").spawn().unwrap();
    std::fs::write(
        agents.join("live.json"),
        json!({"pid":live.id(),"started_at":now_rfc3339(),"thread_id":"thread-b","surface":"exec","model":"m","kind":"exec"}).to_string(),
    )
    .unwrap();
    h.live = Some(live);
    std::fs::write(
        background.join("bg-dead.json"),
        json!({"bg_id":"bg-dead","pid":pid,"pgid":pid,"birth_id":null,"thread_id":null,"command":"sleep 60","cwd":"/","started_at":"2026-11-20T10:00:00Z"}).to_string(),
    )
    .unwrap();
    std::fs::write(background.join("corrupt.json"), "{").unwrap();
    std::fs::write(run.join("bot.pid"), pid.to_string()).unwrap();
    h
}

/// Every file under the home except the tracing log: size, modification
/// time, inode change time, and contents.
fn fingerprint(root: &Path) -> BTreeMap<String, (u64, i64, i64, Vec<u8>)> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, (u64, i64, i64, Vec<u8>)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let rel = path
                .strip_prefix(base)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            if rel == "logs" {
                continue;
            }
            let meta = std::fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                out.insert(format!("{rel}/"), (0, 0, 0, Vec::new()));
                walk(base, &path, out);
            } else {
                let bytes = std::fs::read(&path).unwrap_or_default();
                out.insert(
                    rel,
                    (
                        meta.len(),
                        meta.mtime() * 1_000_000_000 + meta.mtime_nsec(),
                        meta.ctime() * 1_000_000_000 + meta.ctime_nsec(),
                        bytes,
                    ),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

/// The paths whose entry differs. One change is allowed: an existing
/// `-shm` file of a store that has a `-wal`. It is `SQLite`'s shared-memory
/// lock table, which every reader of a WAL database writes its read lock
/// into; it holds no data. Creating or removing one is still a change.
fn changed(
    before: &BTreeMap<String, (u64, i64, i64, Vec<u8>)>,
    after: &BTreeMap<String, (u64, i64, i64, Vec<u8>)>,
) -> Vec<String> {
    let mut keys: Vec<&String> = before.keys().chain(after.keys()).collect();
    keys.sort();
    keys.dedup();
    keys.into_iter()
        .filter(|k| before.get(*k) != after.get(*k))
        .filter(|k| {
            let lock_table =
                k.ends_with("-shm") && before.contains_key(*k) && after.contains_key(*k);
            !lock_table
        })
        .cloned()
        .collect()
}

const LOCAL_VIEWS: [&str; 8] = [
    r#"{"op":"threads_list","kind":"all"}"#,
    r#"{"op":"threads_list","kind":"workers"}"#,
    r#"{"op":"active_agents"}"#,
    r#"{"op":"thread_view","thread_id":"thread-b"}"#,
    r#"{"op":"thread_trajectory","thread_id":"thread-b"}"#,
    r#"{"op":"usage_report","days":7}"#,
    r#"{"op":"monitor_snapshot"}"#,
    r#"{"op":"workspaces"}"#,
];

#[test]
fn test_local_views_and_picker_leave_the_home_unchanged() {
    let h = seeded();
    let before = fingerprint(&h.zdx_home);
    let mut replies = BTreeMap::new();
    for request in LOCAL_VIEWS {
        let (ok, reply, err) = zdx(&h, &["views", "--local", "--file", "-"], request);
        assert!(ok, "{request}: {err}");
        replies.insert(request, reply);
        let diff = changed(&before, &fingerprint(&h.zdx_home));
        assert!(diff.is_empty(), "{request} changed {diff:?}");
    }
    let picker =
        json!({"op":"catalog","kind":"picker","root":h.root,"scope":"general"}).to_string();
    let (ok, reply, err) = zdx(&h, &["helper", "--local", "--file", "-"], &picker);
    assert!(ok, "picker: {err}");
    assert!(reply["body"]["models"].is_array(), "{reply}");
    let diff = changed(&before, &fingerprint(&h.zdx_home));
    assert!(diff.is_empty(), "the picker changed {diff:?}");

    // What the reads saw: the index as it was synced (Alpha, Beta; not the
    // new Gamma), usage of every thread on disk computed in memory, the
    // changed transcript in full, and no dead run or background process.
    let titles: Vec<&str> = replies[LOCAL_VIEWS[0]]["body"]["threads"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["title"].as_str())
        .collect();
    assert!(
        titles.contains(&"Alpha") && titles.contains(&"Beta"),
        "{titles:?}"
    );
    assert!(
        !titles.contains(&"Gamma"),
        "the index is not synced: {titles:?}"
    );
    let usage = &replies[LOCAL_VIEWS[5]]["body"];
    assert_eq!(usage["requests"], 4, "{usage}");
    assert_eq!(usage["input"], 100 + 50 + 7 + 9, "{usage}");
    let days = usage["daily"].as_array().unwrap();
    let sum = |key: &str| {
        days.iter()
            .map(|day| day[key].as_u64().unwrap())
            .sum::<u64>()
    };
    assert_eq!(sum("requests"), 4);
    assert_eq!(sum("fresh_input_tokens"), 166);
    assert_eq!(sum("output_tokens"), 5);
    assert_eq!(sum("uncached_tokens"), 171);
    // The live run is listed; the dead and corrupt markers are skipped (and
    // stay on disk, as the fingerprint shows).
    let runs = replies[LOCAL_VIEWS[2]]["body"].as_array().unwrap();
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0]["thread_id"], "thread-b", "{runs:?}");
    let usages = replies[LOCAL_VIEWS[3]]["body"]["activity"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| a["type"] == "usage")
        .count();
    assert_eq!(usages, 2, "{}", replies[LOCAL_VIEWS[3]]);
    let snapshot = &replies[LOCAL_VIEWS[6]]["body"];
    assert_eq!(snapshot["background_processes"], json!([]), "{snapshot}");
    let bot = snapshot["services"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "bot")
        .unwrap();
    assert_eq!(bot["running"], false, "{snapshot}");
}

/// The control: a normal read on the same home syncs the index and the
/// usage cache and cleans up the dead and corrupt markers, as it always did.
#[test]
fn test_normal_views_still_maintain_the_home() {
    let h = seeded();
    let before = fingerprint(&h.zdx_home);
    for request in LOCAL_VIEWS {
        let (ok, _, err) = zdx(&h, &["views", "--file", "-"], request);
        assert!(ok, "{request}: {err}");
    }
    let diff = changed(&before, &fingerprint(&h.zdx_home));
    assert!(
        h.zdx_home.join("run/agents/live.json").exists(),
        "a live run's marker must stay"
    );
    for path in [
        "run/agents/dead.json",
        "run/agents/corrupt.json",
        "run/background/bg-dead.json",
        "run/background/corrupt.json",
        "run/bot.pid",
    ] {
        assert!(
            diff.iter().any(|d| d == path),
            "{path} not maintained: {diff:?}"
        );
    }
    assert!(
        diff.iter().any(|d| d.starts_with("cache/usage-v4.sqlite")),
        "{diff:?}"
    );
    assert!(
        diff.iter().any(|d| d.starts_with("cache/threads.sqlite")),
        "{diff:?}"
    );
}

/// On a fresh home (no thread index, no usage cache), local reads create
/// no store: the thread list names the missing index.
#[test]
fn test_local_threads_without_an_index_say_so() {
    let dir = tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let h = Seed {
        home: base.join("home"),
        zdx_home: base.join("zh"),
        root: base.join("project"),
        _dir: dir,
        live: None,
    };
    for path in [&h.home, &h.zdx_home, &h.root] {
        std::fs::create_dir_all(path).unwrap();
    }
    thread(&h, "thread-a", "Alpha", &[]);
    let before = fingerprint(&h.zdx_home);
    let (ok, _, err) = zdx(
        &h,
        &["views", "--local", "--file", "-"],
        r#"{"op":"threads_list","kind":"all"}"#,
    );
    assert!(!ok);
    assert!(
        err.contains("Thread list failed") && err.contains("not built yet"),
        "{err}"
    );
    // No other local read creates a store either.
    for request in LOCAL_VIEWS {
        let _ = zdx(&h, &["views", "--local", "--file", "-"], request);
    }
    assert!(
        !h.zdx_home.join("cache").exists(),
        "a local read created the cache directory"
    );
    let diff = changed(&before, &fingerprint(&h.zdx_home));
    assert!(diff.is_empty(), "{diff:?}");
}

/// `zdx service status --json --observe` (the monitor's Services poll)
/// reports a service with a stale PID file as stopped and leaves the file
/// and the rest of the home unchanged; plain `zdx service status` still
/// removes it.
///
/// Opt-in: `zdx service` execs `zdx-go`, so this needs `ZDX_GO_TEST_BIN`.
#[test]
fn test_service_status_observe_keeps_a_stale_pid_file() {
    let Some(bin) = crate::fixtures::go_test_bin() else {
        return;
    };
    let h = seeded();
    let pid_file = h.zdx_home.join("run/bot.pid");
    let before = fingerprint(&h.zdx_home);
    let zdx =
        |h: &Seed, args: &[&str], stdin: &str| zdx_with(h, args, stdin, Some(bin.as_os_str()));
    let (ok, reply, err) = zdx(&h, &["service", "status", "--json", "--observe"], "");
    assert!(ok, "{err}");
    let bot = reply["services"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["service"] == "bot")
        .unwrap();
    assert_eq!(bot["status"], "stopped", "{reply}");
    let diff = changed(&before, &fingerprint(&h.zdx_home));
    assert!(diff.is_empty(), "{diff:?}");

    let (ok, _, err) = zdx(&h, &["service", "status", "--json"], "");
    assert!(ok, "{err}");
    assert!(!pid_file.exists(), "plain status must still remove it");
}
