use std::collections::{HashMap, VecDeque};

use tokio::task::JoinHandle;

use super::event::{ThreadEvent, Usage};
use super::replay::emit_message_events;
use super::storage::Thread;
use crate::core::agent::AgentEventRx;
use crate::providers::merge_cache_read_reported;

#[derive(Debug)]
struct ToolTimingMetadata {
    duration_ms: Option<u64>,
    started_at: Option<String>,
    completed_at: Option<String>,
}

/// Spawns a thread persistence task that consumes events from a channel.
///
/// The task owns the `Thread` and persists relevant events until the channel closes.
/// Returns a `JoinHandle` that resolves when all events have been persisted.
///
/// Only tool-related and interrupt events are persisted via this task.
/// User and assistant messages are handled separately by the chat/agent modules.
///
/// # Example
///
/// ```ignore
/// let thread = Thread::new_with_root(Path::new("."))?;
/// let (tx, rx) = agent::create_event_channel();
/// let persist_handle = spawn_thread_persist_task(thread, rx);
///
/// // ... send events to tx ...
/// drop(tx); // Close channel
///
/// persist_handle.await.unwrap(); // Wait for persistence to finish
/// ```
pub fn spawn_thread_persist_task(mut thread: Thread, mut rx: AgentEventRx) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut usage_persistor = UsagePersistor::new();
        while let Some(event) = rx.recv().await {
            for thread_event in usage_persistor.handle_event(&event) {
                // Best-effort persistence - log errors but don't panic
                if let Err(e) = thread.append(&thread_event) {
                    tracing::warn!(%e, "Failed to persist thread event");
                }
            }
        }

        for thread_event in usage_persistor.finish() {
            if let Err(e) = thread.append(&thread_event) {
                tracing::warn!(%e, "Failed to persist thread event");
            }
        }
    })
}

#[derive(Debug, Default)]
pub(crate) struct UsagePersistor {
    pending: Option<Usage>,
    /// Model/provider from the most recent `UsageUpdate`, attached to every
    /// emitted usage event (including the trailing `finish()` flush and
    /// output-only usage) so attribution survives across flush boundaries.
    /// `None` until the first attributed usage arrives.
    current_model: Option<String>,
    current_provider: Option<String>,
    /// Request prefix fingerprint of the buffered `pending` usage, kept with
    /// it so a flush never attaches the next request's key.
    pending_prefix_key: Option<String>,
    /// Explicit prompt-cache TTL of the buffered `pending` usage's request,
    /// kept with it like `pending_prefix_key`.
    pending_cache_ttl_secs: Option<u64>,
    /// Whether the provider reported the buffered `pending` usage's cache
    /// read, kept with it like `pending_prefix_key`.
    pending_cache_read_reported: Option<bool>,
    /// Input-transformation report of the buffered `pending` usage's
    /// request, kept with it like `pending_prefix_key`. A later report for
    /// the same request replaces it.
    pending_input_transformations: Option<zdx_types::InputTransformations>,
    /// Assembled prompt sizes of the buffered `pending` usage's request, kept
    /// with it like `pending_prefix_key`. Only a prompt-bearing event carries
    /// them, so an output tail never repeats them.
    pending_prompt_bytes: Option<zdx_types::PromptBytes>,
    /// Index into `messages` already flushed to disk for this run.
    /// Combined with the run-entry `prior_message_count` cursor (carried on
    /// every `TurnCheckpoint`/`TurnFinished`), this makes flushes idempotent
    /// across repeated checkpoints — `start = max(prior_count, last_persisted)`.
    last_persisted_index: usize,
    /// Completion metadata arrives before checkpoint snapshots. Keep it keyed
    /// by tool id until the canonical, request-ordered result is flushed.
    tool_timings: HashMap<String, VecDeque<ToolTimingMetadata>>,
}

