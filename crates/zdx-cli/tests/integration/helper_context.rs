//! What the helper runs send to the model: `Read_Thread` and `/tldr` get
//! their rules, the goal, and the transcript only; `/handoff` and
//! `/prompt-builder` also get the names of the subagents and skills a run at
//! their root can use. No helper gets instruction files (global, home,
//! ancestor, root, or nested), the memory index, or skill bodies, while a
//! normal run at the same root still gets its guidance.
//!
//! Every request goes to one mock provider; helper requests are told apart
//! by their template's first line.

use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request};

use crate::fixtures::{MOCK_MODEL, sse_response, text_sse, tool_use_sse};

const SOURCE_THREAD: &str = "source-thread";
const TRANSCRIPT_SENTINEL: &str = "TRANSCRIPT-SENTINEL";
const GOAL_SENTINEL: &str = "GOAL-SENTINEL";
const CALL_READ_THREAD: &str = "CALL-READ-THREAD";
const HELPER_ANSWER: &str = "HELPER-ANSWER";

/// Text that must never reach a helper run.
const LEAKS: [&str; 8] = [
    "GLOBAL-RULE-SENTINEL",
    "HOME-RULE-SENTINEL",
    "ANCESTOR-RULE-SENTINEL",
    "ROOT-RULE-SENTINEL",
    "NESTED-GUIDE-SENTINEL",
    "MEMORY-INDEX-SENTINEL",
    "SKILL-BODY-SENTINEL",
    "AGENT-BODY-SENTINEL",
];

fn can_bind_localhost() -> bool {
    std::net::TcpListener::bind("127.0.0.1:0").is_ok()
}

fn write(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

struct Fixture {
    _dir: TempDir,
    zdx_home: PathBuf,
    user_home: PathBuf,
    root: PathBuf,
}

/// A Git project under `HOME`, so the home and ancestor guides apply to it,
/// with a large unrelated nested guide, a project skill and subagent, a
/// memory index, and a saved source thread rooted there.
fn fixture() -> Fixture {
    let dir = TempDir::new().unwrap();
    let zdx_home = dir.path().join("zdx-home");
    let user_home = dir.path().join("home");
    let root = user_home.join("projects").join("app");
    fs::create_dir_all(&root).unwrap();
    let git = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&root)
        .status()
        .unwrap();
    assert!(git.success());

    let mut config = format!("model = \"{MOCK_MODEL}\"\n");
    for role in [
        "title_model",
        "tldr_model",
        "handoff_model",
        "prompt_builder_model",
        "read_thread_model",
    ] {
        let _ = writeln!(config, "{role} = \"{MOCK_MODEL}\"");
    }
    write(&zdx_home.join("config.toml"), &config);
    write(&zdx_home.join("AGENTS.md"), "GLOBAL-RULE-SENTINEL");
    write(
        &zdx_home.join("memory/Notes/MEMORY.md"),
        "MEMORY-INDEX-SENTINEL",
    );
    write(&user_home.join("AGENTS.md"), "HOME-RULE-SENTINEL");
    write(
        &user_home.join("projects/AGENTS.md"),
        "ANCESTOR-RULE-SENTINEL",
    );
    write(&root.join("AGENTS.md"), "ROOT-RULE-SENTINEL");
    write(
        &root.join("crates/big/AGENTS.md"),
        &format!(
            "NESTED-GUIDE-SENTINEL\n{}",
            "Unrelated nested guidance.\n".repeat(8000)
        ),
    );
    write(
        &root.join(".zdx/skills/fixture-skill/SKILL.md"),
        "---\nname: fixture-skill\ndescription: Synthetic fixture skill.\n---\nSKILL-BODY-SENTINEL\n",
    );
    write(
        &root.join(".zdx/subagents/fixture-agent.md"),
        "---\ndescription: Synthetic fixture agent.\n---\nAGENT-BODY-SENTINEL\n",
    );

    let root_path = root.to_str().unwrap();
    let lines = [
        json!({"type":"meta","schema_version":1,"root_path":root_path,"ts":"2026-01-01T00:00:00Z"}),
        json!({"type":"message","role":"user","text":format!("{TRANSCRIPT_SENTINEL}: plan the synthetic work"),"ts":"2026-01-01T00:00:01Z"}),
        json!({"type":"message","role":"assistant","text":"The synthetic plan is ready.","ts":"2026-01-01T00:00:02Z"}),
    ];
    write(
        &zdx_home
            .join("threads")
            .join(format!("{SOURCE_THREAD}.jsonl")),
        &(lines.map(|line| line.to_string()).join("\n") + "\n"),
    );

    Fixture {
        _dir: dir,
        zdx_home,
        user_home,
        root,
    }
}

