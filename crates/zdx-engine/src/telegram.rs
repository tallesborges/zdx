//! Outbound Telegram: create a forum topic, post a Markdown message, send a
//! raw message, send a document, for the `zdx telegram` CLI subcommands and
//! the native `telegram` tool.
//!
//! Rust resolves the bot token from config and records each delivered post
//! in the destination conversation's thread ([`record_post`]; Rust is the
//! one writer of thread files). Talking to Telegram is the Go client's: each
//! send runs `zdx-go telegram <command>` (`apps/shared/telegram/cli`) with
//! the token in its environment, one JSON request on stdin, and one JSON
//! reply (the receipt, or an error with its delivery class) on stdout. That
//! client validates the request, applies Telegram's limits, retries explicit
//! flood refusals, never resends an ambiguous send, and logs one
//! `Telegram call` line (`client=outbound`) per attempt on its stderr, which
//! is forwarded here to the zdx log.

use std::path::Path;
use std::process::Stdio;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt as _;

use crate::config::Config;

/// The request and reply version of `zdx-go telegram` (its `cli.Protocol`).
const PROTOCOL: u64 = 2;

/// Environment variable that carries the bot token to `zdx-go telegram`.
const TOKEN_ENV: &str = "ZDX_TELEGRAM_BOT_TOKEN";

/// Receipt for one message Telegram accepted: the ids from its answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SentMessage {
    pub chat_id: i64,
    /// Forum topic the message landed in; `None` for the General topic or a
    /// chat without topics.
    pub message_thread_id: Option<i64>,
    pub message_id: i64,
    /// `t.me/c` link to the message; `None` where Telegram has no such link
    /// (private chats and basic groups).
    pub url: Option<String>,
}

/// Thread id of the bot conversation for a chat or forum topic:
/// `telegram-{chat_id}-topic-{topic_id}` in a topic, `telegram-{chat_id}`
/// otherwise. The bot runs every message there through this id.
#[must_use]
pub fn conversation_thread_id(chat_id: i64, topic_id: Option<i64>) -> String {
    match topic_id {
        Some(topic_id) => format!("telegram-{chat_id}-topic-{topic_id}"),
        None => format!("telegram-{chat_id}"),
    }
}

/// Inverse of [`conversation_thread_id`] for topic threads: `(chat_id,
/// topic_id)` from a `telegram-{chat_id}-topic-{topic_id}` id, `None` for
/// anything else.
#[must_use]
pub fn parse_topic_conversation_id(thread_id: &str) -> Option<(i64, i64)> {
    let rest = thread_id.strip_prefix("telegram-")?;
    let (chat, topic) = rest.rsplit_once("-topic-")?;
    Some((chat.parse().ok()?, topic.parse().ok()?))
}

/// `t.me/c/<internal_id>/<topic_id>` link to a supergroup forum topic. `None`
/// for private chats and basic groups, which have no such link.
#[must_use]
pub fn topic_link(chat_id: i64, topic_id: i64) -> Option<String> {
    let internal = chat_id.to_string();
    let internal = internal.strip_prefix("-100")?;
    (!internal.is_empty() && topic_id > 0).then(|| format!("https://t.me/c/{internal}/{topic_id}"))
}

/// What one send carried, for [`record_post`].
#[derive(Debug, Clone, Copy, Default)]
pub struct PostDetails<'a> {
    /// Message text, or a document's caption.
    pub text: Option<&'a str>,
    /// Path of a sent document.
    pub file: Option<&'a Path>,
    /// Background for later replies, not shown in the chat.
    pub context: Option<&'a str>,
    /// Thread of the run that sent it.
    pub source_thread_id: Option<&'a str>,
}

