//! Two orchestrators linked by `/handoff`, through the real Go coordinator
//! and Rust runner: one queues a message for the other
//! (`Send_Orchestrator_Message`), and the receiving turn's attempt to send
//! one back is refused (no loop). The model is a mock; nothing is posted
//! to Telegram.

use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request};

use crate::fixtures::{MOCK_MODEL, sse_response, text_sse, tool_use_sse};

const SOURCE: &str = "telegram--1001234567890-topic-10";
const CHILD: &str = "telegram--1001234567890-topic-20";

/// Writes a thread's metadata as a coordinator does (`update_thread`).
fn update_thread(home: &Path, root: &Path, line: &Value) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_zdx"))
        .env("ZDX_HOME", home)
        .current_dir(root)
        .args(["--root", root.to_str().unwrap()])
        .args(["engine", "thread-op", "--protocol", "2", "--worker-exec"])
        .arg(zdx_engine::orchestration::coordinator_ops::WORKER_EXEC.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "{line}").unwrap();
    let out = child.wait_with_output().unwrap();
    let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(reply["reply"], "thread_updated", "{reply}");
}

/// The text of a request's last message, and whether it is a tool result.
fn last_message(body: &Value) -> (String, bool) {
    let last = body["messages"]
        .as_array()
        .and_then(|m| m.last())
        .cloned()
        .unwrap_or_default();
    let blocks = last["content"].as_array().cloned().unwrap_or_default();
    let tool_result = blocks.iter().any(|b| b["type"] == "tool_result");
    (last["content"].to_string(), tool_result)
}

