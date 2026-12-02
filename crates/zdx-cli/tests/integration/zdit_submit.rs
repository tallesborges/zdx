//! A zdit submit (`ordinary: true, zdit: true`) against a real engine
//! service and a mock provider: the zdit instruction layer, and surface and
//! activity kind `zdit` in the monitor's agent list while the turn runs.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request};

use crate::fixtures::{MOCK_MODEL, sse_response, text_sse};

#[tokio::test]
#[allow(clippy::too_many_lines)] // one flow checked end to end
async fn test_zdit_submit_runs_as_the_zdit_surface() {
    let Some(go) = crate::fixtures::engine_service_bin() else {
        return;
    };
    let zdx_home = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    std::fs::write(root.path().join("AGENTS.md"), "PROJECT-RULE-MARKER\n").unwrap();
    let mock_server = MockServer::start().await;
    let captured: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    let captured_clone = Arc::clone(&captured);
    let body = text_sse("ZDIT-ANSWER");
    // The answer waits, so the monitor sees the turn while it runs.
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(move |req: &Request| {
            *captured_clone.lock().unwrap() = req.body_json().ok();
            sse_response(&body).set_delay(Duration::from_secs(5))
        })
        .mount(&mock_server)
        .await;
    let mut service =
        crate::fixtures::start_engine_service(&go, zdx_home.path(), root.path(), |cmd| {
            cmd.env("HOME", zdx_home.path())
                .env("ANTHROPIC_API_KEY", "test-api-key")
                .env("ANTHROPIC_BASE_URL", mock_server.uri());
        })
        .await;
    let root_arg = root.path().canonicalize().unwrap();
    let root_arg = root_arg.to_str().unwrap();

    let views = |request: Value| -> Value {
        let output = crate::fixtures::zdx_cmd()
            .env("ZDX_HOME", zdx_home.path())
            .args(["--root", root_arg, "views", "--file", "-"])
            .write_stdin(request.to_string())
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        serde_json::from_slice(&output).unwrap()
    };

    let status = crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .args(["engine", "status", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let status: Value = serde_json::from_slice(&status).unwrap();
    let capabilities = status["capabilities"].as_array().unwrap();
    assert!(capabilities.iter().any(|c| c == "zdit_submit"), "{status}");
    assert!(!capabilities.iter().any(|c| c == "acp_submit"), "{status}");

    let socket = zdx_home.path().join("run").join("engine.sock");
    let stream = tokio::net::UnixStream::connect(&socket).await.unwrap();
    let (read, mut write) = stream.into_split();
    let submit = json!({
        "op": "submit", "thread_id": "zdit-1", "root": root_arg,
        "ordinary": true, "zdit": true, "model": MOCK_MODEL,
        "text": "PROMPT-ZDIT", "images": [], "follow": "turn", "delivery": "queue",
    });
    write
        .write_all(format!("{submit}\n").as_bytes())
        .await
        .unwrap();
    let mut lines = BufReader::new(read).lines();
    let reader = tokio::spawn(async move {
        let mut seen = Vec::new();
        loop {
            let line = tokio::time::timeout(Duration::from_mins(1), lines.next_line())
                .await
                .expect("no zdit turn reply")
                .unwrap()
                .expect("the service closed the zdit submit");
            let ended = line.contains(r#""type":"turn_ended""#);
            seen.push(line);
            if ended {
                return seen;
            }
        }
    });

    // The monitor's agent list (the `active_agents` view) names the running
    // turn's surface and activity.
    let started = std::time::Instant::now();
    let agent = loop {
        let snapshot = views(json!({"op": "active_agents"}));
        let found = snapshot["body"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|agent| agent["thread_id"] == "zdit-1")
            .cloned();
        if let Some(agent) = found {
            break agent;
        }
        if reader.is_finished() {
            let seen = reader.await.unwrap();
            panic!("the turn ended before the monitor showed it: {snapshot} {seen:?}");
        }
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the zdit turn never showed in the monitor: {snapshot}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(agent["surface"], "zdit", "{agent}");
    assert_eq!(agent["role"], "zdit", "{agent}");

    let seen = reader.await.unwrap();
    assert!(
        !seen.iter().any(|l| l.contains(r#""reply":"error""#)),
        "{seen:?}"
    );
    assert!(
        seen.iter().any(|l| l.contains("ZDIT-ANSWER")),
        "the turn answered: {seen:?}"
    );

    let request = captured.lock().unwrap().clone().expect("model request");
    let system = request["system"].to_string();
    assert!(system.contains("chat pane of zdit"), "{system}");
    assert!(system.contains("zdit-selection"), "{system}");
    assert!(system.contains("PROJECT-RULE-MARKER"), "{system}");
    assert!(
        !system.contains("ZDX terminal chat") && !system.contains("Agent Client Protocol"),
        "only the zdit layer: {system}"
    );
    let tools: Vec<String> = request["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|tool| tool["name"].as_str().map(str::to_lowercase))
        .collect();
    for tool in ["bash", "edit", "read", "write"] {
        assert!(tools.iter().any(|t| t == tool), "{tool}: {tools:?}");
    }

    // The engine's turn log names the same activity kind.
    let logs: String = std::fs::read_dir(zdx_home.path().join("logs"))
        .unwrap()
        .flatten()
        .map(|entry| std::fs::read_to_string(entry.path()).unwrap_or_default())
        .collect();
    assert!(
        logs.lines()
            .any(|l| l.contains("Turn started") && l.contains(r#"kind="zdit""#)),
        "{logs}"
    );
    service.kill().await.unwrap();
}
