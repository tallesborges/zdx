//! One model request's prompt facts, for the Usage views.
//!
//! The usage report names each run kind's largest prompt by thread, the file
//! line of the request's first usage event, its UTC day, and its prompt size
//! (`core::usage_report::PromptPeak`). This resolves that locator on demand:
//! it reads the one thread, merges its usage events into requests with the
//! trajectory (`core::thread_trajectory`, the same merge the usage index
//! used), and returns only numbers and identifiers: provider token counts,
//! the cache split, context fill, the change from the previous request in the
//! same thread, and the ZDX-side byte sizes per part (`PromptBytes`). No
//! message text, title, tool input, path, or reasoning leaves here.
//!
//! The locator must match exactly: the request that starts on that line, with
//! that day and that prompt size. Anything else is [`RequestLookup::Gone`]
//! (the reader refreshes the report); no other request is ever taken in its
//! place, even one of the same size.
//!
//! Provider tokens and ZDX bytes are different measures: bytes are what ZDX
//! assembled before a provider adapted the request, and their shares never
//! split the provider's token count.

use serde::Serialize;
pub use zdx_types::PromptBytes;

use crate::core::thread_persistence::ThreadEvent;
use crate::core::thread_trajectory::{
    CacheData, ReadUnknown, TrajectorySpan, TrajectorySpanKind, inspect_thread_trajectory,
};
use crate::core::usage_stats::{UNKNOWN_DAY, day_from_ts};

/// Where a usage report saw one request (its `peak`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestLocator {
    /// 1-based line, in the thread file, of the request's first usage event
    /// with counts.
    pub line: u64,
    /// UTC day that event was recorded; `None` when it has no parseable time.
    pub day: Option<i32>,
    /// Uncached input + cache read + cache write the report counted.
    pub prompt_tokens: u64,
}

/// One request, found by its [`RequestLocator`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UsageRequestDetail {
    pub thread_id: String,
    /// The locator's line and day, echoed so a client can tell which
    /// locator an answer is for.
    pub line: u64,
    pub day: Option<i32>,
    /// Index of the request's first usage event among the thread's events:
    /// its trajectory model span's `sequence` (Trajectory links use it).
    pub sequence: u64,
    /// Key of the request's model span in the thread's trajectory.
    pub span_key: String,
    pub turn: usize,
    /// The span's label in its turn, for example `Request 3`.
    pub label: String,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub started_at: Option<String>,
    /// Uncached input + cache read + cache write, as the provider reported.
    pub prompt_tokens: u64,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    /// Whether the cache counters can be trusted; `not_reported` means the
    /// split is unknown, not zero.
    pub cache_data: CacheData,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_unknown: Option<ReadUnknown>,
    /// `prompt_tokens / context_limit`. Absent when the limit is unknown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_fill: Option<f64>,
    /// The previous model request in the same thread. Absent for the first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous: Option<PreviousRequest>,
    /// ZDX-side byte sizes per part. Absent for requests recorded before
    /// ZDX measured them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_bytes: Option<PromptBytes>,
}

/// The request before, in the same thread.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PreviousRequest {
    pub sequence: u64,
    pub span_key: String,
    pub prompt_tokens: u64,
    /// `prompt_tokens` of this request minus the previous one's.
    pub change_tokens: i64,
    /// The previous request used another provider or model.
    pub model_switch: bool,
    /// System prompt, tools, or thinking level changed. Absent when either
    /// request has no recorded fingerprint.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefix_changed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_bytes: Option<PromptBytes>,
}

/// Why a request could not be resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestLookup {
    /// No request starts on the locator's line with its day and prompt size
    /// (the thread changed since the report, or the locator is wrong).
    Gone,
}