fn lines(stdout: &[u8]) -> Vec<Value> {
    String::from_utf8_lossy(stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|err| panic!("{line}: {err}")))
        .collect()
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // one flow, checked end to end
async fn test_a_handoff_peer_gets_the_message_and_cannot_answer_back() {
    let Some(go) = crate::fixtures::engine_service_bin() else {
        return;
    };
    let home = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    for (id, from) in [(SOURCE, None), (CHILD, Some(SOURCE))] {
        let mut line = json!({"op": "update_thread", "thread_id": id, "root": root.path(),
            "persistent_profile": "orchestrator", "model": MOCK_MODEL});
        if let Some(from) = from {
            line["handoff_from"] = json!(from);
        }
        update_thread(home.path(), root.path(), &line);
    }

    // The mock model: the source sends to its handoff child; the child's
    // own message waits a moment (so the peer message queues behind it);
    // the child's peer turn tries to send back. Tool results are recorded.
    let mock = MockServer::start().await;
    let child_busy = Arc::new(AtomicBool::new(false));
    let results: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let peers_notes: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    {
        let child_busy = Arc::clone(&child_busy);
        let results = Arc::clone(&results);
        let peers_notes = Arc::clone(&peers_notes);
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .respond_with(move |req: &Request| {
                let body: Value = req.body_json().unwrap_or_default();
                let (text, tool_result) = last_message(&body);
                if tool_result {
                    results.lock().unwrap().push(text.clone());
                    let answer = if text.contains("peer_loop") {
                        "CHILD-REFUSED-BACK"
                    } else {
                        "SOURCE-DONE"
                    };
                    return sse_response(&text_sse(answer));
                }
                if text.contains("orchestrator_peers") {
                    peers_notes.lock().unwrap().push(text.clone());
                }
                if text.contains("CHILD-USER") {
                    return sse_response(&text_sse("CHILD-USER-DONE"))
                        .set_delay(Duration::from_secs(1));
                }
                if text.contains("CHILD-SECOND") {
                    child_busy.store(true, Ordering::SeqCst);
                    return sse_response(&text_sse("CHILD-SECOND-DONE"))
                        .set_delay(Duration::from_secs(3));
                }
                if text.contains("[Message from orchestrator thread") {
                    let input = json!({"thread_id": SOURCE, "message": "ANSWER-BACK"}).to_string();
                    return sse_response(&tool_use_sse(
                        "toolu_back",
                        "Send_Orchestrator_Message",
                        &input,
                    ));
                }
                if text.contains("SEND-PEER") {
                    let input = json!({"thread_id": CHILD, "message": "PEER-HELLO"}).to_string();
                    return sse_response(&tool_use_sse(
                        "toolu_peer",
                        "Send_Orchestrator_Message",
                        &input,
                    ));
                }
                sse_response(&text_sse("OTHER"))
            })
            .mount(&mock)
            .await;
    }
    let mut service = crate::fixtures::start_engine_service(&go, home.path(), root.path(), |cmd| {
        cmd.env("HOME", home.path())
            .env("ANTHROPIC_API_KEY", "test-api-key")
            .env("ANTHROPIC_BASE_URL", mock.uri());
    })
    .await;
    let send = |thread: &str, text: &str| {
        let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_zdx"));
        cmd.env("ZDX_HOME", home.path())
            .args(["--root", root.path().to_str().unwrap()])
            .args(["engine", "send", "--thread", thread, "-p", text])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        cmd
    };

    // The child is busy with its own messages, the first followed by
    // `--wait` until the thread settles: once that turn ends the follower
    // reads the thread's events, the peer message's included.
    let child_follow = send(CHILD, "CHILD-USER").arg("--wait").spawn().unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let second = send(CHILD, "CHILD-SECOND").output().await.unwrap();
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    for _ in 0..200 {
        if child_busy.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        child_busy.load(Ordering::SeqCst),
        "the child's second turn started"
    );

    let source = tokio::time::timeout(
        Duration::from_mins(1),
        send(SOURCE, "SEND-PEER").arg("--wait").output(),
    )
    .await
    .expect("the source settles")
    .unwrap();
    assert!(
        source.status.success(),
        "{}",
        String::from_utf8_lossy(&source.stderr)
    );
    let source_lines = lines(&source.stdout);
    let ended = source_lines
        .iter()
        .find(|l| l["event"]["type"] == "turn_ended")
        .expect("turn_ended");
    assert_eq!(
        ended["event"]["peer_messages"],
        json!([{"thread_id": CHILD, "title": null, "url": "https://t.me/c/1234567890/20"}]),
        "the receipt reaches the CLI"
    );

    let child = tokio::time::timeout(Duration::from_mins(1), child_follow.wait_with_output())
        .await
        .expect("the child settles")
        .unwrap();
    assert!(
        child.status.success(),
        "{}",
        String::from_utf8_lossy(&child.stderr)
    );
    let child_lines = lines(&child.stdout);
    let types: Vec<&str> = child_lines
        .iter()
        .filter_map(|l| l["event"]["type"].as_str())
        .collect();
    let notice = child_lines
        .iter()
        .position(|l| l["event"]["type"] == "peer_message")
        .expect("the follower decodes the peer event");
    assert_eq!(
        child_lines[notice]["event"]["peer"]["message"],
        "PEER-HELLO"
    );
    assert_eq!(
        child_lines[notice]["event"]["peer"]["source_thread_id"],
        SOURCE
    );
    assert_eq!(
        child_lines[notice]["event"]["peer"]["source_url"],
        "https://t.me/c/1234567890/10"
    );
    assert!(
        child_lines[notice..]
            .iter()
            .any(|l| l["event"]["type"] == "turn_started" && l["event"]["kind"] == "peer_message"),
        "{types:?}"
    );
    assert_eq!(types.last(), Some(&"settled"), "{types:?}");

    // Delivered once, read as another orchestrator's message; the answer
    // back was refused, and the source never got a turn from it.
    let transcript = |id: &str| {
        std::fs::read_to_string(home.path().join("threads").join(format!("{id}.jsonl"))).unwrap()
    };
    let child_file = transcript(CHILD);
    assert_eq!(child_file.matches("PEER-HELLO").count(), 1, "{child_file}");
    assert!(child_file.contains("[Message from orchestrator thread"));
    assert!(child_file.contains("CHILD-REFUSED-BACK"));
    let results = results.lock().unwrap().clone();
    assert!(
        results
            .iter()
            .any(|r| r.contains("\\\"status\\\":\\\"queued\\\"")),
        "{results:?}"
    );
    assert!(
        results.iter().any(|r| r.contains("peer_loop")),
        "{results:?}"
    );
    let source_file = transcript(SOURCE);
    assert!(!source_file.contains("ANSWER-BACK"), "{source_file}");
    assert!(!source_file.contains("[Message from orchestrator thread"));
    // Each saw the other through the handoff link.
    let notes = peers_notes.lock().unwrap().clone();
    assert!(notes.iter().any(|n| n.contains(CHILD)), "{notes:?}");

    service.kill().await.unwrap();
}
