//! Telegram tool.
//!
//! Posts into a Telegram chat or forum topic other than the current
//! conversation: create a topic, post a Markdown message, send a raw
//! message, send a document.
//!
//! Wraps `crate::telegram` (which sends through `zdx-go telegram`), the same
//! core behind the `zdx telegram` CLI subcommands, so agents without a shell
//! can reach the same capability.

use serde::Deserialize;
use serde_json::{Value, json};

use super::{ToolContext, ToolDefinition};
use crate::core::events::ToolOutput;
use crate::telegram::{OutboundError, PostDetails, SentMessage, record_post, resolve_bot_token};

/// Returns the tool definition for the telegram tool.
pub fn definition() -> ToolDefinition {
    ToolDefinition {
        name: "Telegram".to_string(),
        description: "Post into a Telegram chat or forum topic other than the current conversation: post a message, send a file, or create a forum topic. Use when the user asks to send something to another topic, group, or chat (\"manda isso pro tópico X\", \"post this summary in group Z\", \"create a new topic with the trip info\"). Do NOT use it to reply in the current conversation — that is just your normal answer.\n\nResolving `chat_id`: never guess it. Prefer a named profile in the Telegram Workspaces block or `$ZDX_HOME/config.toml` `[telegram.profiles.<name>]`; otherwise read it off an attachment path (`$ZDX_HOME/telegram/<chat_id>/...`); otherwise ask the user. Supergroup ids are negative (`-100...`) — keep the minus sign. `message_thread_id` is the forum topic id; omit it to post in the group's General topic.\n\nMessages: use `post`. Write `text` in the Markdown of a Telegram chat reply; it is rendered the same way: `**bold**`, `*italic*`, `` `code` ``, fenced code, `[label](url)`, `> quotes`, `-` and `1.` lists, and `#` headings as bold lines. Leave a blank line between paragraphs: a single line break joins two lines into one. Raw HTML is shown as written; tables are not supported. `<followups>` and `<media>` blocks are refused: a post has no buttons or attachments. If the content is a table, a diagram, or longer than a couple of screens, write a file and use `send_document`.\n\n`send_message` sends `text` raw, for text already in a Telegram format: `parse_mode` defaults to `html` (also `markdown`, `markdown-v2`, `plain`), nothing is converted, and one unsupported tag rejects the whole message. Supported HTML tags: b, strong, i, em, u, s, code, pre, a href, blockquote, tg-spoiler; escape literal &, <, and >.\n\nLimits: a message shows at most 4096 characters (for `post`, counted after formatting), a caption 1024. Split long content by section into several calls rather than truncating it.\n\nSilent: `silent: true` on `post`, `send_message`, or `send_document` sends without sound (Telegram's `disable_notification`). Recipients still get a notification, only without sound. Omit it for a normal send. `create_topic` cannot be silent: Telegram's topic creation has no such option, so `silent: true` there is refused.\n\nA send returns the posted `message_id` and, in a supergroup, its `url` (a `t.me/c` message link). Use that link when you need to point at the post; never build one from the topic id.\n\nWhat happens when the user answers there: each delivered message or file is recorded in the destination chat or topic's own thread, with this thread's id and the optional `context`. A later message there, a reply or an ordinary one, runs with that record, so the agent knows what was posted and where it came from. Put in `context` what a later answer needs and the message does not show (amounts, source notes, ids); it is not posted. That thread does not see this thread's history beyond the record; say so instead of implying more.\n\nPosting is externally visible and cannot be cleanly unsent. Send without confirming only when the user named the destination in the current turn; otherwise confirm the target chat and topic first, especially for chats with other people in them.".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "description": "Which operation to perform.",
                    "enum": ["post", "send_message", "send_document", "create_topic"]
                },
                "chat_id": {
                    "type": "integer",
                    "description": "Target Telegram chat id. Supergroups are negative (e.g. -1003889440104)."
                },
                "message_thread_id": {
                    "type": "integer",
                    "description": "Forum topic id to post into. Omit to post in the group's General topic. Ignored by `create_topic`."
                },
                "text": {
                    "type": "string",
                    "description": "Message body. Required for `post` (Markdown) and `send_message` (raw, in `parse_mode`)."
                },
                "parse_mode": {
                    "type": "string",
                    "description": "Formatting mode for `send_message` only. Defaults to `html`.",
                    "enum": ["html", "markdown", "markdown-v2", "plain"]
                },
                "path": {
                    "type": "string",
                    "description": "Path to the file to send. Required for `send_document`. Relative paths resolve from the current working directory; $VAR and ~ are expanded. Generate files into $ZDX_ARTIFACT_DIR first."
                },
                "caption": {
                    "type": "string",
                    "description": "Optional caption for `send_document`. Keep detail in a preceding message instead."
                },
                "context": {
                    "type": "string",
                    "description": "Optional background for `post`, `send_message`, and `send_document`, recorded with the post in the destination thread but not posted. Give what a later answer there needs and the message does not show."
                },
                "silent": {
                    "type": "boolean",
                    "description": "Optional for `post`, `send_message`, and `send_document`: send without sound (Telegram's `disable_notification`). Recipients still get a notification. Defaults to false. Refused by `create_topic`."
                },
                "name": {
                    "type": "string",
                    "description": "Topic name. Required for `create_topic`. Returns the new topic id."
                },
                "bot_token": {
                    "type": "string",
                    "description": "Optional bot token override. Defaults to the configured bot. Use it only when the target chat belongs to a different bot than the configured one."
                }
            },
            "required": ["action", "chat_id"],
            "additionalProperties": false
        }),
    }
}