/// Resolves `locator` in `events` (`thread_id`'s, with `lines[i]` the file
/// line of `events[i]`, from `load_thread_events_with_lines`).
///
/// # Errors
/// [`RequestLookup::Gone`] unless the request on `locator.line` has exactly
/// its day and prompt size.
pub fn request_detail(
    thread_id: &str,
    events: &[ThreadEvent],
    lines: &[u64],
    locator: RequestLocator,
) -> Result<UsageRequestDetail, RequestLookup> {
    let report = inspect_thread_trajectory(events);
    let spans: Vec<&TrajectorySpan> = report
        .turns
        .iter()
        .flat_map(|turn| turn.spans.iter())
        .filter(|span| span.kind == TrajectorySpanKind::Model)
        .collect();
    let span = *spans
        .iter()
        .find(|span| lines.get(span.sequence) == Some(&locator.line))
        .ok_or(RequestLookup::Gone)?;
    let Some(ThreadEvent::Usage { ts, .. }) = events.get(span.sequence) else {
        return Err(RequestLookup::Gone);
    };
    let day = Some(day_from_ts(Some(ts))).filter(|day| *day != UNKNOWN_DAY);
    if prompt(span) != locator.prompt_tokens || day != locator.day {
        return Err(RequestLookup::Gone);
    }
    let cache = span.cache.as_ref();
    let previous = cache
        .and_then(|cache| cache.previous_key.as_deref())
        .and_then(|key| spans.iter().find(|candidate| candidate.key == key))
        .map(|before| PreviousRequest {
            sequence: u64::try_from(before.sequence).unwrap_or(u64::MAX),
            span_key: before.key.clone(),
            prompt_tokens: prompt(before),
            change_tokens: signed(prompt(span)) - signed(prompt(before)),
            model_switch: cache.is_some_and(|cache| cache.model_switch),
            prefix_changed: cache.and_then(|cache| cache.prefix_changed),
            prompt_bytes: before.prompt_bytes,
        });
    Ok(UsageRequestDetail {
        thread_id: thread_id.to_string(),
        line: locator.line,
        day,
        sequence: u64::try_from(span.sequence).unwrap_or(u64::MAX),
        span_key: span.key.clone(),
        turn: span.turn,
        label: span.label.clone(),
        model: span.model.clone(),
        provider: span.provider.clone(),
        started_at: span.started_at.clone(),
        prompt_tokens: prompt(span),
        input_tokens: span.input_tokens.unwrap_or(0),
        cache_read_tokens: span.cache_read_tokens.unwrap_or(0),
        cache_write_tokens: span.cache_write_tokens.unwrap_or(0),
        output_tokens: span.output_tokens.unwrap_or(0),
        cache_data: cache.map_or(CacheData::NotReported, |cache| cache.data),
        read_unknown: cache.and_then(|cache| cache.read_unknown),
        context_fill: cache.and_then(|cache| cache.context_fill),
        previous,
        prompt_bytes: span.prompt_bytes,
    })
}

fn prompt(span: &TrajectorySpan) -> u64 {
    span.input_tokens
        .unwrap_or(0)
        .saturating_add(span.cache_read_tokens.unwrap_or(0))
        .saturating_add(span.cache_write_tokens.unwrap_or(0))
}

