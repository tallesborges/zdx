//! Tests for `zdx engine`: the service, its CLI client, and the rule
//! that only the service runs turns on a persistent-profile thread.

use std::fs;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request};

use crate::fixtures::{MOCK_MODEL, sse_response, text_sse};

/// A message sent with `--wait` runs one turn of the built-in orchestrator in
/// the service and prints its events until the thread settles. The thread
/// then belongs to the service: `exec` refuses it, and `status` reports it.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn test_orchestrator_send_wait_runs_the_turn_in_the_service() {
    let Some(go) = crate::fixtures::engine_service_bin() else {
        return;
    };
    let zdx_home = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    let mock_server = MockServer::start().await;
    let captured: Arc<Mutex<Option<serde_json::Value>>> = Arc::new(Mutex::new(None));
    let captured_clone = Arc::clone(&captured);
    let body = text_sse("ORCHESTRATED-ANSWER");
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(move |req: &Request| {
            *captured_clone.lock().unwrap() = req.body_json().ok();
            sse_response(&body)
        })
        .mount(&mock_server)
        .await;

    let mut service =
        crate::fixtures::start_engine_service(&go, zdx_home.path(), root.path(), |cmd| {
            cmd.env("ANTHROPIC_API_KEY", "test-api-key")
                .env("ANTHROPIC_BASE_URL", mock_server.uri());
        })
        .await;

    let output = crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .args(["--root", root.path().to_str().unwrap()])
        .args([
            "engine",
            "send",
            "--thread",
            "issue-1",
            "--model",
            MOCK_MODEL,
            "-p",
            "triage this",
            "--wait",
        ])
        .timeout(Duration::from_mins(1))
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let stdout = String::from_utf8(output).unwrap();
    let lines: Vec<serde_json::Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).expect("JSON line"))
        .collect();
    assert_eq!(lines[0]["reply"], "submitted");
    assert_eq!(lines[0]["thread_id"], "issue-1");
    assert!(
        lines.iter().any(|line| line["event"]["type"] == "agent"
            && line["event"]["event"]["type"] == "turn_finished"
            && line["event"]["event"]["final_text"]
                .as_str()
                .is_some_and(|text| text.contains("ORCHESTRATED-ANSWER"))),
        "{stdout}"
    );
    assert_eq!(
        lines.last().unwrap()["event"]["type"],
        "settled",
        "{stdout}"
    );

    // The orchestrator profile ran, with the non-interactive layer.
    let request = captured.lock().unwrap().clone().expect("model request");
    let system = request["system"].to_string();
    assert!(system.contains("ZDX Orchestrator"), "{system}");
    assert!(system.contains("This run is non-interactive"), "{system}");
    let tools: Vec<String> = request["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .map(|tool| tool["name"].as_str().unwrap_or_default().to_lowercase())
        .collect();
    assert!(tools.contains(&"create_thread".to_string()), "{tools:?}");
    assert!(!tools.contains(&"bash".to_string()), "{tools:?}");

    let transcript = fs::read_to_string(zdx_home.path().join("threads").join("issue-1.jsonl"))
        .expect("thread file");
    assert!(transcript.contains("triage this"));
    assert!(transcript.contains("ORCHESTRATED-ANSWER"));

    // Only the service writes this thread.
    crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .env("ANTHROPIC_API_KEY", "test-api-key")
        .env("ANTHROPIC_BASE_URL", mock_server.uri())
        .args(["--root", root.path().to_str().unwrap()])
        .args([
            "--thread", "issue-1", "exec", "-m", MOCK_MODEL, "-p", "direct",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "zdx engine send --thread issue-1",
        ));

    let status = crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .args(["engine", "status", "--thread", "issue-1", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let status: serde_json::Value = serde_json::from_slice(&status).unwrap();
    assert_eq!(status["settled"], true);
    assert_eq!(status["threads"][0]["thread_id"], "issue-1");
    assert_eq!(status["threads"][0]["profile"], "orchestrator");
    assert_eq!(status["threads"][0]["state"], "idle");

    service.kill().await.unwrap();
}

/// Without a running service the client says how to start one.
#[test]
fn test_orchestrator_send_without_service_names_the_fix() {
    let zdx_home = TempDir::new().unwrap();
    crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .args(["engine", "send", "-p", "hello"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("zdx service start engine"));
}

/// `thread_root` names the thread a Git route means and that thread's stored
/// root: blank or `active` is the most recent Telegram thread, an alias
/// resolves one hop, and a thread without a file has no root. `zdx views`
/// answers it without a service.
#[test]
fn test_thread_root_view_resolves_active_alias_and_stored_root() {
    let zdx_home = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    let worker_root = TempDir::new().unwrap();
    let topic_root = TempDir::new().unwrap();
    let threads = zdx_home.path().join("threads");
    fs::create_dir_all(&threads).unwrap();
    let write_meta = |id: &str, fields: serde_json::Value, age: Duration| {
        let mut meta =
            serde_json::json!({"type": "meta", "schema_version": 1, "ts": "2026-01-02T00:00:00Z"});
        meta.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        let path = threads.join(format!("{id}.jsonl"));
        fs::write(&path, format!("{meta}\n")).unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - age)
            .unwrap();
    };
    write_meta(
        "worker-1",
        serde_json::json!({"root_path": worker_root.path()}),
        Duration::from_hours(2),
    );
    write_meta(
        "telegram-1-topic-1",
        serde_json::json!({"root_path": topic_root.path()}),
        Duration::from_hours(1),
    );
    write_meta(
        "telegram-1-topic-2",
        serde_json::json!({"alias_to": "worker-1", "worker_topic": true}),
        Duration::ZERO,
    );

    let view = |home: &TempDir, request: serde_json::Value| -> serde_json::Value {
        let output = crate::fixtures::zdx_cmd()
            .env("ZDX_HOME", home.path())
            .args(["--root", root.path().to_str().unwrap()])
            .args(["views", "--file", "-"])
            .write_stdin(request.to_string())
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let reply: serde_json::Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(reply["reply"], "view", "{reply}");
        let body = reply["body"].clone();
        assert_eq!(
            body["fallback_root"]
                .as_str()
                .and_then(|path| std::path::Path::new(path).canonicalize().ok()),
            Some(root.path().canonicalize().unwrap()),
            "{body}"
        );
        body
    };
    let path = |dir: &TempDir| serde_json::json!(dir.path().display().to_string());

    for request in [
        serde_json::json!({"op": "thread_root"}),
        serde_json::json!({"op": "thread_root", "thread_id": "active"}),
        serde_json::json!({"op": "thread_root", "thread_id": "  "}),
    ] {
        let body = view(&zdx_home, request);
        assert_eq!(body["thread_id"], "telegram-1-topic-2", "{body}");
        assert_eq!(body["effective_id"], "worker-1", "{body}");
        assert_eq!(body["root_path"], path(&worker_root), "{body}");
    }
    let body = view(
        &zdx_home,
        serde_json::json!({"op": "thread_root", "thread_id": "telegram-1-topic-1"}),
    );
    assert_eq!(body["thread_id"], "telegram-1-topic-1", "{body}");
    assert_eq!(body["effective_id"], "telegram-1-topic-1", "{body}");
    assert_eq!(body["root_path"], path(&topic_root), "{body}");
    let body = view(
        &zdx_home,
        serde_json::json!({"op": "thread_root", "thread_id": "no-such-thread"}),
    );
    assert_eq!(body["thread_id"], "no-such-thread", "{body}");
    assert_eq!(body["effective_id"], "no-such-thread", "{body}");
    assert!(body["root_path"].is_null(), "{body}");

    // A home without Telegram threads: `active` names no thread.
    let empty_home = TempDir::new().unwrap();
    let body = view(&empty_home, serde_json::json!({"op": "thread_root"}));
    assert!(body["thread_id"].is_null(), "{body}");
    assert!(body["effective_id"].is_null(), "{body}");
    assert!(body["root_path"].is_null(), "{body}");

    crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .args(["views", "--file", "-"])
        .write_stdin(r#"{"op":"thread_root","thread_id":"a/b"}"#)
        .assert()
        .failure()
        .stdout(predicates::str::is_empty())
        .stderr(predicates::str::contains("Invalid thread ID"));
}

/// `thread_root` answers both roots absolute, resolved against the answering
/// process's directory, so the gateway never resolves them against its own.
#[test]
fn test_thread_root_view_answers_absolute_roots() {
    let zdx_home = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    fs::create_dir(root.path().join("sub")).unwrap();
    let threads = zdx_home.path().join("threads");
    fs::create_dir_all(&threads).unwrap();
    fs::write(
        threads.join("telegram-1-topic-1.jsonl"),
        "{\"type\":\"meta\",\"schema_version\":1,\"root_path\":\"sub\",\"ts\":\"2026-01-02T00:00:00Z\"}\n",
    )
    .unwrap();

    let output = crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .current_dir(root.path())
        .args(["--root", ".", "views", "--file", "-"])
        .write_stdin(r#"{"op":"thread_root","thread_id":"telegram-1-topic-1"}"#)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let reply: serde_json::Value = serde_json::from_slice(&output).unwrap();
    let absolute = |key: &str| {
        let path = std::path::PathBuf::from(reply["body"][key].as_str().unwrap());
        assert!(path.is_absolute(), "{reply}");
        path.canonicalize().unwrap()
    };
    let root = root.path().canonicalize().unwrap();
    assert_eq!(absolute("fallback_root"), root);
    assert_eq!(absolute("root_path"), root.join("sub"));
}

/// `thread_context` reads the last request that recorded input (cache reads
/// and writes included) behind one alias hop, from `zdx views --local` too,
/// and keeps what it does not know null. `threads_list` rows carry the same
/// reading from the thread index.
#[test]
fn test_thread_context_view_reports_the_last_reading_and_unknowns() {
    let zdx_home = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    let threads = zdx_home.path().join("threads");
    fs::create_dir_all(&threads).unwrap();
    fs::write(
        threads.join("worker-1.jsonl"),
        concat!(
            "{\"type\":\"usage\",\"input_tokens\":10,\"output_tokens\":1,\"cache_read_tokens\":0,\"cache_write_tokens\":0,\"model\":\"old-model\",\"provider\":\"example\",\"ts\":\"2026-01-02T00:00:00Z\"}\n",
            "{\"type\":\"usage\",\"input_tokens\":100,\"output_tokens\":5,\"cache_read_tokens\":900,\"cache_write_tokens\":20,\"model\":\"example-model\",\"provider\":\"example\",\"ts\":\"2026-01-02T00:01:00Z\"}\n",
        ),
    )
    .unwrap();
    fs::write(
        threads.join("telegram-1-topic-2.jsonl"),
        "{\"type\":\"meta\",\"schema_version\":1,\"alias_to\":\"worker-1\",\"worker_topic\":true,\"ts\":\"2026-01-02T00:00:00Z\"}\n",
    )
    .unwrap();

    fs::write(
        threads.join("known-limit.jsonl"),
        "{\"type\":\"usage\",\"input_tokens\":50000,\"output_tokens\":5,\"cache_read_tokens\":0,\"cache_write_tokens\":0,\"model\":\"claude-sonnet-5-5\",\"provider\":\"anthropic\",\"ts\":\"2026-01-02T00:02:00Z\"}\n",
    )
    .unwrap();
    fs::write(
        threads.join("no-reading.jsonl"),
        "{\"type\":\"message\",\"role\":\"user\",\"text\":\"hi\",\"ts\":\"2026-01-02T00:00:00Z\"}\n",
    )
    .unwrap();

    let call = |args: &[&str], request: serde_json::Value| -> serde_json::Value {
        let output = crate::fixtures::zdx_cmd()
            .env("ZDX_HOME", zdx_home.path())
            .args(["--root", root.path().to_str().unwrap()])
            .args(args)
            .write_stdin(request.to_string())
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let reply: serde_json::Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(reply["reply"], "view", "{reply}");
        reply["body"].clone()
    };
    let view = |args: &[&str], thread: &str| {
        call(
            args,
            serde_json::json!({"op": "thread_context", "thread_id": thread}),
        )
    };
    for args in [
        &["views", "--file", "-"][..],
        &["views", "--local", "--file", "-"][..],
    ] {
        let body = view(args, "telegram-1-topic-2");
        assert_eq!(body["source_id"], "worker-1", "{body}");
        let context = &body["context"];
        assert_eq!(context["input_tokens"], 1020, "{body}");
        assert_eq!(context["model"], "example-model", "{body}");
        assert_eq!(context["provider"], "example", "{body}");
        assert_eq!(context["recorded_at"], "2026-01-02T00:01:00Z", "{body}");
        assert_eq!(context["basis"], "last_recorded_request_input", "{body}");
        assert!(context["context_limit"].is_null(), "{body}");
        assert!(context["percent_used"].is_null(), "{body}");
        assert!(body["config_error"].is_null(), "{body}");

        let body = view(args, "no-such-thread");
        assert_eq!(body["source_id"], "no-such-thread", "{body}");
        assert!(body["context"].is_null(), "{body}");

        // The list carries the same reading per row, from the thread index.
        let list = call(args, serde_json::json!({"op": "threads_list"}));
        assert!(list["context_error"].is_null(), "{list}");
        let rows = list["threads"].as_array().unwrap();
        assert_eq!(rows.len(), 4, "{list}");
        for row in rows {
            let id = row["id"].as_str().unwrap();
            assert_eq!(row["context"], view(args, id)["context"], "{id}: {list}");
        }
        let row = |id: &str| rows.iter().find(|r| r["id"] == id).unwrap().clone();
        assert_eq!(
            row("known-limit")["context"]["context_limit"],
            1_000_000,
            "{list}"
        );
        assert_eq!(row("known-limit")["context"]["percent_used"], 5.0, "{list}");
        assert!(row("no-reading")["context"].is_null(), "{list}");
        assert_eq!(
            row("telegram-1-topic-2")["context"]["input_tokens"],
            1020,
            "{list}"
        );
    }
}

/// Starts the engine service against a mock Anthropic endpoint and waits
/// until its socket listens.
async fn start_service(
    go: &std::path::Path,
    zdx_home: &TempDir,
    root: &TempDir,
    mock_server: &MockServer,
) -> tokio::process::Child {
    crate::fixtures::start_engine_service(go, zdx_home.path(), root.path(), |cmd| {
        cmd.env("HOME", zdx_home.path())
            .env("ANTHROPIC_API_KEY", "test-api-key")
            .env("ANTHROPIC_BASE_URL", mock_server.uri());
    })
    .await
}

/// `--ordinary` runs a Telegram topic's agent turn in the service: every
/// builtin tool, the Telegram instruction layer, and a thread that stays
/// ordinary. The routed turn is held for delivery until `send --wait`
/// releases it, then the thread settles. The service reports the capability.
#[allow(clippy::too_many_lines)] // one flow checked end to end
#[tokio::test]
async fn test_orchestrator_send_ordinary_runs_a_routed_agent_turn() {
    let Some(go) = crate::fixtures::engine_service_bin() else {
        return;
    };
    let zdx_home = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    let mock_server = MockServer::start().await;
    let captured: Arc<Mutex<Option<serde_json::Value>>> = Arc::new(Mutex::new(None));
    let captured_clone = Arc::clone(&captured);
    let body = text_sse("ORDINARY-ANSWER");
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(move |req: &Request| {
            *captured_clone.lock().unwrap() = req.body_json().ok();
            sse_response(&body)
        })
        .expect(1)
        .mount(&mock_server)
        .await;
    let mut service = start_service(&go, &zdx_home, &root, &mock_server).await;

    let status = crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .args(["engine", "status", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let status: serde_json::Value = serde_json::from_slice(&status).unwrap();
    assert_eq!(status["protocol"], 2);
    assert!(
        status["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|name| name == "ordinary_submit"),
        "{status}"
    );

    let thread = "telegram--100-topic-7";
    let output = crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .args(["--root", root.path().to_str().unwrap()])
        .args([
            "engine",
            "send",
            "--ordinary",
            "--thread",
            thread,
            "--route-chat",
            "-100",
            "--route-topic",
            "7",
            "--model",
            MOCK_MODEL,
            "-p",
            "hello topic",
            "--wait",
        ])
        .timeout(Duration::from_mins(1))
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let stdout = String::from_utf8(output).unwrap();
    let lines: Vec<serde_json::Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).expect("JSON line"))
        .collect();
    assert_eq!(lines[0]["reply"], "submitted", "{stdout}");
    let event = |kind: &str| {
        lines
            .iter()
            .find(|line| line["event"]["type"] == kind)
            .unwrap_or_else(|| panic!("no {kind} event: {stdout}"))
            .clone()
    };
    assert_eq!(event("turn_started")["event"]["route"]["chat"], -100);
    assert_eq!(event("turn_ended")["event"]["held"], true, "{stdout}");
    assert!(
        lines
            .iter()
            .any(|line| line["event"]["event"]["type"] == "turn_finished"
                && line["event"]["event"]["final_text"]
                    .as_str()
                    .is_some_and(|text| text.contains("ORDINARY-ANSWER"))),
        "{stdout}"
    );
    assert_eq!(
        lines.last().unwrap()["event"]["type"],
        "settled",
        "{stdout}"
    );

    let request = captured.lock().unwrap().clone().expect("model request");
    let system = request["system"].to_string();
    assert!(system.contains("Telegram reply guide"), "{system}");
    assert!(!system.contains("ZDX Orchestrator"), "{system}");
    let tools: Vec<String> = request["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .map(|tool| tool["name"].as_str().unwrap_or_default().to_lowercase())
        .collect();
    assert!(tools.contains(&"bash".to_string()), "{tools:?}");

    let transcript = fs::read_to_string(
        zdx_home
            .path()
            .join("threads")
            .join(format!("{thread}.jsonl")),
    )
    .expect("thread file");
    let meta: serde_json::Value = serde_json::from_str(transcript.lines().next().unwrap()).unwrap();
    assert_eq!(meta["type"], "meta");
    assert!(
        meta.get("subagent_name")
            .is_none_or(serde_json::Value::is_null),
        "{meta}"
    );
    assert_eq!(
        meta["root_path"],
        root.path().canonicalize().unwrap().display().to_string()
    );
    assert!(transcript.contains("hello topic"));
    assert!(transcript.contains("ORDINARY-ANSWER"));

    // The thread stays ordinary: a persistent-profile submit is refused.
    crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .args(["engine", "send", "--thread", thread, "-p", "as profile"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("not a persistent-profile"));
    let status = crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .args(["engine", "status", "--thread", thread, "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let status: serde_json::Value = serde_json::from_slice(&status).unwrap();
    assert!(status["threads"][0]["profile"].is_null(), "{status}");

    // Views come from the service (its status lists them) with the Mini App
    // route bodies.
    let view = |request: serde_json::Value| -> serde_json::Value {
        let output = crate::fixtures::zdx_cmd()
            .env("ZDX_HOME", zdx_home.path())
            .args(["--root", root.path().to_str().unwrap()])
            .args(["views", "--file", "-"])
            .write_stdin(request.to_string())
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        serde_json::from_slice(&output).unwrap()
    };
    let thread_view = view(serde_json::json!({"op":"thread_view","thread_id":thread}));
    assert_eq!(thread_view["reply"], "view", "{thread_view}");
    assert_eq!(thread_view["source_id"], thread);
    assert_eq!(thread_view["body"]["id"], thread);
    assert_eq!(thread_view["body"]["delivering"], false);
    assert!(
        thread_view["body"]["activity"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["text"]
                .as_str()
                .is_some_and(|t| t.contains("ORDINARY-ANSWER"))),
        "{thread_view}"
    );
    let list = view(serde_json::json!({"op":"threads_list"}));
    assert!(
        list["body"]["threads"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == thread),
        "{list}"
    );
    let agents = view(serde_json::json!({"op":"active_agents"}));
    assert!(agents["body"].is_array(), "{agents}");
    let snapshot = view(serde_json::json!({"op":"monitor_snapshot"}));
    assert!(snapshot["body"]["services"].is_array(), "{snapshot}");
    // Quotas are not part of the snapshot: the gateway overlays its own.
    assert_eq!(snapshot["body"]["subscriptions"], serde_json::json!([]));
    assert_eq!(snapshot["body"]["subscriptions_status"], "pending");
    assert!(
        snapshot["body"]["subscriptions_age"].is_null(),
        "{snapshot}"
    );
    // `zdx views` refuses the retired quota view before it reaches the
    // service.
    crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .args(["views", "--file", "-"])
        .write_stdin(r#"{"op":"subscription_quotas"}"#)
        .assert()
        .failure()
        .stdout(predicates::str::is_empty())
        .stderr(predicates::str::contains("parse view request"));
    let usage = view(serde_json::json!({"op":"usage_report","days":7}));
    assert!(usage["body"].is_object(), "{usage}");
    let artifacts = view(serde_json::json!({"op":"artifacts_list","thread_id":thread}));
    assert!(artifacts["body"]["artifacts"].is_array(), "{artifacts}");
    crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .args(["views", "--file", "-"])
        .write_stdin(r#"{"op":"usage_report","days":0}"#)
        .assert()
        .failure()
        .stderr(predicates::str::contains("days must be between 1 and 365"));
    let status = crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .args(["engine", "status", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let status: serde_json::Value = serde_json::from_slice(&status).unwrap();
    assert_eq!(
        status["views_root"]
            .as_str()
            .and_then(|path| std::path::Path::new(path).canonicalize().ok()),
        Some(root.path().canonicalize().unwrap()),
        "{status}"
    );
    for capability in [
        "thread_views",
        "artifact_views",
        "monitor_views",
        "thread_root",
        "thread_context",
    ] {
        assert!(
            status["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|name| name == capability),
            "{status}"
        );
    }
    assert!(
        !status["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|name| name == "git_views"),
        "the Git views are retired: {status}"
    );

    service.kill().await.unwrap();
}

/// Thread writes from the CLI go through the running service, which owns the
/// queue: a reset is refused while a turn runs there. With no service the
/// CLI applies the same operation itself.
#[tokio::test]
async fn test_thread_writes_go_through_the_running_service() {
    let Some(go) = crate::fixtures::engine_service_bin() else {
        return;
    };
    let zdx_home = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(sse_response(&text_sse("SLOW")).set_delay(Duration::from_secs(4)))
        .mount(&mock_server)
        .await;
    let mut service = start_service(&go, &zdx_home, &root, &mock_server).await;
    let thread = "telegram--100-topic-9";
    crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .args(["--root", root.path().to_str().unwrap()])
        .args([
            "engine",
            "send",
            "--ordinary",
            "--thread",
            thread,
            "--model",
            MOCK_MODEL,
            "-p",
            "work",
        ])
        .assert()
        .success();

    crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .args(["threads", "reset", thread])
        .assert()
        .failure()
        .stderr(predicates::str::contains("cancel it first"));
    assert!(
        zdx_home
            .path()
            .join("threads")
            .join(format!("{thread}.jsonl"))
            .exists()
    );

    let output = crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .args(["threads", "update", thread, "--file", "-"])
        .write_stdin(r#"{"title":"Renamed"}"#)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let reply: serde_json::Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(reply["reply"], "thread_updated");
    assert_eq!(reply["title"], "Renamed");

    service.kill().await.unwrap();
    let _ = service.wait().await;
    // The pid file of a killed service is stale; the CLI sees no service and
    // resets directly.
    crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .args(["threads", "reset", thread])
        .assert()
        .success();
    assert!(
        !zdx_home
            .path()
            .join("threads")
            .join(format!("{thread}.jsonl"))
            .exists()
    );
}

/// Holds a thread's run lease the way another process's turn would.
fn hold_run_lease(zdx_home: &TempDir, thread: &str) -> fs::File {
    let dir = zdx_home.path().join("run").join("thread-runs");
    fs::create_dir_all(&dir).unwrap();
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(format!("{thread}.lock")))
        .unwrap();
    file.try_lock().unwrap();
    file
}

/// `zdx exec` on a thread whose run lease another holder has is refused
/// before it writes anything or calls a model.
#[test]
fn test_exec_refuses_a_thread_another_run_holds() {
    let zdx_home = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    let thread = "telegram--100-topic-9";
    let thread_file = zdx_home
        .path()
        .join("threads")
        .join(format!("{thread}.jsonl"));
    fs::create_dir_all(thread_file.parent().unwrap()).unwrap();
    let meta = serde_json::json!({
        "type": "meta", "schema_version": 1, "ts": "2026-01-01T00:00:00Z",
        "root_path": root.path(), "model_override": MOCK_MODEL,
    });
    fs::write(&thread_file, format!("{meta}\n")).unwrap();
    let before = fs::read_to_string(&thread_file).unwrap();
    let _lease = hold_run_lease(&zdx_home, thread);
    crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .env("ANTHROPIC_API_KEY", "test-api-key")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .args(["--root", root.path().to_str().unwrap()])
        .args(["--thread", thread, "exec", "-m", MOCK_MODEL, "-p", "direct"])
        .timeout(Duration::from_mins(1))
        .assert()
        .failure()
        .stderr(predicates::str::contains("turn running elsewhere"));
    assert_eq!(fs::read_to_string(&thread_file).unwrap(), before);
}

/// With no engine service running, `zdx threads reset` resets the thread
/// itself.
#[test]
fn test_threads_reset_without_a_service_resets_directly() {
    let zdx_home = TempDir::new().unwrap();
    let thread = "telegram--100-topic-9";
    let thread_file = zdx_home
        .path()
        .join("threads")
        .join(format!("{thread}.jsonl"));
    fs::create_dir_all(thread_file.parent().unwrap()).unwrap();
    let meta =
        serde_json::json!({"type": "meta", "schema_version": 1, "ts": "2026-01-01T00:00:00Z"});
    fs::write(&thread_file, format!("{meta}\n")).unwrap();
    crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .args(["threads", "reset", thread])
        .assert()
        .success();
    assert!(!thread_file.exists());
}

/// One writer per thread across surfaces: while another holder has the
/// thread's run lease, a service turn and a `zdx exec` turn are both refused
/// before they write anything, and no model request is made. Once the lease
/// is free, the same service turn runs.
#[allow(clippy::too_many_lines)] // one flow checked end to end
#[tokio::test]
async fn test_run_lease_refuses_a_second_writer_on_every_path() {
    let Some(go) = crate::fixtures::engine_service_bin() else {
        return;
    };
    let zdx_home = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(sse_response(&text_sse("LEASED-ANSWER")))
        .expect(1)
        .mount(&mock_server)
        .await;
    let mut service = start_service(&go, &zdx_home, &root, &mock_server).await;
    let thread = "telegram--100-topic-9";
    let thread_file = zdx_home
        .path()
        .join("threads")
        .join(format!("{thread}.jsonl"));

    let send = || {
        crate::fixtures::zdx_cmd()
            .env("ZDX_HOME", zdx_home.path())
            .args(["--root", root.path().to_str().unwrap()])
            .args([
                "engine",
                "send",
                "--ordinary",
                "--thread",
                thread,
                "-p",
                "hello",
                "--wait",
            ])
            .timeout(Duration::from_mins(1))
            .output()
            .unwrap()
    };

    let lease = hold_run_lease(&zdx_home, thread);
    let refused = crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .args(["--root", root.path().to_str().unwrap()])
        .args([
            "engine",
            "send",
            "--ordinary",
            "--thread",
            thread,
            "--model",
            MOCK_MODEL,
            "-p",
            "hello",
            "--wait",
        ])
        .timeout(Duration::from_mins(1))
        .output()
        .unwrap();
    let output = format!(
        "{}{}",
        String::from_utf8_lossy(&refused.stdout),
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(
        output.contains("turn running elsewhere"),
        "new thread not refused: {output}"
    );
    assert!(!thread_file.exists(), "a refused submit wrote the thread");

    // An existing thread: the submit is queued, and its turn is refused
    // before it records the user message.
    drop(lease);
    fs::create_dir_all(thread_file.parent().unwrap()).unwrap();
    let meta = serde_json::json!({
        "type": "meta", "schema_version": 1, "ts": "2026-01-01T00:00:00Z",
        "root_path": root.path(), "model_override": MOCK_MODEL,
    });
    fs::write(&thread_file, format!("{meta}\n")).unwrap();
    let before = fs::read_to_string(&thread_file).unwrap();
    let lease = hold_run_lease(&zdx_home, thread);
    let refused = send();
    let output = format!(
        "{}{}",
        String::from_utf8_lossy(&refused.stdout),
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(!refused.status.success());
    assert!(
        output.contains("turn running elsewhere"),
        "service submit not refused: {output}"
    );
    assert_eq!(
        fs::read_to_string(&thread_file).unwrap(),
        before,
        "a refused service turn wrote the thread"
    );

    let exec = crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .env("ANTHROPIC_API_KEY", "test-api-key")
        .env("ANTHROPIC_BASE_URL", mock_server.uri())
        .args(["--root", root.path().to_str().unwrap()])
        .args(["--thread", thread, "exec", "-m", MOCK_MODEL, "-p", "direct"])
        .timeout(Duration::from_mins(1))
        .output()
        .unwrap();
    assert!(!exec.status.success());
    assert!(
        String::from_utf8_lossy(&exec.stderr).contains("turn running elsewhere"),
        "{}",
        String::from_utf8_lossy(&exec.stderr)
    );
    assert_eq!(
        fs::read_to_string(&thread_file).unwrap(),
        before,
        "a refused exec turn wrote the thread"
    );

    drop(lease);
    let ran = send();
    assert!(
        String::from_utf8_lossy(&ran.stdout).contains("LEASED-ANSWER"),
        "{}",
        String::from_utf8_lossy(&ran.stdout)
    );
    assert!(thread_file.exists());
    service.kill().await.ok();
}

/// The service keeps a thread's run lease while a routed turn waits for its
/// delivery: `zdx exec` on that thread is refused until the renderer
/// releases the turn, then runs.
#[allow(clippy::too_many_lines)] // one flow checked end to end
#[tokio::test]
async fn test_run_lease_covers_the_delivery_hold() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let Some(go) = crate::fixtures::engine_service_bin() else {
        return;
    };
    let zdx_home = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(sse_response(&text_sse("HELD-ANSWER")))
        .expect(2)
        .mount(&mock_server)
        .await;
    let mut service = start_service(&go, &zdx_home, &root, &mock_server).await;
    let thread = "telegram--100-topic-11";

    let socket = zdx_home.path().join("run").join("engine.sock");
    let stream = tokio::net::UnixStream::connect(&socket).await.unwrap();
    let (read, mut write) = stream.into_split();
    write
        .write_all(b"{\"op\":\"subscribe\",\"renderer\":true}\n")
        .await
        .unwrap();
    let mut lines = BufReader::new(read).lines();
    let first = lines.next_line().await.unwrap().expect("subscribe reply");
    let first: serde_json::Value = serde_json::from_str(&first).unwrap();
    assert_eq!(first["reply"], "subscribed", "{first}");
    let holder = first["holder"].as_str().unwrap().to_string();

    crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .args(["--root", root.path().to_str().unwrap()])
        .args([
            "engine",
            "send",
            "--ordinary",
            "--thread",
            thread,
            "--route-chat",
            "-100",
            "--route-topic",
            "11",
            "--model",
            MOCK_MODEL,
            "-p",
            "hello",
        ])
        .timeout(Duration::from_mins(1))
        .assert()
        .success();

    let turn_id = tokio::time::timeout(Duration::from_mins(1), async {
        loop {
            let line = lines.next_line().await.unwrap().expect("event");
            let value: serde_json::Value = serde_json::from_str(&line).unwrap();
            if value["event"]["type"] == "turn_ended" {
                assert_eq!(value["event"]["held"], true, "{line}");
                return value["event"]["turn_id"].as_u64().unwrap();
            }
        }
    })
    .await
    .expect("turn_ended");

    let exec = |prompt: &str| {
        crate::fixtures::zdx_cmd()
            .env("ZDX_HOME", zdx_home.path())
            .env("ANTHROPIC_API_KEY", "test-api-key")
            .env("ANTHROPIC_BASE_URL", mock_server.uri())
            .args(["--root", root.path().to_str().unwrap()])
            .args(["--thread", thread, "exec", "-m", MOCK_MODEL, "-p", prompt])
            .timeout(Duration::from_mins(1))
            .output()
            .unwrap()
    };
    let refused = exec("while held");
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("turn running elsewhere"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );

    crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .args([
            "engine",
            "release",
            "--thread",
            thread,
            "--turn",
            &turn_id.to_string(),
            "--holder",
            "someone-else",
        ])
        .assert()
        .failure();
    crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .args([
            "engine",
            "release",
            "--thread",
            thread,
            "--turn",
            &turn_id.to_string(),
            "--holder",
            &holder,
        ])
        .assert()
        .success();
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let line = lines.next_line().await.unwrap().expect("event");
            if line.contains("\"settled\"") {
                return;
            }
        }
    })
    .await
    .expect("settled");
    // The lease goes with the drain right after it reports the thread idle.
    let mut ran = exec("after release");
    for _ in 0..20 {
        if ran.status.success() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        ran = exec("after release");
    }
    assert!(
        ran.status.success(),
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    service.kill().await.ok();
}

/// Mini App feedback through the real service: a typed refusal queues
/// nothing; a saved submission is queued as a routed turn whose user message
/// carries the feedback prompt and the labelled note image (inline); a retry
/// of the same submission is a `duplicate` and queues nothing.
#[tokio::test]
#[allow(clippy::too_many_lines)] // one flow checked end to end
async fn test_feedback_submit_queues_a_turn_once() {
    // A valid 1×1 PNG.
    const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

    let Some(go) = crate::fixtures::engine_service_bin() else {
        return;
    };
    let zdx_home = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    fs::write(
        zdx_home.path().join("config.toml"),
        "[telegram]\nallowlist_user_ids = [7]\nallowlist_chat_ids = [-100]\n",
    )
    .unwrap();
    let mock_server = MockServer::start().await;
    let bodies: Arc<Mutex<Vec<serde_json::Value>>> = Arc::default();
    let captured = Arc::clone(&bodies);
    let body = text_sse("FEEDBACK-SEEN");
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(move |req: &Request| {
            captured.lock().unwrap().extend(req.body_json().ok());
            sse_response(&body)
        })
        .expect(2)
        .mount(&mock_server)
        .await;
    let mut service = start_service(&go, &zdx_home, &root, &mock_server).await;
    let thread = "telegram--100-topic-21";

    crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .args(["--root", root.path().to_str().unwrap()])
        .args([
            "engine",
            "send",
            "--ordinary",
            "--thread",
            thread,
            "--model",
            MOCK_MODEL,
            "-p",
            "make a page",
            "--wait",
        ])
        .timeout(Duration::from_mins(1))
        .assert()
        .success();
    let artifacts = zdx_home
        .path()
        .join("artifacts")
        .join("threads")
        .join(thread);
    fs::create_dir_all(&artifacts).unwrap();
    fs::write(
        artifacts.join("report.html"),
        "<html><body><h1>Hi</h1></body></html>",
    )
    .unwrap();
    let version = crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .args(["--root", root.path().to_str().unwrap()])
        .args(["views", "--file", "-"])
        .write_stdin(
            serde_json::json!({"op":"artifact_version","thread_id":thread,"path":"report.html"})
                .to_string(),
        )
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let version: serde_json::Value = serde_json::from_slice(&version).unwrap();
    let sha = version["body"]["sha256"]
        .as_str()
        .expect("sha256")
        .to_string();
    let submission = serde_json::json!({
        "submission_id": "sub-00000001",
        "artifact_path": "report.html",
        "artifact_sha256": sha,
        "note": "Overall looks good",
        "annotations": [{
            "intent": "change",
            "comment": "Make the heading blue",
            "target": { "kind": "page" },
            "media": [{ "kind": "image", "mime": "image/png", "data": PNG }],
        }],
    })
    .to_string();
    let feedback = |user: &str, thread: &str, body: &str| {
        crate::fixtures::zdx_cmd()
            .env("ZDX_HOME", zdx_home.path())
            .args(["--root", root.path().to_str().unwrap()])
            .args(["engine", "feedback", "--thread", thread, "--user-id", user])
            .write_stdin(body.to_string())
            .timeout(Duration::from_mins(1))
            .output()
            .unwrap()
    };
    let refused = |output: std::process::Output, code: &str| {
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(code), "expected {code}: {stderr}");
    };
    // Codes (`json_syntax`, `json_data`, ...) are checked in the engine's
    // unit tests; the CLI prints the message.
    refused(feedback("7", thread, "{not json"), "Invalid feedback body");
    refused(
        feedback("7", thread, r#"{"submission_id":1}"#),
        "Invalid feedback body",
    );
    refused(
        feedback("8", thread, &submission),
        "You cannot send feedback",
    );
    refused(feedback("7", "active", &submission), "Reopen the thread");
    refused(
        feedback("7", "plain-cli-thread", &submission),
        "does not belong to a Telegram chat",
    );

    let queued = feedback("7", thread, &submission);
    assert!(
        queued.status.success(),
        "{}",
        String::from_utf8_lossy(&queued.stderr)
    );
    let receipt: serde_json::Value = serde_json::from_slice(&queued.stdout).unwrap();
    assert_eq!(receipt["reply"], "feedback", "{receipt}");
    assert_eq!(receipt["status"], "queued", "{receipt}");
    assert_eq!(receipt["thread_id"], thread);
    assert_eq!(receipt["annotations"], 1);
    assert_eq!(receipt["artifact_name"], "report.html");
    assert_eq!(receipt["route"]["chat"], -100);
    assert!(receipt["input_id"].is_u64(), "{receipt}");

    let again = feedback("7", thread, &submission);
    assert!(again.status.success());
    let again: serde_json::Value = serde_json::from_slice(&again.stdout).unwrap();
    assert_eq!(again["status"], "duplicate", "{again}");

    // The queued turn runs (unrouted to a renderer here, so it is not held).
    let deadline = tokio::time::Instant::now() + Duration::from_mins(1);
    while bodies.lock().unwrap().len() < 2 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "feedback turn never ran"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let request = bodies.lock().unwrap()[1].clone();
    let last = request["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    let content = last["content"].to_string();
    assert!(content.contains("Make the heading blue"), "{content}");
    assert!(content.contains("image attachment saved at"), "{content}");
    assert!(
        last["content"]
            .as_array()
            .is_some_and(|blocks| blocks.iter().any(|block| block["type"] == "image")),
        "{content}"
    );

    // The same service lists the new capabilities.
    let status = crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .args(["engine", "status", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let status: serde_json::Value = serde_json::from_slice(&status).unwrap();
    for capability in [
        "feedback_submit",
        "touched_workers",
        "worker_mirror_route",
        "hold_tokens",
    ] {
        assert!(
            status["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|name| name == capability),
            "{capability}: {status}"
        );
    }
    service.kill().await.ok();
}

/// Helper ops through the real service and their CLI twin: a generated title
/// and recap from the mocked model, the `/btw` seed, and a seeded topic's
/// start (an unresolved source mode refuses creation; a pick resolves).
#[allow(clippy::too_many_lines)] // one flow checked end to end
#[tokio::test]
async fn test_helper_ops_generate_seed_and_topic_start() {
    let Some(go) = crate::fixtures::engine_service_bin() else {
        return;
    };
    let zdx_home = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    fs::write(
        zdx_home.path().join("config.toml"),
        format!("title_model = \"{MOCK_MODEL}\"\ntldr_model = \"{MOCK_MODEL}\"\n"),
    )
    .unwrap();
    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(sse_response(&text_sse("Helper Output")))
        .mount(&mock_server)
        .await;
    let mut service = start_service(&go, &zdx_home, &root, &mock_server).await;
    let thread = "telegram--100-topic-31";
    crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .args(["--root", root.path().to_str().unwrap()])
        .args([
            "engine",
            "send",
            "--ordinary",
            "--thread",
            thread,
            "--model",
            MOCK_MODEL,
            "-p",
            "plan the release",
            "--wait",
        ])
        .timeout(Duration::from_mins(1))
        .assert()
        .success();

    let socket = zdx_home.path().join("run").join("engine.sock");
    let call = |request: serde_json::Value| {
        let socket = socket.clone();
        async move {
            use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
            let stream = tokio::net::UnixStream::connect(&socket).await.unwrap();
            let (read, mut write) = stream.into_split();
            write
                .write_all(format!("{request}\n").as_bytes())
                .await
                .unwrap();
            let line = BufReader::new(read)
                .lines()
                .next_line()
                .await
                .unwrap()
                .unwrap();
            serde_json::from_str::<serde_json::Value>(&line).unwrap()
        }
    };
    let title = call(serde_json::json!({
        "op": "generate", "kind": "title", "root": root.path(), "text": "plan the release",
        "thread_id": thread,
    }))
    .await;
    assert_eq!(title["reply"], "generated", "{title}");
    // The retired quota view is an invalid request on the socket.
    let retired = call(serde_json::json!({"op": "subscription_quotas"})).await;
    assert_eq!(retired["reply"], "error", "{retired}");
    assert_eq!(retired["code"], "invalid", "{retired}");
    assert!(
        title["text"].as_str().unwrap().contains("Helper Output"),
        "{title}"
    );
    let tldr = call(serde_json::json!({
        "op": "generate", "kind": "tldr", "root": root.path(), "thread_id": thread,
    }))
    .await;
    assert_eq!(tldr["reply"], "generated", "{tldr}");
    let missing = call(serde_json::json!({
        "op": "generate", "kind": "tldr", "root": root.path(), "thread_id": "no-such-thread",
    }))
    .await;
    assert_eq!(missing["code"], "not_found", "{missing}");

    let seed =
        call(serde_json::json!({"op":"btw_seed","thread_id":thread,"question":"why?"})).await;
    assert_eq!(seed["reply"], "text", "{seed}");
    assert!(seed["text"].as_str().unwrap().ends_with("why?"), "{seed}");

    let start = call(serde_json::json!({
        "op": "topic_start", "root": root.path(), "source_thread_id": thread,
    }))
    .await;
    assert_eq!(start["reply"], "topic_start", "{start}");
    assert_eq!(
        start["selection"],
        MOCK_MODEL.to_string() + "@off",
        "{start}"
    );

    fs::write(
        zdx_home.path().join("threads").join("gone-mode.jsonl"),
        format!(
            "{}\n",
            serde_json::json!({"type":"meta","schema_version":1,"ts":"2026-01-01T00:00:00Z","model_override":"mode:gone"})
        ),
    )
    .unwrap();
    let refused = call(serde_json::json!({
        "op": "topic_start", "root": root.path(), "source_thread_id": "gone-mode",
    }))
    .await;
    assert_eq!(refused["code"], "invalid", "{refused}");
    // The CLI twin answers the same, without the service.
    let output = crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .args(["helper", "--file", "-"])
        .write_stdin(
            serde_json::json!({
                "op": "topic_start", "root": root.path(), "source_thread_id": "gone-mode",
                "pick": MOCK_MODEL,
            })
            .to_string(),
        )
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let picked: serde_json::Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(picked["reply"], "topic_start", "{picked}");
    assert!(
        picked["selection"]
            .as_str()
            .unwrap()
            .starts_with(MOCK_MODEL),
        "{picked}"
    );

    // Catalogs: the topic's status card, its picker, the launcher, custom
    // commands, resumable threads, and the chat default-model writer.
    let catalog = |query: serde_json::Value| {
        let call = &call;
        async move {
            let reply = call(query).await;
            assert_eq!(reply["reply"], "catalog", "{reply}");
            reply["body"].clone()
        }
    };
    let status = catalog(serde_json::json!({
        "op": "catalog", "kind": "thread_status", "root": root.path(), "thread_id": thread,
    }))
    .await;
    assert_eq!(status["model"], format!("{MOCK_MODEL}@off"), "{status}");
    assert_eq!(status["model_source"], "topic", "{status}");
    assert!(status["usage"]["output"].as_u64().unwrap() > 0, "{status}");
    assert_eq!(status["orchestrator"], false);
    let topic_picker = catalog(serde_json::json!({
        "op": "catalog", "kind": "picker", "root": root.path(), "scope": "topic",
        "thread_id": thread,
    }))
    .await;
    assert_eq!(topic_picker["overridden"], true, "{topic_picker}");
    assert!(
        topic_picker["models"]
            .as_array()
            .is_some_and(|m| !m.is_empty()),
        "{topic_picker}"
    );
    let launcher = catalog(serde_json::json!({
        "op": "catalog", "kind": "launcher", "root": root.path(), "role": "orchestrator",
    }))
    .await;
    assert!(launcher["default_model"].is_string(), "{launcher}");
    let project_commands = root.path().join(".zdx").join("commands");
    fs::create_dir_all(&project_commands).unwrap();
    fs::write(
        project_commands.join("review.md"),
        "---\ndescription: Review the diff\n---\nReview the current diff.",
    )
    .unwrap();
    let commands = catalog(serde_json::json!({
        "op": "catalog", "kind": "custom_commands", "root": root.path(), "native": ["model"],
    }))
    .await;
    assert_eq!(commands["commands"][0]["name"], "review", "{commands}");
    assert_eq!(commands["commands"][0]["source"], "project");
    let resumable = catalog(serde_json::json!({
        "op": "catalog", "kind": "resumable", "root": root.path(),
    }))
    .await;
    assert!(resumable["threads"].is_array(), "{resumable}");
    let set = call(serde_json::json!({
        "op": "set_chat_model", "root": root.path(), "model": "mode:gone",
    }))
    .await;
    assert_eq!(set["code"], "invalid", "{set}");
    let set = call(serde_json::json!({
        "op": "set_chat_model", "root": root.path(), "model": MOCK_MODEL,
    }))
    .await;
    assert_eq!(set["reply"], "chat_model", "{set}");
    service.kill().await.ok();
}

/// The text of a request's last message: its text blocks joined.
fn last_message_text(body: &serde_json::Value) -> String {
    let last = &body["messages"].as_array().unwrap().last().unwrap()["content"];
    match last {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// The output of tool call `id` when the request's last message answers it.
fn last_tool_result(body: &serde_json::Value, id: &str) -> Option<serde_json::Value> {
    let blocks = body["messages"].as_array()?.last()?["content"].as_array()?;
    let block = blocks
        .iter()
        .find(|block| block["type"] == "tool_result" && block["tool_use_id"] == id)?;
    let text = match &block["content"] {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect::<String>(),
        _ => return None,
    };
    serde_json::from_str(&text).ok()
}

/// The id of the worker whose `[worker update]` in `text` holds `marker`.
fn updated_worker(text: &str, marker: &str) -> Option<String> {
    text.split("[worker update] Worker thread `")
        .skip(1)
        .find(|update| update.contains(marker))
        .and_then(|update| update.split('`').next())
        .map(str::to_string)
}

fn tool_names(body: &serde_json::Value) -> Vec<String> {
    body["tools"]
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .map(|tool| tool["name"].as_str().unwrap_or_default().to_lowercase())
                .collect()
        })
        .unwrap_or_default()
}

/// Runs `zdx engine send --wait` on the orchestrator thread until it settles.
fn send_and_settle(zdx_home: &TempDir, root: &TempDir, thread: &str, text: &str, create: bool) {
    let mut cmd = crate::fixtures::zdx_cmd();
    cmd.env("ZDX_HOME", zdx_home.path())
        .args(["--root", root.path().to_str().unwrap()])
        .args(["engine", "send", "--thread", thread, "-p", text, "--wait"]);
    if create {
        cmd.args(["--model", MOCK_MODEL]);
    }
    let output = cmd
        .timeout(Duration::from_mins(3))
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let stdout = String::from_utf8(output).unwrap();
    assert!(
        stdout.lines().last().unwrap().contains("\"settled\""),
        "{stdout}"
    );
}

/// What the mock provider of the specialist-worker test has seen: every
/// request, the HTML worker it was told about, and whether it asked for the
/// revision yet.
#[derive(Default)]
struct Seen {
    bodies: Vec<serde_json::Value>,
    html_worker: Option<String>,
    revised: bool,
}

/// Specialist workers through the engine service, end to end: the
/// orchestrator sees every subagent it can start, and its `Create_Thread`
/// starts the HTML specialist (its root's model), Oracle (on the explicit
/// model, not its own), and a general worker, and refuses an unknown
/// profile. Each worker's model request carries its role, tools, and model.
/// A follow-up, and another after the service restarts (the worker is
/// re-attached), run as the same specialist with its history. The worker
/// updates keep their wording, and a long answer's cut notice leaves the
/// rest to the orchestrator's choice.
#[allow(clippy::too_many_lines)] // one flow checked end to end
#[tokio::test]
async fn test_specialist_workers_keep_their_role_across_follow_ups_and_restarts() {
    let Some(go) = crate::fixtures::engine_service_bin() else {
        return;
    };
    let zdx_home = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    let worker_root = TempDir::new().unwrap();
    let worker_root_path = worker_root.path().canonicalize().unwrap();
    // Worker results wait for the orchestrator's turn instead of steering
    // into it, so each turn's requests are predictable.
    fs::write(
        zdx_home.path().join("config.toml"),
        "model = \"anthropic:claude-haiku-5-5\"\n\n[workers]\nupdate_delivery = \"queue\"\n",
    )
    .unwrap();

    let seen: Arc<Mutex<Seen>> = Arc::new(Mutex::new(Seen::default()));
    let state = Arc::clone(&seen);
    let worker_root_json = serde_json::json!(worker_root_path);
    let long_answer = format!("ORACLE-START {} ORACLE-END", "x".repeat(9000));
    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(move |req: &Request| {
            let body: serde_json::Value = req.body_json().unwrap();
            let mut seen = state.lock().unwrap();
            seen.bodies.push(body.clone());
            let system = body["system"].to_string();
            let text = last_message_text(&body);
            let create = |id: &str, input: serde_json::Value| {
                let mut input = input;
                input["root"] = worker_root_json.clone();
                sse_response(&crate::fixtures::tool_use_sse(
                    id,
                    "Create_Thread",
                    &input.to_string(),
                ))
            };
            let send = |id: &str, thread: &str, message: &str| {
                sse_response(&crate::fixtures::tool_use_sse(
                    id,
                    "Send_Thread_Message",
                    &serde_json::json!({"thread_id": thread, "message": message}).to_string(),
                ))
            };
            if system.contains("ZDX Orchestrator") {
                if let Some(result) = last_tool_result(&body, "toolu_html") {
                    seen.html_worker = result["data"]["thread_id"].as_str().map(str::to_string);
                    return create(
                        "toolu_oracle",
                        serde_json::json!({"prompt": "ORACLE-TASK", "subagent": "oracle", "model": MOCK_MODEL}),
                    );
                }
                if last_tool_result(&body, "toolu_oracle").is_some() {
                    return create(
                        "toolu_unknown",
                        serde_json::json!({"prompt": "NOPE-TASK", "subagent": "no-such-specialist"}),
                    );
                }
                if last_tool_result(&body, "toolu_unknown").is_some() {
                    return create("toolu_plain", serde_json::json!({"prompt": "PLAIN-TASK"}));
                }
                for (id, answer) in [
                    ("toolu_plain", "STARTED"),
                    ("toolu_rev", "SENT"),
                    ("toolu_rev2", "SENT-AGAIN"),
                ] {
                    if last_tool_result(&body, id).is_some() {
                        return sse_response(&text_sse(answer));
                    }
                }
                if text.contains("start the specialists") {
                    return create(
                        "toolu_html",
                        serde_json::json!({"prompt": "HTML-TASK", "subagent": "html-artifact-specialist"}),
                    );
                }
                if text.contains("revise it again") {
                    let html = seen.html_worker.clone().unwrap_or_default();
                    return send("toolu_rev2", &html, "SECOND-REVISION");
                }
                if !seen.revised
                    && let Some(html) = updated_worker(&text, "HTML-DONE-1")
                {
                    seen.revised = true;
                    return send("toolu_rev", &html, "REVISION-TASK");
                }
                return sse_response(&text_sse("UPDATE-OK"));
            }
            let answer = if system.contains("HTML Artifact Specialist") {
                if text.contains("SECOND-REVISION") {
                    "HTML-DONE-3".to_string()
                } else if text.contains("REVISION-TASK") {
                    "HTML-DONE-2".to_string()
                } else {
                    "HTML-DONE-1".to_string()
                }
            } else if system.contains("You are Oracle") {
                long_answer.clone()
            } else if text.contains("PLAIN-TASK") {
                "PLAIN-DONE".to_string()
            } else {
                "OK".to_string()
            };
            sse_response(&text_sse(&answer))
        })
        .mount(&mock_server)
        .await;

    let orchestrator = "spec-orch";
    let mut service = start_service(&go, &zdx_home, &root, &mock_server).await;
    send_and_settle(
        &zdx_home,
        &root,
        orchestrator,
        "start the specialists",
        true,
    );

    let bodies = seen.lock().unwrap().bodies.clone();
    let orchestrator_bodies: Vec<&serde_json::Value> = bodies
        .iter()
        .filter(|body| body["system"].to_string().contains("ZDX Orchestrator"))
        .collect();
    let html: Vec<&serde_json::Value> = bodies
        .iter()
        .filter(|body| {
            body["system"]
                .to_string()
                .contains("HTML Artifact Specialist")
        })
        .collect();
    let oracle: Vec<&serde_json::Value> = bodies
        .iter()
        .filter(|body| body["system"].to_string().contains("You are Oracle"))
        .collect();
    let plain: Vec<&serde_json::Value> = bodies
        .iter()
        .filter(|body| last_message_text(body).contains("PLAIN-TASK"))
        .collect();
    assert_eq!((html.len(), oracle.len(), plain.len()), (2, 1, 1));

    // The orchestrator sees what it can start, names and descriptions only,
    // and `Create_Thread` takes `subagent`; it still has no subagent call.
    let first = orchestrator_bodies[0];
    let first_text = first["messages"].to_string();
    assert!(first_text.contains("# Worker Subagents"), "{first_text}");
    for name in ["explorer", "oracle", "html-artifact-specialist"] {
        assert!(first_text.contains(&format!("- `{name}` — ")), "{name}");
    }
    assert!(!first_text.contains("You are Oracle"));
    let create = first["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "Create_Thread")
        .unwrap();
    assert!(create["input_schema"]["properties"]["subagent"].is_object());
    assert!(!tool_names(first).contains(&"invoke_subagent".to_string()));

    // Each created worker's result names its subagent; the unknown one is
    // refused and creates nothing.
    let result_of = |id: &str| {
        bodies
            .iter()
            .find_map(|body| last_tool_result(body, id))
            .unwrap_or_else(|| panic!("no result for {id}"))
    };
    let html_result = result_of("toolu_html");
    assert_eq!(html_result["data"]["subagent"], "html-artifact-specialist");
    assert_eq!(
        html_result["data"]["worker"]["subagent"],
        "html-artifact-specialist"
    );
    let html_id = html_result["data"]["thread_id"]
        .as_str()
        .unwrap()
        .to_string();
    let oracle_result = result_of("toolu_oracle");
    assert_eq!(oracle_result["data"]["subagent"], "oracle");
    let oracle_id = oracle_result["data"]["thread_id"]
        .as_str()
        .unwrap()
        .to_string();
    let unknown = result_of("toolu_unknown");
    assert_eq!(unknown["ok"], false, "{unknown}");
    assert!(
        unknown.to_string().contains("unknown_subagent"),
        "{unknown}"
    );
    let plain_result = result_of("toolu_plain");
    assert!(plain_result["data"]["subagent"].is_null(), "{plain_result}");
    let workers: Vec<String> = fs::read_dir(zdx_home.path().join("threads"))
        .unwrap()
        .filter_map(|entry| {
            let name = entry.unwrap().file_name().into_string().unwrap();
            let id = name.strip_suffix(".jsonl")?.to_string();
            let meta = fs::read_to_string(zdx_home.path().join("threads").join(&name)).ok()?;
            meta.lines()
                .next()?
                .contains(&format!("\"parent_thread_id\":\"{orchestrator}\""))
                .then_some(id)
        })
        .collect();
    assert_eq!(workers.len(), 3, "{workers:?}");

    // The HTML specialist: its prompt under the project rules and the
    // worker layer, exactly its own tools, the root's model (it names none).
    let worker_layer = "This thread is a worker of the ZDX orchestrator";
    for body in &html {
        let system = body["system"].to_string();
        assert!(system.contains(worker_layer));
        assert!(system.contains("# Skill: html-artifacts"));
        let tools = tool_names(body);
        for tool in ["read", "write", "edit", "bash", "read_thread"] {
            assert!(tools.contains(&tool.to_string()), "{tools:?}");
        }
        for tool in ["create_thread", "invoke_subagent", "apply_patch", "skill"] {
            assert!(!tools.contains(&tool.to_string()), "{tools:?}");
        }
        assert_eq!(body["model"], "claude-haiku-5-5");
    }
    // The follow-up ran in the same thread, with its first turn.
    assert!(last_message_text(html[1]).contains("REVISION-TASK"));
    assert!(html[1]["messages"].to_string().contains("HTML-DONE-1"));

    // Oracle on the explicit model, read-only.
    let tools = tool_names(oracle[0]);
    assert!(tools.contains(&"read".to_string()));
    assert!(!tools.contains(&"bash".to_string()) && !tools.contains(&"write".to_string()));
    assert_eq!(oracle[0]["model"], "claude-sonnet-5");

    // The general worker is unchanged.
    let tools = tool_names(plain[0]);
    assert!(tools.contains(&"bash".to_string()) && tools.contains(&"edit".to_string()));
    assert!(!plain[0]["system"].to_string().contains("Specialist"));

    // Updates keep their wording; a long answer is cut with a notice that
    // leaves reading the rest to the orchestrator.
    let updates: String = orchestrator_bodies
        .iter()
        .map(|body| last_message_text(body))
        .filter(|text| text.contains("[worker update]"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(updates.contains(&format!(
        "[worker update] Worker thread `{html_id}` finished a turn with status: completed.\n\nFinal message:\nHTML-DONE-1\n"
    )));
    assert!(updates.contains(&format!(
        "[worker update] Worker thread `{oracle_id}` finished a turn with status: completed."
    )));
    assert!(
        updates.contains("[truncated: showing the first 8000 of"),
        "{updates}"
    );
    assert!(
        updates.contains("If you need the exact rest, use Read on that file with offset 1.]"),
        "{updates}"
    );
    assert!(!updates.contains("ORACLE-END"));
    let spill = updates
        .split("The exact full text is in `")
        .nth(1)
        .and_then(|rest| rest.split('`').next())
        .unwrap()
        .to_string();
    assert!(fs::read_to_string(&spill).unwrap().ends_with("ORACLE-END"));
    let _ = fs::remove_file(&spill);

    // After a restart the worker is not managed: a follow-up re-attaches it,
    // and it still runs as the HTML specialist, with its history.
    service.kill().await.unwrap();
    let _ = service.wait().await;
    let mut service = start_service(&go, &zdx_home, &root, &mock_server).await;
    send_and_settle(&zdx_home, &root, orchestrator, "revise it again", false);
    let bodies = seen.lock().unwrap().bodies.clone();
    let html: Vec<&serde_json::Value> = bodies
        .iter()
        .filter(|body| {
            body["system"]
                .to_string()
                .contains("HTML Artifact Specialist")
        })
        .collect();
    assert_eq!(html.len(), 3);
    let resumed = html[2];
    assert!(last_message_text(resumed).contains("SECOND-REVISION"));
    assert!(resumed["messages"].to_string().contains("HTML-DONE-2"));
    assert!(resumed["system"].to_string().contains(worker_layer));
    assert!(!tool_names(resumed).contains(&"create_thread".to_string()));
    assert_eq!(resumed["model"], "claude-haiku-5-5");
    let reattached = bodies
        .iter()
        .find_map(|body| last_tool_result(body, "toolu_rev2"))
        .unwrap();
    assert_eq!(reattached["data"]["worker"]["thread_id"], html_id.as_str());
    assert_eq!(
        reattached["data"]["worker"]["subagent"],
        "html-artifact-specialist"
    );
    service.kill().await.ok();
}

/// Writes a worker thread's meta line in `zdx_home`: rooted at `root`,
/// owned by an orchestrator, running as `subagent` when given.
fn write_worker_thread(zdx_home: &TempDir, root: &TempDir, id: &str, subagent: Option<&str>) {
    let threads = zdx_home.path().join("threads");
    fs::create_dir_all(&threads).unwrap();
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
    fs::write(threads.join(format!("{id}.jsonl")), format!("{meta}\n")).unwrap();
}

/// One chat submit (the chat TUI's: `ordinary`, `chat`) on the engine
/// socket, followed until its turn ends; the lines it got.
async fn chat_submit(zdx_home: &TempDir, root: &TempDir, thread: &str, text: &str) -> Vec<String> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let socket = zdx_home.path().join("run").join("engine.sock");
    let stream = tokio::net::UnixStream::connect(&socket).await.unwrap();
    let (read, mut write) = stream.into_split();
    let submit = serde_json::json!({
        "op": "submit", "thread_id": thread, "root": root.path().canonicalize().unwrap(),
        "ordinary": true, "chat": true, "text": text, "images": [],
        "follow": "turn", "delivery": "queue",
    });
    write
        .write_all(format!("{submit}\n").as_bytes())
        .await
        .unwrap();
    let mut lines = BufReader::new(read).lines();
    let mut seen = Vec::new();
    loop {
        let line = tokio::time::timeout(Duration::from_mins(1), lines.next_line())
            .await
            .expect("no chat turn reply")
            .unwrap()
            .expect("the service closed the chat submit");
        let ended = line.contains(r#""type":"turn_ended""#) || line.contains(r#""reply":"error""#);
        seen.push(line);
        if ended {
            return seen;
        }
    }
}

/// A chat turn (the chat TUI resuming a thread) on a specialist worker
/// thread runs as its subagent: the profile's prompt under the project
/// rules and the chat layer (not the worker layer), exactly its tools, its
/// model, and a status that names that model. A general worker thread's
/// chat turn stays the ordinary chat agent. A specialist thread whose
/// profile no longer resolves fails its turn before any model request
/// instead of running as the ordinary agent.
#[allow(clippy::too_many_lines)] // one flow checked end to end
#[tokio::test]
async fn test_chat_turn_on_a_specialist_worker_keeps_its_role() {
    let Some(go) = crate::fixtures::engine_service_bin() else {
        return;
    };
    let zdx_home = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    fs::write(root.path().join("AGENTS.md"), "PROJECT-RULE-MARKER\n").unwrap();
    fs::write(
        zdx_home.path().join("config.toml"),
        "model = \"anthropic:claude-haiku-5-5\"\n",
    )
    .unwrap();
    fs::create_dir_all(zdx_home.path().join("subagents")).unwrap();
    fs::write(
        zdx_home.path().join("subagents/reviewer.md"),
        "---\nname: reviewer\ndescription: Reviews one change.\nmodel: anthropic:claude-opus-5-5\ntools:\n  - read\n  - grep\n---\nYou are the Test Reviewer.\n",
    )
    .unwrap();
    write_worker_thread(&zdx_home, &root, "worker-spec", Some("reviewer"));
    write_worker_thread(&zdx_home, &root, "worker-plain", None);
    write_worker_thread(&zdx_home, &root, "worker-gone", Some("gone"));

    let bodies: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&bodies);
    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(move |req: &Request| {
            let mut bodies = seen.lock().unwrap();
            bodies.push(req.body_json().unwrap());
            sse_response(&text_sse(&format!("CHAT-DONE-{}", bodies.len())))
        })
        .mount(&mock_server)
        .await;
    let mut service = start_service(&go, &zdx_home, &root, &mock_server).await;

    for thread in ["worker-spec", "worker-plain"] {
        let lines = chat_submit(&zdx_home, &root, thread, "CHAT-PROMPT").await;
        assert!(
            lines.iter().any(|line| line.contains("CHAT-DONE-")),
            "{thread}: {lines:?}"
        );
    }
    let gone = chat_submit(&zdx_home, &root, "worker-gone", "CHAT-PROMPT").await;
    let gone = gone.join("\n");
    assert!(gone.contains("Subagent 'gone' not found"), "{gone}");

    let bodies = bodies.lock().unwrap().clone();
    assert_eq!(bodies.len(), 2, "the broken specialist asked the model");
    let (spec, plain) = (&bodies[0], &bodies[1]);
    let system = spec["system"].to_string();
    assert!(system.contains("You are the Test Reviewer."), "{system}");
    assert!(system.contains("PROJECT-RULE-MARKER"));
    assert!(system.contains("ZDX terminal chat"));
    assert!(!system.contains("This thread is a worker of the ZDX orchestrator"));
    let mut tools = tool_names(spec);
    tools.sort();
    assert_eq!(tools, ["grep", "read"]);
    assert_eq!(spec["model"], "claude-opus-5-5");

    let system = plain["system"].to_string();
    assert!(!system.contains("Test Reviewer"));
    assert!(system.contains("ZDX terminal chat"));
    let tools = tool_names(plain);
    assert!(tools.contains(&"bash".to_string()) && tools.contains(&"edit".to_string()));
    assert_eq!(plain["model"], "claude-haiku-5-5");

    // The status the chat TUI shows names the model that runs.
    let socket = zdx_home.path().join("run").join("engine.sock");
    let status = |thread: &str| {
        let socket = socket.clone();
        let request = serde_json::json!({
            "op": "catalog", "kind": "thread_status",
            "root": root.path(), "thread_id": thread,
        });
        async move {
            use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
            let stream = tokio::net::UnixStream::connect(&socket).await.unwrap();
            let (read, mut write) = stream.into_split();
            write
                .write_all(format!("{request}\n").as_bytes())
                .await
                .unwrap();
            let line = BufReader::new(read)
                .lines()
                .next_line()
                .await
                .unwrap()
                .unwrap();
            let reply: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(reply["reply"], "catalog", "{reply}");
            reply["body"].clone()
        }
    };
    let spec_status = status("worker-spec").await;
    let model = spec_status["model"].as_str().unwrap_or_default();
    assert!(
        model.starts_with("anthropic:claude-opus-5-5"),
        "{spec_status}"
    );
    assert!(spec_status["refused"].is_null(), "{spec_status}");
    let plain_status = status("worker-plain").await;
    let model = plain_status["model"].as_str().unwrap_or_default();
    assert!(
        model.starts_with("anthropic:claude-haiku-5-5"),
        "{plain_status}"
    );
    let gone_status = status("worker-gone").await;
    assert!(
        gone_status["refused"]
            .as_str()
            .unwrap_or_default()
            .contains("'gone'"),
        "{gone_status}"
    );
    service.kill().await.ok();
}

/// Through the engine service and real worker plumbing: a `Create_Thread`
/// with an empty `subagent` starts a general worker, which runs with the
/// general tools and reports back. An orchestrator that then keeps sending
/// a refused `subagent` with a new prompt and title each time is stopped at
/// the third identical refusal: the turn fails with a message that names the
/// tool and its error, and no fourth call is made.
#[allow(clippy::too_many_lines)] // one flow checked end to end
#[tokio::test]
async fn test_blank_subagent_starts_a_general_worker_and_a_refusal_loop_fails() {
    let Some(go) = crate::fixtures::engine_service_bin() else {
        return;
    };
    let zdx_home = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    let worker_root = TempDir::new().unwrap();
    let worker_root_json = serde_json::json!(worker_root.path().canonicalize().unwrap());
    fs::write(
        zdx_home.path().join("config.toml"),
        "model = \"anthropic:claude-haiku-5-5\"\n\n[workers]\nupdate_delivery = \"queue\"\n",
    )
    .unwrap();

    let bodies: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
    let state = Arc::clone(&bodies);
    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(move |req: &Request| {
            let body: serde_json::Value = req.body_json().unwrap();
            state.lock().unwrap().push(body.clone());
            let text = last_message_text(&body);
            let create = |id: &str, mut input: serde_json::Value| {
                input["root"] = worker_root_json.clone();
                sse_response(&crate::fixtures::tool_use_sse(
                    id,
                    "Create_Thread",
                    &input.to_string(),
                ))
            };
            if !body["system"].to_string().contains("ZDX Orchestrator") {
                let answer = if text.contains("BLANK-TASK") {
                    "BLANK-DONE"
                } else {
                    "OK"
                };
                return sse_response(&text_sse(answer));
            }
            if last_tool_result(&body, "toolu_blank").is_some() {
                return sse_response(&text_sse("STARTED"));
            }
            for attempt in 0..5 {
                if last_tool_result(&body, &format!("toolu_bad{attempt}")).is_some() {
                    let next = attempt + 1;
                    return create(
                        &format!("toolu_bad{next}"),
                        serde_json::json!({
                            "prompt": format!("BAD-TASK rewrite {next}"),
                            "title": format!("Bad {next}"),
                            "subagent": "general",
                        }),
                    );
                }
            }
            if text.contains("start a blank worker") {
                return create(
                    "toolu_blank",
                    serde_json::json!({"prompt": "BLANK-TASK", "title": "Blank", "subagent": ""}),
                );
            }
            if text.contains("loop on a bad subagent") {
                return create(
                    "toolu_bad0",
                    serde_json::json!({"prompt": "BAD-TASK", "title": "Bad 0", "subagent": "general"}),
                );
            }
            sse_response(&text_sse("UPDATE-OK"))
        })
        .mount(&mock_server)
        .await;

    let orchestrator = "blank-orch";
    let mut service = start_service(&go, &zdx_home, &root, &mock_server).await;
    send_and_settle(&zdx_home, &root, orchestrator, "start a blank worker", true);

    let seen = bodies.lock().unwrap().clone();
    let blank = seen
        .iter()
        .find_map(|body| last_tool_result(body, "toolu_blank"))
        .expect("Create_Thread result");
    assert_eq!(blank["ok"], true, "{blank}");
    assert!(blank["data"]["subagent"].is_null(), "{blank}");
    assert!(blank["data"]["worker"]["subagent"].is_null(), "{blank}");
    let worker_requests: Vec<&serde_json::Value> = seen
        .iter()
        .filter(|body| last_message_text(body).contains("BLANK-TASK"))
        .collect();
    assert_eq!(worker_requests.len(), 1);
    let worker_tools = tool_names(worker_requests[0]);
    assert!(
        worker_tools.contains(&"bash".to_string()),
        "{worker_tools:?}"
    );
    assert!(
        !worker_requests[0]["system"]
            .to_string()
            .contains("You are Oracle")
    );
    assert!(
        seen.iter()
            .any(|body| last_message_text(body).contains("BLANK-DONE")),
        "the worker's update reached the orchestrator"
    );

    let output = crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .args(["--root", root.path().to_str().unwrap()])
        .args([
            "engine",
            "send",
            "--thread",
            orchestrator,
            "-p",
            "loop on a bad subagent",
            "--wait",
        ])
        .timeout(Duration::from_mins(3))
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let failed = stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|line| {
            line["event"]["event"]["type"] == "turn_finished"
                && line["event"]["event"]["status"]
                    .to_string()
                    .contains("failed")
        })
        .unwrap_or_else(|| panic!("no failed turn in {stdout}"));
    let status = failed["event"]["event"]["status"].to_string();
    assert!(
        status.contains("Stopped: the model kept calling create_thread"),
        "{status}"
    );
    assert!(status.contains("unknown_subagent"), "{status}");
    assert!(
        status.contains("output_loop=tool_input_refused"),
        "{status}"
    );

    // The first two refusals went back to the model; the third ended the
    // turn before another model request.
    let seen = bodies.lock().unwrap().clone();
    let answered = |id: &str| seen.iter().find_map(|body| last_tool_result(body, id));
    for id in ["toolu_bad0", "toolu_bad1"] {
        let refused = answered(id).unwrap_or_else(|| panic!("{id} was not answered"));
        assert_eq!(refused["error"]["code"], "unknown_subagent", "{refused}");
    }
    assert!(
        answered("toolu_bad2").is_none(),
        "a fourth call was requested"
    );
    let workers = fs::read_dir(zdx_home.path().join("threads"))
        .unwrap()
        .filter(|entry| {
            let path = entry.as_ref().unwrap().path();
            fs::read_to_string(path).is_ok_and(|text| {
                text.lines().next().is_some_and(|meta| {
                    meta.contains(&format!("\"parent_thread_id\":\"{orchestrator}\""))
                })
            })
        })
        .count();
    assert_eq!(workers, 1, "only the blank-subagent worker was created");
    service.kill().await.ok();
}