/// Records a delivered message in the destination conversation's thread, so
/// a later message there (a reply or an ordinary one) runs with it as
/// context, and links it to the sender's thread (`core::posted::PostLink`)
/// so the sender's later runs find that conversation. Follows one `alias_to`
/// hop, like the bot. Returns the thread it
/// was written to, or `None` when the destination is the sender's own thread,
/// which already holds the send as a tool call.
///
/// # Errors
/// Returns an error if the thread cannot be written. The message is already
/// delivered then; callers report the error and must not resend.
pub fn record_post(sent: &SentMessage, details: PostDetails<'_>) -> Result<Option<String>> {
    use crate::core::posted::PostedMessage;
    use crate::core::thread_persistence::{Thread, ThreadEvent, read_thread_alias};

    let effective = |id: &str| match read_thread_alias(id) {
        Ok(Some(source)) => source,
        _ => id.to_string(),
    };
    let target = effective(&conversation_thread_id(
        sent.chat_id,
        sent.message_thread_id,
    ));
    let source_thread_id = details
        .source_thread_id
        .map(str::trim)
        .filter(|id| !id.is_empty());
    if source_thread_id.is_some_and(|source| effective(source) == target) {
        return Ok(None);
    }

    let post = PostedMessage {
        surface: "telegram".to_string(),
        chat_id: sent.chat_id,
        topic_id: sent.message_thread_id,
        message_id: sent.message_id,
        url: sent.url.clone(),
        text: details.text.map(str::to_string),
        file: details.file.map(|path| path.display().to_string()),
        context: details.context.map(str::to_string),
        source_thread_id: source_thread_id.map(str::to_string),
    }
    .normalized();
    let event = ThreadEvent::posted(post);
    Thread::with_id(target.clone())
        .and_then(|mut thread| thread.append(&event))
        .with_context(|| format!("record posted message in thread {target}"))?;
    if let (Some(source), ThreadEvent::Posted { post, ts }) = (source_thread_id, &event) {
        let link = crate::core::posted::PostLink::new(ts, &target, post);
        if let Err(err) =
            crate::core::posted::append_link(&crate::config::paths::zdx_home(), source, &link)
        {
            tracing::warn!(
                error = %format!("{err:#}"),
                "Linking posted Telegram message to its sender failed"
            );
        }
    }
    Ok(Some(target))
}

/// A send `zdx-go telegram` refused or could not complete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundError {
    /// What it means for delivery: `invalid` and `not_sent` sent nothing,
    /// `rejected` and `flood_wait` were refused by Telegram, `unknown` may
    /// have been delivered and must not be sent again.
    pub class: String,
    pub message: String,
}

impl std::fmt::Display for OutboundError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for OutboundError {}

/// Posts a message written in the Markdown of a Telegram chat reply and
/// returns Telegram's receipt for it. The sender renders it with the bot's
/// converter (raw HTML is shown as written, not passed through), refuses it
/// when the rendered message shows nothing or exceeds Telegram's limit, and
/// sends it as HTML once, without repair or a plain-text fallback. A
/// `<followups>` block or a `<media>` tag is refused before the sender runs:
/// only a chat reply acts on them. `silent` as in [`send_message`].
///
/// # Errors
/// As [`send_message`].
pub async fn post_message(
    token: &str,
    chat_id: i64,
    message_thread_id: Option<i64>,
    text: &str,
    silent: bool,
) -> Result<SentMessage> {
    if crate::core::chat_turn::has_reply_controls(text) {
        return Err(OutboundError {
            class: "invalid".to_string(),
            message: "`<followups>` and `<media>` blocks work only in a chat reply; a post shows no buttons or attachments. Remove them, and send files with send-document".to_string(),
        }
        .into());
    }
    let reply = call(
        token,
        "post",
        json!({
            "chat_id": chat_id,
            "message_thread_id": message_thread_id,
            "text": text,
            "silent": silent,
        }),
    )
    .await?;
    receipt(reply)
}

/// Sends a text message and returns Telegram's receipt for it. `parse_mode`
/// is `html` (the default), `markdown`, `markdown-v2`, or `plain`; the text
/// goes as given, without repair or a plain-text fallback. `silent` sets
/// Telegram's `disable_notification`: recipients get a notification without
/// sound.
///
/// # Errors
/// An [`OutboundError`] when the sender refused the request or the send
/// failed; another error when the sender could not run.
pub async fn send_message(
    token: &str,
    chat_id: i64,
    message_thread_id: Option<i64>,
    text: &str,
    parse_mode: Option<&str>,
    silent: bool,
) -> Result<SentMessage> {
    let reply = call(
        token,
        "send-message",
        json!({
            "chat_id": chat_id,
            "message_thread_id": message_thread_id,
            "text": text,
            "parse_mode": parse_mode.unwrap_or_default(),
            "silent": silent,
        }),
    )
    .await?;
    receipt(reply)
}