#[derive(Debug, Deserialize)]
struct TelegramInput {
    action: String,
    // Models routinely send chat ids as strings; accept both rather than
    // failing the call on a JSON type detail.
    #[serde(deserialize_with = "zdx_tools::i64_or_string::deserialize")]
    chat_id: i64,
    #[serde(
        default,
        deserialize_with = "zdx_tools::i64_or_string::deserialize_optional"
    )]
    message_thread_id: Option<i64>,
    text: Option<String>,
    parse_mode: Option<String>,
    path: Option<String>,
    caption: Option<String>,
    context: Option<String>,
    silent: Option<bool>,
    name: Option<String>,
    bot_token: Option<String>,
}

fn missing(field: &str, action: &str) -> ToolOutput {
    ToolOutput::failure(
        "invalid_input",
        format!("`{field}` is required for action `{action}`"),
        None,
    )
}

/// Executes the telegram tool and returns a structured envelope.
pub async fn execute(input: &Value, ctx: &ToolContext) -> ToolOutput {
    let input: TelegramInput = match serde_json::from_value(input.clone()) {
        Ok(value) => value,
        Err(err) => {
            return ToolOutput::failure(
                "invalid_input",
                "Invalid input for telegram tool",
                Some(format!("Parse error: {err}")),
            );
        }
    };

    let config = ctx.config.clone().unwrap_or_default();
    let token = match resolve_bot_token(&config, input.bot_token.as_deref()) {
        Ok(token) => token,
        Err(err) => {
            return ToolOutput::failure(
                "invalid_config",
                "No Telegram bot token",
                Some(format!("{err:#}")),
            );
        }
    };
    let action = input.action.trim();

    match action {
        "post" => post(&input, ctx, &token).await,
        "send_message" => {
            let Some(text) = input.text.as_deref() else {
                return missing("text", action);
            };
            match crate::telegram::send_message(
                &token,
                input.chat_id,
                input.message_thread_id,
                text,
                input.parse_mode.as_deref(),
                input.silent.unwrap_or(false),
            )
            .await
            {
                Ok(sent) => delivered(&sent, &input, ctx, Some(text.trim()), None),
                Err(err) => failure(&err),
            }
        }
        "send_document" => {
            let Some(path) = input.path.as_deref() else {
                return missing("path", action);
            };
            let resolved = match ctx.resolve_existing_path(path) {
                Ok(resolved) => resolved,
                Err(output) => return output,
            };
            let caption = input
                .caption
                .as_deref()
                .map(str::trim)
                .filter(|caption| !caption.is_empty());

            match crate::telegram::send_document(
                &token,
                input.chat_id,
                input.message_thread_id,
                &resolved.resolved_path,
                caption,
                input.silent.unwrap_or(false),
            )
            .await
            {
                Ok(sent) => delivered(&sent, &input, ctx, caption, Some(&resolved.resolved_path)),
                Err(err) => failure(&err),
            }
        }
        "create_topic" => {
            let Some(name) = input.name.as_deref() else {
                return missing("name", action);
            };
            if input.silent == Some(true) {
                return ToolOutput::failure(
                    "invalid_input",
                    "`silent` is not supported for action `create_topic`",
                    Some(
                        "Telegram's createForumTopic has no disable_notification; send the topic's first message with `silent: true` instead"
                            .to_string(),
                    ),
                );
            }

            match crate::telegram::create_topic(&token, input.chat_id, name).await {
                Ok(message_thread_id) => ToolOutput::success(json!({
                    "created": true,
                    "chat_id": input.chat_id,
                    "message_thread_id": message_thread_id,
                })),
                Err(err) => failure(&err),
            }
        }
        other => ToolOutput::failure(
            "invalid_input",
            format!("Unknown action `{other}`"),
            Some("Expected post, send_message, send_document, or create_topic".to_string()),
        ),
    }
}

