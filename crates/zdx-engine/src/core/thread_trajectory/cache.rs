//! Prompt-cache diagnostics and per-request cost for a trajectory.
//!
//! Everything a surface needs to explain caching is derived here, once, from
//! the persisted usage events: the prompt split and hit ratio, the gap since
//! the previous request, the read the previous request makes expected, flags
//! for unusual requests, the recorded signals that explain a loss, and the
//! list-price cost from the shared `ModelPricing`. Surfaces only render it.

use std::collections::{BTreeMap, HashMap};

use serde::Serialize;

use super::{TrajectorySpan, TrajectorySpanKind, TrajectoryTurn};
use crate::models::ModelPricing;
use crate::providers::cache::{CacheProfile, CacheReporting};

/// Smallest expected read that can flag a loss. Providers do not cache
/// prompts below about this size, so shortfalls under it are noise.
pub const MIN_CACHEABLE_TOKENS: u64 = 1_024;
/// A write is a spike when it is above this size and above
/// [`WRITE_SPIKE_MEDIAN_FACTOR`] times the model's median warm write.
pub const WRITE_SPIKE_MIN_TOKENS: u64 = 10_000;
pub const WRITE_SPIKE_MEDIAN_FACTOR: u64 = 5;

/// What the trajectory knows about one provider model.
#[derive(Debug, Clone, Copy)]
pub struct TrajectoryModelInfo {
    pub cache: CacheProfile,
    /// `None` when the registry has no price for the model.
    pub pricing: Option<ModelPricing>,
    /// The provider bills a flat subscription: list-price cost is not spend.
    pub subscription: bool,
    pub context_limit: Option<u64>,
}

impl Default for TrajectoryModelInfo {
    fn default() -> Self {
        Self {
            cache: crate::providers::cache::cache_profile("", "", None),
            pricing: None,
            subscription: false,
            context_limit: None,
        }
    }
}

/// Whether a request's cache counters can be trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheData {
    /// The route always reports cache usage: a zero is a real zero.
    Reported,
    /// The route may omit cache fields, but this model reported cache
    /// tokens in this thread, so its zeros are treated as real.
    Observed,
    /// No evidence the route reports cache usage, or this request's cache
    /// read is unknown (see `RequestCache::read_unknown`): zeros are unknown,
    /// not misses, and no hit ratio is given.
    NotReported,
}

/// Why one request's cache read is unknown on a route that otherwise
/// reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadUnknown {
    /// The provider's response did not include the cache-read count.
    Omitted,
    /// The request was recorded before ZDX kept whether the provider
    /// reported its cache read, so its recorded 0 may not be a real 0.
    NotRecorded,
}

/// Why a request stands out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheFlag {
    /// The route gives no cache data for this model.
    NoCacheData,
    /// The route reports cache reads, but not for this request
    /// (`read_unknown` says why). Unknown, not a miss.
    ReadUnknown,
    /// Nothing was read, and nothing was expected: the first request, or the
    /// first after a model switch. Expected.
    ColdStart,
    /// The read fell below half the expected read, and the cache TTL is not
    /// known to have passed: it had not passed, or the TTL or the cache age is
    /// unknown (then `causes` has `ttl_unknown`).
    CacheLost,
    /// The read fell below half the expected read after the cache TTL passed.
    MissAfterIdle,
    /// Far more was written than this model usually writes on a warm request.
    WriteSpike,
}

/// A recorded signal that explains a cold start or a loss.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheCause {
    /// No earlier request in the thread.
    FirstRequest,
    /// The previous request used another provider or model.
    ModelSwitch,
    /// The system prompt, tool definitions, or thinking level changed since
    /// the previous request (recorded `prefix_key`s differ).
    PrefixChanged,
    /// More than the route's cache TTL passed since the cache was last used.
    TtlExpired,
    /// The route has no fixed cache TTL, or the cache age is unknown, so a
    /// normal expiry cannot be ruled out.
    TtlUnknown,
    /// No recorded signal explains the loss.
    Unknown,
}

/// Cache facts of one model request. Absent optional fields are unknown.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RequestCache {
    pub data: CacheData,
    pub reporting: CacheReporting,
    /// Uncached input + cache read + cache write.
    pub prompt_tokens: u64,
    /// `cache_read / prompt_tokens`, 0..=1. Absent without cache data.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hit_ratio: Option<f64>,
    /// `prompt_tokens / context_limit`. Absent when the limit is unknown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_fill: Option<f64>,
    /// TTL the cache age is checked against: the TTL the previous request of
    /// the same model asked for, since that request set the lifetime of the
    /// cache this one can read; this request's own TTL when there is no such
    /// request. A request's TTL is its explicit `requested_ttl_secs`, else the
    /// route's default. Absent when the provider has no fixed TTL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl_secs: Option<u64>,
    /// Explicit TTL this request asked for (`cache_ttl_secs` on its usage
    /// event). Absent when it used the route's default TTL, as every request
    /// recorded before ZDX asked for one did.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requested_ttl_secs: Option<u64>,
    /// Span key of the previous model request in the thread.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_key: Option<String>,
    /// Previous request's end to this request's start (exact spans only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idle_gap_ms: Option<u64>,
    /// Time since the cache was last used: the previous request's start plus
    /// its time to first token (prefill done) to this request's start.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_age_ms: Option<u64>,
    /// `cache_age_ms > ttl_secs`. Absent when either is unknown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl_expired: Option<bool>,
    /// Read the previous request makes expected: its read + write on routes
    /// that report writes, its whole prompt on routes that cache implicitly.
    /// Absent for the first request, after a model switch, or without data.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_read_tokens: Option<u64>,
    /// `expected_read_tokens - cache_read`, when positive.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_shortfall_tokens: Option<u64>,
    pub model_switch: bool,
    /// Recorded request prefix fingerprint. Absent on older transcripts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefix_key: Option<String>,
    /// Whether `prefix_key` differs from the previous request's. Absent when
    /// either key is missing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefix_changed: Option<bool>,
    /// Set when this request's cache read is unknown on a route that
    /// otherwise reports it; `data` is then `not_reported`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_unknown: Option<ReadUnknown>,
    /// The usage event's `cache_read_reported`, input to `read_unknown`.
    #[serde(skip)]
    pub(super) read_reported: Option<bool>,
    pub flags: Vec<CacheFlag>,
    /// Recorded signals behind a `cold_start`, `cache_lost`, or
    /// `miss_after_idle` flag; empty otherwise.
    pub causes: Vec<CacheCause>,
}

