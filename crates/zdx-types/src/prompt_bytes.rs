//! Content-free sizes of what ZDX assembled for one model request.

use std::io::Write;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::messages::{
    ChatContentBlock, ChatMessage, MessageContent, ReasoningBlock, ReasoningReplay, ReplayToken,
};
use crate::tools::{ToolResultBlock, ToolResultContent};

/// UTF-8 byte sizes of what ZDX assembled for one model request, per part,
/// and the number of images. Sizes only: never text, paths, ids, or secrets.
///
/// Measured on the request ZDX builds, before a provider adapts it, so the
/// request a provider got can differ (wire format, reasoning replay rules,
/// fallbacks, omissions). The parts are disjoint: each measured byte counts in
/// one part only. Bytes are not tokens; provider token counts are recorded
/// next to these and must never be split by their shares.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptBytes {
    /// The system prompt, with project guidance, memory, skills, and layers.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub system: u64,
    /// Tool definitions, as JSON (name, description, input schema).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub tools: u64,
    /// Runtime-context snapshots put in front of user messages.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub runtime: u64,
    /// User and assistant text, and tool calls (name and input JSON).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub messages: u64,
    /// Text of tool results.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub tool_results: u64,
    /// Reasoning text and replay tokens of the messages the default replay
    /// rule sends back ([`ReasoningReplay`]).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub reasoning: u64,
    /// A helper prompt's fixed rules and labels.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub helper_rules: u64,
    /// A helper prompt's goal, intent, or next message from the caller.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub helper_goal: u64,
    /// A helper prompt's transcript or source messages.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub helper_transcript: u64,
    /// A helper prompt's capability list.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub helper_capabilities: u64,
    /// Images in user messages and tool results. Counted, not sized: what an
    /// image costs does not follow its encoded size.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub images: u64,
}

impl PromptBytes {
    /// Sum of the byte parts (images are not bytes).
    #[must_use]
    pub fn total_bytes(&self) -> u64 {
        self.system
            .saturating_add(self.tools)
            .saturating_add(self.runtime)
            .saturating_add(self.messages)
            .saturating_add(self.tool_results)
            .saturating_add(self.reasoning)
            .saturating_add(self.helper_total())
    }

    /// Sum of the helper parts.
    #[must_use]
    pub fn helper_total(&self) -> u64 {
        self.helper_rules
            .saturating_add(self.helper_goal)
            .saturating_add(self.helper_transcript)
            .saturating_add(self.helper_capabilities)
    }

    /// Only the helper parts of `self`.
    #[must_use]
    pub fn helper_parts(&self) -> Self {
        Self {
            helper_rules: self.helper_rules,
            helper_goal: self.helper_goal,
            helper_transcript: self.helper_transcript,
            helper_capabilities: self.helper_capabilities,
            ..Self::default()
        }
    }
}

/// How a helper's one prompt was put together: each value filled into the
/// template is one helper part. What remains of the trimmed prompt (the
/// template's rules and labels) is `helper_rules`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelperPart {
    Goal,
    Transcript,
    Capabilities,
}