fn signed(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY_1: &str = "2026-03-01T10:00:00Z";
    const DAY_2: &str = "2026-03-02T09:00:00Z";

    /// The locator day of an event at `ts`, as the usage report sets it.
    fn day(ts: &str) -> Option<i32> {
        Some(day_from_ts(Some(ts))).filter(|day| *day != UNKNOWN_DAY)
    }

    fn user(text: &str) -> ThreadEvent {
        ThreadEvent::user_message(text)
    }

    fn usage_at(input: u64, read: u64, output: u64, terminal: bool, ts: &str) -> ThreadEvent {
        let mut event = ThreadEvent::usage_with_span(
            crate::core::thread_persistence::Usage::new(input, output, read, 0),
            Some("model-a".to_string()),
            Some("provider-a".to_string()),
            terminal.then_some(100),
            None,
            None,
            None,
        );
        if let ThreadEvent::Usage { ts: at, .. } = &mut event {
            *at = ts.to_string();
        }
        // The persistor keeps sizes on the prompt-bearing event only.
        event.with_prompt_bytes((input + read > 0).then_some(PromptBytes {
            system: 10,
            tool_results: input * 3,
            ..PromptBytes::default()
        }))
    }

    fn usage(input: u64, read: u64, output: u64, terminal: bool) -> ThreadEvent {
        usage_at(input, read, output, terminal, DAY_1)
    }

    /// Line numbers of a file with no skipped lines.
    fn lines(events: &[ThreadEvent]) -> Vec<u64> {
        (1..=events.len() as u64).collect()
    }

    fn at(line: u64, day: Option<i32>, prompt_tokens: u64) -> RequestLocator {
        RequestLocator {
            line,
            day,
            prompt_tokens,
        }
    }

    #[test]
    fn resolves_the_request_and_its_change_from_the_previous_one() {
        let events = vec![
            ThreadEvent::meta_with_root(None),
            user("secret question"),
            usage(100, 0, 0, false),
            usage(0, 0, 7, true),
            user("next"),
            usage(40, 100, 0, false),
            usage(0, 0, 3, true),
        ];
        let lines = lines(&events);
        let detail = request_detail("t1", &events, &lines, at(6, day(DAY_1), 140)).unwrap();
        assert_eq!((detail.sequence, detail.line), (5, 6));
        assert_eq!(detail.day, day(DAY_1));
        assert_eq!(detail.prompt_tokens, 140);
        assert_eq!((detail.input_tokens, detail.cache_read_tokens), (40, 100));
        assert_eq!(detail.output_tokens, 3);
        let previous = detail.previous.unwrap();
        assert_eq!(previous.sequence, 2);
        assert_eq!(previous.prompt_tokens, 100);
        assert_eq!(previous.change_tokens, 40);
        assert_eq!(previous.prompt_bytes.unwrap().tool_results, 300);
        assert_eq!(detail.prompt_bytes.unwrap().tool_results, 120);

        let first = request_detail("t1", &events, &lines, at(3, day(DAY_1), 100)).unwrap();
        let body = serde_json::to_string(&first).unwrap();
        assert!(!body.contains("secret question"), "{body}");
        assert!(
            !body.contains("\"previous\""),
            "the first request has none: {body}"
        );
    }

    /// Requests of the same size are told apart by their line and day; a
    /// locator never opens one in place of another.
    #[test]
    fn same_size_requests_resolve_only_their_own_locator() {
        let events = vec![
            ThreadEvent::meta_with_root(None),
            user("q1"),
            usage_at(250, 0, 1, true, DAY_1),
            user("q2"),
            usage_at(250, 0, 2, true, DAY_1),
            user("q3"),
            usage_at(250, 0, 3, true, DAY_2),
        ];
        let lines = lines(&events);
        let open = |line, ts| request_detail("t1", &events, &lines, at(line, day(ts), 250));
        assert_eq!(open(3, DAY_1).unwrap().output_tokens, 1);
        assert_eq!(open(5, DAY_1).unwrap().output_tokens, 2);
        assert_eq!(open(7, DAY_2).unwrap().output_tokens, 3);
        // The same line and size on another day is not that request.
        assert_eq!(open(7, DAY_1), Err(RequestLookup::Gone));
        assert_eq!(open(3, DAY_2), Err(RequestLookup::Gone));
    }

    /// A stale locator fails instead of guessing: a line that moved, a size
    /// that changed, a line that is not a request's first event, or one past
    /// the end.
    #[test]
    fn stale_locators_are_gone() {
        let events = vec![
            ThreadEvent::meta_with_root(None),
            user("q"),
            usage(100, 0, 1, true),
            user("q2"),
            usage(250, 0, 1, true),
        ];
        let lines = lines(&events);
        let open = |locator| request_detail("t1", &events, &lines, locator);
        assert!(open(at(5, day(DAY_1), 250)).is_ok());
        for stale in [
            at(3, day(DAY_1), 250),
            at(5, day(DAY_1), 249),
            at(5, None, 250),
            at(4, day(DAY_1), 250),
            at(9, day(DAY_1), 250),
        ] {
            assert_eq!(open(stale), Err(RequestLookup::Gone), "{stale:?}");
        }
    }

    /// Lines the event reader skipped leave gaps; the locator is the file
    /// line, so the request after them is still found by its own line.
    #[test]
    fn file_lines_with_gaps_still_name_the_request() {
        let events = vec![
            ThreadEvent::meta_with_root(None),
            user("q"),
            usage(100, 0, 1, true),
        ];
        let gapped = vec![1, 4, 9];
        let detail = request_detail("t1", &events, &gapped, at(9, day(DAY_1), 100)).unwrap();
        assert_eq!((detail.sequence, detail.line), (2, 9));
        assert_eq!(
            request_detail("t1", &events, &gapped, at(3, day(DAY_1), 100)),
            Err(RequestLookup::Gone)
        );
    }

    /// The answer carries identifiers and numbers only: never the thread's
    /// title, which is free text and can hold prompt words, paths, or keys.
    #[test]
    fn the_detail_leaves_out_the_thread_title() {
        let title = "Deploy with sk-test-SYNTHETIC0000 from /home/example/private/notes.txt";
        let mut meta = ThreadEvent::meta_with_root(Some("/home/example/project".to_string()));
        if let ThreadEvent::Meta { title: slot, .. } = &mut meta {
            *slot = Some(title.to_string());
        }
        let events = vec![meta, user("q"), usage(100, 0, 1, true)];
        let detail =
            request_detail("t1", &events, &lines(&events), at(3, day(DAY_1), 100)).unwrap();
        let body = serde_json::to_string(&detail).unwrap();
        for leak in ["title", "sk-test", "/home/example", "notes.txt", "Deploy"] {
            assert!(!body.contains(leak), "{leak} in {body}");
        }
    }

    #[test]
    fn legacy_requests_keep_unknown_sizes_unknown() {
        let mut legacy = ThreadEvent::usage_with_span(
            crate::core::thread_persistence::Usage::new(80, 2, 0, 0),
            None,
            None,
            Some(10),
            None,
            None,
            None,
        );
        if let ThreadEvent::Usage { ts, .. } = &mut legacy {
            *ts = DAY_1.to_string();
        }
        legacy = legacy.with_prompt_bytes(None);
        let events = vec![ThreadEvent::meta_with_root(None), user("q"), legacy];
        let detail = request_detail("t1", &events, &lines(&events), at(3, day(DAY_1), 80)).unwrap();
        assert!(detail.prompt_bytes.is_none());
        assert!(detail.context_fill.is_none());
        assert_eq!(detail.cache_data, CacheData::NotReported);
    }
}
