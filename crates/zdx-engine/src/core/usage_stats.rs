//! Usage/cost aggregation over saved thread JSONL.
//!
//! Sums token usage across every saved thread under `threads_dir()`, grouped
//! per provider and per model, applying the shared `ModelPricing` cost path.
//! This is the data source for `zdx stats` and the monitor Usage tab.
//!
//! To stay fast at thousands of threads, results are backed by a derived,
//! disposable `SQLite` cache (`$ZDX_HOME/cache/usage-v5.sqlite`) that stores each
//! thread's partial aggregate keyed by `(thread_id, mtime, size)`; only
//! changed or new threads are re-scanned on each run. JSONL stays canonical —
//! the cache is rebuilt transparently if missing or corrupt, and the
//! aggregator falls back to a full lean scan if the cache is unavailable.
//!
//! The cache does not depend on the caller's `default_model`: usage that would
//! fall back to it is stored unattributed and attributed when read. Callers
//! with different configs (the bot, the Monitor, `zdx stats`) share it
//! without invalidating each other.
//!
//! Attribution: usage events carry per-request `model`/`provider`; older events
//! without them fall back to the thread's `model_override` or the supplied
//! `default_model`, and such rows are marked `estimated`.
//!
//! Largest prompts: the scan also merges each thread's usage events into model
//! requests with the trajectory's rule (`core::request_merge`) and keeps, per
//! thread and UTC day, the request with the most prompt tokens (uncached
//! input, cache read, and cache write) and the file line its first usage
//! event is on. With the day and the size, that line is the locator
//! `core::usage_request` resolves on demand; no prompt content is stored.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior};

use crate::config::paths;
use crate::core::request_merge::{PendingRequest, RequestMerge, is_input_bearing, is_terminal};
use crate::core::{thread_index, thread_persistence};
use crate::models::ModelOption;
use crate::providers::{self, ProviderKind};

/// One aggregated row (a provider total, or a single provider+model total).
#[derive(Debug, Clone, serde::Serialize)]
pub struct UsageRow {
    /// Provider id (e.g. `anthropic`, `claude-cli`).
    pub provider: String,
    /// Bare model id. `None` for provider-level rows.
    pub model: Option<String>,
    /// Number of recorded prompts, excluding output-only stream fragments.
    pub requests: u64,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// Billed USD. Zero for subscription providers and rows with no known pricing.
    pub cost_usd: f64,
    /// Provider is subscription-based (flat rate; token cost is not real spend).
    pub subscription: bool,
    /// Pricing was found in the registry for this row.
    pub cost_known: bool,
    /// Any usage in this row was attributed by best-effort fallback rather than
    /// an explicit per-request provider (see the aggregator resolution order).
    pub estimated: bool,
}

impl UsageRow {
    /// Total tokens across all token classes.
    pub fn tokens(&self) -> u64 {
        self.input + self.output + self.cache_read + self.cache_write
    }
}

/// Overall totals across all scanned threads.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct UsageTotals {
    pub requests: u64,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// Sum of billed USD (excludes subscription providers and unknown-pricing rows).
    pub billed_usd: f64,
    /// Tokens spent on subscription providers (not billed per-token).
    pub subscription_tokens: u64,
    /// Number of (provider, model) rows with no known pricing.
    pub unknown_pricing_rows: u64,
}

impl UsageTotals {
    pub fn tokens(&self) -> u64 {
        self.input + self.output + self.cache_read + self.cache_write
    }
}

/// Request and token counts of some usage.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct UsageCounts {
    pub requests: u64,
    /// Tokens across all classes.
    pub tokens: u64,
    /// Tokens without cache reads: input, output, and cache writes.
    pub uncached_tokens: u64,
    pub fresh_input_tokens: u64,
    pub output_tokens: u64,
}

impl UsageCounts {
    fn from_bucket(bucket: &RawBucket) -> Self {
        let fresh_input_tokens = bucket.input + bucket.cache_write;
        Self {
            requests: bucket.requests,
            tokens: bucket.tokens(),
            uncached_tokens: fresh_input_tokens + bucket.output,
            fresh_input_tokens,
            output_tokens: bucket.output,
        }
    }

    fn add(&mut self, other: &UsageCounts) {
        self.requests += other.requests;
        self.tokens += other.tokens;
        self.uncached_tokens += other.uncached_tokens;
        self.fresh_input_tokens += other.fresh_input_tokens;
        self.output_tokens += other.output_tokens;
    }
}

/// Usage on one UTC day, for the daily usage chart.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct DailyUsage {
    /// UTC day number (days since the Unix epoch).
    pub day: i32,
    #[serde(flatten)]
    pub counts: UsageCounts,
    /// The day's usage per provider, sorted by provider id. Empty on a day
    /// with no usage.
    pub by_provider: Vec<DailyProviderUsage>,
}

/// One provider's usage on one day.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct DailyProviderUsage {
    pub provider: String,
    #[serde(flatten)]
    pub counts: UsageCounts,
}

/// Aggregated usage statistics ready for display.
#[derive(Debug, Clone, serde::Serialize)]
pub struct UsageStats {
    pub totals: UsageTotals,
    /// Per-provider rows, sorted by total tokens (descending).
    pub by_provider: Vec<UsageRow>,
    /// Per provider+model rows, sorted by total tokens (descending).
    pub by_model: Vec<UsageRow>,
    /// Per-day usage, ascending by day. A bounded window has one entry for
    /// every day from its first day through today, idle days included; all
    /// time has only the days with usage. Excludes usage with no parseable
    /// timestamp (`UNKNOWN_DAY`).
    pub daily: Vec<DailyUsage>,
    /// Usage in the same number of days just before a bounded window, for a
    /// comparison. `None` for all time.
    pub previous: Option<UsageCounts>,
    /// Number of thread files successfully scanned.
    pub threads_scanned: usize,
    /// Non-fatal issues (e.g. an unreadable thread file that was skipped).
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default)]
struct RawBucket {
    requests: u64,
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
    /// True if any contributing event lacked an explicit provider and had to
    /// be attributed by best-effort fallback (thread `model_override` or bare
    /// model resolution).
    estimated: bool,
}

impl RawBucket {
    fn add_event(
        &mut self,
        input: u64,
        output: u64,
        cache_read: u64,
        cache_write: u64,
        estimated: bool,
    ) {
        // One prompt starts a request. Output tails keep their own UTC day
        // and attribution, but do not start another request, even after midnight.
        self.requests += u64::from(input > 0 || cache_read > 0 || cache_write > 0);
        self.input += input;
        self.output += output;
        self.cache_read += cache_read;
        self.cache_write += cache_write;
        self.estimated |= estimated;
    }

    fn merge(&mut self, other: &RawBucket) {
        self.requests += other.requests;
        self.input += other.input;
        self.output += other.output;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
        self.estimated |= other.estimated;
    }

    fn tokens(&self) -> u64 {
        self.input + self.output + self.cache_read + self.cache_write
    }
}

/// Aggregate usage across all saved threads.
///
/// `default_model` is used to attribute usage for threads that have no
/// `model_override` (typically the active `config.model`).
///
/// Backed by a derived `SQLite` cache so repeat runs only re-scan changed
/// threads. Per-thread read failures are collected into `warnings` and
/// skipped. If the cache is unavailable, falls back to a full lean scan.
///
/// # Errors
/// Returns an error only if both the cache path and a full scan fail (e.g. the
/// threads directory cannot be read).
/// `since_day` restricts the aggregate to usage on or after that UTC day number
/// (days since the Unix epoch); `None` aggregates all time. Usage events whose
/// timestamp cannot be parsed are treated as unknown-day and only appear in the
/// all-time view.
pub fn aggregate_usage(default_model: &str, since_day: Option<i32>) -> Result<UsageStats> {
    aggregate_usage_at(
        &paths::threads_dir(),
        &cache_path(),
        default_model,
        since_day,
    )
}

/// One thread's usage for one `(provider, model)` within the requested window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadUsageRow {
    pub thread_id: String,
    pub provider: String,
    pub model: String,
    pub requests: u64,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl ThreadUsageRow {
    /// Total tokens across all token classes.
    pub fn tokens(&self) -> u64 {
        self.input + self.output + self.cache_read + self.cache_write
    }
}

/// The request with the most prompt tokens, and where it is in its thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestPeak {
    /// Uncached input + cache read + cache write of the merged request.
    pub prompt_tokens: u64,
    /// 1-based line, in the thread file, of the request's first usage event
    /// with counts (`thread_persistence::load_thread_events_with_lines`).
    /// Every line counts, so lines the scan or the event reader skip (blank,
    /// unknown, or unparseable) never shift it.
    pub line: u64,
}

impl RequestPeak {
    /// The larger of two peaks; the earlier request on a tie.
    #[must_use]
    pub fn max(self, other: Self) -> Self {
        if other.prompt_tokens > self.prompt_tokens
            || (other.prompt_tokens == self.prompt_tokens && other.line < self.line)
        {
            other
        } else {
            self
        }
    }
}

/// One thread's usage on one UTC day, with that day's largest prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadDayUsage {
    pub thread_id: String,
    /// UTC day number; `UNKNOWN_DAY` (`i32::MIN`) for usage with no
    /// parseable timestamp, which only an all-time window includes.
    pub day: i32,
    pub requests: u64,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// `None` when no request with prompt tokens started that day.
    pub peak: Option<RequestPeak>,
}

/// Per-thread usage in a window: by provider and model, and by day.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThreadUsage {
    pub rows: Vec<ThreadUsageRow>,
    pub days: Vec<ThreadDayUsage>,
}

/// Like [`aggregate_usage`], plus the same usage split per thread.
///
/// Both halves come from one cache sync and one read snapshot, so the
/// per-thread rows sum exactly to the returned totals. Every usage event lives
/// in the thread file of the run that made the request (a child run's usage is
/// never copied into its parent), so the rows never count a request twice.
///
/// `default_model` `None` leaves usage without a recorded or thread model
/// unattributed (provider `""`) instead of crediting a guessed model.
///
/// # Errors
/// Same as [`aggregate_usage`].
pub fn aggregate_usage_by_thread(
    default_model: Option<&str>,
    since_day: Option<i32>,
) -> Result<(UsageStats, ThreadUsage)> {
    aggregate_at(
        &paths::threads_dir(),
        &cache_path(),
        default_model,
        since_day,
        true,
    )
}

/// UTC day number (days since the Unix epoch) for the current time.
#[must_use]
pub fn today_utc() -> i32 {
    i32::try_from(chrono::Utc::now().timestamp().div_euclid(86_400)).unwrap_or(0)
}

/// UTC day number for an RFC3339 timestamp string. `None` when the timestamp is
/// missing or unparseable; such events are bucketed under `UNKNOWN_DAY`.
pub(crate) fn day_from_ts(ts: Option<&str>) -> i32 {
    ts.and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .and_then(|dt| i32::try_from(dt.timestamp().div_euclid(86_400)).ok())
        .unwrap_or(UNKNOWN_DAY)
}

/// Sentinel day for usage events with no parseable timestamp. Sorts before any
/// real day so a `day >= since_day` filter excludes it from bounded spans while
/// the all-time view (no filter) still counts it.
pub(crate) const UNKNOWN_DAY: i32 = i32::MIN;

/// Aggregates usage/cost for a single thread by id, reusing the same lean
/// scan, attribution, and costing path as the global aggregator.
///
/// `default_model` attributes usage events that lack a per-request
/// model/provider (older transcripts), typically the active `config.model`.
///
/// # Errors
/// Returns an error if the thread file cannot be read or parsed.
pub fn thread_usage_stats(thread_id: &str, default_model: &str) -> Result<UsageStats> {
    thread_usage_stats_at(&paths::threads_dir(), thread_id, default_model)
}

fn thread_usage_stats_at(
    threads_dir: &Path,
    thread_id: &str,
    default_model: &str,
) -> Result<UsageStats> {
    let path = threads_dir.join(format!("{thread_id}.jsonl"));
    let scan = scan_thread_file(&path)?;
    let day_buckets = resolve_thread_buckets(&scan, Some(default_model));
    let (daily, previous) = daily_series(day_rows(&day_buckets), None, today_utc());
    let buckets = collapse_days(day_buckets, None);
    Ok(finalize(buckets, daily, previous, 1, Vec::new()))
}

fn aggregate_usage_at(
    threads_dir: &Path,
    cache_path: &Path,
    default_model: &str,
    since_day: Option<i32>,
) -> Result<UsageStats> {
    aggregate_at(
        threads_dir,
        cache_path,
        Some(default_model),
        since_day,
        false,
    )
    .map(|(stats, _)| stats)
}

/// Shared entry: cache first, full scan as the fallback. Per-thread rows are
/// collected only when `by_thread` is set; otherwise the list is empty.
fn aggregate_at(
    threads_dir: &Path,
    cache_path: &Path,
    default_model: Option<&str>,
    since_day: Option<i32>,
    by_thread: bool,
) -> Result<(UsageStats, ThreadUsage)> {
    match aggregate_cached(threads_dir, cache_path, default_model, since_day, by_thread) {
        Ok(result) => Ok(result),
        Err(err) => {
            tracing::debug!("usage cache unavailable ({err:#}); falling back to full scan");
            aggregate_scan_all(threads_dir, default_model, since_day, by_thread)
        }
    }
}

