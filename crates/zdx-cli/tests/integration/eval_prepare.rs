//! Eval's input contract: `zdx eval-prepare` renders exactly what the
//! production helpers send, reads an explicitly selected thread without
//! writing to the profile, and `exec --stop-at-tool-calls` offers tools
//! without running them.

use std::collections::BTreeMap;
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

const SOURCE: &str = "source-thread";
const ANSWER: &str = "SYNTH-HELPER-ANSWER";
const CALL_READ_THREAD: &str = "SYNTH-CALL-READ-THREAD";

fn can_bind_localhost() -> bool {
    std::net::TcpListener::bind("127.0.0.1:0").is_ok()
}

fn write(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

struct Fixture {
    _dir: TempDir,
    profile: PathBuf,
    scratch: PathBuf,
    home: PathBuf,
    root: PathBuf,
}

fn fixture() -> Fixture {
    let dir = TempDir::new().unwrap();
    let profile = dir.path().join("profile");
    let scratch = dir.path().join("scratch");
    let home = dir.path().join("home");
    let root = home.join("project");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&scratch).unwrap();
    let mut config = format!("model = \"{MOCK_MODEL}\"\n");
    for key in ["tldr_model", "handoff_model", "read_thread_model"] {
        let _ = writeln!(config, "{key} = \"{MOCK_MODEL}\"");
    }
    write(&profile.join("config.toml"), &config);
    write(
        &root.join(".zdx/skills/synthetic-skill/SKILL.md"),
        "---\nname: synthetic-skill\ndescription: Synthetic skill.\n---\nBody\n",
    );
    let root_path = root.to_str().unwrap();
    let lines = [
        json!({"type":"meta","schema_version":1,"root_path":root_path,"ts":"2026-01-01T00:00:00Z"}),
        json!({"type":"message","role":"user","text":"SYNTH-TRANSCRIPT plan {{GOAL}} the work","ts":"2026-01-01T00:00:01Z"}),
        json!({"type":"message","role":"assistant","text":"The synthetic plan is ready.","ts":"2026-01-01T00:00:02Z"}),
    ];
    write(
        &profile.join("threads").join(format!("{SOURCE}.jsonl")),
        &(lines.map(|line| line.to_string()).join("\n") + "\n"),
    );
    Fixture {
        _dir: dir,
        profile,
        scratch,
        home,
        root,
    }
}

fn base(fixture: &Fixture) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zdx"));
    command
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", &fixture.home)
        .env("HTTPS_PROXY", "http://127.0.0.1:9")
        .env("HTTP_PROXY", "http://127.0.0.1:9")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .current_dir(&fixture.root);
    if let Some(tmp) = std::env::var_os("TMPDIR") {
        command.env("TMPDIR", tmp);
    }
    command
}

/// A production run on the profile.
fn production(fixture: &Fixture, mock: &MockServer) -> Command {
    let mut command = base(fixture);
    command
        .env("ZDX_HOME", &fixture.profile)
        .env("ANTHROPIC_API_KEY", "test-api-key")
        .env("ANTHROPIC_BASE_URL", mock.uri())
        .args(["--root", fixture.root.to_str().unwrap()]);
    command
}

/// `zdx eval-prepare` as Eval runs it: a scratch home, the profile to read.
fn prepare(fixture: &Fixture, request: &Value) -> Value {
    let mut child = base(fixture)
        .env("ZDX_HOME", &fixture.scratch)
        .env("ZDX_EVAL_PROFILE", &fixture.profile)
        .env("ZDX_LOG", "off")
        .arg("eval-prepare")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "{request}").unwrap();
    let out = child.wait_with_output().unwrap();
    let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(out.status.success(), "{reply}");
    reply
}

fn user_text(body: &Value) -> String {
    let content = &body["messages"][0]["content"];
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Every file under `dir` with its size and modification time.
fn fingerprint(dir: &Path) -> BTreeMap<PathBuf, (u64, std::time::SystemTime)> {
    let mut files = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let meta = entry.metadata().unwrap();
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                files.insert(entry.path(), (meta.len(), meta.modified().unwrap()));
            }
        }
    }
    files
}