impl RequestCache {
    pub(super) fn seed(
        prefix_key: Option<String>,
        requested_ttl_secs: Option<u64>,
        read_reported: Option<bool>,
    ) -> Self {
        Self {
            data: CacheData::NotReported,
            reporting: CacheReporting::Unreliable,
            prompt_tokens: 0,
            hit_ratio: None,
            context_fill: None,
            ttl_secs: None,
            requested_ttl_secs,
            previous_key: None,
            idle_gap_ms: None,
            cache_age_ms: None,
            ttl_expired: None,
            expected_read_tokens: None,
            read_shortfall_tokens: None,
            model_switch: false,
            prefix_key,
            prefix_changed: None,
            read_unknown: None,
            read_reported,
            flags: Vec::new(),
            causes: Vec::new(),
        }
    }
}

/// List-price cost of one model request, from the shared `ModelPricing`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RequestCost {
    /// Cost at list price (uncached input, output, cache read, cache write).
    pub usd: f64,
    /// What the cache read saved against the full input price.
    pub cache_savings_usd: f64,
    /// Estimated extra paid for `read_shortfall_tokens`: re-sending them at
    /// the cache-write price (input price on implicit-cache routes) instead
    /// of the cache-read price. Present only on `cache_lost` and
    /// `miss_after_idle` requests.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shortfall_usd: Option<f64>,
    /// The provider bills a flat subscription: `usd` is list price, not spend.
    pub subscription: bool,
}

/// Cache and cost totals over a set of model requests.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct CacheRollup {
    pub requests: usize,
    /// Requests whose cache counters can be trusted (`data != not_reported`).
    pub reported_requests: usize,
    /// Token totals over reported requests only.
    pub prompt_tokens: u64,
    pub uncached_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    /// Prompt tokens of requests without cache data.
    pub unreported_prompt_tokens: u64,
    /// `cache_read_tokens / prompt_tokens` over reported requests.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hit_ratio: Option<f64>,
    /// Requests per flag (`no_cache_data` included).
    pub flag_counts: BTreeMap<CacheFlag, usize>,
    /// List-price cost of the priced requests.
    pub cost_usd: f64,
    /// `cost_usd` without subscription requests.
    pub billed_usd: f64,
    pub cache_savings_usd: f64,
    pub shortfall_usd: f64,
    /// Requests with no known price (excluded from the cost sums).
    pub unpriced_requests: usize,
}

impl CacheRollup {
    fn add(&mut self, span: &TrajectorySpan) {
        let Some(cache) = &span.cache else {
            return;
        };
        self.requests += 1;
        if cache.data == CacheData::NotReported {
            self.unreported_prompt_tokens += cache.prompt_tokens;
        } else {
            self.reported_requests += 1;
            self.prompt_tokens += cache.prompt_tokens;
            self.uncached_tokens += span.input_tokens.unwrap_or(0);
            self.cache_read_tokens += span.cache_read_tokens.unwrap_or(0);
            self.cache_write_tokens += span.cache_write_tokens.unwrap_or(0);
        }
        for flag in &cache.flags {
            *self.flag_counts.entry(*flag).or_default() += 1;
        }
        match &span.cost {
            Some(cost) => {
                self.cost_usd += cost.usd;
                if !cost.subscription {
                    self.billed_usd += cost.usd;
                }
                self.cache_savings_usd += cost.cache_savings_usd;
                self.shortfall_usd += cost.shortfall_usd.unwrap_or(0.0);
            }
            None => self.unpriced_requests += 1,
        }
    }

    fn finish(mut self) -> Self {
        self.hit_ratio = ratio(self.cache_read_tokens, self.prompt_tokens);
        self
    }
}

/// Cache totals of one provider model in the thread.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ModelCacheSummary {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub reporting: CacheReporting,
    pub data: CacheData,
    /// TTL of this model's latest request: its explicit TTL, else the
    /// route's default. Absent when the provider has no fixed TTL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_limit: Option<u64>,
    pub subscription: bool,
    /// Median cache write of this model's warm requests, the write-spike
    /// baseline. Absent when no request was warm.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub median_warm_write_tokens: Option<u64>,
    #[serde(flatten)]
    pub totals: CacheRollup,
}

/// Thread-level cache totals plus one row per provider model, in first-use
/// order.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct CacheSummary {
    #[serde(flatten)]
    pub totals: CacheRollup,
    pub models: Vec<ModelCacheSummary>,
}

type ModelKey = (Option<String>, Option<String>);

struct Request {
    turn: usize,
    span: usize,
    group: usize,
}

struct Group {
    key: ModelKey,
    info: TrajectoryModelInfo,
    data: CacheData,
}

/// Fills `cache` and `cost` on every model span and `cache` on every turn
/// that has model requests, and returns the thread summary.
#[allow(clippy::too_many_lines)]
pub(super) fn derive(
    turns: &mut [TrajectoryTurn],
    models: &dyn Fn(Option<&str>, Option<&str>) -> TrajectoryModelInfo,
) -> CacheSummary {
    let mut groups: Vec<Group> = Vec::new();
    let mut group_index: HashMap<ModelKey, usize> = HashMap::new();
    let mut requests = Vec::new();
    for (turn_index, turn) in turns.iter().enumerate() {
        for (span_index, span) in turn.spans.iter().enumerate() {
            if span.kind != TrajectorySpanKind::Model {
                continue;
            }
            let key = (span.provider.clone(), span.model.clone());
            let group = *group_index.entry(key.clone()).or_insert_with(|| {
                groups.push(Group {
                    info: models(key.0.as_deref(), key.1.as_deref()),
                    key,
                    data: CacheData::NotReported,
                });
                groups.len() - 1
            });
            requests.push(Request {
                turn: turn_index,
                span: span_index,
                group,
            });
        }
    }

    for group in &mut groups {
        group.data = match group.info.cache.reporting {
            CacheReporting::ReadsAndWrites | CacheReporting::Reads => CacheData::Reported,
            CacheReporting::Unreliable => CacheData::NotReported,
        };
    }
    for request in &requests {
        let span = &turns[request.turn].spans[request.span];
        let group = &mut groups[request.group];
        if group.data == CacheData::NotReported
            && (span.cache_read_tokens.unwrap_or(0) > 0 || span.cache_write_tokens.unwrap_or(0) > 0)
        {
            group.data = CacheData::Observed;
        }
    }

    for (position, request) in requests.iter().enumerate() {
        let previous = position
            .checked_sub(1)
            .map(|index| &requests[index])
            .map(|previous| {
                (
                    turns[previous.turn].spans[previous.span].clone(),
                    previous.group,
                )
            });
        let group = &groups[request.group];
        let span = &mut turns[request.turn].spans[request.span];
        derive_request(
            span,
            group,
            previous.as_ref().map(|(span, g)| (span, &groups[*g])),
        );
    }

    let mut medians = vec![None; groups.len()];
    for (index, median) in medians.iter_mut().enumerate() {
        let mut warm: Vec<u64> = requests
            .iter()
            .filter(|request| request.group == index)
            .map(|request| &turns[request.turn].spans[request.span])
            .filter(|span| is_warm(span))
            .map(|span| span.cache_write_tokens.unwrap_or(0))
            .collect();
        warm.sort_unstable();
        *median = warm.get(warm.len() / 2).copied();
    }
    for request in &requests {
        let span = &mut turns[request.turn].spans[request.span];
        let Some(median) = medians[request.group] else {
            continue;
        };
        let write = span.cache_write_tokens.unwrap_or(0);
        let Some(cache) = span.cache.as_mut() else {
            continue;
        };
        let lost = cache.flags.iter().any(|flag| {
            matches!(
                flag,
                CacheFlag::NoCacheData
                    | CacheFlag::ReadUnknown
                    | CacheFlag::ColdStart
                    | CacheFlag::CacheLost
                    | CacheFlag::MissAfterIdle
            )
        });
        if !lost
            && write > WRITE_SPIKE_MIN_TOKENS
            && write > median.saturating_mul(WRITE_SPIKE_MEDIAN_FACTOR)
        {
            cache.flags.push(CacheFlag::WriteSpike);
        }
    }

    let mut totals = CacheRollup::default();
    let mut by_group = vec![CacheRollup::default(); groups.len()];
    for turn in turns.iter_mut() {
        let mut rollup = CacheRollup::default();
        for span in &turn.spans {
            rollup.add(span);
            totals.add(span);
        }
        if rollup.requests > 0 {
            turn.cache = Some(rollup.finish());
        }
    }
    let mut latest_ttl: Vec<Option<u64>> = groups.iter().map(|g| g.info.cache.ttl_secs).collect();
    for request in &requests {
        let span = &turns[request.turn].spans[request.span];
        by_group[request.group].add(span);
        if let Some(cache) = &span.cache {
            latest_ttl[request.group] = request_ttl(cache, &groups[request.group].info.cache);
        }
    }

    CacheSummary {
        totals: totals.finish(),
        models: groups
            .into_iter()
            .zip(by_group)
            .zip(medians)
            .zip(latest_ttl)
            .map(|(((group, rollup), median), ttl_secs)| ModelCacheSummary {
                provider: group.key.0,
                model: group.key.1,
                reporting: group.info.cache.reporting,
                data: group.data,
                ttl_secs,
                context_limit: group.info.context_limit,
                subscription: group.info.subscription,
                median_warm_write_tokens: median,
                totals: rollup.finish(),
            })
            .collect(),
    }
}