/// Full (uncached) scan of every thread. Used as the fallback when the cache
/// cannot be opened.
fn aggregate_scan_all(
    threads_dir: &Path,
    default_model: Option<&str>,
    since_day: Option<i32>,
    by_thread: bool,
) -> Result<(UsageStats, ThreadUsage)> {
    let files = thread_persistence::list_thread_files(threads_dir)?;
    let mut all_days: BTreeMap<(String, String, i32), RawBucket> = BTreeMap::new();
    let mut thread_usage = ThreadUsage::default();
    let mut warnings = Vec::new();
    let mut threads_scanned = 0usize;

    for file in &files {
        match scan_thread_file(&file.path) {
            Ok(scan) => {
                threads_scanned += 1;
                let buckets = resolve_thread_buckets(&scan, default_model);
                for (key, bucket) in &buckets {
                    all_days.entry(key.clone()).or_default().merge(bucket);
                }
                if by_thread {
                    thread_usage.days.extend(thread_days(
                        &file.id,
                        &buckets,
                        &scan.peaks,
                        since_day,
                    ));
                    for ((provider, model), bucket) in collapse_days(buckets, since_day) {
                        thread_usage.rows.push(thread_row(
                            file.id.clone(),
                            provider,
                            model,
                            &bucket,
                        ));
                    }
                }
            }
            Err(err) => warnings.push(format!("skipped thread {}: {err}", file.id)),
        }
    }

    let (daily, previous) = daily_series(day_rows(&all_days), since_day, today_utc());
    let raw = collapse_days(all_days, since_day);
    Ok((
        finalize(raw, daily, previous, threads_scanned, warnings),
        thread_usage,
    ))
}

/// One thread's per-day rows on or after `since_day`, with each day's peak.
fn thread_days(
    thread_id: &str,
    buckets: &BTreeMap<(String, String, i32), RawBucket>,
    peaks: &BTreeMap<i32, RequestPeak>,
    since_day: Option<i32>,
) -> Vec<ThreadDayUsage> {
    let mut by_day: BTreeMap<i32, RawBucket> = BTreeMap::new();
    for ((_, _, day), bucket) in buckets {
        if since_day.is_none_or(|since| *day >= since) {
            by_day.entry(*day).or_default().merge(bucket);
        }
    }
    by_day
        .into_iter()
        .map(|(day, bucket)| ThreadDayUsage {
            thread_id: thread_id.to_string(),
            day,
            requests: bucket.requests,
            input: bucket.input,
            output: bucket.output,
            cache_read: bucket.cache_read,
            cache_write: bucket.cache_write,
            peak: peaks.get(&day).copied(),
        })
        .collect()
}

fn thread_row(
    thread_id: String,
    provider: String,
    model: String,
    bucket: &RawBucket,
) -> ThreadUsageRow {
    ThreadUsageRow {
        thread_id,
        provider,
        model,
        requests: bucket.requests,
        input: bucket.input,
        output: bucket.output,
        cache_read: bucket.cache_read,
        cache_write: bucket.cache_write,
    }
}

/// Lists every thread with its `(mtime_ns, size)` change token.
///
/// Prefers the thread index, which already walks the threads directory on its
/// own freshness window and stores exactly these tokens: re-deriving them here
/// meant a second `stat()` of the whole corpus on the dashboard path, for
/// information already in a table. The tokens come from the same
/// `ThreadFileMeta` fields, so they compare directly against this cache's own.
///
/// Falls back to the directory walk when `threads_dir` is not the configured
/// one (tests point it at a temp dir) or when the index is unavailable.
fn thread_file_tokens(threads_dir: &Path) -> Result<Vec<thread_index::IndexedThreadFile>> {
    // Observe-only reads do not sync the index, so its tokens can be old:
    // walk the directory instead.
    if threads_dir == paths::threads_dir() && !crate::observe::active() {
        match thread_index::indexed_thread_files() {
            Ok(files) => return Ok(files),
            Err(err) => {
                tracing::debug!("thread index unavailable for usage stats ({err:#}); walking");
            }
        }
    }
    Ok(thread_persistence::list_thread_files(threads_dir)?
        .into_iter()
        .map(|file| thread_index::IndexedThreadFile {
            id: file.id,
            mtime_ns: mtime_nanos(file.modified),
            size: i64_from(file.size),
        })
        .collect())
}

/// Cache-backed aggregation: syncs only changed/new threads into the `SQLite`
/// cache, then sums all cached per-thread buckets.
fn aggregate_cached(
    threads_dir: &Path,
    cache_path: &Path,
    default_model: Option<&str>,
    since_day: Option<i32>,
    by_thread: bool,
) -> Result<(UsageStats, ThreadUsage)> {
    let files = thread_file_tokens(threads_dir)?;
    let conn = if crate::observe::active() {
        open_cache_copy(cache_path)?
    } else {
        open_cache(cache_path)?
    };
    ensure_cache_valid(&conn)?;

    let cached_meta = load_thread_meta(&conn)?;
    let current_ids: HashSet<&str> = files.iter().map(|file| file.id.as_str()).collect();
    let changed: Vec<&thread_index::IndexedThreadFile> = files
        .iter()
        .filter(|file| cached_meta.get(&file.id) != Some(&(file.mtime_ns, file.size)))
        .collect();
    let removed: Vec<&str> = cached_meta
        .keys()
        .map(String::as_str)
        .filter(|id| !current_ids.contains(id))
        .collect();
    let mut threads_scanned = files.len() - changed.len();
    let mut warnings = Vec::new();

    // Transcripts are parsed with no lock held, and each chunk is written in
    // its own short write transaction. Holding the write lock across the scan
    // (a cold rebuild takes about a minute) made every concurrent caller fail
    // with `SQLITE_BUSY` and fall back to a full uncached scan.
    let chunks: Vec<_> = changed.chunks(SYNC_CHUNK).collect();
    // Concurrent rebuilds start at different chunks, so each one skips what
    // the others finished instead of scanning the same chunks in lockstep.
    let start = rotation_start(chunks.len());
    for chunk in chunks[start..].iter().chain(&chunks[..start]).copied() {
        // Another caller may have synced these since `cached_meta` was read
        // (it started its rebuild first); skip what is already current.
        let mut stale = Vec::with_capacity(chunk.len());
        for file in chunk {
            if cached_token(&conn, &file.id)? == Some((file.mtime_ns, file.size)) {
                threads_scanned += 1;
            } else {
                stale.push(*file);
            }
        }
        if stale.is_empty() {
            continue;
        }
        let scanned: Vec<_> = stale
            .into_iter()
            .map(|file| {
                let path = threads_dir.join(format!("{}.jsonl", file.id));
                let buckets = scan_thread_file(&path)
                    .map(|scan| (resolve_thread_buckets(&scan, None), scan.peaks));
                (file, buckets)
            })
            .collect();
        let tx = Transaction::new_unchecked(&conn, TransactionBehavior::Immediate)?;
        for (file, buckets) in scanned {
            match buckets {
                Ok((buckets, peaks)) => {
                    replace_thread_rows(&tx, &file.id, file.mtime_ns, file.size, &buckets)?;
                    replace_thread_peaks(&tx, &file.id, &peaks)?;
                    threads_scanned += 1;
                }
                Err(err) => {
                    // Drop any now-stale cached rows so the aggregate matches a
                    // full scan (which omits unreadable threads), then warn.
                    delete_thread_rows(&tx, &file.id)?;
                    warnings.push(format!("skipped thread {}: {err}", file.id));
                }
            }
        }
        tx.commit()?;
    }
    // Drop cache rows for threads that no longer exist on disk.
    if !removed.is_empty() {
        let tx = Transaction::new_unchecked(&conn, TransactionBehavior::Immediate)?;
        for id in removed {
            delete_thread_rows(&tx, id)?;
        }
        tx.commit()?;
    }

    // One read transaction, so totals and the daily series come from the same
    // snapshot even while another caller commits.
    let tx = conn.unchecked_transaction()?;
    let default_key = default_model.map_or_else(
        || (UNATTRIBUTED_PROVIDER.to_string(), String::new()),
        default_attribution,
    );
    let raw = load_all_buckets(&tx, since_day, &default_key)?;
    let today = today_utc();
    let rows = load_daily_rows(&tx, since_day.map(|since| previous_start(since, today)))?;
    let thread_usage = if by_thread {
        ThreadUsage {
            rows: load_thread_rows(&tx, since_day, &default_key)?,
            days: load_thread_days(&tx, since_day)?,
        }
    } else {
        ThreadUsage::default()
    };
    tx.commit()?;
    let rows = rows.into_iter().map(|(day, provider, counts)| {
        let provider = if provider == UNATTRIBUTED_PROVIDER {
            default_key.0.clone()
        } else {
            provider
        };
        (day, provider, counts)
    });
    let (daily, previous) = daily_series(rows, since_day, today);
    Ok((
        finalize(raw, daily, previous, threads_scanned, warnings),
        thread_usage,
    ))
}

/// Changed threads parsed and written per write transaction during a sync.
const SYNC_CHUNK: usize = 256;

/// A random index below `len` (0 when empty).
fn rotation_start(len: usize) -> usize {
    let seed =
        std::hash::BuildHasher::hash_one(&std::collections::hash_map::RandomState::new(), ());
    u64::try_from(len)
        .ok()
        .filter(|len| *len > 0)
        .and_then(|len| usize::try_from(seed % len).ok())
        .unwrap_or(0)
}

/// Provider of cached rows whose usage falls back to the caller's
/// `default_model`. No real provider id is empty, so it cannot collide.
const UNATTRIBUTED_PROVIDER: &str = "";

/// `(provider, model)` that unattributed usage is credited to for this caller.
fn default_attribution(default_model: &str) -> (String, String) {
    let selection = providers::resolve_provider(default_model);
    (selection.kind.id().to_string(), selection.model)
}

/// Resolves a thread's usage into per-`(provider, model, day)` buckets, applying
/// the thread-level fallback (`model_override`, else `default_model`) to usage
/// that lacks a per-request provider/model. With `default_model` `None` (the
/// cache), usage that would need it is keyed under [`UNATTRIBUTED_PROVIDER`].
fn resolve_thread_buckets(
    scan: &ThreadUsageScan,
    default_model: Option<&str>,
) -> BTreeMap<(String, String, i32), RawBucket> {
    // A `mode:<name>` override names no model: what it meant when the usage
    // was recorded is unknown, so it gives no attribution of its own.
    let thread_model = scan
        .model_override
        .as_deref()
        .filter(|model| crate::config::mode_ref_name(model).is_none());
    let fallback_key = match (thread_model, default_model) {
        (Some(model), _) | (None, Some(model)) => default_attribution(model),
        (None, None) => (UNATTRIBUTED_PROVIDER.to_string(), String::new()),
    };

    let mut buckets: BTreeMap<(String, String, i32), RawBucket> = BTreeMap::new();
    for usage in &scan.usages {
        let ((provider, model), estimated) = attribute_event(
            usage.provider.as_deref(),
            usage.model.as_deref(),
            &fallback_key,
        );
        buckets
            .entry((provider, model, usage.day))
            .or_default()
            .add_event(
                usage.input,
                usage.output,
                usage.cache_read,
                usage.cache_write,
                estimated,
            );
    }
    buckets
}

/// Collapses day-keyed buckets into `(provider, model)` totals, keeping only
/// days on or after `since_day` (all days when `None`).
fn collapse_days(
    day_buckets: BTreeMap<(String, String, i32), RawBucket>,
    since_day: Option<i32>,
) -> BTreeMap<(String, String), RawBucket> {
    let mut out: BTreeMap<(String, String), RawBucket> = BTreeMap::new();
    for ((provider, model, day), bucket) in day_buckets {
        if since_day.is_some_and(|min| day < min) {
            continue;
        }
        out.entry((provider, model)).or_default().merge(&bucket);
    }
    out
}

/// `(day, provider, counts)` rows of day-keyed buckets.
fn day_rows(
    day_buckets: &BTreeMap<(String, String, i32), RawBucket>,
) -> impl Iterator<Item = (i32, String, UsageCounts)> + '_ {
    day_buckets.iter().map(|((provider, _, day), bucket)| {
        (*day, provider.clone(), UsageCounts::from_bucket(bucket))
    })
}

/// First day of the span just before a window that starts on `since_day` and
/// ends `today`: the span has the window's length.
fn previous_start(since_day: i32, today: i32) -> i32 {
    let len = today.saturating_sub(since_day).saturating_add(1).max(1);
    since_day.saturating_sub(len)
}