/// Fills each `(placeholder, part, value)` into `template` in one pass and
/// returns the trimmed prompt with the byte size of each part.
///
/// Only the template is searched for placeholders: a value is inserted as
/// data and never searched again, so a transcript or goal that quotes a
/// placeholder (`{{GOAL}}`) keeps it verbatim and every byte counts in one
/// part only. Every occurrence of a placeholder in the template is filled.
/// The trim at the end takes its bytes from the parts they belong to.
#[must_use]
pub fn fill_helper_template(
    template: &str,
    fills: &[(&str, HelperPart, &str)],
) -> (String, PromptBytes) {
    let mut text = String::with_capacity(
        template.len() + fills.iter().map(|(_, _, value)| value.len()).sum::<usize>(),
    );
    let mut inserted = Vec::new();
    let mut rest = template;
    loop {
        let next = fills
            .iter()
            .filter(|(placeholder, _, _)| !placeholder.is_empty())
            .filter_map(|fill| rest.find(fill.0).map(|at| (at, fill)))
            .min_by_key(|(at, _)| *at);
        let Some((at, (placeholder, part, value))) = next else {
            text.push_str(rest);
            break;
        };
        text.push_str(&rest[..at]);
        let start = text.len();
        text.push_str(value);
        inserted.push((*part, start..text.len()));
        rest = &rest[at + placeholder.len()..];
    }

    let begin = text.len() - text.trim_start().len();
    let end = text.trim_end().len().max(begin);
    let mut parts = PromptBytes::default();
    for (part, range) in inserted {
        let kept = range.end.min(end).saturating_sub(range.start.max(begin));
        let slot = match part {
            HelperPart::Goal => &mut parts.helper_goal,
            HelperPart::Transcript => &mut parts.helper_transcript,
            HelperPart::Capabilities => &mut parts.helper_capabilities,
        };
        *slot = slot.saturating_add(u64::try_from(kept).unwrap_or(u64::MAX));
    }
    let trimmed = text[begin..end].to_string();
    parts.helper_rules = len(&trimmed).saturating_sub(parts.helper_total());
    (trimmed, parts)
}

/// What one request is built from, as ZDX assembles it.
pub struct PromptAssembly<'a> {
    pub system_prompt: Option<&'a str>,
    /// Byte length of the tool definitions serialized as JSON.
    pub tools_json_bytes: usize,
    /// The messages before the runtime context is put in front of user text.
    pub messages: &'a [ChatMessage],
    /// The message (by index) a helper prompt was assembled into, with its
    /// parts ([`fill_helper_template`]). It counts as those parts only when
    /// its text has exactly their total size; otherwise as `messages`.
    pub helper: Option<(usize, PromptBytes)>,
}

/// Measures `assembly` into disjoint parts. Allocation-free over message
/// content: tool inputs are counted while serialized into a counter.
#[must_use]
pub fn measure(assembly: &PromptAssembly<'_>) -> PromptBytes {
    let mut bytes = PromptBytes {
        system: assembly.system_prompt.map_or(0, len),
        tools: u64::try_from(assembly.tools_json_bytes).unwrap_or(u64::MAX),
        ..PromptBytes::default()
    };
    let replay = ReasoningReplay::for_messages(assembly.messages);
    for (index, message) in assembly.messages.iter().enumerate() {
        if let Some(block) = message.projected_runtime_context() {
            // The block plus the blank line that separates it from the text.
            bytes.runtime = bytes.runtime.saturating_add(len(block) + 2);
        }
        let helper = assembly
            .helper
            .filter(|(at, _)| *at == index)
            .map(|(_, parts)| parts);
        let replays = replay.allows(index, message);
        match &message.content {
            MessageContent::Text(text) => match helper {
                Some(parts) if message.role == "user" && parts.helper_total() == len(text) => {
                    add_helper(&mut bytes, parts);
                }
                _ => bytes.messages = bytes.messages.saturating_add(len(text)),
            },
            MessageContent::Blocks(blocks) => match helper {
                // A helper prompt sent with images: its text blocks are the
                // filled template.
                Some(parts)
                    if message.role == "user" && parts.helper_total() == text_len(blocks) =>
                {
                    add_helper(&mut bytes, parts);
                    for block in blocks {
                        if !matches!(block, ChatContentBlock::Text { .. }) {
                            add_block(&mut bytes, block, replays);
                        }
                    }
                }
                _ => {
                    for block in blocks {
                        add_block(&mut bytes, block, replays);
                    }
                }
            },
        }
    }
    bytes
}

/// Bytes of the text blocks of a message.
fn text_len(blocks: &[ChatContentBlock]) -> u64 {
    blocks
        .iter()
        .map(|block| match block {
            ChatContentBlock::Text { text, .. } => len(text),
            _ => 0,
        })
        .fold(0, u64::saturating_add)
}