#[allow(clippy::too_many_lines)]
fn derive_request(
    span: &mut TrajectorySpan,
    group: &Group,
    previous: Option<(&TrajectorySpan, &Group)>,
) {
    let uncached = span.input_tokens.unwrap_or(0);
    let read = span.cache_read_tokens.unwrap_or(0);
    let write = span.cache_write_tokens.unwrap_or(0);
    let prompt = prompt_tokens(span);
    let profile = group.info.cache;
    let mut cache = span
        .cache
        .take()
        .unwrap_or_else(|| RequestCache::seed(None, None, None));
    cache.read_unknown = read_unknown(read, cache.read_reported, &profile);
    cache.data = if cache.read_unknown.is_some() {
        CacheData::NotReported
    } else {
        group.data
    };
    cache.reporting = profile.reporting;
    cache.prompt_tokens = prompt;
    cache.ttl_secs = request_ttl(&cache, &profile);
    cache.context_fill = group
        .info
        .context_limit
        .filter(|limit| *limit > 0)
        .map(|limit| prompt as f64 / limit as f64);
    let reported = cache.data != CacheData::NotReported;
    if reported {
        cache.hit_ratio = ratio(read, prompt);
    }

    if let Some((previous, previous_group)) = previous {
        cache.previous_key = Some(previous.key.clone());
        cache.model_switch = previous_group.key != group.key;
        if !cache.model_switch {
            cache.ttl_secs = previous
                .cache
                .as_ref()
                .map_or(previous_group.info.cache.ttl_secs, |previous_cache| {
                    request_ttl(previous_cache, &previous_group.info.cache)
                });
        }
        cache.idle_gap_ms = match (previous.end_ms, span.start_ms) {
            (Some(end), Some(start)) => Some(u64::try_from(start - end).unwrap_or(0)),
            _ => None,
        };
        cache.cache_age_ms = match (previous.start_ms, span.start_ms) {
            (Some(previous_start), Some(start)) => {
                let used_at = previous_start
                    + previous
                        .ttft_ms
                        .and_then(|ttft| i64::try_from(ttft).ok())
                        .unwrap_or(0);
                Some(u64::try_from(start - used_at).unwrap_or(0))
            }
            _ => None,
        };
        cache.ttl_expired = match (cache.cache_age_ms, cache.ttl_secs) {
            (Some(age), Some(ttl)) => Some(age > ttl.saturating_mul(1_000)),
            _ => None,
        };
        cache.prefix_changed = match (
            previous
                .cache
                .as_ref()
                .and_then(|c| c.prefix_key.as_deref()),
            cache.prefix_key.as_deref(),
        ) {
            (Some(before), Some(now)) => Some(before != now),
            _ => None,
        };
        if reported && !cache.model_switch {
            let expected = match profile.reporting {
                CacheReporting::ReadsAndWrites => previous
                    .cache_read_tokens
                    .unwrap_or(0)
                    .saturating_add(previous.cache_write_tokens.unwrap_or(0)),
                CacheReporting::Reads | CacheReporting::Unreliable => prompt_tokens(previous),
            };
            cache.expected_read_tokens = Some(expected);
            cache.read_shortfall_tokens = expected.checked_sub(read).filter(|gap| *gap > 0);
        }
    }

    if cache.read_unknown.is_some() {
        cache.flags.push(CacheFlag::ReadUnknown);
    } else if !reported {
        cache.flags.push(CacheFlag::NoCacheData);
    } else if let Some(expected) = cache.expected_read_tokens {
        if expected >= MIN_CACHEABLE_TOKENS && read.saturating_mul(2) < expected {
            if cache.ttl_expired == Some(true) {
                cache.flags.push(CacheFlag::MissAfterIdle);
            } else {
                cache.flags.push(CacheFlag::CacheLost);
            }
            if cache.prefix_changed == Some(true) {
                cache.causes.push(CacheCause::PrefixChanged);
            }
            match cache.ttl_expired {
                Some(true) => cache.causes.push(CacheCause::TtlExpired),
                Some(false) => {}
                None => cache.causes.push(CacheCause::TtlUnknown),
            }
            if cache.causes.is_empty() {
                cache.causes.push(CacheCause::Unknown);
            }
        }
    } else if read == 0 && prompt > 0 {
        cache.flags.push(CacheFlag::ColdStart);
        cache.causes.push(if cache.model_switch {
            CacheCause::ModelSwitch
        } else {
            CacheCause::FirstRequest
        });
    }

    span.cost = group.info.pricing.map(|pricing| {
        let output = span.output_tokens.unwrap_or(0);
        let refill_price = match profile.reporting {
            CacheReporting::ReadsAndWrites => pricing.cache_write,
            CacheReporting::Reads | CacheReporting::Unreliable => pricing.input,
        };
        RequestCost {
            usd: pricing.cost(uncached, output, read, write),
            cache_savings_usd: pricing.cache_savings(read),
            shortfall_usd: cache
                .read_shortfall_tokens
                .filter(|_| {
                    cache
                        .flags
                        .iter()
                        .any(|flag| matches!(flag, CacheFlag::CacheLost | CacheFlag::MissAfterIdle))
                })
                .map(|tokens| {
                    (tokens as f64 / 1_000_000.0) * (refill_price - pricing.cache_read).max(0.0)
                }),
            subscription: group.info.subscription,
        }
    });
    span.cache = Some(cache);
}