/// Sends a local file as a document, with an optional plain-text caption,
/// and returns Telegram's receipt for it. `silent` as in [`send_message`].
///
/// # Errors
/// As [`send_message`]. A file over Telegram's 50 MB bot limit is refused
/// from its size before it is read, as not sent.
pub async fn send_document(
    token: &str,
    chat_id: i64,
    message_thread_id: Option<i64>,
    path: &Path,
    caption: Option<&str>,
    silent: bool,
) -> Result<SentMessage> {
    let reply = call(
        token,
        "send-document",
        json!({
            "chat_id": chat_id,
            "message_thread_id": message_thread_id,
            "path": path,
            "caption": caption.unwrap_or_default(),
            "silent": silent,
        }),
    )
    .await?;
    receipt(reply)
}

/// Creates a forum topic and returns its `message_thread_id`. It cannot be
/// silent: Telegram's `createForumTopic` has no `disable_notification`.
///
/// # Errors
/// As [`send_message`].
pub async fn create_topic(token: &str, chat_id: i64, name: &str) -> Result<i64> {
    let reply = call(
        token,
        "create-topic",
        json!({"chat_id": chat_id, "name": name}),
    )
    .await?;
    reply["message_thread_id"]
        .as_i64()
        .context("the telegram reply has no message_thread_id")
}

fn receipt(reply: Value) -> Result<SentMessage> {
    serde_json::from_value(reply).context("the telegram reply is not a send receipt")
}

async fn call(token: &str, command: &str, request: Value) -> Result<Value> {
    let program = zdx_tools::go_helper::program("sending to Telegram needs it").map_err(|err| {
        OutboundError {
            class: "not_sent".to_string(),
            message: err.message(),
        }
    })?;
    call_at(&program, token, command, request).await
}

/// Runs `program telegram <command>` on one request and returns the reply
/// object (without `error`).
async fn call_at(program: &Path, token: &str, command: &str, mut request: Value) -> Result<Value> {
    request["protocol"] = json!(PROTOCOL);
    let line = serde_json::to_vec(&request).context("encode the telegram request")?;
    let mut child = tokio::process::Command::new(program)
        .args(["telegram", command])
        .env(TOKEN_ENV, token)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|err| OutboundError {
            class: "not_sent".to_string(),
            message: format!("start {} telegram: {err}", program.display()),
        })?;
    if let Some(mut stdin) = child.stdin.take() {
        // A sender that exits before reading answers on stdout anyway.
        let _ = stdin.write_all(&line).await;
    }
    let output = child
        .wait_with_output()
        .await
        .with_context(|| format!("run {} telegram", program.display()))?;

    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut attempted = false;
    let mut detail = None;
    for line in stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        if forward_log(line) {
            attempted = true;
        } else if detail.is_none() {
            detail = Some(line.to_string());
        }
    }

    let reply: Option<Value> = serde_json::from_slice(&output.stdout).ok();
    let Some(reply) = reply.filter(|reply| reply["protocol"] == json!(PROTOCOL)) else {
        let detail = detail
            .unwrap_or_else(|| format!("{} without a protocol {PROTOCOL} reply", output.status));
        let (class, outcome) = if attempted {
            ("unknown", "and the message may have been delivered")
        } else {
            ("not_sent", "(is it from another build?)")
        };
        return Err(OutboundError {
            class: class.to_string(),
            message: format!(
                "{} telegram gave no usable answer {outcome}: {detail}",
                program.display()
            ),
        }
        .into());
    };
    if let Some(error) = reply.get("error") {
        let text = |key: &str| error[key].as_str().unwrap_or_default().to_string();
        return Err(OutboundError {
            class: text("class"),
            message: text("message"),
        }
        .into());
    }
    Ok(reply)
}

/// Logs one `Telegram call` line of the sender (Go `slog` text: `time=…
/// level=… msg=… key=value…`) through tracing. Returns `false` for any other
/// line, which is not logged here.
fn forward_log(line: &str) -> bool {
    let Some((_, rest)) = line
        .strip_prefix("time=")
        .and_then(|rest| rest.split_once(' '))
    else {
        return false;
    };
    let Some((level, rest)) = rest
        .strip_prefix("level=")
        .and_then(|rest| rest.split_once(' '))
    else {
        return false;
    };
    if !rest.starts_with("msg=\"Telegram call") {
        return false;
    }
    match level {
        "ERROR" => tracing::error!(target: "zdx::telegram", "{rest}"),
        "WARN" => tracing::warn!(target: "zdx::telegram", "{rest}"),
        "DEBUG" => tracing::debug!(target: "zdx::telegram", "{rest}"),
        _ => tracing::info!(target: "zdx::telegram", "{rest}"),
    }
    true
}