fn add_helper(bytes: &mut PromptBytes, parts: PromptBytes) {
    bytes.helper_rules = bytes.helper_rules.saturating_add(parts.helper_rules);
    bytes.helper_goal = bytes.helper_goal.saturating_add(parts.helper_goal);
    bytes.helper_transcript = bytes
        .helper_transcript
        .saturating_add(parts.helper_transcript);
    bytes.helper_capabilities = bytes
        .helper_capabilities
        .saturating_add(parts.helper_capabilities);
}

fn add_block(bytes: &mut PromptBytes, block: &ChatContentBlock, replays: bool) {
    match block {
        ChatContentBlock::Text { text, replay } => {
            bytes.messages = bytes.messages.saturating_add(len(text));
            if replays {
                bytes.reasoning = bytes.reasoning.saturating_add(replay_len(replay.as_ref()));
            }
        }
        ChatContentBlock::ToolUse {
            name,
            input,
            replay,
            ..
        } => {
            bytes.messages = bytes
                .messages
                .saturating_add(len(name).saturating_add(json_len(input)));
            if replays {
                bytes.reasoning = bytes.reasoning.saturating_add(replay_len(replay.as_ref()));
            }
        }
        ChatContentBlock::Reasoning(ReasoningBlock { text, replay }) => {
            if replays {
                let text = text.as_deref().map_or(0, len);
                bytes.reasoning = bytes
                    .reasoning
                    .saturating_add(text.saturating_add(replay_len(replay.as_ref())));
            }
        }
        ChatContentBlock::Image { .. } => bytes.images = bytes.images.saturating_add(1),
        ChatContentBlock::ToolResult(result) => match &result.content {
            ToolResultContent::Text(text) => {
                bytes.tool_results = bytes.tool_results.saturating_add(len(text));
            }
            ToolResultContent::Blocks(parts) => {
                for part in parts {
                    match part {
                        ToolResultBlock::Text { text } => {
                            bytes.tool_results = bytes.tool_results.saturating_add(len(text));
                        }
                        ToolResultBlock::Image { .. } => {
                            bytes.images = bytes.images.saturating_add(1);
                        }
                    }
                }
            }
        },
    }
}

fn replay_len(replay: Option<&ReplayToken>) -> u64 {
    match replay {
        None => 0,
        Some(ReplayToken::Anthropic { signature, .. } | ReplayToken::Gemini { signature, .. }) => {
            len(signature)
        }
        Some(ReplayToken::AnthropicRedacted { data }) => len(data),
        Some(ReplayToken::OpenAI {
            id,
            encrypted_content,
            ..
        }) => len(id).saturating_add(len(encrypted_content)),
    }
}

fn len(text: &str) -> u64 {
    u64::try_from(text.len()).unwrap_or(u64::MAX)
}