/// `post`: Markdown rendered like a chat reply. The record keeps the
/// authored Markdown.
async fn post(input: &TelegramInput, ctx: &ToolContext, token: &str) -> ToolOutput {
    let Some(text) = input.text.as_deref() else {
        return missing("text", "post");
    };
    if input
        .parse_mode
        .as_deref()
        .is_some_and(|mode| !mode.trim().is_empty())
    {
        return ToolOutput::failure(
            "invalid_input",
            "`parse_mode` is not supported for action `post`",
            Some(
                "`post` takes Markdown and renders it like a chat reply; use `send_message` for text already in a Telegram format"
                    .to_string(),
            ),
        );
    }
    match crate::telegram::post_message(
        token,
        input.chat_id,
        input.message_thread_id,
        text,
        input.silent.unwrap_or(false),
    )
    .await
    {
        Ok(sent) => delivered(&sent, input, ctx, Some(text.trim()), None),
        Err(err) => failure(&err),
    }
}

/// Records a delivered send in the destination conversation's thread and
/// builds the result.
fn delivered(
    sent: &SentMessage,
    input: &TelegramInput,
    ctx: &ToolContext,
    text: Option<&str>,
    file: Option<&std::path::Path>,
) -> ToolOutput {
    let recorded = record_post(
        sent,
        PostDetails {
            text,
            file,
            context: input.context.as_deref(),
            source_thread_id: ctx.current_thread_id.as_deref(),
        },
    );
    ToolOutput::success(sent_json(
        sent,
        file.map(|file| file.display().to_string()),
        &recorded,
    ))
}

/// The receipt plus where the post was recorded. A record failure does not
/// fail the call: the message is already in the chat and must not be resent.
fn sent_json(
    sent: &SentMessage,
    file: Option<String>,
    recorded: &anyhow::Result<Option<String>>,
) -> Value {
    let mut value = json!({
        "sent": true,
        "chat_id": sent.chat_id,
        "message_thread_id": sent.message_thread_id,
        "message_id": sent.message_id,
        "url": sent.url,
    });
    if let Some(file) = file {
        value["file"] = file.into();
    }
    match recorded {
        Ok(thread_id) => value["recorded_in_thread"] = json!(thread_id),
        Err(err) => {
            tracing::warn!(error = %format!("{err:#}"), "Recording posted Telegram message failed");
            value["recorded_in_thread"] = Value::Null;
            value["record_error"] = format!("{err:#}").into();
        }
    }
    value
}

