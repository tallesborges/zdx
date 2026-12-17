//! Tests for `zdx exec --worker-exec N`: a Go coordinator's worker prompts.

use std::sync::{Arc, Mutex};

use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request};

use crate::fixtures::{MOCK_MODEL, sse_response, text_sse, tool_use_sse};

fn can_bind_localhost() -> bool {
    std::net::TcpListener::bind("127.0.0.1:0").is_ok()
}

fn exec(
    home: &TempDir,
    root: &TempDir,
    mock: &MockServer,
    worker_exec: &str,
) -> std::process::Output {
    crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", home.path())
        .env("ANTHROPIC_API_KEY", "test-api-key")
        .env("ANTHROPIC_BASE_URL", mock.uri())
        .args([
            "--root",
            root.path().to_str().unwrap(),
            "--thread",
            "worker-1",
            "exec",
            "-m",
            MOCK_MODEL,
            "--worker-exec",
            worker_exec,
            "-p",
            "WORKER-PROMPT",
        ])
        .output()
        .unwrap()
}

/// A worker exec contract that is not this build's is refused before the
/// prompt runs: no model request, and the worker's thread is not written.
/// This build's runs the prompt and writes each tool call's activity
/// before the tool's own lines.
#[tokio::test]
async fn test_exec_runs_only_its_own_worker_exec_contract() {
    if !can_bind_localhost() {
        eprintln!("Skipping: cannot bind localhost TCP port in this environment.");
        return;
    }
    let home = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    let mock = MockServer::start().await;
    let bodies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&bodies);
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(move |req: &Request| {
            let mut bodies = seen.lock().unwrap();
            bodies.push(String::from_utf8_lossy(&req.body).to_string());
            if bodies.len() == 1 {
                sse_response(&tool_use_sse(
                    "toolu_w",
                    "bash",
                    r#"{"command":"true","description":"Do nothing"}"#,
                ))
            } else {
                sse_response(&text_sse("WORKER-DONE"))
            }
        })
        .mount(&mock)
        .await;

    // Refused before anything else runs: even a config that cannot be read
    // does not hide the mismatch, and nothing is written in the home. 2 is
    // the contract of coordinators from before worker subagents.
    std::fs::write(home.path().join("config.toml"), "not = [valid").unwrap();
    for other in ["999", "2"] {
        let refused = exec(&home, &root, &mock, other);
        assert!(!refused.status.success());
        let stderr = String::from_utf8_lossy(&refused.stderr);
        assert!(stderr.contains("worker exec"), "{stderr}");
        assert!(refused.stdout.is_empty(), "{:?}", refused.stdout);
    }
    assert!(
        bodies.lock().unwrap().is_empty(),
        "a refused prompt asked the model"
    );
    let written: Vec<_> = std::fs::read_dir(home.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(
        written,
        ["config.toml"],
        "a refused prompt wrote in the home"
    );
    std::fs::remove_file(home.path().join("config.toml")).unwrap();

    let ours = zdx_engine::orchestration::coordinator_ops::WORKER_EXEC.to_string();
    let ran = exec(&home, &root, &mock, &ours);
    assert!(
        ran.status.success(),
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    let lines: Vec<serde_json::Value> = String::from_utf8_lossy(&ran.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let kinds: Vec<String> = lines
        .iter()
        .filter(|line| line["type"] == "worker_activity")
        .map(|line| line["activity"]["kind"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        kinds,
        ["tool_started", "tool_input", "tool_finished"],
        "{lines:?}"
    );
    let started = lines
        .iter()
        .position(|line| line["type"] == "worker_activity")
        .unwrap();
    let tool = lines
        .iter()
        .position(|line| line["type"] == "tool_input_completed")
        .unwrap();
    assert!(started < tool, "activity comes before the tool's own line");
    assert_eq!(lines.last().unwrap()["final_text"], "WORKER-DONE");
    assert_eq!(bodies.lock().unwrap().len(), 2);
}

/// Writes a worker thread's meta line: rooted at `root`, owned by an
/// orchestrator, and running as `subagent` when given.
fn write_worker_meta(home: &TempDir, root: &TempDir, id: &str, subagent: Option<&str>) {
    let threads = home.path().join("threads");
    std::fs::create_dir_all(&threads).unwrap();
    let mut meta = serde_json::json!({
        "type": "meta",
        "schema_version": 1,
        "root_path": root.path().canonicalize().unwrap(),
        "parent_thread_id": "orchestrator-1",
        "ts": "2026-01-01T00:00:00Z",
    });
    if let Some(subagent) = subagent {
        meta["worker_subagent"] = serde_json::json!(subagent);
    }
    std::fs::write(threads.join(format!("{id}.jsonl")), format!("{meta}\n")).unwrap();
}

/// One `zdx --thread ID exec` of a worker thread; `extra` goes before `-p`.
fn run_thread(
    home: &TempDir,
    root: &TempDir,
    mock: &MockServer,
    thread: &str,
    extra: &[&str],
) -> std::process::Output {
    crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", home.path())
        .env("ANTHROPIC_API_KEY", "test-api-key")
        .env("ANTHROPIC_BASE_URL", mock.uri())
        .args([
            "--root",
            root.path().to_str().unwrap(),
            "--thread",
            thread,
            "exec",
        ])
        .args(extra)
        .args(["-p", "WORKER-PROMPT"])
        .output()
        .unwrap()
}

/// A worker thread that records a subagent runs as it on every exec, its
/// first turn and a resumed one: the profile's prompt under the project's
/// instructions and the worker layer, exactly its tools, and its model
/// unless `-m` (the worker's explicit model) is given. A plain worker gets
/// none of it. A profile its root no longer defines, or `--tools`, is
/// refused before any model request. A direct exec keeps the role without
/// the worker layer.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn test_worker_runs_as_its_recorded_subagent() {
    if !can_bind_localhost() {
        eprintln!("Skipping: cannot bind localhost TCP port in this environment.");
        return;
    }
    let home = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    std::fs::write(root.path().join("AGENTS.md"), "PROJECT-RULE-MARKER\n").unwrap();
    std::fs::create_dir_all(home.path().join("subagents")).unwrap();
    std::fs::write(
        home.path().join("subagents/specialist.md"),
        "---\nname: specialist\ndescription: Answers one question.\nmodel: anthropic:claude-opus-5-5\ntools:\n  - read\n  - grep\n---\nYou are the Test Specialist.\n",
    )
    .unwrap();
    write_worker_meta(&home, &root, "worker-spec", Some("specialist"));
    write_worker_meta(&home, &root, "worker-plain", None);
    write_worker_meta(&home, &root, "worker-gone", Some("gone"));

    let mock = MockServer::start().await;
    let bodies: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&bodies);
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(move |req: &Request| {
            let mut bodies = seen.lock().unwrap();
            bodies.push(serde_json::from_slice(&req.body).unwrap());
            sse_response(&text_sse(&format!("DONE-{}", bodies.len())))
        })
        .mount(&mock)
        .await;

    let ours = zdx_engine::orchestration::coordinator_ops::WORKER_EXEC.to_string();
    let worker = ["--worker-exec", ours.as_str()];
    let explicit = ["-m", MOCK_MODEL, "--worker-exec", ours.as_str()];
    for (thread, extra) in [
        ("worker-spec", &worker[..]),
        ("worker-spec", &explicit[..]),
        ("worker-plain", &explicit[..]),
        ("worker-spec", &["-m", MOCK_MODEL][..]),
    ] {
        let out = run_thread(&home, &root, &mock, thread, extra);
        assert!(
            out.status.success(),
            "{thread}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let gone = run_thread(&home, &root, &mock, "worker-gone", &explicit);
    assert!(!gone.status.success());
    let stderr = String::from_utf8_lossy(&gone.stderr);
    assert!(stderr.contains("Subagent 'gone' not found"), "{stderr}");
    let mut widened = vec!["--tools", "bash"];
    widened.extend_from_slice(&explicit);
    let refused = run_thread(&home, &root, &mock, "worker-spec", &widened);
    assert!(!refused.status.success());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("runs as subagent 'specialist'"), "{stderr}");

    let bodies = bodies.lock().unwrap();
    assert_eq!(bodies.len(), 4, "refused runs asked the model");
    let system = |body: &serde_json::Value| body["system"].to_string();
    let tools = |body: &serde_json::Value| -> Vec<String> {
        let mut names: Vec<String> = body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_lowercase())
            .collect();
        names.sort();
        names
    };
    let worker_layer = "This thread is a worker of the ZDX orchestrator";
    let (first, resumed, plain, direct) = (&bodies[0], &bodies[1], &bodies[2], &bodies[3]);
    for body in [first, resumed] {
        assert!(system(body).contains("You are the Test Specialist."));
        assert!(system(body).contains("PROJECT-RULE-MARKER"));
        assert!(system(body).contains(worker_layer));
        assert_eq!(tools(body), ["grep", "read"]);
    }
    // The profile's model, unless the worker's explicit model is passed.
    assert_eq!(first["model"], "claude-opus-5-5");
    assert_eq!(resumed["model"], "claude-sonnet-5");
    // The resumed turn has the first one in its history.
    assert!(resumed["messages"].to_string().contains("DONE-1"));

    assert!(!system(plain).contains("Test Specialist"));
    assert!(system(plain).contains(worker_layer));
    assert!(tools(plain).contains(&"bash".to_string()));

    assert!(system(direct).contains("You are the Test Specialist."));
    assert!(!system(direct).contains(worker_layer));
    assert_eq!(tools(direct), ["grep", "read"]);
}