/// `zdx --root ROOT ...` with only the fixture's homes, the mock provider,
/// and a proxy that refuses anything not on loopback.
fn zdx(fixture: &Fixture, mock: &MockServer) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zdx"));
    command
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("ZDX_HOME", &fixture.zdx_home)
        .env("HOME", &fixture.user_home)
        .env("ANTHROPIC_API_KEY", "test-api-key")
        .env("ANTHROPIC_BASE_URL", mock.uri())
        .env("HTTPS_PROXY", "http://127.0.0.1:9")
        .env("HTTP_PROXY", "http://127.0.0.1:9")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .current_dir(&fixture.root)
        .args(["--root", fixture.root.to_str().unwrap()]);
    if let Some(tmp) = std::env::var_os("TMPDIR") {
        command.env("TMPDIR", tmp);
    }
    command
}

fn generate(fixture: &Fixture, mock: &MockServer, request: &Value) -> Value {
    let mut child = zdx(fixture, mock)
        .args(["engine", "thread-op", "--protocol", "2"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "{request}").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

/// The text of `value`: a string, or the `text` of each block of an array.
fn text_of(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn user_text(body: &Value) -> String {
    body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|message| message["role"] == "user")
        .map(|message| text_of(&message["content"]))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The one recorded request whose first user text starts with `first_line`.
fn helper_request(bodies: &[Value], first_line: &str) -> Value {
    let found: Vec<&Value> = bodies
        .iter()
        .filter(|body| user_text(body).starts_with(first_line))
        .collect();
    assert_eq!(found.len(), 1, "requests starting with {first_line:?}");
    found[0].clone()
}

fn has_tool_result(body: &Value) -> bool {
    body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|message| message["content"].as_array().into_iter().flatten())
        .any(|block| block["type"] == "tool_result")
}

/// The mock: a run with tools whose prompt asks for it calls `Read_Thread`
/// once, then answers; every other request gets `HELPER_ANSWER`.
async fn start_mock() -> (MockServer, Arc<Mutex<Vec<Value>>>) {
    let server = MockServer::start().await;
    let bodies: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&bodies);
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(move |req: &Request| {
            let body: Value = req.body_json().unwrap_or_default();
            recorded.lock().unwrap().push(body.clone());
            let wants_tool = user_text(&body).contains(CALL_READ_THREAD) && !has_tool_result(&body);
            let reply = if wants_tool {
                let input = json!({"thread_id": SOURCE_THREAD, "goal": format!("{GOAL_SENTINEL}: what was planned?")});
                tool_use_sse("toolu_read_thread", "Read_Thread", &input.to_string())
            } else {
                text_sse(HELPER_ANSWER)
            };
            sse_response(&reply)
        })
        .mount(&server)
        .await;
    (server, bodies)
}

fn assert_bare_helper(name: &str, body: &Value) {
    let system = text_of(&body["system"]);
    assert!(system.is_empty(), "{name} got a system prompt: {system}");
    let tools = body["tools"].as_array().map_or(0, Vec::len);
    assert_eq!(tools, 0, "{name} got tools");
    assert_eq!(
        body["messages"].as_array().map_or(0, Vec::len),
        1,
        "{name} sends one message"
    );
    let text = user_text(body);
    for leak in LEAKS {
        assert!(!text.contains(leak), "{name} got {leak}");
    }
    assert!(!text.contains("{{"), "{name} kept a placeholder");
}

fn assert_capabilities(name: &str, text: &str, expected: bool) {
    for capability in ["- fixture-agent: ", "- explorer: ", "- fixture-skill: "] {
        assert_eq!(
            text.contains(capability),
            expected,
            "{name}: capability {capability:?} listed = {}",
            !expected
        );
    }
    assert!(
        !text.contains("- orchestrator: "),
        "{name} lists the reserved profile"
    );
}

#[tokio::test]
async fn test_helpers_get_only_their_task_input() {
    if !can_bind_localhost() {
        eprintln!("Skipping: cannot bind localhost TCP port in this environment.");
        return;
    }
    let fixture = fixture();
    let (mock, bodies) = start_mock().await;
    let root = fixture.root.to_str().unwrap();

    for request in [
        json!({"op":"generate","kind":"tldr","root":root,"thread_id":SOURCE_THREAD}),
        json!({"op":"generate","kind":"handoff","root":root,"thread_id":SOURCE_THREAD,"goal":"continue the synthetic work"}),
        json!({"op":"generate","kind":"prompt_builder","root":root,"text":"a synthetic review loop","thread_id":SOURCE_THREAD}),
    ] {
        let reply = generate(&fixture, &mock, &request);
        assert!(reply.to_string().contains(HELPER_ANSWER), "{reply}");
    }
    let exec = zdx(&fixture, &mock)
        .args(["exec", "-m", MOCK_MODEL, "-p", CALL_READ_THREAD])
        .output()
        .unwrap();
    assert!(exec.status.success(), "{exec:?}");

    let bodies = bodies.lock().unwrap().clone();

    let read_thread = helper_request(&bodies, "Answer the goal using only the thread transcript");
    assert_bare_helper("read_thread", &read_thread);
    let text = user_text(&read_thread);
    assert!(text.contains(TRANSCRIPT_SENTINEL) && text.contains(GOAL_SENTINEL));
    assert_capabilities("read_thread", &text, false);

    let tldr = helper_request(&bodies, "Write a TLDR");
    assert_bare_helper("tldr", &tldr);
    let text = user_text(&tldr);
    assert!(text.contains(TRANSCRIPT_SENTINEL));
    assert_capabilities("tldr", &text, false);

    let handoff = helper_request(&bodies, "You write background context for a new chat");
    assert_bare_helper("handoff", &handoff);
    let text = user_text(&handoff);
    assert!(text.contains(TRANSCRIPT_SENTINEL) && text.contains("continue the synthetic work"));
    assert_capabilities("handoff", &text, true);

    let builder = helper_request(&bodies, "You are a prompt construction tool");
    assert_bare_helper("prompt_builder", &builder);
    let text = user_text(&builder);
    assert!(text.contains("a synthetic review loop"));
    assert_capabilities("prompt_builder", &text, true);

    // The run that called `Read_Thread` is a normal run at the same root: it
    // still gets the instruction chain, the nested guide's path (not its
    // body), the skill, and the memory index.
    let parent = bodies
        .iter()
        .find(|body| {
            body["tools"]
                .as_array()
                .is_some_and(|tools| !tools.is_empty())
                && !has_tool_result(body)
        })
        .expect("the normal run's first request");
    let system = text_of(&parent["system"]);
    for rule in [
        "GLOBAL-RULE-SENTINEL",
        "HOME-RULE-SENTINEL",
        "ANCESTOR-RULE-SENTINEL",
        "ROOT-RULE-SENTINEL",
    ] {
        assert!(system.contains(rule), "normal run lost {rule}");
    }
    assert!(system.contains("crates/big/AGENTS.md"));
    let normal = format!("{system}\n{}", user_text(parent));
    assert!(!normal.contains("NESTED-GUIDE-SENTINEL"));
    assert!(normal.contains("fixture-skill"));
    assert!(normal.contains("MEMORY-INDEX-SENTINEL"));
}
