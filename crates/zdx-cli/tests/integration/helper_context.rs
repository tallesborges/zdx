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

/// A 1×1 PNG, as `generate` carries an image (base64).
const PNG_BASE64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

/// The image blocks of a request's user messages, as `(media_type, data)`.
fn user_images(body: &Value) -> Vec<(String, String)> {
    body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|message| message["role"] == "user")
        .flat_map(|message| message["content"].as_array().into_iter().flatten())
        .filter(|block| block["type"] == "image")
        .map(|block| {
            let source = &block["source"];
            (
                source["media_type"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
                source["data"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

/// A handoff and a drafted prompt send the user's images inline, with the
/// goal or intent and its saved-file line, in their one message. A helper
/// model that cannot read images gets the engine's note in their place, so
/// an image is never dropped without a word.
#[tokio::test]
async fn test_helpers_send_the_users_images() {
    if !can_bind_localhost() {
        eprintln!("Skipping: cannot bind localhost TCP port in this environment.");
        return;
    }
    let fixture = fixture();
    let (mock, bodies) = start_mock().await;
    let root = fixture.root.to_str().unwrap();
    let images = json!([{"mime_type": "image/png", "data": PNG_BASE64}]);
    let saved = "Image attachment saved at /tmp/synthetic-photo.png.";
    for request in [
        json!({"op":"generate","kind":"handoff","root":root,"thread_id":SOURCE_THREAD,
            "goal":format!("is this right?\n\n{saved}"),"images":images}),
        json!({"op":"generate","kind":"prompt_builder","root":root,"thread_id":SOURCE_THREAD,
            "text":format!("describe this screen\n\n{saved}"),"images":images}),
    ] {
        let reply = generate(&fixture, &mock, &request);
        assert!(reply.to_string().contains(HELPER_ANSWER), "{reply}");
    }
    let png = vec![("image/png".to_string(), PNG_BASE64.to_string())];
    let recorded = bodies.lock().unwrap().clone();
    for (name, first_line, goal) in [
        (
            "handoff",
            "You write background context for a new chat",
            "is this right?",
        ),
        (
            "prompt_builder",
            "You are a prompt construction tool",
            "describe this screen",
        ),
    ] {
        let body = helper_request(&recorded, first_line);
        assert_bare_helper(name, &body);
        assert_eq!(user_images(&body), png, "{name} sends the image inline");
        let text = user_text(&body);
        assert!(
            text.contains(goal) && text.contains(saved),
            "{name}: {text}"
        );
    }

    // A prompt builder model that cannot read images (a custom provider
    // declares no image input) gets the note, next to the saved path.
    fs::write(
        fixture.zdx_home.join("config.toml"),
        format!(
            "model = \"{MOCK_MODEL}\"\nprompt_builder_model = \"proxy:some-model\"\n\
             [providers.custom.proxy]\nbase_url = \"{}/v1\"\napi_key = \"test-api-key\"\n\
             models = [\"some-model\"]\napi = \"anthropic\"\n",
            mock.uri()
        ),
    )
    .unwrap();
    bodies.lock().unwrap().clear();
    let reply = generate(
        &fixture,
        &mock,
        &json!({"op":"generate","kind":"prompt_builder","root":root,
            "text":format!("describe this screen\n\n{saved}"),"images":images}),
    );
    assert!(reply.to_string().contains(HELPER_ANSWER), "{reply}");
    let recorded = bodies.lock().unwrap().clone();
    let blind = helper_request(&recorded, "You are a prompt construction tool");
    assert!(
        user_images(&blind).is_empty(),
        "no image bytes for a blind model"
    );
    let text = user_text(&blind);
    assert!(
        text.contains("[Image omitted: the active model cannot read images")
            && text.contains(saved),
        "{text}"
    );
}

/// Usage events of every saved thread, by thread id, with the run's origin.
fn saved_usage(fixture: &Fixture) -> Vec<(String, Option<String>, Vec<Value>)> {
    let mut threads = Vec::new();
    for entry in fs::read_dir(fixture.zdx_home.join("threads")).unwrap() {
        let path = entry.unwrap().path();
        let body = fs::read_to_string(&path).unwrap();
        let events: Vec<Value> = body
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        let origin = events
            .first()
            .and_then(|meta| meta["origin_kind"].as_str())
            .map(str::to_string);
        let usage = events
            .into_iter()
            .filter(|event| event["type"] == "usage")
            .collect();
        let id = path.file_stem().unwrap().to_string_lossy().to_string();
        threads.push((id, origin, usage));
    }
    threads
}

/// Every request records what ZDX assembled per part, as sizes only, on its
/// prompt-bearing usage event; a helper's one message is split into the
/// parts it was filled with. The usage report names the helper's largest
/// prompt, and resolving it returns sizes, never text.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn test_request_sizes_name_their_parts_without_content() {
    if !can_bind_localhost() {
        eprintln!("Skipping: cannot bind localhost TCP port in this environment.");
        return;
    }
    let fixture = fixture();
    let (mock, bodies) = start_mock().await;
    let exec = zdx(&fixture, &mock)
        .args(["exec", "-m", MOCK_MODEL, "-p", CALL_READ_THREAD])
        .output()
        .unwrap();
    assert!(exec.status.success(), "{exec:?}");
    let bodies = bodies.lock().unwrap().clone();
    let threads = saved_usage(&fixture);

    let goal = format!("{GOAL_SENTINEL}: what was planned?");
    let read_thread = helper_request(&bodies, "Answer the goal using only the thread transcript");
    let sent = user_text(&read_thread);
    let (helper_id, _, helper_usage) = threads
        .iter()
        .find(|(_, origin, _)| origin.as_deref() == Some("helper:read_thread"))
        .expect("the helper's thread");
    let bytes = &helper_usage
        .iter()
        .find(|event| event["input_tokens"].as_u64() > Some(0))
        .expect("the helper's prompt event")["prompt_bytes"];
    assert_eq!(bytes["helper_goal"], goal.len(), "{bytes}");
    let parts: u64 = ["helper_rules", "helper_goal", "helper_transcript"]
        .iter()
        .map(|part| bytes[part].as_u64().unwrap_or(0))
        .sum();
    assert_eq!(
        parts,
        sent.len() as u64,
        "parts sum to the sent message: {bytes}"
    );
    assert!(bytes["helper_transcript"].as_u64() > Some(0), "{bytes}");
    for absent in ["system", "tools", "messages", "runtime"] {
        assert!(
            bytes.get(absent).is_none(),
            "helper has no {absent}: {bytes}"
        );
    }

    let (_, _, parent_usage) = threads
        .iter()
        .find(|(_, origin, usage)| origin.is_none() && !usage.is_empty())
        .expect("the normal run's thread");
    let prompts: Vec<&Value> = parent_usage
        .iter()
        .filter(|event| !event["prompt_bytes"].is_null())
        .collect();
    assert_eq!(prompts.len(), 2, "one per request: {parent_usage:?}");
    let first = &prompts[0]["prompt_bytes"];
    for part in ["system", "tools", "messages"] {
        assert!(first[part].as_u64() > Some(0), "{part}: {first}");
    }
    assert!(first.get("tool_results").is_none(), "{first}");
    let second = &prompts[1]["prompt_bytes"];
    assert!(second["tool_results"].as_u64() > Some(0), "{second}");
    assert_eq!(first["system"], second["system"]);
    assert_eq!(first["tools"], second["tools"]);
    // Output tails never repeat the sizes.
    assert!(
        parent_usage
            .iter()
            .filter(|event| event["input_tokens"] == 0)
            .all(|event| event["prompt_bytes"].is_null())
    );

    let leaks = [
        TRANSCRIPT_SENTINEL,
        GOAL_SENTINEL,
        CALL_READ_THREAD,
        "ROOT-RULE-SENTINEL",
    ];
    for (_, _, usage) in &threads {
        let text = serde_json::to_string(usage).unwrap();
        for leak in leaks {
            assert!(!text.contains(leak), "usage events hold {leak}");
        }
    }

    let report = generate(&fixture, &mock, &json!({"op":"usage_report","days":7}));
    let helper_row = report["body"]["by_run"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "helper" && row["name"] == "read_thread")
        .expect("the helper's run row")
        .clone();
    let peak = &helper_row["peak"];
    assert_eq!(peak["thread_id"], helper_id.as_str(), "{helper_row}");
    assert_eq!(helper_row["prompt_tokens"], peak["prompt_tokens"]);
    let day = &report["body"]["by_run_daily"].as_array().unwrap()[0];
    assert!(
        day["by_run"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["peak"] == *peak)
    );

    let request = |line: &Value, day: &Value, prompt: &Value| {
        generate(
            &fixture,
            &mock,
            &json!({"op":"usage_request","thread_id":peak["thread_id"],
                "line":line,"day":day,"prompt_tokens":prompt}),
        )
    };
    let detail = request(&peak["line"], &peak["day"], &peak["prompt_tokens"]);
    let body = &detail["body"];
    assert_eq!(body["line"], peak["line"], "{detail}");
    assert_eq!(body["day"], peak["day"], "{detail}");
    assert!(body["sequence"].is_u64(), "{detail}");
    assert!(body.get("title").is_none(), "{detail}");
    assert_eq!(body["prompt_bytes"]["helper_goal"], goal.len());
    assert!(
        body.get("previous").is_none(),
        "a one-shot helper has no previous request"
    );
    let text = detail.to_string();
    for leak in leaks {
        assert!(!text.contains(leak), "the detail holds {leak}");
    }
    // A locator that no longer matches in full is not found; nothing is
    // guessed in its place.
    let other_day = json!(peak["day"].as_i64().unwrap() - 1);
    let other_line = json!(peak["line"].as_u64().unwrap() + 1);
    for (line, day, prompt) in [
        (&peak["line"], &peak["day"], &json!(999_999)),
        (&peak["line"], &other_day, &peak["prompt_tokens"]),
        (&other_line, &peak["day"], &peak["prompt_tokens"]),
    ] {
        let stale = request(line, day, prompt);
        assert_eq!(stale["message"], "Request not found", "{stale}");
    }
}
