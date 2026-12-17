//! The command operations of `zdx engine thread-op` that a Go coordinator
//! relays (`reset_thread`, `set_chat_model`, `topic_start`, `btw_seed`,
//! `thread_root`, refusals of `generate`, the artifact and monitor views):
//! their replies and writes on synthetic files.

use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::{Value, json};
use tempfile::TempDir;

/// Only PATH and a temp home: nothing of the caller's environment (a
/// provider key) reaches the child. None of these operations calls a
/// provider.
fn isolated(command: &mut Command, home: &Path) {
    command
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("ZDX_HOME", home)
        .env("HOME", home);
}

fn thread_op(home: &Path, root: &Path, line: &Value) -> Value {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zdx"));
    isolated(&mut command, home);
    let mut child = command
        .current_dir(root)
        .args(["--root", root.to_str().unwrap()])
        .args(["engine", "thread-op", "--protocol", "2"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "{line}").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

fn write_thread(home: &Path, id: &str, meta: &Value) {
    let dir = home.join("threads");
    fs::create_dir_all(&dir).unwrap();
    let mut meta = meta.clone();
    meta["type"] = json!("meta");
    meta["schema_version"] = json!(1);
    meta["ts"] = json!("2026-01-01T00:00:00Z");
    let message = json!({"type":"message","role":"user","text":"synthetic question","ts":"2026-01-01T00:00:01Z"});
    fs::write(
        dir.join(format!("{id}.jsonl")),
        format!("{meta}\n{message}\n"),
    )
    .unwrap();
}

/// `thread-op` answers the read-only operations and refusals with their
/// codes, and writes `set_chat_model` and `reset_thread`.
#[allow(clippy::too_many_lines)] // one table checked end to end
#[test]
fn test_thread_op_answers_the_command_ops() {
    let home = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    let home = home.path();
    let root = root.path();
    fs::write(
        home.join("config.toml"),
        "model = \"anthropic:claude-sonnet-5\"\n[[model_modes]]\nname = \"swift\"\n\
         description = \"synthetic fast tier\"\nprimary = \"anthropic:claude-haiku-5-5@low\"\n",
    )
    .unwrap();
    let source = "telegram--100-topic-31";
    write_thread(
        home,
        source,
        &json!({"root_path": root, "model_override": "mode:swift"}),
    );
    write_thread(home, "gone-mode", &json!({"model_override": "mode:gone"}));
    let same = |line: Value| thread_op(home, root, &line);

    let seed = same(json!({"op":"btw_seed","thread_id":source,"question":"why?"}));
    assert_eq!(seed["reply"], "text", "{seed}");
    let bad = same(json!({"op":"btw_seed","thread_id":"../escape","question":"why?"}));
    assert_eq!(bad["code"], "invalid", "{bad}");

    let start = same(json!({"op":"topic_start","root":root,"source_thread_id":source}));
    assert_eq!(start["reply"], "topic_start", "{start}");
    assert_eq!(start["selection"], "mode:swift", "{start}");
    let orchestrator = same(json!({"op":"topic_start","root":root,
        "source_thread_id":source,"profile":"orchestrator"}));
    assert_eq!(orchestrator["reply"], "topic_start", "{orchestrator}");
    let picked = same(json!({"op":"topic_start","root":root,
        "source_thread_id":"gone-mode","pick":"anthropic:claude-sonnet-5"}));
    assert_eq!(picked["reply"], "topic_start", "{picked}");
    for refused in [
        json!({"op":"topic_start","root":root,"source_thread_id":"gone-mode"}),
        json!({"op":"topic_start","root":root,"source_thread_id":source,"profile":"explorer"}),
        json!({"op":"topic_start","root":root,"source_thread_id":source,"pick":"mode:gone"}),
    ] {
        assert_eq!(same(refused.clone())["code"], "invalid", "{refused}");
    }

    let found = same(json!({"op":"thread_root","thread_id":source}));
    assert_eq!(found["reply"], "view", "{found}");
    assert_eq!(found["body"]["effective_id"], source, "{found}");
    assert!(found["body"]["root_path"].is_string(), "{found}");
    let active = same(json!({"op":"thread_root"}));
    assert_eq!(active["body"]["thread_id"], source, "{active}");
    let missing = same(json!({"op":"thread_root","thread_id":"no-such-thread"}));
    assert!(missing["body"]["root_path"].is_null(), "{missing}");
    let invalid = same(json!({"op":"thread_root","thread_id":"../escape"}));
    assert_eq!(invalid["code"], "invalid", "{invalid}");

    // `generate` refusals happen before any model call: the same codes.
    for (refused, code) in [
        (
            json!({"op":"generate","kind":"title","root":root,"text":"  "}),
            "invalid",
        ),
        (
            json!({"op":"generate","kind":"tldr","root":root,"thread_id":"no-such-thread"}),
            "not_found",
        ),
        (
            json!({"op":"generate","kind":"handoff","root":root,"thread_id":"../escape"}),
            "invalid",
        ),
        (
            json!({"op":"generate","kind":"prompt_builder","root":root,"text":""}),
            "invalid",
        ),
        (
            json!({"op":"generate","kind":"prompt_builder","root":root,"text":"x","thread_id":"../escape"}),
            "invalid",
        ),
    ] {
        assert_eq!(same(refused.clone())["code"], code, "{refused}");
    }

    // The artifact and monitor views.
    let artifacts = same(json!({"op":"artifacts_list","thread_id":source}));
    assert_eq!(artifacts["reply"], "view", "{artifacts}");
    for refused in [
        json!({"op":"artifact_resolve","thread_id":source,"path":"/etc/hosts"}),
        json!({"op":"artifact_version","thread_id":source,"path":"nope.txt"}),
        json!({"op":"artifact_canonical","thread_id":source,"path":"../x.png"}),
        json!({"op":"artifacts_list","thread_id":"../escape"}),
    ] {
        assert_eq!(same(refused.clone())["reply"], "error", "{refused}");
    }
    let usage = same(json!({"op":"usage_report","days":30}));
    assert_eq!(usage["body"]["days"], 30, "{usage}");
    assert_eq!(
        same(json!({"op":"usage_report","days":0}))["code"],
        "invalid"
    );
    assert_eq!(
        same(json!({"op":"usage_request","thread_id":"none","line":1,"prompt_tokens":1}))["message"],
        "Thread not found"
    );
    same(json!({"op":"workspaces"}));
    same(json!({"op":"active_agents"}));
    let snapshot = same(json!({"op":"monitor_snapshot"}));
    assert_eq!(snapshot["reply"], "view", "{snapshot}");

    let undefined = same(json!({"op":"set_chat_model","root":root,"model":"mode:gone"}));
    assert_eq!(undefined["code"], "invalid", "{undefined}");
    assert!(!root.join(".zdx").exists());

    // Writes. The `.zdx` directory makes the root a project, so the default
    // goes to its workspace config.
    fs::create_dir_all(root.join(".zdx")).unwrap();
    let config = root.join(".zdx").join("config.toml");
    let set =
        same(json!({"op":"set_chat_model","root":root,"model":"anthropic:claude-opus-5-5@high"}));
    assert_eq!(set["reply"], "chat_model", "{set}");
    let written = fs::read_to_string(&config).unwrap();
    assert!(written.contains("claude-opus-5-5"), "{written}");

    write_thread(home, "telegram-7", &json!({}));
    let reset = same(json!({"op":"reset_thread","thread_id":"telegram-7"}));
    assert_eq!(reset["reply"], "ok", "{reset}");
    assert!(!home.join("threads").join("telegram-7.jsonl").exists());
    assert!(
        home.join("threads")
            .join(format!("{source}.jsonl"))
            .exists()
    );
    same(json!({"op":"reset_thread","thread_id":"telegram-7"}));
    let invalid = same(json!({"op":"reset_thread","thread_id":"../escape"}));
    assert_eq!(invalid["code"], "invalid", "{invalid}");
}

/// `coordinator_runner_ops` lists every engine-service operation thread-op
/// answers, without a model call or a write; a Go coordinator checks it at
/// start. Each listed operation is answered (never the "answers ... only"
/// refusal), and an operation it does not answer is refused.
#[allow(clippy::too_many_lines)] // one request per listed operation
#[test]
fn test_thread_op_lists_the_operations_it_answers() {
    let home = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    let (home, root) = (home.path(), root.path());
    let reply = thread_op(home, root, &json!({"op":"coordinator_runner_ops"}));
    assert_eq!(reply["reply"], "runner_ops", "{reply}");
    let ops: Vec<&str> = reply["ops"]
        .as_array()
        .unwrap()
        .iter()
        .map(|op| op.as_str().unwrap())
        .collect();
    for op in [
        "generate",
        "reset_thread",
        "set_chat_model",
        "topic_start",
        "btw_seed",
        "thread_root",
        "catalog",
        "update_thread",
        "threads_list",
        "thread_view",
        "thread_trajectory",
        "thread_workers",
        "thread_context",
        "resolve_thread",
        "compose_user_text",
        "reply_parts",
        "prepare_image",
        "transcribe_audio",
        "record_delivery",
        "artifacts_list",
        "artifact_resolve",
        "artifact_version",
        "artifact_canonical",
        "monitor_snapshot",
        "active_agents",
        "workspaces",
        "usage_report",
        "usage_request",
        "coordinator_feedback_prepare",
        "coordinator_feedback_mark",
        "coordinator_open_ordinary_thread",
        "coordinator_last_user_message",
        "coordinator_service_config",
    ] {
        assert!(ops.contains(&op), "{op} is not listed: {ops:?}");
    }
    // Requests that parse and need no model, one per listed operation.
    let path = root.join("none.png");
    let requests = [
        json!({"op":"generate","kind":"title","root":root,"text":""}),
        json!({"op":"reset_thread","thread_id":"telegram-9"}),
        json!({"op":"set_chat_model","root":root,"model":"mode:gone"}),
        json!({"op":"topic_start","root":root,"source_thread_id":"none","profile":"x"}),
        json!({"op":"btw_seed","thread_id":"none","question":"q"}),
        json!({"op":"thread_root","thread_id":"none"}),
        json!({"op":"catalog","kind":"custom_commands","root":root}),
        json!({"op":"update_thread","thread_id":"../escape"}),
        json!({"op":"threads_list"}),
        json!({"op":"thread_view","thread_id":"none"}),
        json!({"op":"thread_trajectory","thread_id":"none"}),
        json!({"op":"thread_workers","thread_id":"none"}),
        json!({"op":"thread_context","thread_id":"none"}),
        json!({"op":"resolve_thread","chat_id":-1,"topic_id":2}),
        json!({"op":"compose_user_text","text":"hi"}),
        json!({"op":"reply_parts","final_text":"hi"}),
        json!({"op":"prepare_image","path":path}),
        json!({"op":"record_delivery","thread_id":"none","record":{"id":"r","surface":"telegram","items":[]}}),
        json!({"op":"artifacts_list","thread_id":"none"}),
        json!({"op":"artifact_resolve","thread_id":"none","path":"x.txt"}),
        json!({"op":"artifact_version","thread_id":"none","path":"x.txt"}),
        json!({"op":"artifact_canonical","thread_id":"none","path":"x.png"}),
        json!({"op":"monitor_snapshot"}),
        json!({"op":"active_agents"}),
        json!({"op":"workspaces"}),
        json!({"op":"usage_report","days":0}),
        json!({"op":"usage_request","thread_id":"none","line":1,"prompt_tokens":1}),
        json!({"op":"coordinator_feedback_prepare","thread_id":"telegram-7","user_id":7,
            "root":root,"submission":"{not json"}),
        json!({"op":"coordinator_feedback_mark","thread_id":"telegram-7","submission_id":"s",
            "queued":true}),
        json!({"op":"coordinator_open_ordinary_thread","thread_id":"telegram-7","root":root,
            "model":"mode:gone"}),
        json!({"op":"coordinator_last_user_message","thread_id":"telegram-7"}),
        json!({"op":"coordinator_service_config","root":root}),
    ];
    let mut answered: Vec<&str> = vec!["transcribe_audio"];
    for request in &requests {
        let reply = thread_op(home, root, request);
        let message = reply["message"].as_str().unwrap_or_default();
        assert!(
            !message.contains("thread-op answers") && !message.contains("parse the request"),
            "{request}: {reply}"
        );
        answered.push(request["op"].as_str().unwrap());
    }
    answered.sort_unstable();
    let mut listed = ops.clone();
    listed.sort_unstable();
    assert_eq!(listed, answered, "every listed operation is exercised here");
    let refused = thread_op(home, root, &json!({"op":"no_such_view","thread_id":"none"}));
    assert_eq!(refused["code"], "invalid", "{refused}");
}

/// The removed `@fast` modifier is refused before anything is written,
/// created, or queued, and the current selection stays; `mode:fast` (a mode
/// named `fast`) and plain specs still work.
#[test]
fn test_removed_fast_modifier_is_refused_on_input() {
    let home = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    let home = home.path();
    let root = root.path();
    let config = "model = \"anthropic:claude-sonnet-5\"\n[[model_modes]]\nname = \"fast\"\n\
                  description = \"quick checks\"\nprimary = \"anthropic:claude-haiku-5-5@low\"\n";
    fs::write(home.join("config.toml"), config).unwrap();
    let thread = "telegram--100-topic-41";
    write_thread(
        home,
        thread,
        &json!({"root_path": root, "model_override": "anthropic:claude-opus-5@high"}),
    );
    let thread_file = home.join("threads").join(format!("{thread}.jsonl"));
    let before = fs::read_to_string(&thread_file).unwrap();
    let same = |line: Value| thread_op(home, root, &line);
    let refused = |reply: &Value, fix: &str| {
        assert_eq!(reply["code"], "invalid", "{reply}");
        let message = reply["message"].as_str().unwrap_or_default();
        assert!(message.contains(&format!("use `{fix}`")), "{reply}");
    };

    // A thread pick (TUI and bot `/model`): the stored override stays.
    for (spec, fix) in [
        ("openai:gpt-6@high@fast", "openai:gpt-6@high"),
        ("openai-codex@work:gpt-6@fast", "openai-codex@work:gpt-6"),
    ] {
        let reply = same(json!({"op":"update_thread","thread_id":thread,"model":spec}));
        refused(&reply, fix);
    }
    assert_eq!(fs::read_to_string(&thread_file).unwrap(), before);

    // The chat default: the config file stays.
    refused(
        &same(json!({"op":"set_chat_model","root":root,"model":"openai:gpt-6@fast"})),
        "openai:gpt-6",
    );
    assert_eq!(
        fs::read_to_string(home.join("config.toml")).unwrap(),
        config
    );

    // A new topic's pick, and a new thread (`zdx engine send --model`): no
    // thread file is created.
    refused(
        &same(
            json!({"op":"topic_start","root":root,"source_thread_id":thread,
            "pick":"openai:gpt-6@fast@low"}),
        ),
        "openai:gpt-6@low",
    );
    refused(
        &same(
            json!({"op":"coordinator_open_ordinary_thread","thread_id":"telegram-8",
            "root":root,"model":"openai:gpt-6@fast"}),
        ),
        "openai:gpt-6",
    );
    assert!(!home.join("threads").join("telegram-8.jsonl").exists());

    // `mode:fast` and plain specs are accepted.
    let picked = same(json!({"op":"update_thread","thread_id":thread,"model":"mode:fast"}));
    assert_eq!(picked["reply"], "thread_updated", "{picked}");
    let opened = same(
        json!({"op":"coordinator_open_ordinary_thread","thread_id":"telegram-9",
        "root":root,"model":"anthropic:claude-opus-5@high"}),
    );
    assert!(opened["code"].is_null(), "{opened}");
    assert!(home.join("threads").join("telegram-9.jsonl").exists());
}