impl UsagePersistor {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    #[allow(clippy::too_many_lines)]
    fn handle_event(&mut self, event: &crate::core::events::AgentEvent) -> Vec<ThreadEvent> {
        use crate::core::events::AgentEvent;

        let mut events = Vec::new();

        match event {
            AgentEvent::UsageUpdate {
                input_tokens,
                output_tokens,
                cache_read_input_tokens,
                cache_creation_input_tokens,
                model,
                provider,
                duration_ms,
                ttft_ms,
                started_at,
                completed_at,
                prefix_key,
                cache_ttl_secs,
                cache_read_reported,
                input_transformations,
                prompt_bytes,
            } => {
                self.current_model = (!model.is_empty()).then(|| model.clone());
                self.current_provider = (!provider.is_empty()).then(|| provider.clone());

                if *input_tokens > 0
                    || *cache_read_input_tokens > 0
                    || *cache_creation_input_tokens > 0
                {
                    self.flush_pending(&mut events);
                    self.pending = Some(Usage::new(
                        *input_tokens,
                        0,
                        *cache_read_input_tokens,
                        *cache_creation_input_tokens,
                    ));
                    self.pending_prefix_key.clone_from(prefix_key);
                    self.pending_cache_ttl_secs = *cache_ttl_secs;
                    self.pending_cache_read_reported = *cache_read_reported;
                    self.pending_input_transformations = *input_transformations;
                    self.pending_prompt_bytes = prompt_bytes.as_deref().copied();
                } else if self.pending.is_some() {
                    self.pending_cache_read_reported = merge_cache_read_reported(
                        self.pending_cache_read_reported,
                        *cache_read_reported,
                    );
                    if input_transformations.is_some() {
                        self.pending_input_transformations = *input_transformations;
                    }
                }

                if *output_tokens > 0 {
                    if let Some(mut usage) = self.pending.take() {
                        usage.output += *output_tokens;
                        let key = self
                            .pending_prefix_key
                            .take()
                            .or_else(|| prefix_key.clone());
                        let ttl = self.pending_cache_ttl_secs.take().or(*cache_ttl_secs);
                        let reported = self.pending_cache_read_reported.take();
                        let transformations = self.pending_input_transformations.take();
                        let bytes = self.pending_prompt_bytes.take();
                        events.push(
                            self.usage_event(
                                usage,
                                *duration_ms,
                                *ttft_ms,
                                started_at.clone(),
                                completed_at.clone(),
                            )
                            .with_prefix_key(key)
                            .with_cache_ttl_secs(ttl)
                            .with_cache_read_reported(reported)
                            .with_input_transformations(transformations)
                            .with_prompt_bytes(bytes),
                        );
                    } else {
                        events.push(
                            self.usage_event(
                                Usage::new(0, *output_tokens, 0, 0),
                                *duration_ms,
                                *ttft_ms,
                                started_at.clone(),
                                completed_at.clone(),
                            )
                            .with_prefix_key(prefix_key.clone())
                            .with_cache_ttl_secs(*cache_ttl_secs)
                            .with_cache_read_reported(*cache_read_reported)
                            .with_input_transformations(*input_transformations),
                        );
                    }
                } else if duration_ms.is_some() || (started_at.is_some() && completed_at.is_some())
                {
                    let usage = self.pending.take().unwrap_or_default();
                    let key = self
                        .pending_prefix_key
                        .take()
                        .or_else(|| prefix_key.clone());
                    let ttl = self.pending_cache_ttl_secs.take().or(*cache_ttl_secs);
                    let reported = merge_cache_read_reported(
                        self.pending_cache_read_reported.take(),
                        *cache_read_reported,
                    );
                    let pending_transformations = self.pending_input_transformations.take();
                    let transformations = input_transformations.or(pending_transformations);
                    let bytes = self.pending_prompt_bytes.take();
                    events.push(
                        self.usage_event(
                            usage,
                            *duration_ms,
                            *ttft_ms,
                            started_at.clone(),
                            completed_at.clone(),
                        )
                        .with_prefix_key(key)
                        .with_cache_ttl_secs(ttl)
                        .with_cache_read_reported(reported)
                        .with_input_transformations(transformations)
                        .with_prompt_bytes(bytes),
                    );
                }
            }
            AgentEvent::ToolCompleted {
                id,
                duration_ms,
                started_at,
                completed_at,
                ..
            } => {
                self.tool_timings
                    .entry(id.clone())
                    .or_default()
                    .push_back(ToolTimingMetadata {
                        duration_ms: *duration_ms,
                        started_at: started_at.clone(),
                        completed_at: completed_at.clone(),
                    });
            }
            AgentEvent::TurnCheckpoint {
                messages,
                prior_message_count,
            } => {
                self.flush_pending(&mut events);
                self.flush_messages(messages, *prior_message_count, &mut events);
            }
            AgentEvent::TurnFinished {
                messages,
                prior_message_count,
                ..
            } => {
                self.flush_pending(&mut events);
                self.flush_messages(messages, *prior_message_count, &mut events);
                if let Some(thread_event) = ThreadEvent::from_agent(event) {
                    events.push(thread_event);
                }
            }
            _ => {
                if let Some(thread_event) = ThreadEvent::from_agent(event) {
                    events.push(thread_event);
                }
            }
        }

        events
    }

