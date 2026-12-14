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
    // does not hide the mismatch, and nothing is written in the home.
    std::fs::write(home.path().join("config.toml"), "not = [valid").unwrap();
    let refused = exec(&home, &root, &mock, "999");
    assert!(!refused.status.success());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("worker exec"), "{stderr}");
    assert!(refused.stdout.is_empty(), "{:?}", refused.stdout);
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