async fn mock() -> (MockServer, Arc<Mutex<Vec<Value>>>) {
    let server = MockServer::start().await;
    let bodies: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&bodies);
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(move |req: &Request| {
            let body: Value = req.body_json().unwrap_or_default();
            recorded.lock().unwrap().push(body.clone());
            let text = user_text(&body);
            let tool_round = body["messages"].as_array().map_or(0, Vec::len) > 1;
            let reply = if text.contains(CALL_READ_THREAD) && !tool_round {
                let input = json!({"thread_id": SOURCE, "goal": "SYNTH-GOAL"});
                tool_use_sse("toolu_read", "Read_Thread", &input.to_string())
            } else if text.contains("SYNTH-STOP") {
                let input = json!({"command": "touch stop-marker"});
                tool_use_sse("toolu_bash", "bash", &input.to_string())
            } else {
                text_sse(ANSWER)
            };
            sse_response(&reply)
        })
        .mount(&server)
        .await;
    (server, bodies)
}

fn helper_body(bodies: &[Value], first_line: &str) -> Value {
    let found: Vec<&Value> = bodies
        .iter()
        .filter(|body| user_text(body).starts_with(first_line))
        .collect();
    assert_eq!(found.len(), 1, "{first_line}");
    found[0].clone()
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // one flow checked end to end
async fn eval_prepare_renders_what_production_helpers_send() {
    if !can_bind_localhost() {
        eprintln!("Skipping: cannot bind localhost TCP port in this environment.");
        return;
    }
    let fixture = fixture();
    let (server, bodies) = mock().await;
    let root = fixture.root.to_str().unwrap();
    for request in [
        json!({"op":"generate","kind":"tldr","root":root,"thread_id":SOURCE}),
        json!({"op":"generate","kind":"handoff","root":root,"thread_id":SOURCE,"goal":"SYNTH-NEXT"}),
    ] {
        let mut child = production(&fixture, &server)
            .args(["engine", "thread-op", "--protocol", "2"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(child.stdin.take().unwrap(), "{request}").unwrap();
        assert!(child.wait_with_output().unwrap().status.success());
    }
    let exec = production(&fixture, &server)
        .args([
            "--no-thread",
            "exec",
            "-m",
            MOCK_MODEL,
            "-p",
            CALL_READ_THREAD,
        ])
        .output()
        .unwrap();
    assert!(exec.status.success(), "{exec:?}");
    let server_bodies = Arc::clone(&bodies);
    let bodies = bodies.lock().unwrap().clone();

    let before = fingerprint(&fixture.profile);
    let baseline = prepare(&fixture, &json!({"op":"baseline","root":root}));
    let thread = prepare(&fixture, &json!({"op":"thread","thread_id":SOURCE}));
    let template = |kind: &str| -> String {
        baseline["helpers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|helper| helper["kind"] == kind)
            .unwrap()["template"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let render = |kind: &str, transcript: &Value, goal: &str| -> String {
        prepare(
            &fixture,
            &json!({"op":"render","kind":kind,"template":template(kind),
                "transcript":transcript,"goal":goal,"capabilities":thread["capabilities"]}),
        )["prompt"]
            .as_str()
            .unwrap()
            .to_string()
    };

    // Eval sends a rendered input the way its trials do: a threadless
    // `exec` with no tools and no system prompt, at the helper's level.
    let eval_body = |prompt: &str, thinking: &str| -> Value {
        let file = fixture.scratch.join("prompt.txt");
        fs::write(&file, prompt).unwrap();
        let start = server_bodies.lock().unwrap().len();
        let out = base(&fixture)
            .env("ZDX_HOME", fixture.scratch.join("trial"))
            .env("ZDX_EVAL_PROFILE", &fixture.profile)
            .env("ANTHROPIC_API_KEY", "test-api-key")
            .env("ANTHROPIC_BASE_URL", server.uri())
            .args([
                "--no-thread",
                "--root",
                fixture.scratch.to_str().unwrap(),
                "exec",
                "--no-tools",
                "--no-system-prompt",
                "-m",
                &format!("{MOCK_MODEL}@{thinking}"),
                "--prompt-file",
                file.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let recorded = server_bodies.lock().unwrap();
        assert_eq!(recorded.len(), start + 1);
        recorded[start].clone()
    };
    let tldr = helper_body(&bodies, "Write a TLDR");
    assert_eq!(
        eval_body(&render("tldr", &thread["transcript"], ""), "low"),
        tldr
    );
    let handoff = helper_body(&bodies, "You write background context for a new chat");
    assert_eq!(
        eval_body(
            &render("handoff", &thread["handoff_transcript"], "SYNTH-NEXT"),
            "low"
        ),
        handoff
    );
    assert!(
        thread["capabilities"]
            .as_str()
            .unwrap()
            .contains("- synthetic-skill: ")
    );
    let read = helper_body(&bodies, "Answer the goal using only the thread transcript");
    let caller = baseline["default_thinking"].as_str().unwrap();
    assert_eq!(
        eval_body(
            &render("read_thread", &thread["transcript"], "SYNTH-GOAL"),
            caller
        ),
        read
    );
    for body in [&tldr, &handoff, &read] {
        assert!(body["system"].is_null(), "helpers send no system prompt");
        assert!(body["tools"].as_array().is_none_or(Vec::is_empty));
    }

    // The TLDR child saved the exact input it sent; Eval reads it back as is.
    let child = fs::read_dir(fixture.profile.join("threads"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            fs::read_to_string(path)
                .unwrap()
                .lines()
                .next()
                .is_some_and(|meta| meta.contains("\"origin_kind\":\"helper:tldr\""))
        })
        .expect("the TLDR child thread");
    let id = child.file_stem().unwrap().to_str().unwrap();
    let saved = prepare(&fixture, &json!({"op":"thread","thread_id":id}));
    assert_eq!(saved["origin_kind"], "helper:tldr");
    assert_eq!(saved["user_messages"][0]["sent"], user_text(&tldr));

    assert_eq!(baseline["helpers"][1]["thinking"], "low");
    assert_eq!(before, fingerprint(&fixture.profile), "the profile changed");
    let refused = base(&fixture)
        .env("ZDX_HOME", &fixture.scratch)
        .env("ZDX_EVAL_PROFILE", &fixture.profile)
        .arg("eval-prepare")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            writeln!(
                child.stdin.take().unwrap(),
                "{}",
                json!({"op":"thread","thread_id":"../profile/config"})
            )?;
            child.wait_with_output()
        })
        .unwrap();
    assert!(!refused.status.success());
}

#[tokio::test]
async fn stop_at_tool_calls_offers_tools_without_running_them() {
    if !can_bind_localhost() {
        eprintln!("Skipping: cannot bind localhost TCP port in this environment.");
        return;
    }
    let fixture = fixture();
    let (server, bodies) = mock().await;
    let out = production(&fixture, &server)
        .args([
            "--no-thread",
            "exec",
            "-m",
            MOCK_MODEL,
            "--tools",
            "bash",
            "--stop-at-tool-calls",
            "-p",
            "SYNTH-STOP",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("\"tool_input_completed\""), "{stdout}");
    assert!(stdout.contains("touch stop-marker"));
    assert!(!stdout.contains("\"tool_completed\""), "{stdout}");
    assert!(stdout.contains("\"turn_finished\""));
    assert!(!fixture.root.join("stop-marker").exists(), "the tool ran");
    let bodies = bodies.lock().unwrap();
    assert_eq!(bodies.len(), 1, "one request, no tool round");
    assert!(bodies[0]["tools"].as_array().unwrap().iter().any(|tool| {
        tool["name"]
            .as_str()
            .is_some_and(|name| name.eq_ignore_ascii_case("bash"))
    }));
}

/// An Eval trial as Eval starts it: a private home, the profile to read.
fn trial(fixture: &Fixture, server: &MockServer, home: &str) -> Command {
    let mut command = base(fixture);
    command
        .env("ZDX_HOME", fixture.scratch.join(home))
        .env("ZDX_EVAL_PROFILE", &fixture.profile)
        .env("ZDX_LOG", "off")
        .env("ANTHROPIC_API_KEY", "test-api-key")
        .env("ANTHROPIC_BASE_URL", server.uri());
    command
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // resolve, send, and refuse checked in one flow
async fn eval_input_is_resolved_without_sending_and_a_changed_input_is_refused() {
    if !can_bind_localhost() {
        eprintln!("Skipping: cannot bind localhost TCP port in this environment.");
        return;
    }
    let fixture = fixture();
    let (server, bodies) = mock().await;
    let system = fixture.scratch.join("system.txt");
    let prompt = fixture.scratch.join("prompt.txt");
    fs::write(&system, "SYNTH-RULES").unwrap();
    fs::write(&prompt, "SYNTH-STOP").unwrap();
    let custom = |root: &Path, check: &[&str], home: &str| {
        let mut args = vec![
            "--no-thread".to_string(),
            "--root".into(),
            root.to_str().unwrap().into(),
            "exec".into(),
            "--effective-system-prompt-file".into(),
            system.to_str().unwrap().into(),
            "--tools".into(),
            "bash,read".into(),
            "--no-background-commands".into(),
            "--stop-at-tool-calls".into(),
            "-m".into(),
            format!("{MOCK_MODEL}@low"),
        ];
        args.extend(check.iter().map(ToString::to_string));
        args.extend(["--prompt-file".into(), prompt.to_str().unwrap().into()]);
        trial(&fixture, &server, home).args(args).output().unwrap()
    };
    let resolve = |root: &Path, home: &str| -> Value {
        let file = fixture.scratch.join(format!("{home}.json"));
        let out = custom(root, &["--eval-resolve", file.to_str().unwrap()], home);
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice(&fs::read(file).unwrap()).unwrap()
    };

    // Two trial folders resolve to one digest: the folder is a placeholder.
    let other = fixture.home.join("other-trial-root");
    fs::create_dir_all(&other).unwrap();
    let reviewed = resolve(&fixture.root, "preview");
    assert_eq!(resolve(&other, "preview-2")["digest"], reviewed["digest"]);
    assert_eq!(bodies.lock().unwrap().len(), 0, "resolving sent a request");
    assert_eq!(reviewed["system"], "SYNTH-RULES");
    assert_eq!(reviewed["thinking"], "low");
    let mut names: Vec<String> = reviewed["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_ascii_lowercase())
        .collect();
    names.sort();
    assert_eq!(names, ["bash", "read"], "only the chosen tools");
    let bash = reviewed["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"].as_str().unwrap().eq_ignore_ascii_case("bash"))
        .unwrap();
    assert!(
        bash["input_schema"]["properties"]
            .get("background")
            .is_none(),
        "bash is foreground-only"
    );
    let digest = reviewed["digest"].as_str().unwrap();

    // The reviewed input is sent once; the tool call is reported, not run.
    let sent = custom(&other, &["--eval-expect", digest], "trial-1");
    assert!(sent.status.success(), "{sent:?}");
    assert_eq!(bodies.lock().unwrap().len(), 1);
    assert!(!other.join("stop-marker").exists(), "the tool ran");

    // A changed input (here the system prompt; for a role, its rendered
    // prompt or project files) fails before any request.
    fs::write(&system, "SYNTH-RULES, edited after review").unwrap();
    let refused = custom(&other, &["--eval-expect", digest], "trial-2");
    assert!(!refused.status.success());
    let stdout = String::from_utf8_lossy(&refused.stdout);
    assert!(
        stdout.contains("Eval input changed after review"),
        "{stdout}"
    );
    assert_eq!(bodies.lock().unwrap().len(), 1, "a changed input was sent");

    // A native role resolves its rendered prompt the same way.
    let role = |root: &Path, home: &str| -> Value {
        let file = fixture.scratch.join(format!("{home}.json"));
        let out = trial(&fixture, &server, home)
            .args([
                "--no-thread",
                "--root",
                root.to_str().unwrap(),
                "exec",
                "--subagent",
                "explorer",
                "-m",
                MOCK_MODEL,
                "--eval-resolve",
                file.to_str().unwrap(),
                "--prompt-file",
                prompt.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice(&fs::read(file).unwrap()).unwrap()
    };
    let explorer = role(&fixture.root, "role-1");
    assert_eq!(role(&other, "role-2")["digest"], explorer["digest"]);
    assert!(explorer["system"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(
        !explorer.to_string().contains(other.to_str().unwrap()),
        "a trial path leaked into the reviewed input"
    );
    assert_eq!(bodies.lock().unwrap().len(), 1);
}

/// Every request a mock server received, on any path.
async fn received(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .map_or(0, |requests| requests.len())
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // review, route change, and refusal checked in one flow
async fn eval_review_is_bound_to_the_account_and_destination() {
    if !can_bind_localhost() {
        eprintln!("Skipping: cannot bind localhost TCP port in this environment.");
        return;
    }
    let fixture = fixture();
    let (first, bodies) = mock().await;
    // The destination a route moves to after review. Nothing may reach it.
    let second = MockServer::start().await;
    let prompt = fixture.scratch.join("prompt.txt");
    fs::write(&prompt, "SYNTH-PRIVATE text for the reviewed route").unwrap();
    let root = fixture.root.to_str().unwrap();
    let exec = |model: &str, url: &str, check: &[&str], home: &str| {
        let mut args = vec![
            "--no-thread",
            "--root",
            root,
            "exec",
            "--no-tools",
            "--no-system-prompt",
            "-m",
            model,
        ];
        args.extend_from_slice(check);
        args.extend(["--prompt-file", prompt.to_str().unwrap()]);
        base(&fixture)
            .env("ZDX_HOME", fixture.scratch.join(home))
            .env("ZDX_EVAL_PROFILE", &fixture.profile)
            .env("ZDX_LOG", "off")
            .env("ANTHROPIC_API_KEY", "test-api-key")
            .env("ANTHROPIC_BASE_URL", url)
            .args(&args)
            .output()
            .unwrap()
    };
    let resolve = |model: &str, url: &str, home: &str| -> Value {
        let file = fixture.scratch.join(format!("{home}.json"));
        let out = exec(
            model,
            url,
            &["--eval-resolve", file.to_str().unwrap()],
            home,
        );
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice(&fs::read(file).unwrap()).unwrap()
    };
    let refused = |out: &std::process::Output| {
        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
        assert!(!out.status.success(), "{stdout}");
        assert!(
            stdout.contains("Eval input changed after review"),
            "{stdout}"
        );
        stdout
    };

    // The review names the account-qualified model and where it goes.
    let reviewed = resolve(MOCK_MODEL, &first.uri(), "review-1");
    assert_eq!(reviewed["route"]["model"], MOCK_MODEL);
    assert_eq!(reviewed["route"]["destination"], first.uri());
    let digest = reviewed["digest"].as_str().unwrap().to_string();
    // The same model at another endpoint is another input.
    let moved = resolve(MOCK_MODEL, &second.uri(), "review-2");
    assert_eq!(moved["route"]["model"], reviewed["route"]["model"]);
    assert_ne!(moved["digest"], reviewed["digest"]);
    refused(&exec(
        MOCK_MODEL,
        &second.uri(),
        &["--eval-expect", &digest],
        "trial-1",
    ));
    assert_eq!(
        received(&second).await,
        0,
        "a request reached the new route"
    );
    assert_eq!(bodies.lock().unwrap().len(), 0);
    let sent = exec(
        MOCK_MODEL,
        &first.uri(),
        &["--eval-expect", &digest],
        "trial-2",
    );
    assert!(sent.status.success(), "{sent:?}");
    assert_eq!(bodies.lock().unwrap().len(), 1);

    // Two named accounts of one provider stay apart in the review.
    let alpha = resolve("claude-cli@alpha:claude-sonnet-5", &first.uri(), "acct-1");
    let beta = resolve("claude-cli@beta:claude-sonnet-5", &first.uri(), "acct-2");
    assert_eq!(alpha["route"]["model"], "claude-cli@alpha:claude-sonnet-5");
    assert_eq!(beta["route"]["model"], "claude-cli@beta:claude-sonnet-5");
    assert_eq!(alpha["route"]["account"], "alpha");
    assert_ne!(alpha["digest"], beta["digest"]);

    // A custom provider whose URL alone changes after review: the private
    // path is never shown, and the new endpoint gets nothing.
    let config_file = fixture.profile.join("config.toml");
    let original = fs::read_to_string(&config_file).unwrap();
    let custom = |url: &str| {
        write(
            &config_file,
            &format!(
                "{original}\n[providers.custom.synth]\nbase_url = \"{url}/acct-0000/v1\"\napi = \"anthropic\"\napi_key = \"synthetic-key\"\nmodels = [\"model-x\"]\n"
            ),
        );
    };
    custom(&first.uri());
    let routed = resolve("synth:model-x", &first.uri(), "custom-1");
    assert_eq!(routed["route"]["model"], "synth:model-x");
    assert_eq!(routed["route"]["destination"], format!("{}/…", first.uri()));
    assert!(!routed.to_string().contains("acct-0000"), "{routed}");
    let digest = routed["digest"].as_str().unwrap().to_string();
    custom(&second.uri());
    let stdout = refused(&exec(
        "synth:model-x",
        &first.uri(),
        &["--eval-expect", &digest],
        "custom-2",
    ));
    assert!(!stdout.contains("acct-0000"), "{stdout}");
    assert_eq!(received(&second).await, 0, "a request reached the new URL");
    assert_eq!(received(&first).await, 1);
    write(&config_file, &original);
}

#[test]
fn decision_replay_uses_the_threads_own_chat_and_folder() {
    let fixture = fixture();
    let folder = |name: &str| {
        let dir = fixture.home.join(name);
        fs::create_dir_all(&dir).unwrap();
        dir.to_str().unwrap().to_string()
    };
    let (first, second, saved) = (folder("orch-a"), folder("orch-b"), folder("saved"));
    let mut config = fs::read_to_string(fixture.profile.join("config.toml")).unwrap();
    for (name, chat, cwd) in [("alpha", -1001, &first), ("beta", -1002, &second)] {
        let _ = write!(
            config,
            "\n[telegram.profiles.{name}]\nchat_id = {chat}\ncwd = \"{cwd}\"\norchestrator = true\n"
        );
    }
    write(&fixture.profile.join("config.toml"), &config);
    for (id, root) in [
        ("telegram--1002-topic-7", &saved),
        ("telegram--1009-topic-1", &saved),
    ] {
        let lines = [
            json!({"type":"meta","schema_version":1,"root_path":root,"ts":"2026-01-01T00:00:00Z"}),
            json!({"type":"message","role":"user","text":"start a worker","ts":"2026-01-01T00:00:01Z"}),
            json!({"type":"tool_use","id":"t1","name":"Create_Thread","input":{"prompt":"p"},"ts":"2026-01-01T00:00:02Z"}),
            json!({"type":"tool_result","tool_use_id":"t1","output":{},"ok":true,"ts":"2026-01-01T00:00:03Z"}),
            json!({"type":"tool_use","id":"t2","name":"Telegram","input":{"text":"t"},"ts":"2026-01-01T00:00:04Z"}),
        ];
        write(
            &fixture.profile.join("threads").join(format!("{id}.jsonl")),
            &(lines.map(|line| line.to_string()).join("\n") + "\n"),
        );
    }
    // A saved call carries its saved result's status, or none.
    let saved_turn = prepare(
        &fixture,
        &json!({"op":"thread","thread_id":"telegram--1002-topic-7"}),
    );
    let uses = &saved_turn["user_messages"][0]["tool_uses"];
    assert_eq!(uses[0]["result"], "ok", "{uses}");
    assert!(uses[1]["result"].is_null(), "{uses}");
    let role = |thread: Option<&str>| {
        prepare(
            &fixture,
            &json!({"op":"role","name":"orchestrator","surface":"telegram","thread_id":thread}),
        )
    };
    let notes = |reply: &Value| reply["notes"].to_string();

    // The thread's chat picks its own profile, and its saved folder the root.
    let replay = role(Some("telegram--1002-topic-7"));
    assert_eq!(replay["surface"], "telegram");
    assert_eq!(replay["chat_id"], -1002);
    assert_eq!(replay["root"], saved.as_str());
    // A chat with no orchestrator profile now is never rendered for another.
    let orphan = role(Some("telegram--1009-topic-1"));
    assert_eq!(orphan["surface"], "exec");
    assert!(orphan["chat_id"].is_null());
    assert!(notes(&orphan).contains("has no orchestrator Telegram profile"));
    // A new decision with several profiles to choose from picks none.
    let preset = role(None);
    assert_eq!(preset["surface"], "exec");
    assert!(notes(&preset).contains("Several orchestrator profiles"));
}

#[tokio::test]
async fn eval_children_keep_raw_provider_errors_out_of_their_events() {
    if !can_bind_localhost() {
        eprintln!("Skipping: cannot bind localhost TCP port in this environment.");
        return;
    }
    let fixture = fixture();
    let server = MockServer::start().await;
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = Arc::clone(&calls);
    let body = |status: &str| {
        json!({"type":"error","error":{"type":status,
            "message":"echoed sk-ant-SYNTHETIC0123456789 input"},"raw":"SYNTH-RAW-BODY"})
        .to_string()
    };
    let (retry, terminal) = (body("overloaded_error"), body("invalid_request_error"));
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(move |_: &Request| {
            match seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                0 => wiremock::ResponseTemplate::new(503).set_body_string(retry.clone()),
                _ => wiremock::ResponseTemplate::new(400).set_body_string(terminal.clone()),
            }
        })
        .mount(&server)
        .await;
    let trace = fixture.scratch.join("trace");
    fs::create_dir_all(&trace).unwrap();
    let out = trial(&fixture, &server, "trial")
        .args([
            "--debug-trace",
            trace.to_str().unwrap(),
            "--no-thread",
            "--root",
            fixture.root.to_str().unwrap(),
            "exec",
            "--no-tools",
            "--no-system-prompt",
            "-m",
            MOCK_MODEL,
            "-p",
            "hello",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("\"provider_retry\"") && stdout.contains("\"error\""),
        "{stdout}"
    );
    assert!(
        !stdout.contains("SYNTH-RAW-BODY"),
        "a raw body reached the events"
    );
    assert!(
        !stdout.contains("SYNTHETIC0123456789"),
        "a key reached the events"
    );
    assert!(!stdout.contains("\"details\""), "{stdout}");
    assert!(stdout.contains("[redacted]"), "{stdout}");
    // With request capture on, the raw events stay in the private trace.
    let diagnostics = fs::read_to_string(trace.join("diagnostics.jsonl")).unwrap();
    assert!(diagnostics.contains("SYNTH-RAW-BODY"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(trace.join("diagnostics.jsonl"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0, "diagnostics are owner-only");
    }
}