fn failure(err: &anyhow::Error) -> ToolOutput {
    if err
        .downcast_ref::<OutboundError>()
        .is_some_and(|err| err.class == "invalid")
    {
        return ToolOutput::failure(
            "invalid_input",
            "Invalid Telegram request",
            Some(format!("{err:#}")),
        );
    }
    ToolOutput::failure(
        "execution_failed",
        "Telegram request failed",
        Some(format!("{err:#}")),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> ToolContext {
        ToolContext::new(std::env::temp_dir(), None)
    }

    #[test]
    fn definition_exposes_four_actions() {
        let definition = definition();
        assert_eq!(definition.name, "Telegram");

        let actions = definition.input_schema["properties"]["action"]["enum"]
            .as_array()
            .expect("action enum");
        assert_eq!(
            actions,
            &vec![
                json!("post"),
                json!("send_message"),
                json!("send_document"),
                json!("create_topic")
            ]
        );

        let required = definition.input_schema["required"]
            .as_array()
            .expect("required");
        assert!(required.contains(&json!("action")));
        assert!(required.contains(&json!("chat_id")));
    }

    #[test]
    fn silent_is_an_optional_boolean_that_defaults_to_false() {
        let schema = definition().input_schema;
        assert_eq!(schema["properties"]["silent"]["type"], "boolean");
        assert!(
            !schema["required"]
                .as_array()
                .expect("required")
                .contains(&json!("silent"))
        );

        let parse = |input: Value| -> TelegramInput { serde_json::from_value(input).unwrap() };
        let base = json!({ "action": "send_message", "chat_id": -100, "text": "hi" });
        assert_eq!(parse(base.clone()).silent, None);
        for (value, want) in [
            (json!(true), Some(true)),
            (json!(false), Some(false)),
            (Value::Null, None),
        ] {
            let mut input = base.clone();
            input["silent"] = value;
            assert_eq!(parse(input).silent, want);
        }
    }

    /// Telegram's createForumTopic has no `disable_notification`, so a
    /// silent topic is refused before any call instead of being ignored.
    #[tokio::test]
    async fn create_topic_refuses_silent() {
        let mut config = crate::config::Config::default();
        config.telegram.bot_token = Some("123:test-token".to_string());
        let ctx = ctx().with_config(&config);
        let output = execute(
            &json!({ "action": "create_topic", "chat_id": -100, "name": "Trip", "silent": true }),
            &ctx,
        )
        .await;
        assert!(
            matches!(
                &output,
                ToolOutput::Failure { error, .. }
                    if error.code == "invalid_input"
                        && error.message.contains("`silent` is not supported for action `create_topic`")
            ),
            "{output:?}"
        );
    }

    #[tokio::test]
    async fn rejects_unknown_actions() {
        let output = execute(&json!({ "action": "delete_chat", "chat_id": -100 }), &ctx()).await;
        assert!(!output.is_ok());
    }

    #[tokio::test]
    async fn requires_action_specific_fields() {
        // Missing fields must fail before any network call.
        for input in [
            json!({ "action": "post", "chat_id": -100 }),
            json!({ "action": "send_message", "chat_id": -100 }),
            json!({ "action": "send_document", "chat_id": -100 }),
            json!({ "action": "create_topic", "chat_id": -100 }),
        ] {
            let output = execute(&input, &ctx()).await;
            assert!(!output.is_ok(), "expected failure for {input}");
        }
    }

    /// `post` refuses a parse mode and chat-reply controls before any send,
    /// and through the real sender refuses text that shows nothing.
    #[tokio::test]
    async fn post_refuses_what_it_cannot_render() {
        let mut config = crate::config::Config::default();
        config.telegram.bot_token = Some("123:test-token".to_string());
        let ctx = ctx().with_config(&config);
        let output = execute(
            &json!({ "action": "post", "chat_id": -100, "text": "**hi**", "parse_mode": "html" }),
            &ctx,
        )
        .await;
        assert!(
            matches!(&output, ToolOutput::Failure { error, .. }
                if error.code == "invalid_input" && error.message.contains("`parse_mode` is not supported for action `post`")),
            "{output:?}"
        );
        let output = execute(
            &json!({
                "action": "post", "chat_id": -100, "message_thread_id": 7, "silent": true,
                "text": "Done.\n<followups><followup>Mark it done</followup></followups>"
            }),
            &ctx,
        )
        .await;
        assert!(
            matches!(&output, ToolOutput::Failure { error, .. }
                if error.code == "invalid_input"
                    && error.details.as_deref().is_some_and(|d| d.contains("work only in a chat reply"))),
            "{output:?}"
        );

        if !zdx_tools::go_helper::available_for_tests() {
            return;
        }
        let output = execute(
            &json!({ "action": "post", "chat_id": -100, "text": "![](image.png)" }),
            &ctx,
        )
        .await;
        assert!(
            matches!(&output, ToolOutput::Failure { error, .. }
                if error.code == "invalid_input"
                    && error.details.as_deref() == Some("text shows nothing once formatted")),
            "{output:?}"
        );
    }

    /// Through the real sender, which validates before any network call.
    #[tokio::test]
    async fn blank_optional_parse_mode_and_token_use_defaults() {
        if !zdx_tools::go_helper::available_for_tests() {
            return;
        }
        let mut config = crate::config::Config::default();
        config.telegram.bot_token = Some("123:test-token".to_string());
        let ctx = ctx().with_config(&config);
        let omitted = execute(
            &json!({ "action": "send_message", "chat_id": -100, "text": "" }),
            &ctx,
        )
        .await;
        assert!(
            matches!(
                &omitted,
                ToolOutput::Failure { error, .. }
                    if error.code == "invalid_input"
                        && error.details.as_deref() == Some("text must not be empty")
            ),
            "{omitted:?}"
        );

        for blank in ["", " \t\n"] {
            let output = execute(
                &json!({
                    "action": "send_message", "chat_id": -100, "text": "",
                    "parse_mode": blank, "bot_token": blank
                }),
                &ctx,
            )
            .await;
            assert_eq!(output, omitted);
        }

        let invalid = execute(
            &json!({ "action": "send_message", "chat_id": -100, "text": "hi", "parse_mode": "rst" }),
            &ctx,
        )
        .await;
        assert!(
            matches!(
                &invalid,
                ToolOutput::Failure { error, .. }
                    if error.message == "Invalid Telegram request"
                        && error.details.as_deref().is_some_and(|d| d.contains("invalid parse mode: rst"))
            ),
            "{invalid:?}"
        );
    }

    #[test]
    fn result_reports_where_the_post_was_recorded() {
        let sent = SentMessage {
            chat_id: -1_001_234_567_890,
            message_thread_id: Some(17),
            message_id: 42,
            url: Some("https://t.me/c/1234567890/17/42".to_string()),
        };
        let ok = sent_json(
            &sent,
            None,
            &Ok(Some("telegram--1001234567890-topic-17".to_string())),
        );
        assert_eq!(ok["sent"], true);
        assert_eq!(ok["recorded_in_thread"], "telegram--1001234567890-topic-17");
        assert!(ok.get("record_error").is_none());

        let own = sent_json(&sent, None, &Ok(None));
        assert_eq!(own["recorded_in_thread"], Value::Null);

        let failed = sent_json(&sent, None, &Err(anyhow::anyhow!("disk full")));
        assert_eq!(failed["sent"], true, "the message was still delivered");
        assert_eq!(failed["record_error"], "disk full");
    }

    #[test]
    fn accepts_ids_as_strings_or_integers() {
        // Models routinely send numeric ids as JSON strings; both must parse.
        let from_strings: TelegramInput = serde_json::from_value(json!({
            "action": "send_message",
            "chat_id": "-1001234567890",
            "message_thread_id": "18923",
            "text": "hi"
        }))
        .expect("string ids parse");
        assert_eq!(from_strings.chat_id, -1_001_234_567_890);
        assert_eq!(from_strings.message_thread_id, Some(18923));

        let from_ints: TelegramInput = serde_json::from_value(json!({
            "action": "send_message",
            "chat_id": -1_001_234_567_890_i64,
            "message_thread_id": 18923,
            "text": "hi"
        }))
        .expect("integer ids parse");
        assert_eq!(from_ints.chat_id, -1_001_234_567_890);
        assert_eq!(from_ints.message_thread_id, Some(18923));

        let omitted: TelegramInput = serde_json::from_value(json!({
            "action": "create_topic",
            "chat_id": -100,
            "name": "x"
        }))
        .expect("omitted thread id parses");
        assert_eq!(omitted.message_thread_id, None);
    }
}