/// Builds the daily series and the previous-span totals from
/// `(day, provider, counts)` rows. With `since_day`, the series has every day
/// from `since_day` through `today` (and any later day with usage), so idle
/// days are present with zero counts, and the previous span is
/// [`previous_start`] up to `since_day`. Without it, the series has only the
/// days with usage and there is no previous span. Unknown-day usage
/// (`UNKNOWN_DAY`) is never in either.
fn daily_series(
    rows: impl IntoIterator<Item = (i32, String, UsageCounts)>,
    since_day: Option<i32>,
    today: i32,
) -> (Vec<DailyUsage>, Option<UsageCounts>) {
    let mut by_day: BTreeMap<i32, BTreeMap<String, UsageCounts>> = BTreeMap::new();
    let mut previous = since_day.map(|_| UsageCounts::default());
    let previous_from = since_day.map(|since| previous_start(since, today));
    for (day, provider, counts) in rows {
        if day == UNKNOWN_DAY {
            continue;
        }
        match since_day {
            Some(since) if day < since => {
                if let (Some(previous), Some(from)) = (previous.as_mut(), previous_from)
                    && day >= from
                {
                    previous.add(&counts);
                }
            }
            _ => by_day
                .entry(day)
                .or_default()
                .entry(provider)
                .or_default()
                .add(&counts),
        }
    }
    if let Some(since) = since_day {
        let last = by_day
            .keys()
            .next_back()
            .copied()
            .unwrap_or(today)
            .max(today);
        for day in since..=last {
            by_day.entry(day).or_default();
        }
    }
    let daily = by_day
        .into_iter()
        .map(|(day, providers)| {
            let mut counts = UsageCounts::default();
            let by_provider = providers
                .into_iter()
                .map(|(provider, provider_counts)| {
                    counts.add(&provider_counts);
                    DailyProviderUsage {
                        provider,
                        counts: provider_counts,
                    }
                })
                .collect();
            DailyUsage {
                day,
                counts,
                by_provider,
            }
        })
        .collect();
    (daily, previous)
}

/// Converts a file mtime to nanoseconds-since-epoch for the cache key.
fn mtime_nanos(modified: Option<SystemTime>) -> i64 {
    modified
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |d| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX))
}

// ── Derived SQLite cache ────────────────────────────────────────────────────

/// Bumped when the cache table layout or row meaning changes; a mismatch drops
/// and rebuilds the per-thread tables.
const CACHE_SCHEMA_VERSION: &str = "5";

const CREATE_META_SQL: &str =
    "CREATE TABLE IF NOT EXISTS cache_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);";

const CREATE_DATA_SQL: &str = "\
CREATE TABLE IF NOT EXISTS thread_meta (
    thread_id TEXT PRIMARY KEY,
    mtime_ns INTEGER NOT NULL,
    size INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS thread_usage (
    thread_id TEXT NOT NULL,
    provider TEXT NOT NULL,
    model TEXT NOT NULL,
    day INTEGER NOT NULL,
    requests INTEGER NOT NULL,
    input INTEGER NOT NULL,
    output INTEGER NOT NULL,
    cache_read INTEGER NOT NULL,
    cache_write INTEGER NOT NULL,
    estimated INTEGER NOT NULL,
    PRIMARY KEY (thread_id, provider, model, day)
);
CREATE INDEX IF NOT EXISTS idx_thread_usage_day ON thread_usage(day);
CREATE TABLE IF NOT EXISTS thread_peak (
    thread_id TEXT NOT NULL,
    day INTEGER NOT NULL,
    prompt_tokens INTEGER NOT NULL,
    line INTEGER NOT NULL,
    PRIMARY KEY (thread_id, day)
);
CREATE INDEX IF NOT EXISTS idx_thread_peak_day ON thread_peak(day);";

/// Older runners would keep invalidating a shared file on schema mismatch.
fn cache_path() -> PathBuf {
    paths::zdx_home()
        .join("cache")
        .join(format!("usage-v{CACHE_SCHEMA_VERSION}.sqlite"))
}

/// Opens the cache, recreating the file once only if it is genuinely
/// corrupt/not-a-database. Transient errors (locks, permissions) propagate so
/// the caller falls back to a full scan instead of deleting a live cache.
fn open_cache(path: &Path) -> Result<Connection> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).context("create cache dir")?;
    }
    match try_open_cache(path) {
        Ok(conn) => Ok(conn),
        Err(err) if is_cache_corruption(&err) => {
            // Drop the corrupt file and its WAL/SHM sidecars, then rebuild.
            let _ = std::fs::remove_file(path);
            let _ = std::fs::remove_file(path.with_extension("sqlite-wal"));
            let _ = std::fs::remove_file(path.with_extension("sqlite-shm"));
            try_open_cache(path).context("recreate usage cache")
        }
        Err(err) => Err(err),
    }
}

/// An in-memory copy of the cache at `path` for observe-only mode: the sync
/// below then brings the copy, never the file, up to date. A missing,
/// unreadable, or other-schema cache is an empty copy, so every thread is
/// scanned in memory.
fn open_cache_copy(path: &Path) -> Result<Connection> {
    use rusqlite::OpenFlags;

    let conn = Connection::open_in_memory_with_flags(
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.execute_batch(CREATE_META_SQL)?;
    if !path.exists() {
        return Ok(conn);
    }
    let mode = if path.with_extension("sqlite-wal").exists() {
        "mode=ro"
    } else {
        "immutable=1"
    };
    let uri = format!("{}?{mode}", crate::observe::sqlite_uri(path));
    conn.execute("ATTACH DATABASE ?1 AS disk", [uri])?;
    let copied = (|| -> Result<bool> {
        let version: Option<String> = conn
            .query_row(
                "SELECT value FROM disk.cache_meta WHERE key = 'schema_version'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if version.as_deref() != Some(CACHE_SCHEMA_VERSION) {
            return Ok(false);
        }
        conn.execute_batch(CREATE_DATA_SQL)?;
        conn.execute_batch(
            "INSERT INTO main.thread_meta SELECT * FROM disk.thread_meta;
             INSERT INTO main.thread_usage SELECT * FROM disk.thread_usage;
             INSERT INTO main.thread_peak SELECT * FROM disk.thread_peak;",
        )?;
        write_meta(&conn, "schema_version", CACHE_SCHEMA_VERSION)?;
        Ok(true)
    })();
    conn.execute_batch("DETACH DATABASE disk")?;
    match copied {
        Ok(true) => {}
        Ok(false) => tracing::debug!("usage cache has another schema; scanning in memory"),
        Err(err) => tracing::debug!("usage cache unreadable ({err:#}); scanning in memory"),
    }
    Ok(conn)
}

/// True only for errors that mean the file isn't a usable `SQLite` database
/// (a not-a-database / corruption code). Lock, permission, and other
/// transient errors return false.
fn is_cache_corruption(err: &anyhow::Error) -> bool {
    err.downcast_ref::<rusqlite::Error>().is_some_and(|e| {
        matches!(
            e,
            rusqlite::Error::SqliteFailure(ffi, _)
                if matches!(
                    ffi.code,
                    rusqlite::ErrorCode::NotADatabase | rusqlite::ErrorCode::DatabaseCorrupt
                )
        )
    })
}

fn try_open_cache(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(CACHE_BUSY_TIMEOUT)?;
    enable_wal(&conn)?;
    conn.execute_batch("PRAGMA synchronous=NORMAL;")?;
    // No `integrity_check` here: it scans every page, so the cost grows with
    // the cache and every open pays it. The schema statement below fails with
    // a corruption code on a broken file, which is what `is_cache_corruption`
    // recovers from.
    conn.execute_batch(CREATE_META_SQL)?;
    Ok(conn)
}

const CACHE_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Switches the cache to WAL. The switch does not wait on the busy handler, so
/// callers that open a new cache file at the same time get `SQLITE_BUSY` here
/// (verified 2026-10-14); retry until one of them has switched the file.
fn enable_wal(conn: &Connection) -> Result<()> {
    let deadline = Instant::now() + CACHE_BUSY_TIMEOUT;
    loop {
        match conn.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(())) {
            Err(rusqlite::Error::SqliteFailure(ffi, _))
                if ffi.code == rusqlite::ErrorCode::DatabaseBusy && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            result => return result.map_err(Into::into),
        }
    }
}

/// Ensures the cache matches the current schema version; a mismatch drops and
/// recreates the data tables.
///
/// A current cache takes no lock. Otherwise the version is checked again under
/// the write lock, so a caller that lost the race does not drop the tables that
/// another caller has just created and started to fill.
fn ensure_cache_valid(conn: &Connection) -> Result<()> {
    if schema_is_current(conn)? {
        return Ok(());
    }
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    if !schema_is_current(&tx)? {
        tx.execute_batch(
            "DROP TABLE IF EXISTS thread_meta; DROP TABLE IF EXISTS thread_usage; \
             DROP TABLE IF EXISTS thread_peak;",
        )?;
        tx.execute_batch(CREATE_DATA_SQL)?;
        write_meta(&tx, "schema_version", CACHE_SCHEMA_VERSION)?;
    }
    tx.commit()?;
    Ok(())
}

fn schema_is_current(conn: &Connection) -> Result<bool> {
    Ok(read_meta(conn, "schema_version")?.as_deref() == Some(CACHE_SCHEMA_VERSION))
}

fn read_meta(conn: &Connection, key: &str) -> Result<Option<String>> {
    conn.query_row("SELECT value FROM cache_meta WHERE key = ?1", [key], |r| {
        r.get::<_, String>(0)
    })
    .optional()
    .map_err(Into::into)
}

fn write_meta(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO cache_meta(key, value) VALUES(?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        (key, value),
    )?;
    Ok(())
}

fn load_thread_meta(conn: &Connection) -> Result<HashMap<String, (i64, i64)>> {
    let mut stmt = conn.prepare("SELECT thread_id, mtime_ns, size FROM thread_meta")?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            (r.get::<_, i64>(1)?, r.get::<_, i64>(2)?),
        ))
    })?;
    let mut map = HashMap::new();
    for row in rows {
        let (id, meta) = row?;
        map.insert(id, meta);
    }
    Ok(map)
}

fn cached_token(conn: &Connection, id: &str) -> Result<Option<(i64, i64)>> {
    conn.prepare_cached("SELECT mtime_ns, size FROM thread_meta WHERE thread_id = ?1")?
        .query_row([id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))
        .optional()
        .map_err(Into::into)
}