/// The TTL a request gave the cache it wrote or read: its explicit TTL, else
/// the route's default.
fn request_ttl(cache: &RequestCache, profile: &CacheProfile) -> Option<u64> {
    cache.requested_ttl_secs.or(profile.ttl_secs)
}

/// Why a request's cache read is unknown, if it is. A positive read is always
/// known; a 0 is unknown when the response omitted the count, or, on a route
/// that may omit it, when the event does not record whether it did.
fn read_unknown(read: u64, reported: Option<bool>, profile: &CacheProfile) -> Option<ReadUnknown> {
    if read > 0 {
        return None;
    }
    match reported {
        Some(true) => None,
        Some(false) => Some(ReadUnknown::Omitted),
        None => profile.may_omit_read.then_some(ReadUnknown::NotRecorded),
    }
}

/// A request that read at least half of what it was expected to read.
fn is_warm(span: &TrajectorySpan) -> bool {
    span.cache.as_ref().is_some_and(|cache| {
        cache.data != CacheData::NotReported
            && cache.expected_read_tokens.is_some_and(|expected| {
                expected > 0 && span.cache_read_tokens.unwrap_or(0).saturating_mul(2) >= expected
            })
    })
}

fn prompt_tokens(span: &TrajectorySpan) -> u64 {
    span.input_tokens
        .unwrap_or(0)
        .saturating_add(span.cache_read_tokens.unwrap_or(0))
        .saturating_add(span.cache_write_tokens.unwrap_or(0))
}

fn ratio(part: u64, whole: u64) -> Option<f64> {
    (whole > 0).then(|| part as f64 / whole as f64)
}