/// Serialized JSON length of `value`, without building the string.
fn json_len(value: &Value) -> u64 {
    struct Counter(u64);
    impl Write for Counter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 = self
                .0
                .saturating_add(u64::try_from(buf.len()).unwrap_or(u64::MAX));
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter(0);
    let _ = serde_json::to_writer(&mut counter, value);
    counter.0
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero(value: &u64) -> bool {
    *value == 0
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::tools::ToolResult;

    fn result(text: &str) -> ChatMessage {
        ChatMessage::tool_results(vec![ToolResult {
            tool_use_id: "call-1".to_string(),
            content: ToolResultContent::Text(text.to_string()),
            is_error: false,
        }])
    }

    #[test]
    fn parts_are_disjoint_and_cover_each_source_once() {
        let call = ChatContentBlock::tool_use("call-1", "Read", json!({"path": "a.txt"}));
        let messages = vec![
            ChatMessage::user("hello").with_context(Some("  <rt>abc</rt>  ".to_string())),
            ChatMessage::assistant_blocks(vec![
                ChatContentBlock::Reasoning(ReasoningBlock {
                    text: Some("think".to_string()),
                    replay: Some(ReplayToken::Anthropic {
                        signature: "sig".to_string(),
                        origin: String::new(),
                    }),
                }),
                ChatContentBlock::text("ok"),
                call,
            ]),
            result("file body"),
        ];
        let bytes = measure(&PromptAssembly {
            system_prompt: Some("system!"),
            tools_json_bytes: 40,
            messages: &messages,
            helper: None,
        });
        assert_eq!(bytes.system, 7);
        assert_eq!(bytes.tools, 40);
        // Trimmed block plus the blank line before the user text.
        assert_eq!(bytes.runtime, "<rt>abc</rt>".len() as u64 + 2);
        let call_input = r#"{"path":"a.txt"}"#.len() as u64;
        assert_eq!(bytes.messages, 5 + 2 + 4 + call_input);
        assert_eq!(bytes.tool_results, 9);
        assert_eq!(bytes.reasoning, 5 + 3);
        assert_eq!(bytes.images, 0);
        assert_eq!(bytes.total_bytes(), 7 + 40 + 14 + (11 + call_input) + 9 + 8);
    }

    #[test]
    fn a_growing_tool_result_shows_in_tool_results_only() {
        let small = vec![ChatMessage::user("q"), result(&"x".repeat(10))];
        let large = vec![ChatMessage::user("q"), result(&"x".repeat(10_000))];
        let at = |messages: &[ChatMessage]| {
            measure(&PromptAssembly {
                system_prompt: None,
                tools_json_bytes: 0,
                messages,
                helper: None,
            })
        };
        let (before, after) = (at(&small), at(&large));
        assert_eq!(after.tool_results - before.tool_results, 9_990);
        assert_eq!(after.messages, before.messages);
    }

    #[test]
    fn images_are_counted_not_sized() {
        let messages = vec![ChatMessage {
            role: "user".to_string(),
            phase: None,
            context: None,
            context_key: None,
            content: MessageContent::Blocks(vec![
                ChatContentBlock::text("look"),
                ChatContentBlock::Image {
                    mime_type: "image/png".to_string(),
                    data: "A".repeat(50_000),
                },
            ]),
        }];
        let bytes = measure(&PromptAssembly {
            system_prompt: None,
            tools_json_bytes: 0,
            messages: &messages,
            helper: None,
        });
        assert_eq!((bytes.messages, bytes.images), (4, 1));
        assert_eq!(bytes.total_bytes(), 4);
    }

    #[test]
    fn earlier_turns_reasoning_is_outside_the_default_replay_scope() {
        let thinking = || {
            ChatMessage::assistant_blocks(vec![ChatContentBlock::Reasoning(ReasoningBlock {
                text: Some("abcd".to_string()),
                replay: None,
            })])
        };
        let messages = vec![
            ChatMessage::user("one"),
            thinking(),
            ChatMessage::user("two"),
            thinking(),
        ];
        let bytes = measure(&PromptAssembly {
            system_prompt: None,
            tools_json_bytes: 0,
            messages: &messages,
            helper: None,
        });
        assert_eq!(bytes.reasoning, 4);
    }

    #[test]
    fn helper_template_parts_sum_to_the_trimmed_prompt() {
        let template = "\nRules here.\n<goal>{{GOAL}}</goal>\n{{THREAD}}\n";
        let (prompt, parts) = fill_helper_template(
            template,
            &[
                ("{{THREAD}}", HelperPart::Transcript, "line one\nline two"),
                ("{{GOAL}}", HelperPart::Goal, "find it"),
            ],
        );
        let expected = template
            .replace("{{THREAD}}", "line one\nline two")
            .replace("{{GOAL}}", "find it");
        assert_eq!(prompt, expected.trim());
        assert_eq!(parts.helper_transcript, 17);
        assert_eq!(parts.helper_goal, 7);
        assert_eq!(parts.helper_total(), prompt.len() as u64);
        assert_eq!(parts.helper_rules, prompt.len() as u64 - 24);

        let messages = vec![ChatMessage::user(prompt.clone())];
        let measured = measure(&PromptAssembly {
            system_prompt: None,
            tools_json_bytes: 0,
            messages: &messages,
            helper: Some((0, parts)),
        });
        assert_eq!(measured.messages, 0);
        assert_eq!(measured.helper_parts(), parts);

        // Sent with an image, the text block is still the assembled prompt;
        // the image is counted.
        let with_image = vec![ChatMessage {
            role: "user".to_string(),
            phase: None,
            context: None,
            context_key: None,
            content: MessageContent::Blocks(vec![
                ChatContentBlock::text(prompt.clone()),
                ChatContentBlock::Image {
                    mime_type: "image/png".to_string(),
                    data: "A".repeat(100),
                },
            ]),
        }];
        let measured = measure(&PromptAssembly {
            system_prompt: None,
            tools_json_bytes: 0,
            messages: &with_image,
            helper: Some((0, parts)),
        });
        assert_eq!(
            (measured.messages, measured.images, measured.helper_parts()),
            (0, 1, parts)
        );

        // A message that is not the assembled prompt stays a plain message.
        let other = vec![ChatMessage::user(format!("{prompt}!"))];
        let measured = measure(&PromptAssembly {
            system_prompt: None,
            tools_json_bytes: 0,
            messages: &other,
            helper: Some((0, parts)),
        });
        assert_eq!(measured.helper_total(), 0);
        assert_eq!(measured.messages, prompt.len() as u64 + 1);
    }

    /// A transcript, goal, or capability list that quotes a placeholder keeps
    /// it as text: nothing is filled into a value, and each value counts once
    /// in its own part.
    #[test]
    fn placeholders_inside_filled_values_stay_data() {
        let template =
            "\nRules.\n<goal>{{GOAL}}</goal>\n<thread>\n{{THREAD}}\n</thread>\n{{CAPS}}\n";
        let transcript = "user: what does {{GOAL}} do?\nassistant: see {{CAPS}} and {{THREAD}}";
        let goal = "explain {{THREAD}} and {{GOAL}}";
        let caps = "- tool {{GOAL}}";
        let (prompt, parts) = fill_helper_template(
            template,
            &[
                ("{{CAPS}}", HelperPart::Capabilities, caps),
                ("{{THREAD}}", HelperPart::Transcript, transcript),
                ("{{GOAL}}", HelperPart::Goal, goal),
            ],
        );
        assert_eq!(
            prompt,
            format!("Rules.\n<goal>{goal}</goal>\n<thread>\n{transcript}\n</thread>\n{caps}")
        );
        assert_eq!(
            (
                parts.helper_goal,
                parts.helper_transcript,
                parts.helper_capabilities
            ),
            (
                goal.len() as u64,
                transcript.len() as u64,
                caps.len() as u64
            )
        );
        assert_eq!(
            parts.helper_rules,
            "Rules.\n<goal></goal>\n<thread>\n\n</thread>\n".len() as u64
        );
        assert_eq!(parts.helper_total(), prompt.len() as u64);

        // The recorded split still applies to the message the child sends.
        let messages = vec![ChatMessage::user(prompt)];
        let measured = measure(&PromptAssembly {
            system_prompt: None,
            tools_json_bytes: 0,
            messages: &messages,
            helper: Some((0, parts)),
        });
        assert_eq!((measured.messages, measured.helper_parts()), (0, parts));
    }

    #[test]
    fn every_placeholder_in_the_template_is_filled_and_counted() {
        let (prompt, parts) = fill_helper_template(
            "{{GOAL}} / {{GOAL}}",
            &[("{{GOAL}}", HelperPart::Goal, "ab")],
        );
        assert_eq!(prompt, "ab / ab");
        assert_eq!((parts.helper_goal, parts.helper_rules), (4, 3));

        // Without values that quote placeholders, the result is the plain
        // replace chain, trimmed.
        let template = "  <a>{{A}}</a>{{B}}<a>{{A}}</a>\n";
        let (prompt, _) = fill_helper_template(
            template,
            &[
                ("{{A}}", HelperPart::Transcript, "x\ny"),
                ("{{B}}", HelperPart::Goal, "-"),
            ],
        );
        assert_eq!(
            prompt,
            template
                .replace("{{A}}", "x\ny")
                .replace("{{B}}", "-")
                .trim()
        );
    }

    /// The final trim takes edge whitespace from the part it belongs to.
    #[test]
    fn trimmed_edge_whitespace_leaves_the_part_it_came_from() {
        let (prompt, parts) = fill_helper_template(
            "{{THREAD}}\nRules.\n{{GOAL}}",
            &[
                ("{{THREAD}}", HelperPart::Transcript, "  \n line \n"),
                ("{{GOAL}}", HelperPart::Goal, "   "),
            ],
        );
        assert_eq!(prompt, "line \n\nRules.");
        assert_eq!(parts.helper_transcript, "line \n".len() as u64);
        assert_eq!(parts.helper_goal, 0);
        assert_eq!(parts.helper_rules, "\nRules.".len() as u64);
        assert_eq!(parts.helper_total(), prompt.len() as u64);

        let (prompt, parts) =
            fill_helper_template("  {{GOAL}}  ", &[("{{GOAL}}", HelperPart::Goal, " ")]);
        assert_eq!((prompt.as_str(), parts), ("", PromptBytes::default()));
    }

    /// Time to measure one request of a long thread. Run in release:
    /// `cargo test --release -p zdx-types --lib bench_measure -- --ignored --nocapture`
    #[test]
    #[ignore = "benchmark; run by hand"]
    fn bench_measure_a_long_thread() {
        let output = "y".repeat(12_000);
        let mut messages = vec![ChatMessage::user("start").with_context(Some("r".repeat(9_000)))];
        for i in 0..400 {
            messages.push(ChatMessage::assistant_blocks(vec![
                ChatContentBlock::Reasoning(ReasoningBlock {
                    text: Some("t".repeat(800)),
                    replay: Some(ReplayToken::Anthropic {
                        signature: "s".repeat(400),
                        origin: String::new(),
                    }),
                }),
                ChatContentBlock::tool_use(
                    format!("c{i}"),
                    "Edit",
                    json!({"path": "src/lib.rs", "old": "a".repeat(600), "new": "b".repeat(600)}),
                ),
            ]));
            messages.push(result(&output));
        }
        let bytes: usize = messages
            .iter()
            .map(|m| serde_json::to_string(m).unwrap().len())
            .sum();
        let runs = 200;
        let start = std::time::Instant::now();
        let mut total = 0;
        for _ in 0..runs {
            total += measure(&PromptAssembly {
                system_prompt: Some(&"s".repeat(60_000)),
                tools_json_bytes: 45_000,
                messages: &messages,
                helper: None,
            })
            .total_bytes();
        }
        let per = start.elapsed() / runs;
        eprintln!(
            "{} messages, {:.1} MiB serialized: {per:?} per request ({total} bytes summed)",
            messages.len(),
            bytes as f64 / 1_048_576.0
        );
    }

    #[test]
    fn serialized_form_is_sizes_only() {
        let bytes = PromptBytes {
            system: 3,
            images: 1,
            ..PromptBytes::default()
        };
        assert_eq!(
            serde_json::to_string(&bytes).unwrap(),
            r#"{"system":3,"images":1}"#
        );
        assert_eq!(
            serde_json::from_str::<PromptBytes>("{}").unwrap(),
            PromptBytes::default()
        );
    }
}