    /// Walks the new turn-suffix of `messages` (from `max(prior_count,
    /// last_persisted_index)` to the end) and emits ordered `ThreadEvent`s
    /// for each block of each `ChatMessage`. Idempotent across repeated
    /// checkpoints because `last_persisted_index` advances monotonically.
    /// Interrupted turns may produce a final snapshot shorter than an earlier
    /// checkpoint; in that case there is nothing new to flush.
    pub(crate) fn flush_messages(
        &mut self,
        full: &[crate::providers::ChatMessage],
        prior_count: usize,
        events: &mut Vec<ThreadEvent>,
    ) {
        let start = std::cmp::max(prior_count, self.last_persisted_index);
        if start >= full.len() {
            return;
        }

        for msg in &full[start..] {
            let event_start = events.len();
            emit_message_events(msg, events);
            for event in &mut events[event_start..] {
                if let ThreadEvent::ToolResult {
                    tool_use_id,
                    duration_ms,
                    started_at,
                    completed_at,
                    ..
                } = event
                    && let Some(queue) = self.tool_timings.get_mut(tool_use_id)
                {
                    if let Some(timing) = queue.pop_front() {
                        *duration_ms = timing.duration_ms;
                        *started_at = timing.started_at;
                        *completed_at = timing.completed_at;
                    }
                    if queue.is_empty() {
                        self.tool_timings.remove(tool_use_id);
                    }
                }
            }
        }

        self.last_persisted_index = full.len();
    }

    fn flush_pending(&mut self, events: &mut Vec<ThreadEvent>) {
        let key = self.pending_prefix_key.take();
        let ttl = self.pending_cache_ttl_secs.take();
        let reported = self.pending_cache_read_reported.take();
        let transformations = self.pending_input_transformations.take();
        let bytes = self.pending_prompt_bytes.take();
        if let Some(usage) = self.pending.take()
            && usage.total() > 0
        {
            events.push(
                self.usage_event(usage, None, None, None, None)
                    .with_prefix_key(key)
                    .with_cache_ttl_secs(ttl)
                    .with_cache_read_reported(reported)
                    .with_input_transformations(transformations)
                    .with_prompt_bytes(bytes),
            );
        }
    }

    /// Builds a usage `ThreadEvent`, attaching the current model/provider and
    /// optional per-request latency (present only on terminal usage events).
    fn usage_event(
        &self,
        usage: Usage,
        duration_ms: Option<u64>,
        ttft_ms: Option<u64>,
        started_at: Option<String>,
        completed_at: Option<String>,
    ) -> ThreadEvent {
        ThreadEvent::usage_with_span(
            usage,
            self.current_model.clone(),
            self.current_provider.clone(),
            duration_ms,
            ttft_ms,
            started_at,
            completed_at,
        )
    }