/// Model facts from the registry: cache profile, price, subscription billing,
/// and context limit.
pub(super) fn registry_model_info(
    provider: Option<&str>,
    model: Option<&str>,
) -> TrajectoryModelInfo {
    use crate::models::ModelOption;
    use crate::providers::ProviderKind;

    let (provider, model) = match (provider.filter(|p| !p.is_empty()), model) {
        (Some(provider), Some(model)) => (provider.to_string(), model.to_string()),
        (None, Some(model)) => {
            let selection = crate::providers::resolve_provider(model);
            (selection.kind.id().to_string(), selection.model)
        }
        (Some(provider), None) => {
            return TrajectoryModelInfo {
                cache: crate::providers::cache::cache_profile(provider, "", None),
                subscription: ProviderKind::from_id(provider)
                    .is_some_and(ProviderKind::is_subscription),
                ..TrajectoryModelInfo::default()
            };
        }
        (None, None) => return TrajectoryModelInfo::default(),
    };
    let kind = ProviderKind::from_id(&provider);
    let option = ModelOption::find_by_provider_and_id(&provider, &model);
    let api_hint = match kind {
        Some(_) => option.and_then(|m| m.capabilities.api).map(str::to_string),
        None => crate::models::user_model_api_override(&provider, &model),
    };
    TrajectoryModelInfo {
        cache: crate::providers::cache::cache_profile(&provider, &model, api_hint.as_deref()),
        pricing: option.map(|m| m.pricing),
        subscription: kind.is_some_and(ProviderKind::is_subscription),
        context_limit: option.map(|m| m.context_limit).filter(|limit| *limit > 0),
    }
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};
    use serde_json::json;

    use super::super::{
        ThreadTrajectoryReport, TrajectorySpanKind, inspect_thread_trajectory_with_models,
    };
    use super::*;
    use crate::core::thread_persistence::ThreadEvent;

    const PRICING: ModelPricing = ModelPricing {
        input: 3.0,
        output: 15.0,
        cache_read: 0.3,
        cache_write: 3.75,
    };

    fn models(provider: Option<&str>, model: Option<&str>) -> TrajectoryModelInfo {
        let Some(provider) = provider else {
            return TrajectoryModelInfo::default();
        };
        TrajectoryModelInfo {
            cache: crate::providers::cache::cache_profile(provider, model.unwrap_or(""), None),
            pricing: matches!(provider, "anthropic" | "claude-cli" | "openai").then_some(PRICING),
            subscription: provider == "claude-cli",
            context_limit: Some(200_000),
        }
    }

    fn inspect(events: &[ThreadEvent]) -> ThreadTrajectoryReport {
        inspect_thread_trajectory_with_models(
            events,
            &[],
            Utc.with_ymd_and_hms(2026, 1, 1, 12, 0, 0).unwrap(),
            &models,
        )
    }

    fn user(ts: &str) -> ThreadEvent {
        ThreadEvent::Message {
            role: "user".to_string(),
            text: "inspect".to_string(),
            phase: None,
            context: None,
            context_key: None,
            input_note: None,
            replay: None,
            ts: ts.to_string(),
        }
    }

    /// One model request starting `start_s` seconds after 10:00:00 and
    /// lasting `duration_s`, with a 1 s time to first token.
    #[derive(Clone, Copy)]
    struct Req<'a> {
        provider: &'a str,
        model: &'a str,
        uncached: u64,
        read: u64,
        write: u64,
        start_s: f64,
        duration_s: f64,
        prefix_key: Option<&'a str>,
    }

    fn req(uncached: u64, read: u64, write: u64, start_s: f64) -> Req<'static> {
        Req {
            provider: "anthropic",
            model: "claude-a",
            uncached,
            read,
            write,
            start_s,
            duration_s: 2.0,
            prefix_key: Some("key-1"),
        }
    }

    fn at(seconds: f64) -> String {
        let base = Utc.with_ymd_and_hms(2026, 1, 1, 10, 0, 0).unwrap();
        let instant = base + chrono::Duration::milliseconds((seconds * 1_000.0) as i64);
        instant.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    }

    fn usage(r: Req<'_>) -> ThreadEvent {
        ThreadEvent::Usage {
            input_tokens: r.uncached,
            output_tokens: 100,
            cache_read_tokens: r.read,
            cache_write_tokens: r.write,
            model: Some(r.model.to_string()),
            provider: Some(r.provider.to_string()),
            duration_ms: Some((r.duration_s * 1_000.0) as u64),
            ttft_ms: Some(1_000),
            started_at: Some(at(r.start_s)),
            completed_at: Some(at(r.start_s + r.duration_s)),
            prefix_key: r.prefix_key.map(str::to_string),
            cache_ttl_secs: None,
            cache_read_reported: None,
            input_transformations: None,
            prompt_bytes: None,
            ts: at(r.start_s + r.duration_s),
        }
    }

    fn thread(requests: &[Req<'_>]) -> Vec<ThreadEvent> {
        let mut events = vec![user(&at(0.0))];
        events.extend(requests.iter().copied().map(usage));
        events
    }

    fn caches(report: &ThreadTrajectoryReport) -> Vec<&RequestCache> {
        spans(report)
            .into_iter()
            .map(|span| span.cache.as_ref().expect("model span has cache facts"))
            .collect()
    }

    fn spans(report: &ThreadTrajectoryReport) -> Vec<&TrajectorySpan> {
        report
            .turns
            .iter()
            .flat_map(|turn| turn.spans.iter())
            .filter(|span| span.kind == TrajectorySpanKind::Model)
            .collect()
    }

    #[test]
    fn derives_prompt_split_hit_ratio_gap_and_expected_read() {
        let report = inspect(&thread(&[
            req(3, 0, 20_000, 0.0),
            req(4, 20_000, 2_000, 5.0),
        ]));
        let caches = caches(&report);
        assert_eq!(caches[0].prompt_tokens, 20_003);
        assert_eq!(caches[0].flags, vec![CacheFlag::ColdStart]);
        assert_eq!(caches[0].causes, vec![CacheCause::FirstRequest]);
        assert_eq!(caches[0].expected_read_tokens, None);

        let second = caches[1];
        assert_eq!(second.data, CacheData::Reported);
        assert_eq!(second.reporting, CacheReporting::ReadsAndWrites);
        assert_eq!(second.prompt_tokens, 22_004);
        assert!((second.hit_ratio.unwrap() - 20_000.0 / 22_004.0).abs() < 1e-9);
        assert_eq!(second.idle_gap_ms, Some(3_000));
        assert_eq!(second.cache_age_ms, Some(4_000));
        assert_eq!(second.ttl_secs, Some(300));
        assert_eq!(second.ttl_expired, Some(false));
        assert_eq!(second.expected_read_tokens, Some(20_000));
        assert_eq!(second.read_shortfall_tokens, None);
        assert_eq!(
            second.previous_key.as_deref(),
            Some(spans(&report)[0].key.as_str())
        );
        assert_eq!(second.prefix_changed, Some(false));
        assert!(second.flags.is_empty());
        assert!(second.causes.is_empty());
        assert!((second.context_fill.unwrap() - 22_004.0 / 200_000.0).abs() < 1e-9);
    }

    #[test]
    fn flags_cache_lost_mid_turn_with_unknown_cause() {
        let report = inspect(&thread(&[
            req(3, 30_000, 2_000, 0.0),
            req(5, 0, 32_000, 5.0),
        ]));
        let lost = caches(&report)[1];
        assert_eq!(lost.expected_read_tokens, Some(32_000));
        assert_eq!(lost.read_shortfall_tokens, Some(32_000));
        assert_eq!(lost.flags, vec![CacheFlag::CacheLost]);
        assert_eq!(lost.causes, vec![CacheCause::Unknown]);
    }

    #[test]
    fn attributes_a_loss_to_a_changed_prefix() {
        let mut changed = req(5, 0, 32_000, 5.0);
        changed.prefix_key = Some("key-2");
        let report = inspect(&thread(&[req(3, 30_000, 2_000, 0.0), changed]));
        let lost = caches(&report)[1];
        assert_eq!(lost.prefix_changed, Some(true));
        assert_eq!(lost.flags, vec![CacheFlag::CacheLost]);
        assert_eq!(lost.causes, vec![CacheCause::PrefixChanged]);
    }

    #[test]
    fn a_loss_without_a_known_cache_age_keeps_the_expiry_open() {
        // The previous request has a duration but no boundaries, so the cache
        // age is unknown even though the route's TTL is known.
        let mut untimed = usage(req(3, 30_000, 2_000, 0.0));
        if let ThreadEvent::Usage {
            started_at,
            completed_at,
            ..
        } = &mut untimed
        {
            *started_at = None;
            *completed_at = None;
        }
        let report = inspect(&[user(&at(0.0)), untimed, usage(req(5, 0, 32_000, 5.0))]);
        let lost = caches(&report)[1];
        assert_eq!(lost.ttl_secs, Some(300));
        assert_eq!(lost.cache_age_ms, None);
        assert_eq!(lost.ttl_expired, None);
        assert_eq!(lost.flags, vec![CacheFlag::CacheLost]);
        assert_eq!(lost.causes, vec![CacheCause::TtlUnknown]);
    }

    fn subscription(uncached: u64, read: u64, write: u64, start_s: f64) -> Req<'static> {
        Req {
            provider: "claude-cli",
            ..req(uncached, read, write, start_s)
        }
    }

    fn one_hour(r: Req<'_>) -> ThreadEvent {
        usage(r).with_cache_ttl_secs(Some(3_600))
    }

    #[test]
    fn a_one_hour_request_is_checked_against_one_hour() {
        // 20 minutes between requests that both asked for one hour.
        let report = inspect(&[
            user(&at(0.0)),
            one_hour(subscription(3, 30_000, 2_000, 0.0)),
            one_hour(subscription(5, 0, 32_000, 1_200.0)),
            one_hour(subscription(5, 32_000, 1_000, 2_400.0)),
        ]);
        let caches = caches(&report);
        assert_eq!(caches[0].requested_ttl_secs, Some(3_600));
        assert_eq!(caches[0].ttl_secs, Some(3_600));
        let lost = caches[1];
        assert_eq!(lost.ttl_secs, Some(3_600));
        assert_eq!(lost.ttl_expired, Some(false));
        assert_eq!(lost.flags, vec![CacheFlag::CacheLost]);
        assert_eq!(lost.causes, vec![CacheCause::Unknown]);
        assert_eq!(caches[2].ttl_expired, Some(false));
        assert!(caches[2].flags.is_empty());
        assert_eq!(report.cache.models[0].ttl_secs, Some(3_600));
    }

    #[test]
    fn a_record_without_a_ttl_keeps_the_route_default_across_the_switch() {
        // A request recorded before ZDX asked for one hour wrote a 5-minute
        // cache: the first one-hour request 20 minutes later finds it expired.
        // From then on the cache lives one hour.
        let report = inspect(&[
            user(&at(0.0)),
            usage(subscription(3, 30_000, 2_000, 0.0)),
            one_hour(subscription(5, 0, 32_000, 1_200.0)),
            one_hour(subscription(5, 0, 33_000, 2_400.0)),
        ]);
        let caches = caches(&report);
        assert_eq!(caches[0].requested_ttl_secs, None);
        assert_eq!(caches[0].ttl_secs, Some(ANTHROPIC_DEFAULT_TTL));

        let switch = caches[1];
        assert_eq!(switch.requested_ttl_secs, Some(3_600));
        assert_eq!(switch.ttl_secs, Some(ANTHROPIC_DEFAULT_TTL));
        assert_eq!(switch.ttl_expired, Some(true));
        assert_eq!(switch.flags, vec![CacheFlag::MissAfterIdle]);
        assert_eq!(switch.causes, vec![CacheCause::TtlExpired]);

        let after = caches[2];
        assert_eq!(after.ttl_secs, Some(3_600));
        assert_eq!(after.ttl_expired, Some(false));
        assert_eq!(after.flags, vec![CacheFlag::CacheLost]);

        let json = serde_json::to_value(caches[0]).unwrap();
        assert!(json.get("requested_ttl_secs").is_none());
        assert_eq!(report.cache.models[0].ttl_secs, Some(3_600));
    }

    const ANTHROPIC_DEFAULT_TTL: u64 = crate::providers::cache::ANTHROPIC_EPHEMERAL_TTL_SECS;

    #[test]
    fn flags_miss_after_idle_past_the_ttl() {
        // Previous request started at 0 s with a 1 s TTFT: the cache was last
        // used at 1 s; the next request starts at 302 s, 301 s later.
        let report = inspect(&thread(&[
            req(3, 30_000, 2_000, 0.0),
            req(5, 0, 32_000, 302.0),
        ]));
        let idle = caches(&report)[1];
        assert_eq!(idle.cache_age_ms, Some(301_000));
        assert_eq!(idle.idle_gap_ms, Some(300_000));
        assert_eq!(idle.ttl_expired, Some(true));
        assert_eq!(idle.flags, vec![CacheFlag::MissAfterIdle]);
        assert_eq!(idle.causes, vec![CacheCause::TtlExpired]);
    }

    #[test]
    fn ttl_counts_from_prefill_not_from_the_end_of_a_long_request() {
        // A 290 s request then a request 20 s after it ends: 309 s since the
        // cache was used, past the TTL, though the idle gap is short.
        let mut long = req(3, 30_000, 2_000, 0.0);
        long.duration_s = 290.0;
        let report = inspect(&thread(&[long, req(5, 0, 32_000, 310.0)]));
        let idle = caches(&report)[1];
        assert_eq!(idle.idle_gap_ms, Some(20_000));
        assert_eq!(idle.ttl_expired, Some(true));
        assert_eq!(idle.flags, vec![CacheFlag::MissAfterIdle]);
    }

    #[test]
    fn a_changed_prefix_and_an_expired_ttl_are_both_reported() {
        let mut changed = req(5, 0, 32_000, 400.0);
        changed.prefix_key = Some("key-2");
        let report = inspect(&thread(&[req(3, 30_000, 2_000, 0.0), changed]));
        assert_eq!(
            caches(&report)[1].causes,
            vec![CacheCause::PrefixChanged, CacheCause::TtlExpired]
        );
    }

    #[test]
    fn a_model_switch_is_a_cold_start_not_a_loss() {
        let mut other = req(5, 0, 32_000, 5.0);
        other.model = "claude-b";
        let report = inspect(&thread(&[req(3, 30_000, 2_000, 0.0), other]));
        let switched = caches(&report)[1];
        assert!(switched.model_switch);
        assert_eq!(switched.expected_read_tokens, None);
        assert_eq!(switched.flags, vec![CacheFlag::ColdStart]);
        assert_eq!(switched.causes, vec![CacheCause::ModelSwitch]);
        assert_eq!(report.cache.models.len(), 2);
    }

    #[test]
    fn unreported_routes_show_unknown_not_misses() {
        let compat = |start_s| Req {
            provider: "openrouter",
            model: "model-b",
            uncached: 50_000,
            read: 0,
            write: 0,
            start_s,
            duration_s: 2.0,
            prefix_key: None,
        };
        let report = inspect(&thread(&[compat(0.0), compat(5.0)]));
        for cache in caches(&report) {
            assert_eq!(cache.data, CacheData::NotReported);
            assert_eq!(cache.reporting, CacheReporting::Unreliable);
            assert_eq!(cache.hit_ratio, None);
            assert_eq!(cache.expected_read_tokens, None);
            assert_eq!(cache.flags, vec![CacheFlag::NoCacheData]);
            assert!(cache.causes.is_empty());
        }
        let totals = &report.cache.totals;
        assert_eq!(totals.reported_requests, 0);
        assert_eq!(totals.hit_ratio, None);
        assert_eq!(totals.unreported_prompt_tokens, 100_000);
        assert_eq!(totals.flag_counts.get(&CacheFlag::NoCacheData), Some(&2));
        assert_eq!(report.cache.models[0].data, CacheData::NotReported);
    }

    #[test]
    fn an_unreliable_route_that_reports_reads_is_observed() {
        let compat = |read, uncached, start_s| Req {
            provider: "openrouter",
            model: "model-b",
            uncached,
            read,
            write: 0,
            start_s,
            duration_s: 2.0,
            prefix_key: None,
        };
        let report = inspect(&thread(&[
            compat(0, 40_000, 0.0),
            compat(39_000, 2_000, 5.0),
            compat(0, 42_000, 10.0),
        ]));
        let caches = caches(&report);
        assert!(caches.iter().all(|cache| cache.data == CacheData::Observed));
        // Implicit caching: the whole previous prompt is expected.
        assert_eq!(caches[1].expected_read_tokens, Some(40_000));
        assert!(caches[1].flags.is_empty());
        assert_eq!(caches[2].expected_read_tokens, Some(41_000));
        assert_eq!(caches[2].flags, vec![CacheFlag::CacheLost]);
        assert_eq!(caches[2].ttl_expired, None);
        assert_eq!(caches[2].causes, vec![CacheCause::TtlUnknown]);
    }

    #[test]
    fn reads_only_routes_expect_the_previous_prompt() {
        let responses = |read, uncached, start_s| Req {
            provider: "openai",
            model: "model-c",
            uncached,
            read,
            write: 0,
            start_s,
            duration_s: 2.0,
            prefix_key: None,
        };
        let report = inspect(&thread(&[
            responses(0, 30_000, 0.0),
            responses(29_952, 1_000, 5.0),
        ]));
        let caches = caches(&report);
        assert_eq!(caches[0].data, CacheData::Reported);
        assert_eq!(caches[0].reporting, CacheReporting::Reads);
        assert_eq!(caches[0].ttl_secs, None);
        assert_eq!(caches[1].expected_read_tokens, Some(30_000));
        assert_eq!(caches[1].read_shortfall_tokens, Some(48));
        assert!(caches[1].flags.is_empty());
        // No TTL known: a large idle gap is not called an expiry.
        assert_eq!(caches[1].ttl_expired, None);
    }

    #[test]
    fn an_unknown_gemini_read_is_not_a_miss_and_stays_out_of_the_hit_rate() {
        let gemini = |read, uncached, start_s, reported: Option<bool>| {
            usage(Req {
                provider: "google-antigravity",
                model: "model-g",
                uncached,
                read,
                write: 0,
                start_s,
                duration_s: 2.0,
                prefix_key: None,
            })
            .with_cache_read_reported(reported)
        };
        let report = inspect(&[
            user(&at(0.0)),
            // The response omitted the read.
            gemini(0, 40_000, 0.0, Some(false)),
            gemini(38_000, 2_500, 5.0, Some(true)),
            // A reported 0 is a real miss.
            gemini(0, 42_000, 10.0, Some(true)),
            // Legacy events: a 0 is ambiguous, a positive read is not.
            gemini(0, 43_000, 15.0, None),
            gemini(41_000, 3_000, 20.0, None),
        ]);
        let caches = caches(&report);

        assert_eq!(caches[0].read_unknown, Some(ReadUnknown::Omitted));
        assert_eq!(caches[0].data, CacheData::NotReported);
        assert_eq!(caches[0].hit_ratio, None);
        assert_eq!(caches[0].flags, vec![CacheFlag::ReadUnknown]);
        assert!(caches[0].causes.is_empty());

        assert_eq!(caches[1].read_unknown, None);
        assert_eq!(caches[1].data, CacheData::Reported);
        assert_eq!(caches[1].expected_read_tokens, Some(40_000));
        assert!(caches[1].flags.is_empty());

        assert_eq!(caches[2].read_unknown, None);
        assert_eq!(caches[2].hit_ratio, Some(0.0));
        assert_eq!(caches[2].flags, vec![CacheFlag::CacheLost]);

        assert_eq!(caches[3].read_unknown, Some(ReadUnknown::NotRecorded));
        assert_eq!(caches[3].data, CacheData::NotReported);
        assert_eq!(caches[3].read_shortfall_tokens, None);
        assert_eq!(caches[3].flags, vec![CacheFlag::ReadUnknown]);

        assert_eq!(caches[4].read_unknown, None);
        assert_eq!(caches[4].expected_read_tokens, Some(43_000));
        assert!(caches[4].flags.is_empty());

        let totals = &report.cache.totals;
        assert_eq!(totals.requests, 5);
        assert_eq!(totals.reported_requests, 3);
        assert_eq!(totals.prompt_tokens, 40_500 + 42_000 + 44_000);
        assert_eq!(totals.cache_read_tokens, 79_000);
        assert_eq!(totals.unreported_prompt_tokens, 40_000 + 43_000);
        assert!((totals.hit_ratio.unwrap() - 79_000.0 / 126_500.0).abs() < 1e-9);
        assert_eq!(totals.flag_counts.get(&CacheFlag::ReadUnknown), Some(&2));
        assert_eq!(totals.flag_counts.get(&CacheFlag::CacheLost), Some(&1));
        assert_eq!(report.cache.models[0].data, CacheData::Reported);

        let omitted = serde_json::to_value(caches[0]).unwrap();
        assert_eq!(omitted["read_unknown"], json!("omitted"));
        assert_eq!(omitted["flags"], json!(["read_unknown"]));
        assert!(omitted.get("read_reported").is_none());
        let legacy = serde_json::to_value(caches[3]).unwrap();
        assert_eq!(legacy["read_unknown"], json!("not_recorded"));
        assert!(
            serde_json::to_value(caches[1])
                .unwrap()
                .get("read_unknown")
                .is_none()
        );
    }

    #[test]
    fn a_legacy_zero_on_a_route_that_always_reports_stays_known() {
        let report = inspect(&thread(&[
            req(3, 30_000, 2_000, 0.0),
            req(5, 0, 32_000, 5.0),
        ]));
        let lost = caches(&report)[1];
        assert_eq!(lost.read_unknown, None);
        assert_eq!(lost.flags, vec![CacheFlag::CacheLost]);
    }

    #[test]
    fn small_prompts_below_the_cacheable_minimum_are_not_flagged() {
        let report = inspect(&thread(&[req(800, 0, 0, 0.0), req(900, 0, 0, 5.0)]));
        let second = caches(&report)[1];
        assert_eq!(second.expected_read_tokens, Some(0));
        assert!(second.flags.is_empty());
    }

    #[test]
    fn flags_a_write_spike_against_the_models_median_warm_write() {
        let report = inspect(&thread(&[
            req(3, 0, 20_000, 0.0),
            req(3, 20_000, 1_000, 5.0),
            req(3, 21_000, 1_200, 10.0),
            req(3, 22_200, 900, 15.0),
            req(3, 23_100, 40_000, 20.0),
        ]));
        let caches = caches(&report);
        assert_eq!(caches[4].flags, vec![CacheFlag::WriteSpike]);
        assert!(caches[4].causes.is_empty());
        assert!(caches[1..4].iter().all(|cache| cache.flags.is_empty()));
        assert_eq!(report.cache.models[0].median_warm_write_tokens, Some(1_200));
    }

    #[test]
    fn a_rewrite_after_a_loss_is_not_also_a_spike() {
        let report = inspect(&thread(&[
            req(3, 0, 20_000, 0.0),
            req(3, 20_000, 1_000, 5.0),
            req(3, 21_000, 1_000, 10.0),
            req(3, 0, 60_000, 15.0),
        ]));
        assert_eq!(caches(&report)[3].flags, vec![CacheFlag::CacheLost]);
    }

    #[test]
    fn rolls_up_per_turn_per_model_and_thread() {
        let mut events = thread(&[req(3, 0, 20_000, 0.0), req(4, 20_000, 2_000, 5.0)]);
        events.push(user(&at(30.0)));
        events.push(usage(Req {
            provider: "openrouter",
            model: "model-b",
            uncached: 10_000,
            read: 0,
            write: 0,
            start_s: 31.0,
            duration_s: 2.0,
            prefix_key: None,
        }));
        let report = inspect(&events);
        let first = report.turns[0].cache.as_ref().unwrap();
        assert_eq!(first.requests, 2);
        assert_eq!(first.reported_requests, 2);
        assert_eq!(first.prompt_tokens, 42_007);
        assert_eq!(first.cache_read_tokens, 20_000);
        assert_eq!(first.cache_write_tokens, 22_000);
        assert_eq!(first.uncached_tokens, 7);
        assert!((first.hit_ratio.unwrap() - 20_000.0 / 42_007.0).abs() < 1e-9);

        let totals = &report.cache.totals;
        assert_eq!(totals.requests, 3);
        assert_eq!(totals.reported_requests, 2);
        assert_eq!(totals.prompt_tokens, 42_007);
        assert_eq!(totals.unreported_prompt_tokens, 10_000);
        assert_eq!(totals.hit_ratio, first.hit_ratio);
        assert_eq!(totals.flag_counts.get(&CacheFlag::ColdStart), Some(&1));
        assert_eq!(totals.flag_counts.get(&CacheFlag::NoCacheData), Some(&1));
        assert_eq!(totals.unpriced_requests, 1);

        let models = &report.cache.models;
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].model.as_deref(), Some("claude-a"));
        assert_eq!(models[0].reporting, CacheReporting::ReadsAndWrites);
        assert_eq!(models[0].ttl_secs, Some(300));
        assert_eq!(models[0].totals.requests, 2);
        assert_eq!(models[1].model.as_deref(), Some("model-b"));
        assert_eq!(models[1].data, CacheData::NotReported);
        assert_eq!(models[1].totals.hit_ratio, None);
    }

    #[test]
    fn computes_request_cost_from_shared_pricing() {
        let report = inspect(&thread(&[
            req(1_000, 0, 20_000, 0.0),
            req(1_000, 0, 21_000, 5.0),
        ]));
        let spans = spans(&report);
        let first = spans[0].cost.as_ref().unwrap();
        let expected = PRICING.cost(1_000, 100, 0, 20_000);
        assert!((first.usd - expected).abs() < 1e-12);
        assert!(first.cache_savings_usd.abs() < 1e-12);
        assert_eq!(first.shortfall_usd, None);
        assert!(!first.subscription);

        // Lost 20,000 tokens: re-written at 3.75 instead of read at 0.3.
        let lost = spans[1].cost.as_ref().unwrap();
        let shortfall = lost.shortfall_usd.unwrap();
        assert!((shortfall - 20_000.0 / 1_000_000.0 * (3.75 - 0.3)).abs() < 1e-12);

        let totals = &report.cache.totals;
        assert!((totals.cost_usd - (first.usd + lost.usd)).abs() < 1e-12);
        assert!((totals.billed_usd - totals.cost_usd).abs() < 1e-12);
        assert!((totals.shortfall_usd - shortfall).abs() < 1e-12);
        assert_eq!(totals.unpriced_requests, 0);
    }

    #[test]
    fn cache_savings_and_subscription_billing() {
        let mut sub = req(10, 50_000, 0, 0.0);
        sub.provider = "claude-cli";
        let report = inspect(&thread(&[sub]));
        let cost = spans(&report)[0].cost.clone().unwrap();
        assert!(cost.subscription);
        assert!((cost.cache_savings_usd - PRICING.cache_savings(50_000)).abs() < 1e-12);
        let totals = &report.cache.totals;
        assert!(totals.cost_usd > 0.0);
        assert!(totals.billed_usd.abs() < 1e-12);
        assert!(report.cache.models[0].subscription);
    }

    #[test]
    fn legacy_usage_without_attribution_timing_or_keys() {
        let events = vec![
            user("2025-01-01T10:00:00Z"),
            ThreadEvent::Usage {
                input_tokens: 5,
                output_tokens: 10,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                model: None,
                provider: None,
                duration_ms: None,
                ttft_ms: None,
                started_at: None,
                completed_at: None,
                prefix_key: None,
                cache_ttl_secs: None,
                cache_read_reported: None,
                input_transformations: None,
                prompt_bytes: None,
                ts: "2025-01-01T10:00:01Z".to_string(),
            },
            ThreadEvent::Usage {
                input_tokens: 5,
                output_tokens: 10,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                model: None,
                provider: None,
                duration_ms: None,
                ttft_ms: None,
                started_at: None,
                completed_at: None,
                prefix_key: None,
                cache_ttl_secs: None,
                cache_read_reported: None,
                input_transformations: None,
                prompt_bytes: None,
                ts: "2025-01-01T10:00:02Z".to_string(),
            },
        ];
        let report = inspect(&events);
        let caches = caches(&report);
        assert_eq!(caches.len(), 2);
        let second = caches[1];
        assert_eq!(second.data, CacheData::NotReported);
        assert_eq!(second.idle_gap_ms, None);
        assert_eq!(second.cache_age_ms, None);
        assert_eq!(second.ttl_expired, None);
        assert_eq!(second.prefix_changed, None);
        assert_eq!(second.flags, vec![CacheFlag::NoCacheData]);
        assert!(spans(&report)[0].cost.is_none());
    }

    #[test]
    fn older_transcript_lines_deserialize_without_new_fields() {
        let line = r#"{"type":"usage","input_tokens":3,"output_tokens":4,"cache_read_tokens":5,"cache_write_tokens":6,"model":"claude-a","provider":"anthropic","ts":"2025-01-01T10:00:01Z"}"#;
        let event: ThreadEvent = serde_json::from_str(line).unwrap();
        let ThreadEvent::Usage { prefix_key, .. } = &event else {
            panic!("expected usage");
        };
        assert_eq!(prefix_key, &None);
        let report = inspect(&[user("2025-01-01T10:00:00Z"), event]);
        let cache = caches(&report)[0];
        assert_eq!(cache.prompt_tokens, 14);
        assert_eq!(cache.prefix_key, None);
    }

    #[test]
    fn text_report_shows_cache_totals_flags_and_causes() {
        let mut changed = req(5, 0, 32_000, 5.0);
        changed.prefix_key = Some("key-2");
        let report = inspect(&thread(&[req(3, 30_000, 2_000, 0.0), changed]));
        let text = super::super::format_thread_trajectory_report(&report).join("\n");
        assert!(
            text.contains("Cache: 47% hit (2/2 requests report it)"),
            "{text}"
        );
        assert!(text.contains("Cache flags: cache lost 1"), "{text}");
        assert!(
            text.contains("cache 0% hit · cache lost (prompt prefix changed)"),
            "{text}"
        );
        assert!(text.contains("Est. list cost: $"), "{text}");
    }

    #[test]
    fn serializes_the_documented_wire_shape() {
        let mut changed = req(5, 0, 32_000, 5.0);
        changed.prefix_key = Some("key-2");
        let report = inspect(&thread(&[req(3, 30_000, 2_000, 0.0), changed]));
        let value = serde_json::to_value(&report).unwrap();
        let span = &value["turns"][0]["spans"][2];
        assert_eq!(span["cache"]["data"], json!("reported"));
        assert_eq!(span["cache"]["reporting"], json!("reads_and_writes"));
        assert_eq!(span["cache"]["flags"], json!(["cache_lost"]));
        assert_eq!(span["cache"]["causes"], json!(["prefix_changed"]));
        assert_eq!(span["cache"]["prefix_key"], json!("key-2"));
        assert!(span["cost"]["usd"].is_number());
        assert_eq!(value["turns"][0]["cache"]["requests"], json!(2));
        assert_eq!(value["cache"]["requests"], json!(2));
        assert_eq!(value["cache"]["flag_counts"]["cache_lost"], json!(1));
        assert_eq!(value["cache"]["models"][0]["provider"], json!("anthropic"));
        assert_eq!(value["cache"]["models"][0]["requests"], json!(2));
        // Input spans and tool spans carry no cache facts.
        assert!(value["turns"][0]["spans"][0].get("cache").is_none());
    }
}