/// Resolves the bot token from an explicit override, config, then environment.
///
/// # Errors
/// Returns an error when no token is configured.
pub fn resolve_bot_token(config: &Config, override_token: Option<&str>) -> Result<String> {
    let candidates = [
        override_token.map(str::to_string),
        config.telegram.bot_token.clone(),
        std::env::var("ZDX_TELEGRAM_BOT_TOKEN").ok(),
        std::env::var("TELEGRAM_BOT_TOKEN").ok(),
    ];

    for candidate in candidates.into_iter().flatten() {
        let trimmed = candidate.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }

    bail!(
        "Telegram bot token is required (set telegram.bot_token, ZDX_TELEGRAM_BOT_TOKEN, or TELEGRAM_BOT_TOKEN)"
    )
}

/// What a Telegram gateway process needs to serve the bot: the bot's
/// resolved runtime (the token only on request), the Mini App server, the
/// bot root, and each profile's chat binding. Printed by
/// `zdx telegram settings`.
#[derive(Debug, Clone, Serialize)]
pub struct GatewaySettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bot_token: Option<String>,
    pub allowlist_user_ids: Vec<i64>,
    /// Includes every profile chat.
    pub allowlist_chat_ids: Vec<i64>,
    pub server: GatewayServer,
    /// `[telegram.share]`, when configured.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub share: Option<GatewayShare>,
    /// Root of chats without a profile.
    pub root: std::path::PathBuf,
    pub profiles: Vec<GatewayProfile>,
    /// Every config file that feeds these settings or a profile's config
    /// ([`watched_config_layers`]), absolute, existing or not: a change to
    /// any of them means the profile configs must be read again.
    pub config_layers: Vec<std::path::PathBuf>,
}

/// Every config file that feeds the bot-level config at `root` or any
/// Telegram profile's config (the layers of each profile's cwd), in order,
/// without repeats. Files that do not exist yet are included: creating one
/// is a change. The bot reloads when any of them changes; the gateway reads
/// the list from its settings.
#[must_use]
pub fn watched_config_layers(root: &Path, config: &Config) -> Vec<std::path::PathBuf> {
    let mut layers = crate::config::paths::config_layer_paths_for(root);
    for profile in config.telegram.profiles.values() {
        let cwd = profile.cwd_path();
        let cwd = cwd.canonicalize().unwrap_or(cwd);
        for path in crate::config::paths::config_layer_paths_for(&cwd) {
            if !layers.contains(&path) {
                layers.push(path);
            }
        }
    }
    layers
}

#[derive(Debug, Clone, Serialize)]
pub struct GatewayServer {
    pub enabled: bool,
    pub port: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mini_app_url: Option<String>,
}

/// Artifact sharing for the gateway. The admin token is included only with
/// `include_token`, like the bot token.
#[derive(Debug, Clone, Serialize)]
pub struct GatewayShare {
    pub enabled: bool,
    pub base_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub admin_token: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct GatewayProfile {
    pub name: String,
    pub chat_id: i64,
    /// The profile's root, as turns in its chat run (canonicalized when it
    /// exists).
    pub cwd: std::path::PathBuf,
    pub orchestrator: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker_root: Option<String>,
}

/// `[telegram.share]` of the global config file only. The share admin token
/// can publish anything, so a workspace overlay must not be able to send it
/// to another `base_url`. Only that table is read: the global file alone
/// need not be a complete config.
fn global_share_config() -> Result<Option<crate::config::TelegramShareConfig>> {
    let path = crate::config::paths::config_path();
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(anyhow::Error::new(error).context(format!("read {}", path.display())));
        }
    };
    let doc: toml::Value =
        toml::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
    let Some(table) = doc
        .get("telegram")
        .and_then(|telegram| telegram.get("share"))
    else {
        return Ok(None);
    };
    table
        .clone()
        .try_into()
        .map(Some)
        .with_context(|| format!("read [telegram.share] in {}", path.display()))
}