fn replace_thread_rows(
    conn: &Connection,
    id: &str,
    mtime_ns: i64,
    size: i64,
    buckets: &BTreeMap<(String, String, i32), RawBucket>,
) -> Result<()> {
    conn.execute("DELETE FROM thread_usage WHERE thread_id = ?1", [id])?;
    {
        let mut stmt = conn.prepare_cached(
            "INSERT INTO thread_usage \
             (thread_id, provider, model, day, requests, input, output, cache_read, cache_write, estimated) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )?;
        for ((provider, model, day), bucket) in buckets {
            stmt.execute(rusqlite::params![
                id,
                provider.as_str(),
                model.as_str(),
                day,
                i64_from(bucket.requests),
                i64_from(bucket.input),
                i64_from(bucket.output),
                i64_from(bucket.cache_read),
                i64_from(bucket.cache_write),
                bucket.estimated,
            ])?;
        }
    }
    conn.execute(
        "INSERT INTO thread_meta(thread_id, mtime_ns, size) VALUES(?1, ?2, ?3) \
         ON CONFLICT(thread_id) DO UPDATE SET mtime_ns = excluded.mtime_ns, size = excluded.size",
        (id, mtime_ns, size),
    )?;
    Ok(())
}

fn replace_thread_peaks(
    conn: &Connection,
    id: &str,
    peaks: &BTreeMap<i32, RequestPeak>,
) -> Result<()> {
    conn.execute("DELETE FROM thread_peak WHERE thread_id = ?1", [id])?;
    let mut stmt = conn.prepare_cached(
        "INSERT INTO thread_peak (thread_id, day, prompt_tokens, line) VALUES (?1, ?2, ?3, ?4)",
    )?;
    for (day, peak) in peaks {
        stmt.execute(rusqlite::params![
            id,
            day,
            i64_from(peak.prompt_tokens),
            i64_from(peak.line),
        ])?;
    }
    Ok(())
}

fn delete_thread_rows(conn: &Connection, id: &str) -> Result<()> {
    conn.execute("DELETE FROM thread_usage WHERE thread_id = ?1", [id])?;
    conn.execute("DELETE FROM thread_peak WHERE thread_id = ?1", [id])?;
    conn.execute("DELETE FROM thread_meta WHERE thread_id = ?1", [id])?;
    Ok(())
}

/// Loads and collapses all cached rows into `(provider, model)` totals, keeping
/// only days on or after `since_day` (all days when `None`). Unattributed rows
/// are credited to `default_key`.
fn load_all_buckets(
    conn: &Connection,
    since_day: Option<i32>,
    default_key: &(String, String),
) -> Result<BTreeMap<(String, String), RawBucket>> {
    let min_day = since_day.unwrap_or(i32::MIN);
    let mut stmt = conn.prepare(
        "SELECT provider, model, requests, input, output, cache_read, cache_write, estimated \
         FROM thread_usage WHERE day >= ?1",
    )?;
    let rows = stmt.query_map([min_day], |r| {
        Ok((
            (r.get::<_, String>(0)?, r.get::<_, String>(1)?),
            RawBucket {
                requests: u64_from(r.get::<_, i64>(2)?),
                input: u64_from(r.get::<_, i64>(3)?),
                output: u64_from(r.get::<_, i64>(4)?),
                cache_read: u64_from(r.get::<_, i64>(5)?),
                cache_write: u64_from(r.get::<_, i64>(6)?),
                estimated: r.get::<_, bool>(7)?,
            },
        ))
    })?;

    let mut map: BTreeMap<(String, String), RawBucket> = BTreeMap::new();
    for row in rows {
        let (key, bucket) = row?;
        let key = if key.0 == UNATTRIBUTED_PROVIDER {
            default_key.clone()
        } else {
            key
        };
        map.entry(key).or_default().merge(&bucket);
    }
    Ok(map)
}

/// Loads per-thread `(provider, model)` totals on or after `since_day`, summed
/// in SQL. Unattributed rows are credited to `default_key`, as in
/// [`load_all_buckets`].
fn load_thread_rows(
    conn: &Connection,
    since_day: Option<i32>,
    default_key: &(String, String),
) -> Result<Vec<ThreadUsageRow>> {
    let min_day = since_day.unwrap_or(i32::MIN);
    let mut stmt = conn.prepare(
        "SELECT thread_id, provider, model, SUM(requests), SUM(input), SUM(output), \
         SUM(cache_read), SUM(cache_write) \
         FROM thread_usage WHERE day >= ?1 GROUP BY thread_id, provider, model",
    )?;
    let rows = stmt.query_map([min_day], |r| {
        Ok((
            (
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ),
            RawBucket {
                requests: u64_from(r.get::<_, i64>(3)?),
                input: u64_from(r.get::<_, i64>(4)?),
                output: u64_from(r.get::<_, i64>(5)?),
                cache_read: u64_from(r.get::<_, i64>(6)?),
                cache_write: u64_from(r.get::<_, i64>(7)?),
                estimated: false,
            },
        ))
    })?;

    let mut merged: BTreeMap<(String, String, String), RawBucket> = BTreeMap::new();
    for row in rows {
        let ((thread_id, provider, model), bucket) = row?;
        let (provider, model) = if provider == UNATTRIBUTED_PROVIDER {
            default_key.clone()
        } else {
            (provider, model)
        };
        merged
            .entry((thread_id, provider, model))
            .or_default()
            .merge(&bucket);
    }
    Ok(merged
        .into_iter()
        .map(|((thread_id, provider, model), bucket)| {
            thread_row(thread_id, provider, model, &bucket)
        })
        .collect())
}

/// Per-thread, per-day rows on or after `since_day` (all days when `None`),
/// summed over providers and models in SQL, each with that day's peak.
fn load_thread_days(conn: &Connection, since_day: Option<i32>) -> Result<Vec<ThreadDayUsage>> {
    let min_day = since_day.unwrap_or(i32::MIN);
    let mut stmt = conn.prepare(
        "SELECT u.thread_id, u.day, SUM(u.requests), SUM(u.input), SUM(u.output), \
         SUM(u.cache_read), SUM(u.cache_write), p.prompt_tokens, p.line \
         FROM thread_usage u \
         LEFT JOIN thread_peak p ON p.thread_id = u.thread_id AND p.day = u.day \
         WHERE u.day >= ?1 GROUP BY u.thread_id, u.day",
    )?;
    let rows = stmt.query_map([min_day], |r| {
        let peak = match (r.get::<_, Option<i64>>(7)?, r.get::<_, Option<i64>>(8)?) {
            (Some(prompt_tokens), Some(line)) => Some(RequestPeak {
                prompt_tokens: u64_from(prompt_tokens),
                line: u64_from(line),
            }),
            _ => None,
        };
        Ok(ThreadDayUsage {
            thread_id: r.get(0)?,
            day: r.get(1)?,
            requests: u64_from(r.get::<_, i64>(2)?),
            input: u64_from(r.get::<_, i64>(3)?),
            output: u64_from(r.get::<_, i64>(4)?),
            cache_read: u64_from(r.get::<_, i64>(5)?),
            cache_write: u64_from(r.get::<_, i64>(6)?),
            peak,
        })
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

/// Loads the per-day token series from the cache, keeping only days on or after
/// `since_day` and excluding unknown-day usage. Sorted ascending by day.
/// Per `(day, provider)` counts on or after `min_day` (all days when `None`),
/// summed in SQL, without unknown-day usage. Unattributed rows keep
/// [`UNATTRIBUTED_PROVIDER`].
fn load_daily_rows(
    conn: &Connection,
    min_day: Option<i32>,
) -> Result<Vec<(i32, String, UsageCounts)>> {
    let mut stmt = conn.prepare(
        "SELECT day, provider, SUM(requests), SUM(input), SUM(output), SUM(cache_read), SUM(cache_write) \
         FROM thread_usage WHERE day >= ?1 AND day > ?2 GROUP BY day, provider",
    )?;
    let rows = stmt.query_map([min_day.unwrap_or(i32::MIN), UNKNOWN_DAY], |r| {
        Ok((
            r.get::<_, i32>(0)?,
            r.get::<_, String>(1)?,
            UsageCounts::from_bucket(&RawBucket {
                requests: u64_from(r.get::<_, i64>(2)?),
                input: u64_from(r.get::<_, i64>(3)?),
                output: u64_from(r.get::<_, i64>(4)?),
                cache_read: u64_from(r.get::<_, i64>(5)?),
                cache_write: u64_from(r.get::<_, i64>(6)?),
                estimated: false,
            }),
        ))
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

fn i64_from(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

fn u64_from(v: i64) -> u64 {
    u64::try_from(v).unwrap_or(0)
}

/// A minimally-parsed usage record from a thread's JSONL. Only the fields the
/// aggregator needs are deserialized.
struct LeanUsage {
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
    model: Option<String>,
    provider: Option<String>,
    /// UTC day number (days since the Unix epoch), or `UNKNOWN_DAY` when the
    /// event carried no parseable timestamp.
    day: i32,
}

/// Result of a lean per-thread scan: the thread's `model_override` (for
/// fallback attribution), its usage records, and its largest prompt per UTC
/// day.
struct ThreadUsageScan {
    model_override: Option<String>,
    usages: Vec<LeanUsage>,
    peaks: BTreeMap<i32, RequestPeak>,
}

/// What the scan reads of every line: its type, and for a message whether it
/// starts a turn. Other fields are skipped without being allocated.
#[derive(serde::Deserialize)]
struct LineTag {
    #[serde(rename = "type")]
    ty: String,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    phase: Option<String>,
}

/// The request being merged from a thread's usage lines
/// (`core::request_merge`), with only what a peak needs.
#[derive(Default, Clone, Copy)]
struct LeanRequest {
    line: u64,
    day: i32,
    started: bool,
    prompt_tokens: u64,
}

impl PendingRequest for LeanRequest {
    fn has_input(&self) -> bool {
        self.prompt_tokens > 0
    }
}

impl LeanRequest {
    fn merge(&mut self, line: u64, usage: &LeanUsage) {
        // The request starts at its first fragment with counts, as the
        // trajectory's model span does; that fragment's line and day name it.
        if !self.started && (usage.output > 0 || prompt_of(usage) > 0) {
            self.started = true;
            self.line = line;
            self.day = usage.day;
        }
        self.prompt_tokens = self.prompt_tokens.saturating_add(prompt_of(usage));
    }
}

fn prompt_of(usage: &LeanUsage) -> u64 {
    usage
        .input
        .saturating_add(usage.cache_read)
        .saturating_add(usage.cache_write)
}

/// Keeps `request` as its day's peak when it has the most prompt tokens.
fn record_peak(peaks: &mut BTreeMap<i32, RequestPeak>, request: LeanRequest) {
    if !request.has_input() {
        return;
    }
    let peak = RequestPeak {
        prompt_tokens: request.prompt_tokens,
        line: request.line,
    };
    peaks
        .entry(request.day)
        .and_modify(|kept| *kept = kept.max(peak))
        .or_insert(peak);
}

/// A usage line. The counters and `ts` stay optional so totals still count
/// older lines that lack them; only a line with all of them is an event the
/// trajectory reads ([`UsageLine::is_event`]).
#[derive(serde::Deserialize)]
struct UsageLine {
    #[serde(default)]
    input_tokens: Option<u64>,
    #[serde(default)]
    output_tokens: Option<u64>,
    #[serde(default)]
    cache_read_tokens: Option<u64>,
    #[serde(default)]
    cache_write_tokens: Option<u64>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    ts: Option<String>,
    #[serde(default)]
    duration_ms: Option<serde::de::IgnoredAny>,
    #[serde(default)]
    ttft_ms: Option<serde::de::IgnoredAny>,
    #[serde(default)]
    started_at: Option<serde::de::IgnoredAny>,
    #[serde(default)]
    completed_at: Option<serde::de::IgnoredAny>,
}

impl UsageLine {
    /// Whether the line has every field `ThreadEvent::Usage` requires, so the
    /// event reader keeps it and the trajectory merges it into a request.
    /// Only such lines take part in request merging here.
    fn is_event(&self) -> bool {
        self.input_tokens.is_some()
            && self.output_tokens.is_some()
            && self.cache_read_tokens.is_some()
            && self.cache_write_tokens.is_some()
            && self.ts.is_some()
    }
}

#[derive(serde::Deserialize)]
struct MetaLine {
    #[serde(default)]
    model_override: Option<String>,
}

/// Scans one thread's JSONL, extracting only `usage` and `meta` data. Each
/// line's `type` is peeked first — serde skips the other fields without
/// allocating them — so large message/reasoning/tool lines cost only
/// tokenization instead of a full `ThreadEvent` deserialization. Malformed
/// lines are skipped, matching the resilience of `read_events`.
fn scan_thread_file(path: &Path) -> Result<ThreadUsageScan> {
    let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    scan_usage_reader(BufReader::new(file)).with_context(|| format!("read {}", path.display()))
}

fn scan_usage_reader<R: BufRead>(reader: R) -> std::io::Result<ThreadUsageScan> {
    let mut model_override = None;
    let mut usages = Vec::new();
    let mut peaks = BTreeMap::new();
    let mut requests = RequestMerge::<LeanRequest>::default();

    // Lines are numbered like `load_thread_events_with_lines` numbers them:
    // every line counts, so a line the scan or the event reader skips
    // (blank, unknown type, unparseable) never shifts a request's locator.
    for (index, line) in reader.lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let Ok(tag) = serde_json::from_str::<LineTag>(&line) else {
            continue;
        };
        let at = u64::try_from(index + 1).unwrap_or(u64::MAX);
        match tag.ty.as_str() {
            "usage" => {
                if let Ok(u) = serde_json::from_str::<UsageLine>(&line) {
                    let event = u.is_event();
                    let usage = LeanUsage {
                        input: u.input_tokens.unwrap_or(0),
                        output: u.output_tokens.unwrap_or(0),
                        cache_read: u.cache_read_tokens.unwrap_or(0),
                        cache_write: u.cache_write_tokens.unwrap_or(0),
                        model: u.model,
                        provider: u.provider,
                        day: day_from_ts(u.ts.as_deref()),
                    };
                    if event {
                        let terminal = is_terminal(
                            u.duration_ms.is_some() || u.ttft_ms.is_some(),
                            u.started_at.is_some(),
                            u.completed_at.is_some(),
                        );
                        let input_bearing =
                            is_input_bearing(usage.input, usage.cache_read, usage.cache_write);
                        let ended = requests.usage(terminal, input_bearing, |request| {
                            request.merge(at, &usage);
                        });
                        for request in ended.into_iter().flatten() {
                            record_peak(&mut peaks, request);
                        }
                    }
                    usages.push(usage);
                }
            }
            "tool_use" => {
                if let Some(request) = requests.boundary() {
                    record_peak(&mut peaks, request);
                }
            }
            "message"
                if tag.role.as_deref() == Some("user")
                    && tag.phase.as_deref() != Some(zdx_types::STEER_PHASE) =>
            {
                if let Some(request) = requests.boundary() {
                    record_peak(&mut peaks, request);
                }
            }
            "meta" if model_override.is_none() => {
                if let Ok(m) = serde_json::from_str::<MetaLine>(&line) {
                    model_override = m.model_override;
                }
            }
            _ => {}
        }
    }
    if let Some(request) = requests.boundary() {
        record_peak(&mut peaks, request);
    }

    Ok(ThreadUsageScan {
        model_override,
        usages,
        peaks,
    })
}

/// Resolves the `(provider, model)` bucket key for a usage event.
///
/// Resolution order: (a) explicit provider on the event → accurate; (b) model
/// present without provider → resolve any `provider:` prefix, else estimated;
/// (c) no attribution → thread-level fallback, estimated.
fn attribute_event(
    provider: Option<&str>,
    model: Option<&str>,
    fallback_key: &(String, String),
) -> ((String, String), bool) {
    let provider = provider.filter(|p| !p.is_empty());
    let model = model.filter(|m| !m.is_empty());
    match (provider, model) {
        (Some(provider), Some(model)) => ((provider.to_string(), model.to_string()), false),
        (Some(provider), None) => ((provider.to_string(), String::new()), true),
        (None, Some(model)) => {
            let selection = providers::resolve_provider(model);
            ((selection.kind.id().to_string(), selection.model), true)
        }
        (None, None) => (fallback_key.clone(), true),
    }
}

fn finalize(
    raw: BTreeMap<(String, String), RawBucket>,
    daily: Vec<DailyUsage>,
    previous: Option<UsageCounts>,
    threads_scanned: usize,
    warnings: Vec<String>,
) -> UsageStats {
    let mut by_model = Vec::with_capacity(raw.len());
    let mut provider_raw: BTreeMap<String, RawBucket> = BTreeMap::new();
    let mut provider_subscription: BTreeMap<String, bool> = BTreeMap::new();
    let mut provider_cost: BTreeMap<String, f64> = BTreeMap::new();
    let mut provider_unknown: BTreeMap<String, bool> = BTreeMap::new();
    let mut totals = UsageTotals::default();

    for ((provider, model), bucket) in raw {
        let subscription =
            ProviderKind::from_id(&provider).is_some_and(ProviderKind::is_subscription);
        let pricing = ModelOption::find_by_provider_and_id(&provider, &model).map(|m| m.pricing);
        let cost_known = pricing.is_some();
        let cost_usd = if subscription {
            0.0
        } else {
            pricing.map_or(0.0, |p| {
                p.cost(
                    bucket.input,
                    bucket.output,
                    bucket.cache_read,
                    bucket.cache_write,
                )
            })
        };

        totals.requests += bucket.requests;
        totals.input += bucket.input;
        totals.output += bucket.output;
        totals.cache_read += bucket.cache_read;
        totals.cache_write += bucket.cache_write;
        if subscription {
            totals.subscription_tokens += bucket.tokens();
        } else if cost_known {
            totals.billed_usd += cost_usd;
        } else {
            totals.unknown_pricing_rows += 1;
        }

        provider_raw
            .entry(provider.clone())
            .or_default()
            .merge(&bucket);
        provider_subscription.insert(provider.clone(), subscription);
        *provider_cost.entry(provider.clone()).or_insert(0.0) += cost_usd;
        let unknown = !subscription && !cost_known;
        let entry = provider_unknown.entry(provider.clone()).or_insert(false);
        *entry = *entry || unknown;

        by_model.push(UsageRow {
            provider,
            model: Some(model),
            requests: bucket.requests,
            input: bucket.input,
            output: bucket.output,
            cache_read: bucket.cache_read,
            cache_write: bucket.cache_write,
            cost_usd,
            subscription,
            cost_known,
            estimated: bucket.estimated,
        });
    }

    let mut by_provider: Vec<UsageRow> = provider_raw
        .into_iter()
        .map(|(provider, bucket)| {
            let subscription = provider_subscription
                .get(&provider)
                .copied()
                .unwrap_or(false);
            let has_unknown = provider_unknown.get(&provider).copied().unwrap_or(false);
            UsageRow {
                cost_usd: provider_cost.get(&provider).copied().unwrap_or(0.0),
                requests: bucket.requests,
                input: bucket.input,
                output: bucket.output,
                cache_read: bucket.cache_read,
                cache_write: bucket.cache_write,
                subscription,
                cost_known: !has_unknown,
                estimated: bucket.estimated,
                provider,
                model: None,
            }
        })
        .collect();

    by_provider.sort_by(|a, b| {
        b.tokens()
            .cmp(&a.tokens())
            .then(a.provider.cmp(&b.provider))
    });
    by_model.sort_by(|a, b| {
        b.tokens()
            .cmp(&a.tokens())
            .then(a.provider.cmp(&b.provider))
    });

    UsageStats {
        totals,
        by_provider,
        by_model,
        daily,
        previous,
        threads_scanned,
        warnings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::thread_persistence::ThreadEvent;
    use crate::core::usage_request::{
        RequestLocator, RequestLookup, UsageRequestDetail, request_detail,
    };

    fn write_thread(dir: &Path, id: &str, lines: &[String]) {
        let mut body = lines.join("\n");
        body.push('\n');
        std::fs::write(dir.join(format!("{id}.jsonl")), body).unwrap();
    }

    fn usage_line(input: u64, output: u64, model: Option<&str>, provider: Option<&str>) -> String {
        usage_line_at(input, output, model, provider, "t")
    }

    fn usage_line_at(
        input: u64,
        output: u64,
        model: Option<&str>,
        provider: Option<&str>,
        ts: &str,
    ) -> String {
        let attribution = match (model, provider) {
            (Some(m), Some(p)) => format!(r#","model":"{m}","provider":"{p}""#),
            _ => String::new(),
        };
        format!(
            r#"{{"type":"usage","input_tokens":{input},"output_tokens":{output},"cache_read_tokens":0,"cache_write_tokens":0{attribution},"ts":"{ts}"}}"#
        )
    }

    /// RFC3339 timestamp `days` before now, for building day-scoped fixtures.
    fn ts_days_ago(days: i64) -> String {
        (chrono::Utc::now() - chrono::Duration::days(days))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    }

    /// A usage event at `ts`, terminal when `terminal` (it then carries the
    /// request's timing).
    fn usage_event(
        (input, output, read, write): (u64, u64, u64, u64),
        terminal: bool,
        ts: &str,
    ) -> ThreadEvent {
        let mut event = ThreadEvent::usage_with_span(
            thread_persistence::Usage::new(input, output, read, write),
            Some("model-a".to_string()),
            Some("provider-a".to_string()),
            terminal.then_some(1_000),
            terminal.then_some(200),
            None,
            None,
        );
        if let ThreadEvent::Usage { ts: at, .. } = &mut event {
            *at = ts.to_string();
        }
        event
    }

    fn lines(events: &[ThreadEvent]) -> Vec<String> {
        events
            .iter()
            .map(|event| serde_json::to_string(event).unwrap())
            .collect()
    }

    /// Resolves `peak` the way the Usage view does: from the thread file's
    /// events and their line numbers, through the trajectory.
    fn resolve(id: &str, day: i32, peak: RequestPeak) -> Result<UsageRequestDetail, RequestLookup> {
        let (events, lines) = thread_persistence::load_thread_events_with_lines(id).unwrap();
        request_detail(
            id,
            &events,
            &lines,
            RequestLocator {
                line: peak.line,
                day: (day != UNKNOWN_DAY).then_some(day),
                prompt_tokens: peak.prompt_tokens,
            },
        )
    }

    /// Fragments merge into requests the way the trajectory merges them, and
    /// each day's peak resolves to the trajectory span of that request, also
    /// when the file has lines the event reader skips.
    #[test]
    fn peaks_merge_fragments_and_locate_the_trajectory_request() {
        let _home = crate::test_support::temp_zdx_home();
        let dir = paths::threads_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let yesterday = "2026-01-01T23:59:50Z";
        let today = "2026-01-02T00:00:05Z";
        let events = vec![
            ThreadEvent::meta_with_root(None),
            ThreadEvent::user_message("first"),
            // One request: prompt before midnight, output and timing after.
            usage_event((100, 0, 0, 0), false, yesterday),
            usage_event((0, 9, 0, 0), true, today),
            ThreadEvent::tool_use("call-1", "read", serde_json::json!({"path": "a"})),
            ThreadEvent::tool_result("call-1", serde_json::json!({"ok": true}), true),
            // A growing tool result: the next prompt is larger, split into a
            // prompt fragment, an output tick, and a timing-only terminal.
            usage_event((50, 0, 400, 10), false, today),
            usage_event((0, 3, 0, 0), false, today),
            usage_event((0, 0, 0, 0), true, today),
            ThreadEvent::user_message("second"),
            // Two prompts without timing between them are two requests.
            usage_event((2, 1, 100, 10), false, today),
            usage_event((0, 4, 110, 0), false, today),
            // A steer is input of the running turn, not a boundary.
            ThreadEvent::Message {
                role: "user".to_string(),
                text: "steer".to_string(),
                phase: Some(zdx_types::STEER_PHASE.to_string()),
                context: None,
                context_key: None,
                input_note: None,
                replay: None,
                ts: today.to_string(),
            },
            usage_event((0, 0, 0, 5), true, today),
        ];
        let mut body = lines(&events);
        // Lines the event reader skips: an event type this build does not
        // know, a blank line, a broken line, and an older usage line without
        // the fields an event needs. None may shift or change a request.
        body.insert(
            1,
            r#"{"type":"retired_kind","ts":"2026-01-01T00:00:00Z"}"#.to_string(),
        );
        body.insert(2, String::new());
        body.insert(6, r#"{"type":"usage","input_tokens": BROKEN"#.to_string());
        body.insert(
            8,
            format!(r#"{{"type":"usage","input_tokens":9000,"output_tokens":1,"ts":"{today}"}}"#),
        );
        write_thread(&dir, "t", &body);
        let scan = scan_thread_file(&dir.join("t.jsonl")).unwrap();

        let day = |ts: &str| day_from_ts(Some(ts));
        let first = scan.peaks[&day(yesterday)];
        // Event 2 is on line 5: after the meta, the two skipped lines, and
        // the first user message.
        assert_eq!(
            first,
            RequestPeak {
                prompt_tokens: 100,
                line: 5
            }
        );
        let detail = resolve("t", day(yesterday), first).unwrap();
        assert_eq!((detail.sequence, detail.prompt_tokens), (2, 100));

        let second = scan.peaks[&day(today)];
        assert_eq!(second.prompt_tokens, 460);
        let detail = resolve("t", day(today), second).unwrap();
        assert_eq!((detail.sequence, detail.prompt_tokens), (6, 460));
        assert_eq!(scan.peaks.len(), 2);

        // The older usage line still counts in the totals.
        assert!(scan.usages.iter().any(|usage| usage.input == 9000));
    }

    #[test]
    fn peaks_ignore_output_only_requests_and_lines_that_are_not_events() {
        let _home = crate::test_support::temp_zdx_home();
        let dir = paths::threads_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let today = ts_days_ago(0);
        let events = vec![
            ThreadEvent::meta_with_root(None),
            ThreadEvent::user_message("q"),
            usage_event((0, 7, 0, 0), true, &today),
        ];
        let mut body = lines(&events);
        // An older line without a timestamp or cache counters: totals count
        // it, but the trajectory never sees it, so it cannot be a peak.
        body.push(r#"{"type":"usage","input_tokens":30,"output_tokens":1}"#.to_string());
        // An event with an unparseable time: its peak has an unknown day.
        body.push(
            r#"{"type":"usage","input_tokens":20,"output_tokens":1,"cache_read_tokens":0,"cache_write_tokens":0,"duration_ms":5,"ts":"not a time"}"#
                .to_string(),
        );
        write_thread(&dir, "t", &body);
        let scan = scan_thread_file(&dir.join("t.jsonl")).unwrap();
        let peak = RequestPeak {
            prompt_tokens: 20,
            line: 5,
        };
        assert_eq!(
            scan.peaks.iter().map(|(d, p)| (*d, *p)).collect::<Vec<_>>(),
            vec![(UNKNOWN_DAY, peak)]
        );
        let detail = resolve("t", UNKNOWN_DAY, peak).unwrap();
        assert_eq!((detail.sequence, detail.day), (3, None));
    }

    /// Cached and scanned day rows agree, carry their day's peak, and a
    /// bounded window leaves out older days and unknown-day usage.
    #[test]
    fn thread_days_keep_window_boundaries_and_match_a_full_scan() {
        let _home = crate::test_support::temp_zdx_home();
        let dir = tempfile::tempdir().unwrap();
        let threads = dir.path().join("threads");
        std::fs::create_dir_all(&threads).unwrap();
        let cache = dir.path().join("cache/usage.sqlite");
        let events = |old: &str, recent: &str| {
            vec![
                ThreadEvent::meta_with_root(None),
                ThreadEvent::user_message("q"),
                usage_event((500, 1, 0, 0), true, old),
                ThreadEvent::user_message("q2"),
                usage_event((10, 1, 90, 0), true, recent),
            ]
        };
        write_thread(
            &threads,
            "a",
            &lines(&events(&ts_days_ago(9), &ts_days_ago(1))),
        );
        let mut b = lines(&events(&ts_days_ago(2), &ts_days_ago(0)));
        b.push(
            r#"{"type":"usage","input_tokens":900,"output_tokens":1,"cache_read_tokens":0,"cache_write_tokens":0,"duration_ms":5,"ts":""}"#
                .to_string(),
        );
        write_thread(&threads, "b", &b);

        let since = Some(today_utc() - 6);
        let (_, mut cached) = aggregate_cached(&threads, &cache, None, since, true).unwrap();
        let (_, mut scanned) = aggregate_scan_all(&threads, None, since, true).unwrap();
        for usage in [&mut cached, &mut scanned] {
            usage
                .days
                .sort_by(|x, y| (&x.thread_id, x.day).cmp(&(&y.thread_id, y.day)));
        }
        assert_eq!(cached.days, scanned.days);
        let peaks: Vec<(&str, i32, u64)> = cached
            .days
            .iter()
            .map(|row| {
                (
                    row.thread_id.as_str(),
                    today_utc() - row.day,
                    row.peak.unwrap().prompt_tokens,
                )
            })
            .collect();
        // `a`'s 9-day-old request and `b`'s unknown-day one are outside.
        assert_eq!(peaks, vec![("a", 1, 100), ("b", 2, 500), ("b", 0, 100)]);

        // All time keeps both, unknown day included.
        let (_, all) = aggregate_cached(&threads, &cache, None, None, true).unwrap();
        assert!(
            all.days.iter().any(|row| row.day == UNKNOWN_DAY
                && row.peak.map(|peak| peak.prompt_tokens) == Some(900))
        );
        assert_eq!(all.days.len(), 5);
    }

    /// A cache from another schema is dropped and rebuilt with peaks; the
    /// file name follows the schema, so older builds keep their own file.
    #[test]
    fn cache_schema_bump_rebuilds_peaks() {
        let home = crate::test_support::temp_zdx_home();
        assert_eq!(
            cache_path(),
            home.path()
                .join("cache")
                .join(format!("usage-v{CACHE_SCHEMA_VERSION}.sqlite"))
        );
        let dir = tempfile::tempdir().unwrap();
        let threads = dir.path().join("threads");
        std::fs::create_dir_all(&threads).unwrap();
        let cache = dir.path().join("cache/usage.sqlite");
        let today = ts_days_ago(0);
        write_thread(
            &threads,
            "t",
            &lines(&[
                ThreadEvent::meta_with_root(None),
                ThreadEvent::user_message("q"),
                usage_event((70, 1, 0, 0), true, &today),
            ]),
        );
        let load = || {
            aggregate_cached(&threads, &cache, None, None, true)
                .unwrap()
                .1
        };
        assert_eq!(load().days[0].peak.unwrap().prompt_tokens, 70);
        {
            let conn = open_cache(&cache).unwrap();
            conn.execute("DELETE FROM thread_peak", []).unwrap();
            write_meta(&conn, "schema_version", "3").unwrap();
        }
        assert_eq!(load().days[0].peak.unwrap().prompt_tokens, 70);
    }

    /// The lean scan as it was before largest prompts: type tag and usage
    /// counters only. Kept here to measure what the peak tracking costs.
    fn scan_without_peaks(path: &Path) -> usize {
        #[derive(serde::Deserialize)]
        struct Tag {
            #[serde(rename = "type")]
            ty: String,
        }
        #[derive(serde::Deserialize)]
        #[allow(dead_code)]
        struct Line {
            #[serde(default)]
            input_tokens: u64,
            #[serde(default)]
            output_tokens: u64,
            #[serde(default)]
            model: Option<String>,
            #[serde(default)]
            ts: Option<String>,
        }
        let reader = BufReader::new(File::open(path).unwrap());
        let mut n = 0;
        for line in reader.lines() {
            let line = line.unwrap();
            if line.is_empty() {
                continue;
            }
            let Ok(tag) = serde_json::from_str::<Tag>(&line) else {
                continue;
            };
            if tag.ty == "usage" && serde_json::from_str::<Line>(&line).is_ok() {
                n += 1;
            }
        }
        n
    }

    /// Synthetic corpus: `threads` files of about `kib` KiB each, shaped like
    /// agent threads (turns of tool calls with large results and split usage).
    fn synthetic_corpus(dir: &Path, threads: usize, kib: usize) {
        let filler = "x".repeat(2_000);
        for t in 0..threads {
            let mut lines =
                vec![serde_json::to_string(&ThreadEvent::meta_with_root(None)).unwrap()];
            let mut bytes = 0;
            let mut turn = 0;
            while bytes < kib * 1024 {
                turn += 1;
                let ts = ts_days_ago(i64::from(turn % 20));
                let mut add = |event: ThreadEvent, lines: &mut Vec<String>| {
                    let line = serde_json::to_string(&event).unwrap();
                    bytes += line.len();
                    lines.push(line);
                };
                add(
                    ThreadEvent::user_message(format!("turn {turn} {}", &filler[..200])),
                    &mut lines,
                );
                for call in 0..4u64 {
                    add(
                        usage_event((1_000 + call, 0, 40_000 * call, 900), false, &ts),
                        &mut lines,
                    );
                    add(usage_event((0, 300, 0, 0), true, &ts), &mut lines);
                    let id = format!("c{turn}-{call}");
                    add(
                        ThreadEvent::tool_use(
                            &id,
                            "read",
                            serde_json::json!({"path": "src/main.rs"}),
                        ),
                        &mut lines,
                    );
                    add(
                        ThreadEvent::tool_result(
                            &id,
                            serde_json::json!({"ok": true, "data": filler.repeat(3)}),
                            true,
                        ),
                        &mut lines,
                    );
                }
                add(ThreadEvent::assistant_message(&filler[..400]), &mut lines);
            }
            write_thread(dir, &format!("thread-{t:05}"), &lines);
        }
    }

    /// Cost of the largest-prompt tracking on a synthetic corpus, and of a
    /// cold cache build and a warm no-change sync. Run in release:
    /// `ZDX_BENCH_THREADS=1000 cargo test --release -p zdx-engine --lib bench_usage_scan -- --ignored --nocapture`
    #[test]
    #[ignore = "benchmark; run by hand"]
    fn bench_usage_scan_with_peaks() {
        let _home = crate::test_support::temp_zdx_home();
        let threads_n: usize = std::env::var("ZDX_BENCH_THREADS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(300);
        let kib: usize = std::env::var("ZDX_BENCH_KIB")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(400);
        let dir = tempfile::tempdir().unwrap();
        let threads = dir.path().join("threads");
        std::fs::create_dir_all(&threads).unwrap();
        synthetic_corpus(&threads, threads_n, kib);
        let files: Vec<PathBuf> = std::fs::read_dir(&threads)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        let total: u64 = files.iter().map(|f| f.metadata().unwrap().len()).sum();
        eprintln!(
            "corpus: {} threads, {:.1} MiB",
            files.len(),
            total as f64 / 1_048_576.0
        );

        let time = |f: &dyn Fn()| {
            let start = Instant::now();
            f();
            start.elapsed()
        };
        // Warm the page cache, then alternate so neither side gets it alone.
        for file in &files {
            scan_without_peaks(file);
        }
        let mut before = Duration::ZERO;
        let mut after = Duration::ZERO;
        for _ in 0..3 {
            before += time(&|| {
                for file in &files {
                    scan_without_peaks(file);
                }
            });
            after += time(&|| {
                for file in &files {
                    scan_thread_file(file).unwrap();
                }
            });
        }
        eprintln!(
            "full scan, mean of 3: without peaks {:?}, with peaks {:?} ({:+.1}%)",
            before / 3,
            after / 3,
            (after.as_secs_f64() / before.as_secs_f64() - 1.0) * 100.0
        );

        let cache = dir.path().join("cache/usage.sqlite");
        let cold = time(&|| {
            aggregate_cached(&threads, &cache, None, Some(today_utc() - 29), true).unwrap();
        });
        let warm = time(&|| {
            aggregate_cached(&threads, &cache, None, Some(today_utc() - 29), true).unwrap();
        });
        let warm7 = time(&|| {
            aggregate_cached(&threads, &cache, None, Some(today_utc() - 6), true).unwrap();
        });
        let size = std::fs::metadata(&cache).unwrap().len();
        eprintln!(
            "cache: cold build {cold:?}, warm 30-day read {warm:?}, warm 7-day read {warm7:?}, file {:.1} MiB",
            size as f64 / 1_048_576.0
        );
    }

    #[test]
    fn thread_usage_stats_scopes_to_one_thread() {
        let dir = tempfile::tempdir().unwrap();
        let threads = dir.path().join("threads");
        std::fs::create_dir_all(&threads).unwrap();

        write_thread(
            &threads,
            "child",
            &[
                usage_line(100, 50, Some("gpt-5.5"), Some("openai-codex")),
                usage_line(20, 10, Some("gpt-5.5"), Some("openai-codex")),
            ],
        );
        // A sibling thread must NOT contribute to the single-thread stats.
        write_thread(
            &threads,
            "other",
            &[usage_line(999, 999, Some("gpt-5.5"), Some("openai-codex"))],
        );

        let stats = thread_usage_stats_at(&threads, "child", "claude-opus-4-8").unwrap();
        assert_eq!(stats.threads_scanned, 1);
        assert_eq!(stats.totals.requests, 2);
        assert_eq!((stats.totals.input, stats.totals.output), (120, 60));
        assert_eq!(stats.totals.tokens(), 180);
    }

    #[test]
    fn per_thread_rows_match_totals_in_cache_and_scan() {
        let dir = tempfile::tempdir().unwrap();
        let threads = dir.path().join("threads");
        std::fs::create_dir_all(&threads).unwrap();
        let cache = dir.path().join("cache/usage.sqlite");

        write_thread(
            &threads,
            "a",
            &[
                usage_line_at(
                    100,
                    50,
                    Some("gpt-5.5"),
                    Some("openai-codex"),
                    &ts_days_ago(1),
                ),
                // No attribution: credited to the caller's default model.
                usage_line_at(10, 5, None, None, &ts_days_ago(1)),
                // Outside the window.
                usage_line_at(
                    1000,
                    0,
                    Some("gpt-5.5"),
                    Some("openai-codex"),
                    &ts_days_ago(20),
                ),
            ],
        );
        write_thread(
            &threads,
            "b",
            &[usage_line_at(
                7,
                3,
                Some("gpt-5.5"),
                Some("openai-codex"),
                &ts_days_ago(0),
            )],
        );

        let since = Some(today_utc() - 6);
        let (cached_stats, cached_usage) =
            aggregate_cached(&threads, &cache, Some("claude-opus-4-8"), since, true).unwrap();
        let (scanned_stats, scanned_usage) =
            aggregate_scan_all(&threads, Some("claude-opus-4-8"), since, true).unwrap();
        let (mut cached, mut scanned) = (cached_usage.rows, scanned_usage.rows);
        cached.sort_by(|x, y| (&x.thread_id, &x.model).cmp(&(&y.thread_id, &y.model)));
        scanned.sort_by(|x, y| (&x.thread_id, &x.model).cmp(&(&y.thread_id, &y.model)));
        assert_eq!(cached, scanned);
        let (mut cached_days, mut scanned_days) = (cached_usage.days, scanned_usage.days);
        cached_days.sort_by(|x, y| (&x.thread_id, x.day).cmp(&(&y.thread_id, y.day)));
        scanned_days.sort_by(|x, y| (&x.thread_id, x.day).cmp(&(&y.thread_id, y.day)));
        assert_eq!(cached_days, scanned_days);

        let default = default_attribution("claude-opus-4-8");
        assert_eq!(cached.len(), 3);
        assert!(cached.iter().any(|row| row.thread_id == "a"
            && (row.provider.as_str(), row.model.as_str())
                == (default.0.as_str(), default.1.as_str())
            && row.tokens() == 15));
        for stats in [&cached_stats, &scanned_stats] {
            assert_eq!(stats.totals.tokens(), 175);
            assert_eq!(
                cached.iter().map(ThreadUsageRow::tokens).sum::<u64>(),
                stats.totals.tokens()
            );
        }

        // Without `by_thread` no rows are collected.
        let (_, none) =
            aggregate_cached(&threads, &cache, Some("claude-opus-4-8"), since, false).unwrap();
        assert_eq!(none, ThreadUsage::default());
    }

    #[test]
    fn cache_incremental_reflects_new_changed_and_deleted_threads() {
        let dir = tempfile::tempdir().unwrap();
        let threads = dir.path().join("threads");
        std::fs::create_dir_all(&threads).unwrap();
        let cache = dir.path().join("cache/usage.sqlite");

        write_thread(
            &threads,
            "a",
            &[usage_line(100, 50, Some("gpt-5.5"), Some("openai-codex"))],
        );
        let s1 = aggregate_usage_at(&threads, &cache, "claude-opus-4-8", None).unwrap();
        assert_eq!(s1.threads_scanned, 1);
        assert_eq!((s1.totals.input, s1.totals.output), (100, 50));

        // New thread is picked up incrementally.
        write_thread(
            &threads,
            "b",
            &[usage_line(7, 3, Some("gpt-5.5"), Some("openai-codex"))],
        );
        let s2 = aggregate_usage_at(&threads, &cache, "claude-opus-4-8", None).unwrap();
        assert_eq!(s2.threads_scanned, 2);
        assert_eq!((s2.totals.input, s2.totals.output), (107, 53));

        // A changed (larger) thread is re-scanned and its rows replaced.
        write_thread(
            &threads,
            "a",
            &[
                usage_line(100, 50, Some("gpt-5.5"), Some("openai-codex")),
                usage_line(200, 20, Some("gpt-5.5"), Some("openai-codex")),
            ],
        );
        let s3 = aggregate_usage_at(&threads, &cache, "claude-opus-4-8", None).unwrap();
        assert_eq!((s3.totals.input, s3.totals.output), (307, 73));

        // A deleted thread drops out of the aggregate.
        std::fs::remove_file(threads.join("b.jsonl")).unwrap();
        let s4 = aggregate_usage_at(&threads, &cache, "claude-opus-4-8", None).unwrap();
        assert_eq!(s4.threads_scanned, 1);
        assert_eq!((s4.totals.input, s4.totals.output), (300, 70));
    }

    #[test]
    fn usage_counts_prompts_not_stream_fragments_after_cache_upgrade() {
        let _home = crate::test_support::temp_zdx_home();
        let threads = tempfile::tempdir().unwrap();
        let cache = cache_path();
        let today = ts_days_ago(0);
        let claude = |input, output, read, write| {
            serde_json::json!({
                "type": "usage", "provider": "claude-cli", "model": "model-a", "ts": today,
                "input_tokens": input, "output_tokens": output,
                "cache_read_tokens": read, "cache_write_tokens": write,
            })
            .to_string()
        };
        write_thread(
            threads.path(),
            "split",
            &[
                claude(2, 1, 100, 10),
                claude(0, 9, 0, 0),
                claude(0, 0, 0, 0),
                claude(0, 4, 110, 0),
                claude(0, 2, 0, 0),
                claude(0, 3, 0, 40),
                usage_line_at(20, 7, Some("model-b"), Some("openai-codex"), &today),
            ],
        );
        let since = Some(today_utc());
        let load = || aggregate_cached(threads.path(), &cache, None, since, true).unwrap();
        load();
        {
            // A cache the previous release wrote: schema 4, inflated request
            // counts, and no peak table yet.
            let conn = open_cache(&cache).unwrap();
            conn.execute(
                "UPDATE thread_usage SET requests = 6 WHERE provider = 'claude-cli'",
                [],
            )
            .unwrap();
            conn.execute_batch("DROP TABLE thread_peak").unwrap();
            write_meta(&conn, "schema_version", "4").unwrap();
        }
        let (scan, scanned) = aggregate_scan_all(threads.path(), None, since, true).unwrap();
        for (stats, usage) in [load(), load()] {
            assert_eq!(stats.daily, scan.daily);
            assert_eq!(stats.totals.requests, 4);
            assert_eq!(stats.totals.tokens(), 308);
            assert_eq!(stats.totals.subscription_tokens, 308);
            assert_eq!(usage.rows.iter().map(|row| row.requests).sum::<u64>(), 4);
            assert_eq!(usage.days, scanned.days);
            // Each prompt starts its own request; the largest is the first.
            assert_eq!(usage.days[0].peak.map(|peak| peak.prompt_tokens), Some(112));
            let day = &stats.daily[0];
            assert_eq!(day.counts.fresh_input_tokens, 72);
            assert_eq!(day.counts.output_tokens, 26);
            assert_eq!(day.counts.uncached_tokens, 98);
            assert_eq!(day.by_provider[0].counts.requests, 3);
            assert_eq!(day.by_provider[0].counts.fresh_input_tokens, 52);
            assert_eq!(day.by_provider[1].counts.requests, 1);
            assert_eq!(day.by_provider[1].counts.fresh_input_tokens, 20);
        }
    }

    #[test]
    fn usage_output_after_midnight_keeps_its_day_and_cost_without_a_new_request() {
        let _home = crate::test_support::temp_zdx_home();
        let threads = tempfile::tempdir().unwrap();
        let event = |input, output, ts| {
            usage_line_at(
                input,
                output,
                Some("claude-opus-5-5"),
                Some("anthropic"),
                ts,
            )
        };
        write_thread(
            threads.path(),
            "split",
            &[
                event(100, 1, "2026-01-01T23:59:59Z"),
                event(0, 9, "2026-01-02T00:00:01Z"),
            ],
        );
        let stats = thread_usage_stats_at(threads.path(), "split", "").unwrap();
        assert_eq!(stats.daily[0].counts.requests, 1);
        assert_eq!(stats.daily[1].counts.requests, 0);
        assert_eq!(stats.daily[1].counts.output_tokens, 9);
        assert_eq!(stats.totals.output, 10);
        let model = ModelOption::find_by_provider_and_id("anthropic", "claude-opus-5-5").unwrap();
        let expected = model.pricing.cost(100, 10, 0, 0);
        assert!((stats.totals.billed_usd - expected).abs() < f64::EPSILON);
    }

    #[test]
    fn cache_rebuilds_when_corrupt() {
        let dir = tempfile::tempdir().unwrap();
        let threads = dir.path().join("threads");
        std::fs::create_dir_all(&threads).unwrap();
        let cache = dir.path().join("cache/usage.sqlite");

        write_thread(
            &threads,
            "a",
            &[usage_line(100, 50, Some("gpt-5.5"), Some("openai-codex"))],
        );
        aggregate_usage_at(&threads, &cache, "claude-opus-4-8", None).unwrap();

        // Corrupt the cache; the next run must rebuild it and still be correct.
        std::fs::write(&cache, b"definitely not a sqlite database").unwrap();
        let s = aggregate_usage_at(&threads, &cache, "claude-opus-4-8", None).unwrap();
        assert_eq!(s.threads_scanned, 1);
        assert_eq!((s.totals.input, s.totals.output), (100, 50));
    }

    #[test]
    fn cache_attributes_legacy_usage_per_caller_without_rebuilding() {
        let dir = tempfile::tempdir().unwrap();
        let threads = dir.path().join("threads");
        std::fs::create_dir_all(&threads).unwrap();
        let cache = dir.path().join("cache/usage.sqlite");

        // Legacy usage: no per-request model/provider and no model_override, so
        // attribution falls back to `default_model`.
        write_thread(&threads, "legacy", &[usage_line(100, 50, None, None)]);

        let (m1, m2) = ("claude-opus-4-8", "gpt-5.5");
        let s1 = aggregate_usage_at(&threads, &cache, m1, None).unwrap();
        // Same size and mtime, different content: only a rescan would see it.
        let path = threads.join("legacy.jsonl");
        let mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
        write_thread(&threads, "legacy", &[usage_line(900, 50, None, None)]);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
        let s2 = aggregate_usage_at(&threads, &cache, m2, None).unwrap();
        let s1_again = aggregate_usage_at(&threads, &cache, m1, None).unwrap();
        assert_eq!(
            (s2.totals.input, s1_again.totals.input),
            (100, 100),
            "a caller with another default_model must not rebuild the cache"
        );

        let expect1 = providers::resolve_provider(m1).model;
        let expect2 = providers::resolve_provider(m2).model;
        assert_ne!(expect1, expect2, "test models must resolve differently");
        assert_eq!(s1.by_model[0].model.as_deref(), Some(expect1.as_str()));
        assert_eq!(
            s2.by_model[0].model.as_deref(),
            Some(expect2.as_str()),
            "legacy usage follows each caller's default_model"
        );
        assert_eq!(s1_again.by_model[0].model, s1.by_model[0].model);
    }

    #[test]
    fn cached_attribution_follows_caller_provider_and_span() {
        let dir = tempfile::tempdir().unwrap();
        let threads = dir.path().join("threads");
        std::fs::create_dir_all(&threads).unwrap();
        let cache = dir.path().join("cache/usage.sqlite");
        let (today, old) = (ts_days_ago(0), ts_days_ago(60));

        write_thread(
            &threads,
            "mixed",
            &[
                usage_line_at(100, 10, Some("gpt-5.5"), Some("openai"), &today),
                usage_line_at(20, 2, None, None, &today),
                usage_line_at(1000, 100, None, None, &old),
            ],
        );
        write_thread(
            &threads,
            "explicit",
            &[usage_line_at(
                7,
                3,
                Some("claude-opus-4-8"),
                Some("claude-cli"),
                &today,
            )],
        );

        let billed = "openai:gpt-5.5";
        let subscription = "claude-cli:claude-opus-4-8";
        let since = Some(today_utc() - 6);
        let row = |stats: &UsageStats, provider: &str| {
            stats
                .by_model
                .iter()
                .find(|row| row.provider == provider)
                .cloned()
                .unwrap()
        };

        // Unattributed usage merges into the caller's explicit row, which
        // then counts as estimated; the other provider's row stays exact.
        let a = aggregate_usage_at(&threads, &cache, billed, since).unwrap();
        let (openai, claude) = (row(&a, "openai"), row(&a, "claude-cli"));
        assert_eq!((openai.requests, openai.input, openai.output), (2, 120, 12));
        assert!(openai.estimated && !openai.subscription);
        assert_eq!((claude.input, claude.output), (7, 3));
        assert!(!claude.estimated && claude.subscription);
        assert_eq!(a.totals.subscription_tokens, 10);

        let b = aggregate_usage_at(&threads, &cache, subscription, since).unwrap();
        let (openai, claude) = (row(&b, "openai"), row(&b, "claude-cli"));
        assert_eq!((openai.input, openai.output), (100, 10));
        assert!(!openai.estimated);
        assert_eq!((claude.requests, claude.input, claude.output), (2, 27, 5));
        assert!(claude.estimated && claude.subscription);
        assert!(claude.cost_usd.abs() < f64::EPSILON);
        assert_eq!(b.totals.subscription_tokens, 32);
        let claude_provider = b
            .by_provider
            .iter()
            .find(|row| row.provider == "claude-cli")
            .unwrap();
        assert!(claude_provider.estimated && claude_provider.subscription);

        // The bounded span drops the old unattributed usage; all time keeps it.
        let all = aggregate_usage_at(&threads, &cache, subscription, None).unwrap();
        assert_eq!(row(&all, "claude-cli").input, 1027);
        assert_eq!(all.totals.tokens(), b.totals.tokens() + 1100);

        // Attribution never changes the daily series.
        let days = |stats: &UsageStats| {
            stats
                .daily
                .iter()
                .filter(|d| d.counts.tokens > 0)
                .map(|d| (d.day, d.counts.tokens))
                .collect::<Vec<_>>()
        };
        assert_eq!(days(&a), vec![(today_utc(), 142)]);
        assert_eq!(days(&a), days(&b));
        assert_eq!(all.daily.len(), 2);
    }

    #[test]
    fn concurrent_callers_sync_a_fresh_cache_without_falling_back() {
        let dir = tempfile::tempdir().unwrap();
        let threads = dir.path().join("threads");
        std::fs::create_dir_all(&threads).unwrap();
        let cache = dir.path().join("cache/usage.sqlite");
        let count: u64 = 3 * SYNC_CHUNK as u64;
        for i in 0..count {
            write_thread(
                &threads,
                &format!("t{i}"),
                &[
                    usage_line(1, 0, Some("gpt-5.5"), Some("openai")),
                    usage_line(1, 0, None, None),
                ],
            );
        }

        let models = [
            "claude-opus-4-8",
            "claude-cli:claude-opus-4-8",
            "gemini:gemini-3-pro",
        ];
        let barrier = std::sync::Barrier::new(models.len() * 2);
        std::thread::scope(|scope| {
            let callers: Vec<_> = models
                .iter()
                .chain(models.iter())
                .map(|model| {
                    let (threads, cache, barrier) = (&threads, &cache, &barrier);
                    scope.spawn(move || {
                        barrier.wait();
                        // Not `aggregate_usage_at`: a fallback scan would hide a
                        // cache failure behind a correct result.
                        let (stats, _) = aggregate_cached(threads, cache, Some(model), None, false)
                            .unwrap_or_else(|err| panic!("{model}: {err:#}"));
                        (
                            stats.totals.input,
                            stats.threads_scanned,
                            stats.by_provider.len(),
                        )
                    })
                })
                .collect();
            for caller in callers {
                assert_eq!(caller.join().unwrap(), (2 * count, 3 * SYNC_CHUNK, 2));
            }
        });

        let conn = open_cache(&cache).unwrap();
        let rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM thread_meta", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, i64::try_from(count).unwrap());
    }

    #[test]
    fn since_day_filters_usage_by_span() {
        let dir = tempfile::tempdir().unwrap();
        let threads = dir.path().join("threads");
        std::fs::create_dir_all(&threads).unwrap();
        let cache = dir.path().join("cache/usage.sqlite");

        // One recent event (today) and one old event (60 days ago).
        write_thread(
            &threads,
            "t",
            &[
                usage_line_at(
                    100,
                    50,
                    Some("gpt-5.5"),
                    Some("openai-codex"),
                    &ts_days_ago(0),
                ),
                usage_line_at(
                    999,
                    999,
                    Some("gpt-5.5"),
                    Some("openai-codex"),
                    &ts_days_ago(60),
                ),
            ],
        );

        // All-time counts both events.
        let all = aggregate_usage_at(&threads, &cache, "claude-opus-4-8", None).unwrap();
        assert_eq!(all.totals.requests, 2);
        assert_eq!((all.totals.input, all.totals.output), (1099, 1049));

        // Last 7 days keeps only the recent event.
        let recent =
            aggregate_usage_at(&threads, &cache, "claude-opus-4-8", Some(today_utc() - 6)).unwrap();
        assert_eq!(recent.totals.requests, 1);
        assert_eq!((recent.totals.input, recent.totals.output), (100, 50));

        // Both spans read from the same synced cache without re-scanning.
        assert_eq!(recent.threads_scanned, 1);

        // Daily series: all-time has both days; last-7d has all 7 days, with
        // usage only today.
        assert_eq!(all.daily.len(), 2);
        assert_eq!(all.daily.iter().map(|d| d.counts.tokens).sum::<u64>(), 2148);
        assert_eq!(recent.daily.len(), 7);
        assert_eq!(recent.daily[6].day, today_utc());
        assert_eq!(recent.daily[6].counts.tokens, 150);
        assert!(recent.daily[..6].iter().all(|d| d.counts.tokens == 0));
    }

    #[test]
    fn daily_series_fills_idle_days_and_sums_the_span_before() {
        let counts = |requests, tokens, uncached_tokens| UsageCounts {
            requests,
            tokens,
            uncached_tokens,
            fresh_input_tokens: uncached_tokens,
            output_tokens: 0,
        };
        let rows = vec![
            (100, "openai-codex".to_string(), counts(1, 10, 4)),
            (100, "claude-cli".to_string(), counts(2, 30, 6)),
            (102, "claude-cli".to_string(), counts(1, 5, 5)),
            // The span before a 3-day window ending on day 102 is 97..=99.
            (99, "claude-cli".to_string(), counts(4, 40, 8)),
            (97, "openai-codex".to_string(), counts(1, 1, 1)),
            (96, "claude-cli".to_string(), counts(9, 90, 9)),
            (UNKNOWN_DAY, "claude-cli".to_string(), counts(7, 70, 7)),
        ];

        let (daily, previous) = daily_series(rows.clone(), Some(100), 102);
        assert_eq!(
            daily.iter().map(|d| d.day).collect::<Vec<_>>(),
            vec![100, 101, 102]
        );
        assert_eq!(daily[0].counts, counts(3, 40, 10));
        assert_eq!(
            daily[0]
                .by_provider
                .iter()
                .map(|p| (p.provider.as_str(), p.counts.tokens))
                .collect::<Vec<_>>(),
            vec![("claude-cli", 30), ("openai-codex", 10)]
        );
        assert_eq!(daily[1].counts, UsageCounts::default());
        assert!(daily[1].by_provider.is_empty());
        assert_eq!(previous, Some(counts(5, 41, 9)));

        // All time: only days with usage, no span before, no unknown day.
        let (daily, previous) = daily_series(rows, None, 102);
        assert_eq!(
            daily.iter().map(|d| d.day).collect::<Vec<_>>(),
            vec![96, 97, 99, 100, 102]
        );
        assert_eq!(previous, None);
    }

    #[test]
    fn cached_and_scanned_daily_series_agree() {
        let dir = tempfile::tempdir().unwrap();
        let threads = dir.path().join("threads");
        std::fs::create_dir_all(&threads).unwrap();
        let cache = dir.path().join("cache/usage.sqlite");
        let cached_read = r#"{"type":"usage","input_tokens":3,"output_tokens":2,"cache_read_tokens":100,"cache_write_tokens":1,"ts":"TS"}"#
            .replace("TS", &ts_days_ago(0));
        write_thread(
            &threads,
            "t",
            &[
                usage_line_at(
                    10,
                    5,
                    Some("gpt-5.5"),
                    Some("openai-codex"),
                    &ts_days_ago(0),
                ),
                cached_read,
                usage_line_at(7, 1, Some("gpt-5.5"), Some("openai-codex"), &ts_days_ago(2)),
                usage_line_at(
                    50,
                    0,
                    Some("gpt-5.5"),
                    Some("openai-codex"),
                    &ts_days_ago(8),
                ),
                usage_line_at(
                    900,
                    0,
                    Some("gpt-5.5"),
                    Some("openai-codex"),
                    &ts_days_ago(20),
                ),
            ],
        );
        let since = Some(today_utc() - 6);
        let cached =
            aggregate_usage_at(&threads, &cache, "claude-cli:claude-opus-4-8", since).unwrap();
        let (scanned, _) =
            aggregate_scan_all(&threads, Some("claude-cli:claude-opus-4-8"), since, false).unwrap();
        assert_eq!(cached.daily, scanned.daily);
        assert_eq!(cached.previous, scanned.previous);

        assert_eq!(cached.daily.len(), 7);
        let today = &cached.daily[6];
        assert_eq!(today.counts.requests, 2);
        assert_eq!(today.counts.tokens, 121);
        assert_eq!(today.counts.uncached_tokens, 21);
        assert_eq!(today.counts.fresh_input_tokens, 14);
        assert_eq!(today.counts.output_tokens, 7);
        // The unattributed event goes to the caller's default provider.
        assert_eq!(
            today
                .by_provider
                .iter()
                .map(|p| (p.provider.as_str(), p.counts.tokens))
                .collect::<Vec<_>>(),
            vec![("claude-cli", 106), ("openai-codex", 15)]
        );
        assert_eq!(cached.daily[4].counts.tokens, 8);
        assert_eq!(
            cached.previous,
            Some(UsageCounts {
                requests: 1,
                tokens: 50,
                uncached_tokens: 50,
                fresh_input_tokens: 50,
                output_tokens: 0,
            })
        );
    }

    #[test]
    fn daily_series_excludes_unknown_day_usage() {
        let dir = tempfile::tempdir().unwrap();
        let threads = dir.path().join("threads");
        std::fs::create_dir_all(&threads).unwrap();
        let cache = dir.path().join("cache/usage.sqlite");

        // One dated event today plus one legacy event with no parseable ts.
        write_thread(
            &threads,
            "t",
            &[
                usage_line_at(
                    10,
                    5,
                    Some("gpt-5.5"),
                    Some("openai-codex"),
                    &ts_days_ago(0),
                ),
                usage_line(100, 50, Some("gpt-5.5"), Some("openai-codex")),
            ],
        );

        let all = aggregate_usage_at(&threads, &cache, "claude-opus-4-8", None).unwrap();
        // Totals count both, but the daily chart omits the undated event.
        assert_eq!(all.totals.requests, 2);
        assert_eq!(all.daily.len(), 1);
        assert_eq!(all.daily[0].counts.tokens, 15);
    }

    #[test]
    fn unknown_day_usage_only_in_all_time_span() {
        let dir = tempfile::tempdir().unwrap();
        let threads = dir.path().join("threads");
        std::fs::create_dir_all(&threads).unwrap();
        let cache = dir.path().join("cache/usage.sqlite");

        // Legacy event with an unparseable timestamp (`"ts":"t"`).
        write_thread(
            &threads,
            "legacy",
            &[usage_line(100, 50, Some("gpt-5.5"), Some("openai-codex"))],
        );

        let all = aggregate_usage_at(&threads, &cache, "claude-opus-4-8", None).unwrap();
        assert_eq!(all.totals.requests, 1);

        let bounded =
            aggregate_usage_at(&threads, &cache, "claude-opus-4-8", Some(today_utc() - 6)).unwrap();
        assert_eq!(
            bounded.totals.requests, 0,
            "unknown-day usage must not appear in a bounded span"
        );
    }

    #[test]
    fn lean_reader_extracts_usage_and_meta_skips_other_lines() {
        // A realistic thread: meta first, a large message line (must be
        // ignored), two usage events (one with per-request model/provider,
        // one legacy without), and a malformed line (must be skipped).
        let big_text = "x".repeat(10_000);
        let jsonl = format!(
            concat!(
                r#"{{"type":"meta","schema_version":1,"model_override":"claude-opus-4-8"}}"#,
                "\n",
                r#"{{"type":"message","role":"assistant","content":[{{"type":"text","text":"{big}"}}],"ts":"t"}}"#,
                "\n",
                r#"{{"type":"usage","input_tokens":100,"output_tokens":50,"cache_read_tokens":10,"cache_write_tokens":5,"model":"gpt-5.5","provider":"openai-codex","ts":"t"}}"#,
                "\n",
                r#"{{"type":"usage","input_tokens":7,"output_tokens":3,"cache_read_tokens":0,"cache_write_tokens":0,"ts":"t"}}"#,
                "\n",
                r#"{{"type":"usage","input_tokens": BROKEN"#,
                "\n",
            ),
            big = big_text,
        );

        let scan = scan_usage_reader(std::io::Cursor::new(jsonl)).unwrap();

        assert_eq!(scan.model_override.as_deref(), Some("claude-opus-4-8"));
        assert_eq!(scan.usages.len(), 2, "message + malformed lines skipped");

        let first = &scan.usages[0];
        assert_eq!(
            (
                first.input,
                first.output,
                first.cache_read,
                first.cache_write
            ),
            (100, 50, 10, 5)
        );
        assert_eq!(first.model.as_deref(), Some("gpt-5.5"));
        assert_eq!(first.provider.as_deref(), Some("openai-codex"));

        let second = &scan.usages[1];
        assert_eq!((second.input, second.output), (7, 3));
        assert!(second.model.is_none() && second.provider.is_none());
    }

    #[test]
    #[allow(clippy::float_cmp)]
    fn unknown_provider_and_model_is_bucketed_without_cost() {
        let mut raw = BTreeMap::new();
        raw.insert(
            (
                "faketest-provider".to_string(),
                "faketest-model".to_string(),
            ),
            RawBucket {
                requests: 2,
                input: 1_000,
                output: 500,
                cache_read: 0,
                cache_write: 0,
                estimated: false,
            },
        );

        let stats = finalize(raw, Vec::new(), None, 1, Vec::new());

        assert_eq!(stats.by_model.len(), 1);
        let row = &stats.by_model[0];
        assert!(!row.cost_known);
        assert_eq!(row.cost_usd, 0.0);
        assert_eq!(stats.totals.unknown_pricing_rows, 1);
        assert_eq!(stats.totals.requests, 2);
        assert_eq!(stats.totals.tokens(), 1_500);
        assert_eq!(stats.totals.billed_usd, 0.0);
    }

    #[test]
    #[allow(clippy::float_cmp)]
    fn subscription_provider_tokens_excluded_from_billed() {
        let Some(sub_provider) = ProviderKind::all()
            .iter()
            .find(|k| k.is_subscription())
            .map(|k| k.id().to_string())
        else {
            return; // no subscription providers registered; nothing to assert
        };

        let mut raw = BTreeMap::new();
        raw.insert(
            (sub_provider.clone(), "any-model".to_string()),
            RawBucket {
                requests: 3,
                input: 2_000,
                output: 1_000,
                cache_read: 500,
                cache_write: 0,
                estimated: false,
            },
        );

        let stats = finalize(raw, Vec::new(), None, 1, Vec::new());

        let row = &stats.by_model[0];
        assert!(row.subscription);
        assert_eq!(row.cost_usd, 0.0);
        assert_eq!(stats.totals.subscription_tokens, 3_500);
        assert_eq!(stats.totals.billed_usd, 0.0);
        assert_eq!(stats.totals.unknown_pricing_rows, 0);
    }

    /// Manual benchmark against a real thread corpus (read-only). Run with
    /// `ZDX_USAGE_BENCH_THREADS=<dir>` and `--ignored --nocapture`.
    #[test]
    #[ignore = "manual benchmark over a real thread corpus"]
    fn bench_concurrent_callers_on_real_corpus() {
        let Ok(threads) = std::env::var("ZDX_USAGE_BENCH_THREADS") else {
            return;
        };
        let threads = PathBuf::from(threads);
        // A temp home keeps the corpus off the live thread index: callers then
        // walk the directory instead of syncing the index.
        let dir = crate::test_support::temp_zdx_home();
        let models = [
            "claude-opus-4-8",
            "openai:gpt-5.5",
            "claude-cli:claude-opus-4-8",
        ];
        // (phase, cache file, start delay in seconds for each caller)
        let phases: [(&str, &str, &[u64]); 4] = [
            ("solo-cold", "solo.sqlite", &[0]),
            ("cold", "a.sqlite", &[0, 0, 0]),
            ("warm", "a.sqlite", &[0, 0, 0]),
            ("staggered-cold", "b.sqlite", &[0, 15, 30]),
        ];
        for (phase, cache, delays) in phases {
            let cache = dir.path().join("cache").join(cache);
            let barrier = std::sync::Barrier::new(delays.len());
            std::thread::scope(|scope| {
                let handles: Vec<_> = models
                    .iter()
                    .zip(delays.iter().copied())
                    .map(|(model, delay)| {
                        let (threads, cache, barrier) = (&threads, &cache, &barrier);
                        scope.spawn(move || {
                            barrier.wait();
                            std::thread::sleep(std::time::Duration::from_secs(delay));
                            let start = std::time::Instant::now();
                            let result = aggregate_cached(
                                threads,
                                cache,
                                Some(model),
                                Some(today_utc() - 29),
                                false,
                            );
                            (
                                model,
                                start.elapsed(),
                                result.map(|(s, _)| s.totals.tokens()),
                            )
                        })
                    })
                    .collect();
                for handle in handles {
                    let (model, elapsed, result) = handle.join().unwrap();
                    eprintln!("{phase} {model}: {elapsed:.2?} {result:?}");
                }
            });
        }
    }
}