    fn finish(&mut self) -> Vec<ThreadEvent> {
        let mut events = Vec::new();
        self.flush_pending(&mut events);
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::events::AgentEvent;

    fn update(input: u64, output: u64, terminal: bool, key: Option<&str>) -> AgentEvent {
        AgentEvent::UsageUpdate {
            input_tokens: input,
            output_tokens: output,
            cache_read_input_tokens: 0,
            cache_creation_input_tokens: 0,
            cache_read_reported: None,
            input_transformations: None,
            prompt_bytes: None,
            model: "model-a".to_string(),
            provider: "provider-a".to_string(),
            duration_ms: terminal.then_some(10),
            ttft_ms: None,
            started_at: None,
            completed_at: None,
            prefix_key: key.map(str::to_string),
            cache_ttl_secs: None,
        }
    }

    fn keys(events: &[ThreadEvent]) -> Vec<Option<String>> {
        events
            .iter()
            .filter_map(|event| match event {
                ThreadEvent::Usage { prefix_key, .. } => Some(prefix_key.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn usage_keeps_the_prefix_key_of_its_own_request() {
        let mut persistor = UsagePersistor::new();
        // Request 1 buffers input under key-a; request 2's input flushes it.
        assert!(
            persistor
                .handle_event(&update(100, 0, false, Some("key-a")))
                .is_empty()
        );
        let flushed = persistor.handle_event(&update(200, 0, false, Some("key-b")));
        assert_eq!(keys(&flushed), vec![Some("key-a".to_string())]);
        let terminal = persistor.handle_event(&update(0, 5, true, Some("key-b")));
        assert_eq!(keys(&terminal), vec![Some("key-b".to_string())]);
    }

    #[test]
    fn usage_without_a_key_stays_unkeyed() {
        let mut persistor = UsagePersistor::new();
        persistor.handle_event(&update(100, 0, false, None));
        let terminal = persistor.handle_event(&update(0, 5, true, None));
        assert_eq!(keys(&terminal), vec![None]);
    }

    fn with_ttl(mut event: AgentEvent, ttl: Option<u64>) -> AgentEvent {
        if let AgentEvent::UsageUpdate { cache_ttl_secs, .. } = &mut event {
            *cache_ttl_secs = ttl;
        }
        event
    }

    fn ttls(events: &[ThreadEvent]) -> Vec<Option<u64>> {
        events
            .iter()
            .filter_map(|event| match event {
                ThreadEvent::Usage { cache_ttl_secs, .. } => Some(*cache_ttl_secs),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn usage_keeps_the_cache_ttl_of_its_own_request() {
        let mut persistor = UsagePersistor::new();
        persistor.handle_event(&with_ttl(update(100, 0, false, None), Some(3_600)));
        // The next request uses the default TTL; its input flushes request 1.
        let flushed = persistor.handle_event(&update(200, 0, false, None));
        assert_eq!(ttls(&flushed), vec![Some(3_600)]);
        let line = serde_json::to_value(&flushed[0]).unwrap();
        assert_eq!(line["cache_ttl_secs"], serde_json::json!(3_600));
        let terminal = persistor.handle_event(&update(0, 5, true, None));
        assert_eq!(ttls(&terminal), vec![None]);
        let line = serde_json::to_value(&terminal[0]).unwrap();
        assert!(line.get("cache_ttl_secs").is_none());
    }

    fn reported(mut event: AgentEvent, flag: Option<bool>) -> AgentEvent {
        if let AgentEvent::UsageUpdate {
            cache_read_reported,
            ..
        } = &mut event
        {
            *cache_read_reported = flag;
        }
        event
    }

    fn reported_flags(events: &[ThreadEvent]) -> Vec<Option<bool>> {
        events
            .iter()
            .filter_map(|event| match event {
                ThreadEvent::Usage {
                    cache_read_reported,
                    ..
                } => Some(*cache_read_reported),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn usage_keeps_whether_the_cache_read_was_reported() {
        let mut persistor = UsagePersistor::new();
        // Request 1 omits its read; request 2's input flushes it with that mark.
        persistor.handle_event(&reported(update(100, 0, false, None), Some(false)));
        let flushed = persistor.handle_event(&reported(update(200, 0, false, None), Some(true)));
        assert_eq!(reported_flags(&flushed), vec![Some(false)]);
        // The output-only terminal event of request 2 carries no mark of its own.
        let terminal = persistor.handle_event(&update(0, 5, true, None));
        assert_eq!(reported_flags(&terminal), vec![Some(true)]);

        // One combined event, as the Gemini route sends it.
        let mut persistor = UsagePersistor::new();
        let single = persistor.handle_event(&reported(update(300, 5, true, None), Some(false)));
        assert_eq!(reported_flags(&single), vec![Some(false)]);
        let line = serde_json::to_value(&single[0]).unwrap();
        assert_eq!(line["cache_read_reported"], serde_json::json!(false));

        // Routes that do not record the mark write no field.
        let mut persistor = UsagePersistor::new();
        let plain = persistor.handle_event(&update(300, 5, true, None));
        let line = serde_json::to_value(&plain[0]).unwrap();
        assert!(line.get("cache_read_reported").is_none());
    }

    #[test]
    fn legacy_usage_events_read_without_the_mark() {
        let legacy: ThreadEvent = serde_json::from_value(serde_json::json!({
            "type": "usage",
            "input_tokens": 10,
            "output_tokens": 2,
            "cache_read_tokens": 0,
            "cache_write_tokens": 0,
            "provider": "google-antigravity",
            "ts": "2026-01-01T00:00:00Z"
        }))
        .unwrap();
        assert_eq!(reported_flags(&[legacy]), vec![None]);
    }
    fn with_report(
        mut event: AgentEvent,
        report: Option<zdx_types::InputTransformations>,
    ) -> AgentEvent {
        if let AgentEvent::UsageUpdate {
            input_transformations,
            ..
        } = &mut event
        {
            *input_transformations = report;
        }
        event
    }

    fn reports(events: &[ThreadEvent]) -> Vec<Option<zdx_types::InputTransformations>> {
        events
            .iter()
            .filter_map(|event| match event {
                ThreadEvent::Usage {
                    input_transformations,
                    ..
                } => Some(*input_transformations),
                _ => None,
            })
            .collect()
    }

    fn removed(turn_boundary: u32) -> zdx_types::InputTransformations {
        zdx_types::InputTransformations {
            removed_reasoning: zdx_types::ReasoningRemovals {
                turn_boundary,
                ..Default::default()
            },
            unrecognized: 0,
        }
    }

    #[test]
    fn usage_keeps_the_input_transformation_report_of_its_request() {
        // One combined event, as the engine sends a request's final usage.
        let mut persistor = UsagePersistor::new();
        let single =
            persistor.handle_event(&with_report(update(300, 5, true, None), Some(removed(2))));
        assert_eq!(reports(&single), vec![Some(removed(2))]);
        let line = serde_json::to_value(&single[0]).unwrap();
        assert_eq!(
            line["input_transformations"],
            serde_json::json!({ "removed_reasoning": { "turn_boundary": 2 } })
        );

        // A report of no entries is stored as `{}`, not dropped.
        let mut persistor = UsagePersistor::new();
        let empty = persistor.handle_event(&with_report(
            update(300, 5, true, None),
            Some(zdx_types::InputTransformations::default()),
        ));
        let line = serde_json::to_value(&empty[0]).unwrap();
        assert_eq!(line["input_transformations"], serde_json::json!({}));

        // Split fragments: the input fragment's report is kept for the
        // request, and the terminal timing-only fragment's later report
        // replaces it. The next request starts without one.
        let mut persistor = UsagePersistor::new();
        assert!(
            persistor
                .handle_event(&with_report(update(100, 0, false, None), Some(removed(1))))
                .is_empty()
        );
        let terminal =
            persistor.handle_event(&with_report(update(0, 0, true, None), Some(removed(4))));
        assert_eq!(reports(&terminal), vec![Some(removed(4))]);
        let next = persistor.handle_event(&update(200, 5, true, None));
        assert_eq!(reports(&next), vec![None]);

        // An input fragment flushed by the next request keeps its own report.
        let mut persistor = UsagePersistor::new();
        persistor.handle_event(&with_report(update(100, 0, false, None), Some(removed(1))));
        let flushed = persistor.handle_event(&update(200, 0, false, None));
        assert_eq!(reports(&flushed), vec![Some(removed(1))]);

        // Requests without a report write no field.
        let mut persistor = UsagePersistor::new();
        let plain = persistor.handle_event(&update(300, 5, true, None));
        let line = serde_json::to_value(&plain[0]).unwrap();
        assert!(line.get("input_transformations").is_none());
    }

    #[test]
    fn usage_events_read_the_input_transformation_report_as_stored() {
        let read = |extra: serde_json::Value| -> ThreadEvent {
            let mut line = serde_json::json!({
                "type": "usage",
                "input_tokens": 10,
                "output_tokens": 2,
                "cache_read_tokens": 0,
                "cache_write_tokens": 0,
                "provider": "openai-codex",
                "ts": "2026-01-01T00:00:00Z"
            });
            line.as_object_mut()
                .unwrap()
                .extend(extra.as_object().cloned().unwrap_or_default());
            serde_json::from_value(line).unwrap()
        };
        assert_eq!(reports(&[read(serde_json::json!({}))]), vec![None]);
        assert_eq!(
            reports(&[read(serde_json::json!({ "input_transformations": {} }))]),
            vec![Some(zdx_types::InputTransformations::default())]
        );
        // A count written by a newer build that this one does not know is ignored.
        assert_eq!(
            reports(&[read(serde_json::json!({ "input_transformations": {
                "removed_reasoning": { "turn_boundary": 1, "newer_reason": 3 },
                "newer_field": 2
            } }))]),
            vec![Some(removed(1))]
        );
    }
}