/// Resolves [`GatewaySettings`] the way the bot resolves its own runtime.
///
/// # Errors
/// Returns an error when the Telegram runtime is not validly configured (no
/// token, no allowed user, a broken profile).
pub fn gateway_settings(
    config: &Config,
    root: &Path,
    include_token: bool,
) -> Result<GatewaySettings> {
    let runtime = config.resolve_telegram_runtime()?;
    let profiles = config
        .telegram
        .profiles
        .iter()
        .map(|(name, profile)| {
            let cwd = profile.cwd_path();
            GatewayProfile {
                name: name.clone(),
                chat_id: profile.chat_id,
                cwd: cwd.canonicalize().unwrap_or(cwd),
                orchestrator: profile.orchestrator,
                worker_root: profile.worker_root.clone(),
            }
        })
        .collect();
    let server = config.telegram.server.clone().unwrap_or_default();
    let share = global_share_config()?.map(|share| GatewayShare {
        enabled: share.enabled,
        base_url: share.base_url.clone(),
        admin_token: if include_token {
            share.resolved_admin_token()
        } else {
            None
        },
    });
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    Ok(GatewaySettings {
        bot_token: include_token.then_some(runtime.bot_token),
        allowlist_user_ids: runtime.allowlist_user_ids,
        allowlist_chat_ids: runtime.allowlist_chat_ids,
        server: GatewayServer {
            enabled: server.enabled,
            port: server.port,
            mini_app_url: server.mini_app_url,
        },
        share,
        config_layers: watched_config_layers(&root, config),
        root,
        profiles,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The watched layers are the root's, then each profile cwd's new ones,
    /// absolute, without repeats, including files that do not exist yet.
    #[test]
    fn watched_layers_cover_root_and_profile_cwds() {
        let home = crate::test_support::temp_zdx_home();
        let root = home.path().join("root");
        let project = home.path().join("project");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        let mut config = Config::default();
        for (name, chat_id, cwd) in [("a", -1, &project), ("b", -2, &project), ("c", -3, &root)] {
            config.telegram.profiles.insert(
                name.to_string(),
                crate::config::TelegramProfileConfig {
                    chat_id,
                    cwd: cwd.display().to_string(),
                    orchestrator: false,
                    worker_root: None,
                },
            );
        }
        let layers = watched_config_layers(&root, &config);
        let root_layers = crate::config::paths::config_layer_paths_for(&root);
        assert_eq!(layers[..root_layers.len()], root_layers[..]);
        let project_layer = project
            .canonicalize()
            .unwrap()
            .join(".zdx")
            .join("config.toml");
        assert!(layers.contains(&project_layer), "{layers:?}");
        assert!(!project_layer.exists());
        let mut unique = layers.clone();
        unique.dedup();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), layers.len(), "no repeats");
        assert!(layers.iter().all(|path| path.is_absolute()));
    }

    #[cfg(unix)]
    fn script(dir: &Path, body: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let path = dir.join("fake-zdx-go");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// The request goes on stdin with the protocol, the token only in the
    /// environment, and the receipt comes back from stdout.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_sender_gets_the_token_in_its_environment_and_returns_the_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let program = script(
            dir.path(),
            &format!(
                r#"cat > "{dir}/request"; printf '%s' "${TOKEN_ENV}" > "{dir}/token"; echo "$@" > "{dir}/args"
echo 'time=2026-01-01T00:00:00Z level=INFO msg="Telegram call" client=outbound' >&2
echo '{{"protocol":2,"chat_id":-1001234567890,"message_thread_id":17,"message_id":4242,"url":"https://t.me/c/1234567890/17/4242"}}'"#,
                dir = dir.path().display()
            ),
        );
        let reply = call_at(
            &program,
            "123:test-token",
            "send-message",
            json!({"chat_id": -1_001_234_567_890_i64, "text": "hello"}),
        )
        .await
        .expect("reply");
        assert_eq!(
            receipt(reply).expect("receipt"),
            SentMessage {
                chat_id: -1_001_234_567_890,
                message_thread_id: Some(17),
                message_id: 4242,
                url: Some("https://t.me/c/1234567890/17/4242".to_string()),
            }
        );
        let read = |name: &str| std::fs::read_to_string(dir.path().join(name)).unwrap();
        assert_eq!(read("token"), "123:test-token");
        assert_eq!(read("args").trim(), "telegram send-message");
        let request: Value = serde_json::from_str(&read("request")).unwrap();
        assert_eq!(request["protocol"], 2);
        assert_eq!(request["text"], "hello");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_refusal_keeps_its_class_and_a_missing_reply_says_why() {
        let dir = tempfile::tempdir().unwrap();
        let program = script(
            dir.path(),
            r#"cat >/dev/null; echo '{"protocol":2,"error":{"class":"rejected","message":"Telegram API error for sendMessage (400): Bad Request: chat not found"}}'; exit 1"#,
        );
        let err = call_at(&program, "t", "send-message", json!({}))
            .await
            .unwrap_err();
        let err = err.downcast_ref::<OutboundError>().expect("outbound error");
        assert_eq!(err.class, "rejected");
        assert!(err.message.contains("chat not found"), "{err}");

        let old = script(
            dir.path(),
            "cat >/dev/null; echo 'zdx-go: unknown command \"telegram\"' >&2; echo usage >&2; exit 2",
        );
        let err = call_at(&old, "t", "send-message", json!({}))
            .await
            .unwrap_err();
        let err = err.downcast_ref::<OutboundError>().expect("outbound error");
        assert_eq!(err.class, "not_sent");
        assert!(err.message.contains("another build"), "{err}");
        assert!(
            err.message.ends_with("unknown command \"telegram\""),
            "{err}"
        );

        let crashed = script(
            dir.path(),
            r#"cat >/dev/null; echo 'time=x level=INFO msg="Telegram call" outcome=ok' >&2; exit 3"#,
        );
        let err = call_at(&crashed, "t", "send-message", json!({}))
            .await
            .unwrap_err();
        let err = err.downcast_ref::<OutboundError>().expect("outbound error");
        assert_eq!(err.class, "unknown", "a call was made: {err}");
        assert!(err.message.contains("may have been delivered"), "{err}");
    }

    /// The real sender refuses an invalid request before any network call.
    #[tokio::test]
    async fn the_real_sender_refuses_invalid_requests() {
        if !zdx_tools::go_helper::available_for_tests() {
            return;
        }
        for err in [
            send_message("123:t", -100, None, " \n", None, false).await,
            send_message("123:t", -100, None, "hi", Some("rst"), false).await,
        ] {
            let err = err.unwrap_err();
            let err = err.downcast_ref::<OutboundError>().expect("outbound error");
            assert_eq!(err.class, "invalid", "{err}");
        }
        let err = send_message("123:t", -100, None, "", None, false)
            .await
            .unwrap_err();
        assert_eq!(err.to_string(), "text must not be empty");
        let err = create_topic("123:t", -100, " ").await.unwrap_err();
        assert_eq!(err.to_string(), "topic name must not be empty");
        for (text, want) in [
            (" \n", "text must not be empty"),
            ("![](image.png)", "text shows nothing once formatted"),
        ] {
            let err = post_message("123:t", -100, None, text, false)
                .await
                .unwrap_err();
            let err = err.downcast_ref::<OutboundError>().expect("outbound error");
            assert_eq!(
                (err.class.as_str(), err.message.as_str()),
                ("invalid", want)
            );
        }
    }

    /// Chat-reply controls are refused before the sender runs, so nothing
    /// can reach Telegram and no `zdx-go` is needed to refuse them.
    #[tokio::test]
    async fn a_post_with_reply_controls_is_refused_before_the_sender() {
        for text in [
            "Done.\n<followups><followup>Mark it done</followup></followups>",
            "Report: <media>/tmp/example/private-report.pdf</media>",
        ] {
            let err = post_message("123:t", -100, Some(7), text, true)
                .await
                .unwrap_err();
            let err = err.downcast_ref::<OutboundError>().expect("outbound error");
            assert_eq!(err.class, "invalid", "{err}");
            assert!(err.message.contains("work only in a chat reply"), "{err}");
        }
    }

    #[test]
    fn only_call_lines_are_forwarded() {
        assert!(forward_log(
            r#"time=2026-01-01T00:00:00Z level=WARN msg="Telegram call" client=outbound outcome=rejected"#
        ));
        assert!(!forward_log("zdx-go: unknown command"));
        assert!(!forward_log(r#"time=x level=INFO msg="something else""#));
    }
}

#[cfg(test)]
mod record_tests {
    use super::*;
    use crate::core::posted::PostedMessage;
    use crate::core::thread_persistence::{
        Thread, ThreadEvent, load_thread_events, load_thread_replay,
    };

    fn posts(thread_id: &str) -> Vec<(String, PostedMessage)> {
        load_thread_events(thread_id)
            .expect("events")
            .into_iter()
            .filter_map(|event| match event {
                ThreadEvent::Posted { post, ts } => Some((ts, post)),
                _ => None,
            })
            .collect()
    }

    fn sent(topic: Option<i64>, message_id: i64) -> SentMessage {
        SentMessage {
            chat_id: -1_001_234_567_890,
            message_thread_id: topic,
            message_id,
            url: Some(match topic {
                Some(topic) => format!("https://t.me/c/1234567890/{topic}/{message_id}"),
                None => format!("https://t.me/c/1234567890/{message_id}"),
            }),
        }
    }

    /// The shared path behind the CLI and the tool: a delivered message lands
    /// in the destination conversation's thread with its context and sender,
    /// and replay turns it into the note for the next user message.
    #[test]
    fn a_delivered_message_is_recorded_in_the_destination_thread() {
        let _home = crate::test_support::temp_zdx_home();
        let text = "⏰ Pay the cleaner: due 30/10";
        let sent = sent(Some(69), 70);

        let recorded = record_post(
            &sent,
            PostDetails {
                text: Some(text),
                context: Some("  Expected: R$ 100,00 (to be confirmed)  "),
                source_thread_id: Some("job-example-1"),
                ..PostDetails::default()
            },
        )
        .expect("record");
        let thread_id = "telegram--1001234567890-topic-69";
        assert_eq!(recorded.as_deref(), Some(thread_id));

        let posts = posts(thread_id);
        assert_eq!(posts.len(), 1);
        let post = &posts[0].1;
        assert_eq!(post.message_id, 70);
        assert_eq!(post.topic_id, Some(69));
        assert_eq!(post.text.as_deref(), Some(text));
        assert_eq!(
            post.context.as_deref(),
            Some("Expected: R$ 100,00 (to be confirmed)")
        );
        assert_eq!(post.source_thread_id.as_deref(), Some("job-example-1"));
        assert_eq!(post.url.as_deref(), Some("https://t.me/c/1234567890/69/70"));

        let links =
            crate::core::posted::links_from(&crate::config::paths::zdx_home(), "job-example-1")
                .expect("links");
        assert_eq!(links.len(), 1, "the sender's later runs can find the post");
        assert_eq!(links[0].target_thread_id, thread_id);
        assert_eq!(links[0].message_id, 70);
        assert_eq!(links[0].ts, posts[0].0);

        let replay = load_thread_replay(thread_id).expect("replay");
        assert!(replay.messages.is_empty());
        let note = replay.trailing_note.expect("note");
        assert!(note.contains("by thread job-example-1"), "{note}");
        assert!(
            note.contains("Expected: R$ 100,00 (to be confirmed)"),
            "{note}"
        );
    }

    #[test]
    fn a_send_into_the_senders_own_thread_is_not_recorded() {
        let _home = crate::test_support::temp_zdx_home();
        let own = conversation_thread_id(-1_001_234_567_890, Some(5));
        let recorded = record_post(
            &sent(Some(5), 9),
            PostDetails {
                text: Some("hi"),
                source_thread_id: Some(&own),
                ..PostDetails::default()
            },
        )
        .expect("record");
        assert_eq!(recorded, None);
        assert!(posts(&own).is_empty());
    }

    /// A resumed topic reads its history from the source thread, so the post
    /// goes there; a sender running in that source thread is the same thread.
    #[test]
    fn records_follow_one_alias_hop() {
        let _home = crate::test_support::temp_zdx_home();
        let topic = conversation_thread_id(-1_001_234_567_890, Some(8));
        Thread::with_id(topic.clone())
            .expect("thread")
            .set_alias(Some("source-thread".to_string()))
            .expect("alias");

        let recorded = record_post(
            &sent(Some(8), 3),
            PostDetails {
                text: Some("hi"),
                ..PostDetails::default()
            },
        )
        .expect("record");
        assert_eq!(recorded.as_deref(), Some("source-thread"));
        assert_eq!(posts("source-thread").len(), 1);

        let skipped = record_post(
            &sent(Some(8), 4),
            PostDetails {
                text: Some("again"),
                source_thread_id: Some("source-thread"),
                ..PostDetails::default()
            },
        )
        .expect("record");
        assert_eq!(skipped, None);
    }

    #[test]
    fn general_topic_posts_use_the_chat_thread() {
        assert_eq!(
            conversation_thread_id(-1_001_234_567_890, None),
            "telegram--1001234567890"
        );
        assert_eq!(
            conversation_thread_id(-1_001_234_567_890, Some(7)),
            "telegram--1001234567890-topic-7"
        );
    }
}
