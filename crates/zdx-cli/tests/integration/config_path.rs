use std::fs;

use predicates::prelude::*;
use serde_json::Value;
use tempfile::tempdir;

#[test]
fn test_config_path_command() {
    let dir = tempdir().unwrap();

    crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", dir.path())
        .args(["config", "path"])
        .assert()
        .success()
        .stdout(predicate::str::contains("config.toml"));
}

#[test]
fn test_config_init_creates_file() {
    let dir = tempdir().unwrap();
    let config_path = dir.path().join("config.toml");

    assert!(!config_path.exists());

    crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", dir.path())
        .args(["config", "init"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Created config at"));

    assert!(config_path.exists());

    let contents = fs::read_to_string(&config_path).unwrap();
    assert!(contents.contains("model ="));
    assert!(contents.contains("# max_tokens ="));
}

#[test]
fn test_config_init_fails_if_exists() {
    let dir = tempdir().unwrap();
    let config_path = dir.path().join("config.toml");

    fs::write(&config_path, "# existing config").unwrap();

    crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", dir.path())
        .args(["config", "init"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("already exists"));
}

#[test]
fn test_config_help_shows_subcommands() {
    crate::fixtures::zdx_cmd()
        .args(["config", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("path"))
        .stdout(predicate::str::contains("init"))
        .stdout(predicate::str::contains("get"))
        .stdout(predicate::str::contains("set"))
        .stdout(predicate::str::contains("unset"));
}

#[test]
fn test_config_get_set_unset() {
    let zdx_home = tempdir().unwrap();
    let isolated_cwd = tempdir().unwrap();

    // Init config
    config_cmd(&zdx_home, &isolated_cwd, &["config", "init"])
        .assert()
        .success();

    // Set model
    config_cmd(
        &zdx_home,
        &isolated_cwd,
        &["config", "set", "model", "test-model-1"],
    )
    .assert()
    .success()
    .stdout(predicate::str::contains("Set model"));

    // Get model
    config_cmd(&zdx_home, &isolated_cwd, &["config", "get", "model"])
        .assert()
        .success()
        .stdout(predicate::str::contains("test-model-1"));

    // Unset a key
    config_cmd(
        &zdx_home,
        &isolated_cwd,
        &["config", "unset", "bash_foreground_bound_secs"],
    )
    .assert()
    .success()
    .stdout(predicate::str::contains("Unset bash_foreground_bound_secs"));

    // Set array elements generically (e.g. model modes)
    config_cmd(
        &zdx_home,
        &isolated_cwd,
        &["config", "set", "model_modes.0.name", "fast"],
    )
    .assert()
    .success();

    config_cmd(
        &zdx_home,
        &isolated_cwd,
        &[
            "config",
            "set",
            "model_modes.0.primary",
            "google-antigravity:gemini-3.8-flash-high@high",
        ],
    )
    .assert()
    .success();

    // Plain get on array field works without --json
    config_cmd(&zdx_home, &isolated_cwd, &["config", "get", "model_modes"])
        .assert()
        .success()
        .stdout(predicate::str::contains("fast"))
        .stdout(predicate::str::contains("gemini-3.8-flash-high"));

    // Plain get on indexed field
    config_cmd(
        &zdx_home,
        &isolated_cwd,
        &["config", "get", "model_modes.0.primary"],
    )
    .assert()
    .success()
    .stdout(predicate::str::contains(
        "google-antigravity:gemini-3.8-flash-high@high",
    ));

    // Unset array element
    config_cmd(
        &zdx_home,
        &isolated_cwd,
        &["config", "unset", "model_modes.0"],
    )
    .assert()
    .success()
    .stdout(predicate::str::contains("Unset model_modes.0"));
}

#[test]
fn test_config_set_rejects_removed_keys() {
    let zdx_home = tempdir().unwrap();
    let isolated_cwd = tempdir().unwrap();

    config_cmd(&zdx_home, &isolated_cwd, &["config", "init"])
        .assert()
        .success();

    // The removed `thinking` key is rejected instead of silently ignored
    config_cmd(
        &zdx_home,
        &isolated_cwd,
        &["config", "set", "model_modes.0.thinking", "high"],
    )
    .assert()
    .failure()
    .stderr(predicate::str::contains("model_modes[0].thinking"))
    .stderr(predicate::str::contains("model spec"));

    // The removed `[[favorites]]` list is rejected and points at model modes
    config_cmd(
        &zdx_home,
        &isolated_cwd,
        &["config", "set", "favorites.0.alias", "Fast"],
    )
    .assert()
    .failure()
    .stderr(predicate::str::contains("`favorites` was removed"))
    .stderr(predicate::str::contains("model_modes"));

    // The removed top-level `thinking_level` key is rejected too
    config_cmd(
        &zdx_home,
        &isolated_cwd,
        &["config", "set", "thinking_level", "high"],
    )
    .assert()
    .failure()
    .stderr(predicate::str::contains("thinking_level"))
    .stderr(predicate::str::contains("model spec"));

    // Validation rejects invalid schema writes
    config_cmd(
        &zdx_home,
        &isolated_cwd,
        &[
            "config",
            "set",
            "bash_foreground_bound_secs",
            "not_a_number",
        ],
    )
    .assert()
    .failure()
    .stderr(predicate::str::contains("modified config would be invalid"));
}

/// Builds a `config` CLI invocation isolated to the given home and cwd.
fn config_cmd(
    zdx_home: &tempfile::TempDir,
    cwd: &tempfile::TempDir,
    args: &[&str],
) -> assert_cmd::Command {
    let mut cmd = crate::fixtures::zdx_cmd();
    cmd.current_dir(cwd.path()).env("ZDX_HOME", zdx_home.path());
    cmd.args(args);
    cmd
}

#[test]
fn test_bot_init_updates_global_telegram_config() {
    let zdx_home = tempdir().unwrap();
    let config_path = zdx_home.path().join("config.toml");

    crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .args([
            "bot",
            "init",
            "--bot-token",
            "123456:abc",
            "--user-id",
            "42",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Saved Telegram bot settings"));

    assert!(config_path.exists());
    let contents = fs::read_to_string(&config_path).unwrap();
    assert!(contents.contains("[telegram]"));
    assert!(contents.contains("bot_token = \"123456:abc\""));
    assert!(contents.contains("allowlist_user_ids = [42]"));
}

#[test]
fn test_bot_command_fails_when_token_is_missing() {
    let zdx_home = tempdir().unwrap();
    crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        // A temp HOME too: `zdx bot` would otherwise exec an installed
        // ~/.local/bin/zdx-go if the token check ever stopped first.
        .env("HOME", zdx_home.path())
        .env_remove("ZDX_GO")
        .env_remove("ZDX_TELEGRAM_BOT_TOKEN")
        .env_remove("TELEGRAM_BOT_TOKEN")
        .args(["bot"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("telegram.bot_token"));
}

#[test]
fn test_telegram_command_requires_bot_token() {
    let zdx_home = tempdir().unwrap();

    crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .env_remove("ZDX_TELEGRAM_BOT_TOKEN")
        .env_remove("TELEGRAM_BOT_TOKEN")
        .args([
            "telegram",
            "create-topic",
            "--chat-id",
            "-100123",
            "--name",
            "Test Topic",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Telegram bot token is required"));
}

/// `zdx telegram` sends through `zdx-go telegram`: without it nothing is
/// sent. The sender's own checks are tested in `apps/shared/telegram`.
#[test]
fn test_telegram_send_needs_the_go_sender() {
    let zdx_home = tempdir().unwrap();
    let send = |go: &std::path::Path| {
        let mut cmd = crate::fixtures::zdx_cmd();
        cmd.env("ZDX_HOME", zdx_home.path())
            .env("ZDX_GO", go)
            .env("ZDX_TELEGRAM_BOT_TOKEN", "123:test-token")
            .args([
                "telegram",
                "send-message",
                "--chat-id",
                "-100123",
                "--text",
                " ",
            ]);
        cmd
    };
    send(&zdx_home.path().join("missing-zdx-go"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("sending to Telegram needs it"));
}

/// `--silent` reaches the sender as `"silent": true` on both send types, and
/// a send without it carries `"silent": false`; the topic, receipt, and
/// destination record are the same either way. `create-topic` has no
/// `--silent`. The sender maps `silent` to `disable_notification` (tested in
/// `apps/shared/telegram/cli`).
#[cfg(unix)]
#[test]
fn test_telegram_silent_reaches_the_sender() {
    use std::os::unix::fs::PermissionsExt as _;

    let zdx_home = tempdir().unwrap();
    let requests = zdx_home.path().join("requests");
    fs::create_dir_all(&requests).unwrap();
    let go = zdx_home.path().join("fake-zdx-go");
    fs::write(
        &go,
        format!(
            "#!/bin/sh\nn=$(ls '{dir}' | wc -l | tr -d ' ')\ncat > '{dir}/'$n\necho '{{\"protocol\":2,\"chat_id\":-1001234567890,\"message_thread_id\":17,\"message_id\":'$((n + 100))',\"url\":\"https://t.me/c/1234567890/17/'$((n + 100))'\"}}'\n",
            dir = requests.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&go, fs::Permissions::from_mode(0o755)).unwrap();
    let document = zdx_home.path().join("report.txt");
    fs::write(&document, "report body").unwrap();
    let send = |args: &[&str]| -> Value {
        let output = crate::fixtures::zdx_cmd()
            .env("ZDX_HOME", zdx_home.path())
            .env("ZDX_GO", &go)
            .env("ZDX_TELEGRAM_BOT_TOKEN", "123:test-token")
            .env_remove("ZDX_THREAD_ID")
            .args(["telegram"])
            .args(args)
            .args([
                "--chat-id",
                "-1001234567890",
                "--message-thread-id",
                "17",
                "--json",
            ])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        serde_json::from_slice(&output).unwrap()
    };
    let doc = document.to_str().unwrap();
    let cases: [(&[&str], bool); 4] = [
        (&["send-message", "--text", "hi"], false),
        (&["send-message", "--text", "hi", "--silent"], true),
        (&["send-document", "--path", doc, "--caption", "cap"], false),
        (
            &[
                "send-document",
                "--path",
                doc,
                "--caption",
                "cap",
                "--silent",
            ],
            true,
        ),
    ];
    for (n, (args, silent)) in cases.iter().enumerate() {
        let receipt = send(args);
        assert_eq!(receipt["message_id"], 100 + n, "{receipt}");
        assert_eq!(receipt["message_thread_id"], 17, "{receipt}");
        assert_eq!(
            receipt["recorded_in_thread"], "telegram--1001234567890-topic-17",
            "{receipt}"
        );
        let request: Value =
            serde_json::from_str(&fs::read_to_string(requests.join(n.to_string())).unwrap())
                .unwrap();
        assert_eq!(request["protocol"], 2, "{request}");
        assert_eq!(request["silent"], *silent, "{args:?}: {request}");
        assert_eq!(request["message_thread_id"], 17, "{request}");
        assert_eq!(request["chat_id"], -1_001_234_567_890_i64, "{request}");
    }

    crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .env("ZDX_GO", &go)
        .env("ZDX_TELEGRAM_BOT_TOKEN", "123:test-token")
        .args([
            "telegram",
            "create-topic",
            "--chat-id",
            "-1001234567890",
            "--name",
            "Trip",
            "--silent",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--silent"));
    assert_eq!(fs::read_dir(&requests).unwrap().count(), 4, "nothing sent");
}

/// A fake `zdx-go` that saves each request as `<n>` and its argv as
/// `args<n>` in `requests`, and answers with a topic receipt (message id
/// `100 + n`).
#[cfg(unix)]
fn recording_sender(home: &std::path::Path) -> (std::path::PathBuf, std::path::PathBuf) {
    use std::os::unix::fs::PermissionsExt as _;

    let requests = home.join("requests");
    fs::create_dir_all(&requests).unwrap();
    let go = home.join("fake-zdx-go");
    fs::write(
        &go,
        format!(
            "#!/bin/sh\nn=$(ls '{dir}' | grep -v args | wc -l | tr -d ' ')\necho \"$@\" > '{dir}/args'$n\ncat > '{dir}/'$n\necho '{{\"protocol\":2,\"chat_id\":-1001234567890,\"message_thread_id\":17,\"message_id\":'$((n + 100))',\"url\":\"https://t.me/c/1234567890/17/'$((n + 100))'\"}}'\n",
            dir = requests.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&go, fs::Permissions::from_mode(0o755)).unwrap();
    (go, requests)
}

/// `zdx telegram ARGS` to topic 17 through `go`, as job thread
/// `job-example-20261216-120000`.
#[cfg(unix)]
fn telegram_to_topic(
    home: &std::path::Path,
    go: &std::path::Path,
    args: &[&str],
) -> assert_cmd::Command {
    let mut cmd = crate::fixtures::zdx_cmd();
    cmd.env("ZDX_HOME", home)
        .env("ZDX_GO", go)
        .env("ZDX_TELEGRAM_BOT_TOKEN", "123:test-token")
        .env("ZDX_THREAD_ID", "job-example-20261216-120000")
        .args(["telegram"])
        .args(args)
        .args(["--chat-id", "-1001234567890", "--message-thread-id", "17"]);
    cmd
}

/// `zdx telegram post` hands the authored Markdown to `zdx-go telegram post`
/// (which renders and checks it; tested in `apps/shared/telegram/cli`) with
/// the topic and `silent`, never the private context, and records the
/// authored Markdown with its context in the destination thread.
#[cfg(unix)]
#[test]
fn test_telegram_post_sends_markdown_through_the_sender() {
    let zdx_home = tempdir().unwrap();
    let (go, requests) = recording_sender(zdx_home.path());
    let markdown = "**Renew the example permit.** Due Friday.\n\n- **Evidence:** office page\n- **Your call:** submit";
    let context = "PRIVATE-CONTEXT-SENTINEL ref ABC123";
    let text = format!("\n{markdown}\n");
    let args = [
        "post",
        "--text",
        &text,
        "--silent",
        "--context",
        context,
        "--json",
    ];
    let output = telegram_to_topic(zdx_home.path(), &go, &args)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let receipt: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(receipt["message_id"], 100, "{receipt}");
    assert_eq!(
        receipt["recorded_in_thread"], "telegram--1001234567890-topic-17",
        "{receipt}"
    );
    let called = fs::read_to_string(requests.join("args0")).unwrap();
    assert_eq!(called.trim(), "telegram post");
    let raw = fs::read_to_string(requests.join("0")).unwrap();
    assert!(!raw.contains("PRIVATE-CONTEXT-SENTINEL"), "{raw}");
    let request: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(request["protocol"], 2, "{request}");
    assert_eq!(request["text"], text, "{request}");
    assert_eq!(request["silent"], true, "{request}");
    assert_eq!(request["message_thread_id"], 17, "{request}");
    assert!(request.get("parse_mode").is_none(), "{request}");

    let thread = fs::read_to_string(
        zdx_home
            .path()
            .join("threads")
            .join("telegram--1001234567890-topic-17.jsonl"),
    )
    .unwrap();
    let posted: Value = thread
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|event| event["type"] == "posted")
        .expect("posted event");
    assert_eq!(posted["text"], markdown, "{posted}");
    assert_eq!(posted["context"], context, "{posted}");
    assert_eq!(
        posted["source_thread_id"], "job-example-20261216-120000",
        "{posted}"
    );
}

/// Chat-reply controls in a post are refused before the sender runs,
/// `send-message` keeps its raw HTML default, and `post --help` carries the
/// writing guide.
#[cfg(unix)]
#[test]
fn test_telegram_post_refuses_reply_controls_and_keeps_send_message_raw() {
    let zdx_home = tempdir().unwrap();
    let (go, requests) = recording_sender(zdx_home.path());
    let controls = "Done.\n<followups><followup>Mark it done</followup></followups>";
    telegram_to_topic(zdx_home.path(), &go, &["post", "--text", controls])
        .assert()
        .failure()
        .stderr(predicate::str::contains("work only in a chat reply"));
    assert!(!requests.join("0").exists(), "nothing reached the sender");

    telegram_to_topic(
        zdx_home.path(),
        &go,
        &["send-message", "--text", "<b>raw</b>"],
    )
    .assert()
    .success();
    assert_eq!(
        fs::read_to_string(requests.join("args0")).unwrap().trim(),
        "telegram send-message"
    );
    let request: Value =
        serde_json::from_str(&fs::read_to_string(requests.join("0")).unwrap()).unwrap();
    assert_eq!(request["parse_mode"], "html", "{request}");
    assert_eq!(request["text"], "<b>raw</b>", "{request}");

    crate::fixtures::zdx_cmd()
        .env("ZDX_HOME", zdx_home.path())
        .args(["telegram", "post", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("## Length and formatting"))
        .stdout(predicate::str::contains(
            "Leave a blank line between paragraphs",
        ));
}

/// `set-setting` checks the change against every layer before it writes, a
/// dry run writes nothing, the JSON names the file and which workspaces read
/// it, and `reset-setting` removes the key again. `workspaces --json` then
/// lists each mode of `model_modes`.
#[test]
fn test_config_set_and_reset_setting() {
    let home = tempdir().unwrap();
    let zdx_home = home.path().join(".zdx");
    let project = home.path().join("proj");
    fs::create_dir_all(&zdx_home).unwrap();
    fs::create_dir_all(project.join(".zdx")).unwrap();
    fs::write(
        zdx_home.join("config.toml"),
        "model = \"openai:gpt-6@high\"\n\n[[model_modes]]\nname = \"fast\"\ndescription = \"quick\"\nprimary = \"openai:gpt-6@low\"\n",
    )
    .unwrap();
    let overlay = project.join(".zdx").join("config.toml");
    let zdx = |args: &[&str]| {
        let mut cmd = crate::fixtures::zdx_cmd();
        cmd.env("ZDX_HOME", &zdx_home)
            .env("HOME", home.path())
            .current_dir(&project)
            .args(args);
        cmd
    };
    let json = |args: &[&str]| -> Value {
        serde_json::from_slice(&zdx(args).assert().success().get_output().stdout).unwrap()
    };

    zdx(&["config", "set-setting", "model", "mode:nope", "--dry-run"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("names no configured model mode"));
    let dry = json(&[
        "config",
        "set-setting",
        "model",
        "mode:fast",
        "--dry-run",
        "--json",
    ]);
    assert_eq!(dry["changed"], true);
    assert_eq!(dry["reach"]["reads"], serde_json::json!(["proj"]));
    assert!(!overlay.exists(), "a dry run writes nothing");

    let wrote = json(&["config", "set-setting", "model", "mode:fast", "--json"]);
    assert_eq!(wrote["setting"]["value"], "mode:fast");
    assert_eq!(wrote["setting"]["resolves_to"], "openai:gpt-6@low");
    assert_eq!(
        fs::read_to_string(&overlay).unwrap().trim(),
        "model = \"mode:fast\""
    );

    zdx(&["config", "set-setting", "subagents.enabled", "maybe"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("`on` or `off`"));

    let reset = json(&["config", "reset-setting", "model", "--json"]);
    assert_eq!(reset["changed"], true);
    assert_eq!(reset["setting"]["value"], "openai:gpt-6@high");
    assert_eq!(reset["setting"]["source"]["layer"], "global");

    let modes = r#"[{"name":"fast","description":"quick","primary":"openai:gpt-6@medium","alternatives":[]}]"#;
    json(&[
        "config",
        "set-setting",
        "model_modes",
        modes,
        "--global",
        "--json",
    ]);
    let global = fs::read_to_string(zdx_home.join("config.toml")).unwrap();
    assert!(
        global.contains("primary = \"openai:gpt-6@medium\""),
        "{global}"
    );

    let reports = json(&["config", "workspaces", "--json"]);
    let setting = reports[0]["settings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|setting| setting["key"] == "model_modes")
        .unwrap()
        .clone();
    assert_eq!(setting["modes"][0]["name"], "fast");
    assert_eq!(setting["modes"][0]["thinking"], "medium");
}
