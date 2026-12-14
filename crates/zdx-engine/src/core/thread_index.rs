//! Derived thread index over canonical thread JSONL files.
//!
//! Owns `$ZDX_HOME/cache/threads.sqlite`: thread metadata, export dirty state,
//! an FTS index over titles plus user/assistant message text, and tool-call
//! rows. Canonical JSONL stays the source of truth; this cache is disposable
//! and rebuilt incrementally from `(mtime,size)` changes.
//!
//! ## Intentional semantic differences from the raw-JSONL file scan
//!
//! - Thread text search matches the title plus user/assistant message text
//!   only. Tool arguments/results, reasoning text, and JSONL structural noise
//!   are no longer searched (tool discovery uses the dedicated tool rows).
//! - Query words match as OR of case-insensitive token-prefix phrases via
//!   FTS5 (`unicode61`); mid-word substring matches come from a LIKE fallback
//!   over titles only, which runs when FTS finds nothing. Because the match
//!   is an OR, results are ranked by `bm25` scaled by a recency decay rather
//!   than by mtime alone — an OR over common words otherwise matches nearly
//!   the whole corpus and degrades the search into "newest threads". Queryless
//!   listing stays newest-first. `thread_fts` is contentless (`content=''`),
//!   so it stores no transcript copy and hits resolve through
//!   `thread_meta.doc_id = thread_fts.rowid`; reading a stored FTS column
//!   would load a document's full text per hit.
//! - `activity_at` derives from indexed event timestamps, falling back to file
//!   modification time (the file scan only did this when date filters were
//!   active). A metadata-only row has it unset until content is indexed.
//! - Tool matches use a deterministic `tool_ts DESC, thread_id, tool_use_id`
//!   ordering instead of the scan's per-thread insertion order for ties.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use serde::Serialize;

use crate::config;
use crate::core::thread_persistence::{
    self, ThreadEvent, ThreadSearchOptions, ThreadSearchResult, ThreadSummary, ThreadToolMatch,
    ThreadToolSearchOptions,
};
use crate::core::{fts_query, recency, thread_export};

const SCHEMA_VERSION: &str = "7";

const CREATE_SQL: &str = "\
CREATE TABLE IF NOT EXISTS cache_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS thread_meta (
    doc_id INTEGER PRIMARY KEY,
    thread_id TEXT NOT NULL UNIQUE,
    mtime_ns INTEGER NOT NULL,
    size INTEGER NOT NULL,
    title TEXT,
    root_path TEXT,
    handoff_from TEXT,
    origin_kind TEXT,
    parent_thread_id TEXT,
    subagent_name TEXT,
    activity_at TEXT,
    modified_at TEXT,
    preview TEXT,
    alias_to TEXT,
    worker_topic INTEGER NOT NULL DEFAULT 0,
    -- Change token of the revision whose *content* (preview, activity_at, FTS
    -- text, tool rows) was last indexed. Tracked apart from (mtime_ns,size),
    -- which tracks the metadata columns, because indexing content re-reads and
    -- re-tokenizes the whole transcript while metadata costs one line. NULL
    -- means the row has metadata only and content has never been built.
    content_mtime_ns INTEGER,
    content_size INTEGER,
    -- Last request that recorded input tokens, from the file's tail
    -- (thread_persistence::read_latest_context_usage_at), kept with the
    -- metadata so a thread list reads context without opening transcripts.
    -- ctx_input_tokens NULL: no such request in the tail, or the read failed.
    ctx_input_tokens INTEGER,
    ctx_model TEXT,
    ctx_provider TEXT,
    ctx_recorded_at TEXT
);
CREATE INDEX IF NOT EXISTS idx_thread_meta_content_stale
    ON thread_meta(thread_id)
    WHERE content_mtime_ns IS NOT mtime_ns OR content_size IS NOT size;
-- Export freshness is derived from the export files themselves, so no table
-- records it. Dropped in place rather than via a SCHEMA_VERSION bump, which
-- would cost a full corpus rebuild to delete one unused table.
DROP TABLE IF EXISTS thread_export_state;
CREATE VIRTUAL TABLE IF NOT EXISTS thread_fts USING fts5(
    title,
    text,
    content = '',
    contentless_delete = 1,
    tokenize = 'unicode61'
);
CREATE TABLE IF NOT EXISTS thread_tool (
    thread_id TEXT NOT NULL,
    tool_use_id TEXT NOT NULL,
    tool_name TEXT NOT NULL,
    tool_ts TEXT,
    tool_date TEXT,
    status TEXT NOT NULL,
    args_summary TEXT NOT NULL,
    error_code TEXT,
    error_message TEXT,
    error_details TEXT
);
CREATE INDEX IF NOT EXISTS idx_thread_tool_thread ON thread_tool(thread_id);
CREATE INDEX IF NOT EXISTS idx_thread_tool_ts ON thread_tool(tool_ts);
CREATE INDEX IF NOT EXISTS idx_thread_meta_list
    ON thread_meta(origin_kind, mtime_ns DESC, thread_id);
CREATE INDEX IF NOT EXISTS idx_thread_meta_project
    ON thread_meta(root_path, mtime_ns DESC, thread_id);
CREATE INDEX IF NOT EXISTS idx_thread_meta_parent
    ON thread_meta(parent_thread_id);
CREATE INDEX IF NOT EXISTS idx_thread_meta_worker_mirror
    ON thread_meta(alias_to) WHERE worker_topic = 1;
CREATE INDEX IF NOT EXISTS idx_thread_meta_handoff
    ON thread_meta(handoff_from) WHERE handoff_from IS NOT NULL;";

/// Process-wide `threads.sqlite` handle, keyed by its path.
///
/// Opening runs pragmas plus schema setup, so every entry point shares one
/// connection instead of paying that per call. The key reopens the handle
/// when `ZDX_HOME` resolves elsewhere (parallel unit tests each have their
/// own home).
static CONNECTION: Mutex<Option<(PathBuf, Connection)>> = Mutex::new(None);

/// Last completed incremental sync and the database it synced, used to keep
/// read paths off the filesystem walk when they are called repeatedly.
static LAST_SYNC: Mutex<Option<SyncStamp>> = Mutex::new(None);

/// When a sync of one database (`Connection::path`) completed.
type SyncStamp = (String, Instant);

fn conn_key(conn: &Connection) -> String {
    conn.path().unwrap_or_default().to_string()
}

/// How long a completed sync keeps read paths from walking the threads
/// directory again.
///
/// The walk stats every thread file (~140ms at 9.5k threads), so it must not
/// ride along with every read. Reads tolerate a result set that is up to this
/// old; explicit indexing (`zdx memory index`) calls [`sync`] directly.
const SYNC_INTERVAL: Duration = Duration::from_secs(10);

/// Resets the process-wide thread index cache and timestamp.
///
/// Intended for tests to reset state when running in isolation.
pub fn reset_cache_for_test() {
    let mut conn = CONNECTION.lock().unwrap_or_else(PoisonError::into_inner);
    *conn = None;
    let mut last = LAST_SYNC.lock().unwrap_or_else(PoisonError::into_inner);
    *last = None;
    let mut meta = LAST_META_SYNC
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    *meta = None;
}

fn with_conn<T>(f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    let mut guard = CONNECTION.lock().unwrap_or_else(PoisonError::into_inner);
    let path = db_path();
    if guard
        .as_ref()
        .is_none_or(|(open_path, _)| *open_path != path)
    {
        let conn = if crate::observe::active() {
            open_observed(&path)?
        } else {
            open(&path)?
        };
        *guard = Some((path, conn));
    }
    f(&guard.as_ref().expect("connection opened above").1)
}

/// A sync riding along with a read that takes longer than this is reported at
/// `info` so it shows up in the default log, since the caller waited for it.
const SLOW_SYNC: Duration = Duration::from_millis(500);

/// How much of a changed thread a read path needs brought up to date.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SyncScope {
    /// Metadata columns only ([`SUMMARY_COLUMNS`]). One line read per changed
    /// thread. Every listing, lineage and lookup path needs only this.
    Meta,
    /// Metadata plus derived content: preview, `activity_at`, FTS text and tool
    /// rows. Re-reads and re-tokenizes each changed transcript in full, so only
    /// search and browse — which read those columns — ask for it.
    Full,
}

/// Last completed sync per scope, so a cheap metadata sync cannot satisfy the
/// freshness window of a reader that needs content indexed.
static LAST_META_SYNC: Mutex<Option<SyncStamp>> = Mutex::new(None);

/// Runs the incremental sync unless one of at least `scope` finished within
/// [`SYNC_INTERVAL`].
///
/// The duration is logged because this is the one corpus-sized step on an
/// otherwise indexed read path: when a caller (the Mini App, the TUI) stalls,
/// this line is what says whether it was waiting on the index.
fn sync_if_stale(conn: &Connection, scope: SyncScope) -> Result<()> {
    // Observe-only reads take the index as it is: no sync, no write.
    if crate::observe::active() {
        return Ok(());
    }
    let slot = match scope {
        SyncScope::Meta => &LAST_META_SYNC,
        SyncScope::Full => &LAST_SYNC,
    };
    {
        let last = slot.lock().unwrap_or_else(PoisonError::into_inner);
        if last
            .as_ref()
            .is_some_and(|(key, at)| *key == conn_key(conn) && at.elapsed() < SYNC_INTERVAL)
        {
            return Ok(());
        }
    }

    let started = Instant::now();
    let summary = sync_scoped(conn, scope)?;
    let elapsed = started.elapsed();
    let elapsed_ms = elapsed.as_millis();
    if elapsed >= SLOW_SYNC {
        tracing::info!(
            elapsed_ms,
            scope = ?scope,
            files = summary.files_enumerated,
            read = summary.metas_read,
            content = summary.contents_indexed,
            "Slow thread index sync on a read path"
        );
    } else {
        tracing::debug!(
            elapsed_ms,
            scope = ?scope,
            files = summary.files_enumerated,
            read = summary.metas_read,
            content = summary.contents_indexed,
            "Thread index sync"
        );
    }

    Ok(())
}

/// Counters from one incremental `threads.sqlite` sync.
///
/// `files_enumerated` counts cheap directory stats; `metas_read` counts the
/// expensive canonical JSONL opens (meta line + full event parse) for
/// new/changed threads.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct ThreadCacheSyncSummary {
    pub files_enumerated: usize,
    pub metas_read: usize,
    pub rows_upserted: usize,
    pub rows_removed: usize,
    /// Threads whose derived content (preview, `activity_at`, FTS, tool rows)
    /// was rebuilt. Only a full-scope sync does this work.
    pub contents_indexed: usize,
}

/// Returns the `threads.sqlite` path.
#[must_use]
pub fn db_path() -> PathBuf {
    config::paths::zdx_home()
        .join("cache")
        .join("threads.sqlite")
}

/// Syncs the thread index and nothing else.
///
/// Deliberately excludes transcript export and the memory index: this runs on
/// install so a `SCHEMA_VERSION` bump rebuilds here rather than inside the first
/// request after a restart, and pulling in the other corpora would defeat that
/// by costing seconds when there is nothing to do.
///
/// # Errors
/// Returns an error when the cache cannot be opened or synced.
pub fn reindex() -> Result<ThreadCacheSyncSummary> {
    with_conn(|conn| {
        let summary = sync(conn).context("sync native thread metadata cache")?;
        // Fold the WAL back into the database. A rebuild writes the whole cache
        // in one transaction, and an unchecked WAL reached 464MB on a
        // 13.6k-thread store — enough that opening a fresh connection cost
        // ~3.8s before reading a single row, which every CLI invocation and
        // every bot restart pays. Best-effort: a live reader makes this busy,
        // and the next run will checkpoint instead.
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
        Ok(summary)
    })
}

/// Opens (creating/rebuilding as needed) the thread index and syncs it
/// incrementally, then exports transcripts selected by dirty state.
///
/// # Errors
/// Returns an error when the cache cannot be opened or synced.
pub fn sync_and_export(
    force: bool,
) -> Result<(ThreadCacheSyncSummary, thread_export::ThreadExportSummary)> {
    with_conn(|conn| {
        let sync = sync(conn).context("sync native thread metadata cache")?;
        let export =
            export_threads_from_cache(conn, force).context("export changed thread transcripts")?;
        Ok((sync, export))
    })
}

/// Column list backing [`summary_from_row`]; the two must stay in step.
const SUMMARY_COLUMNS: &str = "thread_id, mtime_ns, title, root_path, handoff_from, \
     origin_kind, parent_thread_id, subagent_name, alias_to, worker_topic";

/// SQL form of the canonical worker rule
/// ([`crate::core::thread_persistence::is_worker_lineage`]): top-level thread
/// with a recorded parent.
pub(crate) const WORKER_SQL: &str = "origin_kind IS NULL AND parent_thread_id IS NOT NULL";

/// Maps a [`SUMMARY_COLUMNS`] row onto a [`ThreadSummary`].
fn summary_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ThreadSummary> {
    Ok(ThreadSummary {
        id: row.get(0)?,
        modified: system_time_from_nanos(row.get(1)?),
        title: row.get(2)?,
        root_path: row.get(3)?,
        handoff_from: row.get(4)?,
        origin_kind: row.get(5)?,
        parent_thread_id: row.get(6)?,
        subagent_name: row.get(7)?,
        alias_to: row.get(8)?,
        worker_topic: row.get::<_, i64>(9)? != 0,
    })
}

/// Returns top-level thread summaries from the cache, newest first.
///
/// Syncs incrementally first so results reflect on-disk reality; unchanged
/// threads are answered from the cache without opening their JSONL files.
///
/// # Errors
/// Returns an error when the cache cannot be opened, synced, or read.
pub fn list_threads_cached() -> Result<Vec<ThreadSummary>> {
    with_conn(|conn| {
        sync_if_stale(conn, SyncScope::Meta)?;
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT {SUMMARY_COLUMNS} FROM thread_meta WHERE origin_kind IS NULL
             ORDER BY mtime_ns DESC, thread_id ASC"
        ))?;
        let rows = stmt.query_map([], summary_from_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    })
}

/// Returns every thread summary from the cache including child runs
/// (subagents/helpers), newest first.
///
/// The cached counterpart of `thread_persistence::list_all_threads`, which
/// opens every thread file to read one meta line each.
///
/// # Errors
/// Returns an error when the cache cannot be opened, synced, or read.
pub fn list_all_threads_cached() -> Result<Vec<ThreadSummary>> {
    with_conn(|conn| {
        sync_if_stale(conn, SyncScope::Meta)?;
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT {SUMMARY_COLUMNS} FROM thread_meta
             ORDER BY mtime_ns DESC, thread_id ASC"
        ))?;
        let rows = stmt.query_map([], summary_from_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    })
}

/// Returns the child runs spawned by `parent_id`, newest first.
///
/// Answers the `zdx threads show` lineage footer from an indexed lookup rather
/// than filtering a full-corpus listing.
///
/// # Errors
/// Returns an error when the cache cannot be opened, synced, or read.
pub fn child_runs_cached(parent_id: &str) -> Result<Vec<ThreadSummary>> {
    with_conn(|conn| {
        sync_if_stale(conn, SyncScope::Meta)?;
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT {SUMMARY_COLUMNS} FROM thread_meta WHERE parent_thread_id = ?1
             ORDER BY mtime_ns DESC, thread_id ASC"
        ))?;
        let rows = stmt.query_map([parent_id], summary_from_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    })
}

/// Returns the threads handed off from `source_id` (their `handoff_from`),
/// newest first, from the index as it is: no sync, so it costs one indexed
/// lookup on a turn's path. The write that records a handoff indexes it
/// ([`index_thread_meta_now`]); other changes arrive with the next sync.
///
/// # Errors
/// Returns an error when the cache cannot be opened or read.
pub fn handoff_children_indexed(source_id: &str) -> Result<Vec<ThreadSummary>> {
    with_conn(|conn| {
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT {SUMMARY_COLUMNS} FROM thread_meta WHERE handoff_from = ?1
             ORDER BY mtime_ns DESC, thread_id ASC"
        ))?;
        let rows = stmt.query_map([source_id], summary_from_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    })
}

/// Indexes one thread's metadata now, from its file, without a sync: for a
/// write that a later no-sync read relies on ([`handoff_children_indexed`]).
/// Its content is indexed by the next full sync, as for any changed thread.
/// Observe-only mode writes nothing.
///
/// # Errors
/// Returns an error when the file or the cache cannot be read or written.
pub fn index_thread_meta_now(id: &str) -> Result<()> {
    if crate::observe::active() {
        return Ok(());
    }
    let path = config::paths::threads_dir().join(format!("{id}.jsonl"));
    let md = fs::metadata(&path).with_context(|| format!("stat {}", path.display()))?;
    let file = thread_persistence::ThreadFileMeta {
        id: id.to_string(),
        modified: md.modified().ok(),
        size: md.len(),
        path,
    };
    with_conn(|conn| {
        // An index that was never synced has no schema version yet and is
        // rebuilt on its next open: build it now instead (once).
        if read_meta(conn, "schema_version")?.is_none() {
            return sync_scoped(conn, SyncScope::Meta).map(|_| ());
        }
        let size = i64::try_from(file.size).unwrap_or(i64::MAX);
        index_thread_metadata(conn, &file, mtime_nanos(file.modified), size)
    })
}

/// Counts worker children for each of `parent_ids`, in one indexed query.
///
/// Scoped to the ids handed in — the caller passes the page it is about to
/// render, so this stays a bounded lookup over `idx_thread_meta_parent` rather
/// than a corpus scan. Parents with no workers are absent from the map.
///
/// Only children with `origin_kind IS NULL` count: subagent and helper runs
/// share the same `parent_thread_id` link but are not workers.
///
/// # Errors
/// Returns an error when the cache cannot be opened, synced, or read.
pub fn worker_counts_for_parents(parent_ids: &[&str]) -> Result<HashMap<String, usize>> {
    if parent_ids.is_empty() {
        return Ok(HashMap::new());
    }
    with_conn(|conn| {
        sync_if_stale(conn, SyncScope::Meta)?;
        let placeholders = std::iter::repeat_n("?", parent_ids.len())
            .collect::<Vec<_>>()
            .join(",");
        let mut stmt = conn.prepare(&format!(
            "SELECT parent_thread_id, COUNT(*) FROM thread_meta
             WHERE {WORKER_SQL} AND parent_thread_id IN ({placeholders})
             GROUP BY parent_thread_id"
        ))?;
        let rows = stmt.query_map(rusqlite::params_from_iter(parent_ids), |row| {
            let count: i64 = row.get(1)?;
            Ok((
                row.get::<_, String>(0)?,
                usize::try_from(count).unwrap_or(0),
            ))
        })?;
        rows.collect::<rusqlite::Result<HashMap<_, _>>>()
            .map_err(Into::into)
    })
}

/// Returns one thread summary by ID from the cache.
///
/// # Errors
/// Returns an error when the cache cannot be opened, synced, or read.
pub fn read_summary_cached(id: &str) -> Result<Option<ThreadSummary>> {
    with_conn(|conn| {
        sync_if_stale(conn, SyncScope::Meta)?;
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT {SUMMARY_COLUMNS} FROM thread_meta WHERE thread_id = ?1"
        ))?;
        stmt.query_row([id], summary_from_row)
            .optional()
            .map_err(Into::into)
    })
}

/// Returns cached summaries for `ids`, keyed by thread id, in indexed lookups.
///
/// Ids the index does not know are absent from the map; callers must treat
/// them as unknown rather than guess.
///
/// # Errors
/// Returns an error when the cache cannot be opened, synced, or read.
pub fn summaries_for_ids(ids: &[&str]) -> Result<HashMap<String, ThreadSummary>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    with_conn(|conn| {
        sync_if_stale(conn, SyncScope::Meta)?;
        let mut out = HashMap::with_capacity(ids.len());
        // Below SQLite's default host-parameter limit.
        for chunk in ids.chunks(500) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let mut stmt = conn.prepare(&format!(
                "SELECT {SUMMARY_COLUMNS} FROM thread_meta WHERE thread_id IN ({placeholders})"
            ))?;
            let rows = stmt.query_map(params_from_iter(chunk), summary_from_row)?;
            for row in rows {
                let summary = row?;
                out.insert(summary.id.clone(), summary);
            }
        }
        Ok(out)
    })
}

/// Resolves the mirror topic thread that mirrors `worker_thread_id`.
///
/// Replaces a full-corpus `list_worker_topics()` scan with one indexed lookup
/// against the partial index on `alias_to WHERE worker_topic = 1`.
///
/// # Errors
/// Returns an error when the cache cannot be opened, synced, or read.
pub fn mirror_thread_id_for_worker(worker_thread_id: &str) -> Result<Option<String>> {
    with_conn(|conn| {
        sync_if_stale(conn, SyncScope::Meta)?;
        let mut stmt = conn.prepare_cached(
            "SELECT thread_id FROM thread_meta
             WHERE worker_topic = 1 AND alias_to = ?1
             ORDER BY mtime_ns DESC LIMIT 1",
        )?;
        stmt.query_row([worker_thread_id], |row| row.get(0))
            .optional()
            .map_err(Into::into)
    })
}

/// One thread file's identity and change token, as recorded by the index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexedThreadFile {
    pub id: String,
    pub mtime_ns: i64,
    pub size: i64,
}

/// Returns every known thread file with its `(mtime_ns, size)` change token,
/// answered from `threads.sqlite` after a metadata sync.
///
/// This exists so a second derived cache does not have to `stat()` the whole
/// corpus just to learn what changed. The index already walks the directory
/// once per [`SYNC_INTERVAL`] and stores exactly this; re-deriving it costs
/// ~18k syscalls for information already sitting in a table.
///
/// The tokens are byte-identical to what a caller would compute itself: both
/// sides read `ThreadFileMeta` through [`mtime_nanos`], so a consumer can
/// compare them against its own stored tokens directly.
///
/// # Errors
/// Returns an error when the cache cannot be opened, synced, or read.
pub fn indexed_thread_files() -> Result<Vec<IndexedThreadFile>> {
    with_conn(|conn| {
        sync_if_stale(conn, SyncScope::Meta)?;
        let mut stmt = conn.prepare_cached("SELECT thread_id, mtime_ns, size FROM thread_meta")?;
        let rows = stmt.query_map([], |row| {
            Ok(IndexedThreadFile {
                id: row.get(0)?,
                mtime_ns: row.get(1)?,
                size: row.get(2)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    })
}

/// Returns at most `limit` top-level thread summaries from the cache, newest
/// first.
///
/// Ordering and the limit are both applied in SQL, so a browse view never
/// materializes the whole corpus to show one page. Syncs incrementally first,
/// like [`list_threads_cached`].
///
/// # Errors
/// Returns an error when the cache cannot be opened, synced, or read.
pub fn list_recent_threads_cached(limit: usize) -> Result<Vec<ThreadSummary>> {
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    with_conn(|conn| {
        sync_if_stale(conn, SyncScope::Meta)?;
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT {SUMMARY_COLUMNS} FROM thread_meta WHERE origin_kind IS NULL
             ORDER BY mtime_ns DESC, thread_id ASC LIMIT ?1"
        ))?;
        let rows = stmt.query_map([limit], summary_from_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    })
}

/// Returns at most `limit` orchestrator worker threads, newest first.
///
/// Workers are identified by [`WORKER_SQL`], the SQL form of
/// [`ThreadSummary::is_worker`]; filtering, ordering, and the limit all run in
/// SQL.
///
/// # Errors
/// Returns an error when the cache cannot be opened, synced, or read.
pub fn list_recent_workers_cached(limit: usize) -> Result<Vec<ThreadSummary>> {
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    with_conn(|conn| {
        sync_if_stale(conn, SyncScope::Meta)?;
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT {SUMMARY_COLUMNS} FROM thread_meta WHERE {WORKER_SQL}
             ORDER BY mtime_ns DESC, thread_id ASC LIMIT ?1"
        ))?;
        let rows = stmt.query_map([limit], summary_from_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    })
}

/// Indexed context readings for a page of threads, by requested id: the
/// thread's own reading, or for a thread with `alias_to` the reading of the
/// thread it aliases (as `thread_context` follows one hop). Ids with no
/// reading are absent. One indexed lookup for the page, no file reads, and
/// no sync: callers list the page right before, which synced.
///
/// # Errors
/// Returns an error when the cache cannot be opened or read.
pub fn context_readings_for_ids(
    ids: &[&str],
) -> Result<HashMap<String, thread_persistence::LatestContextUsage>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    with_conn(|conn| {
        let placeholders = vec!["?"; ids.len()].join(",");
        let mut stmt = conn.prepare(&format!(
            "SELECT m.thread_id, s.ctx_input_tokens, s.ctx_model, s.ctx_provider, s.ctx_recorded_at
             FROM thread_meta m
             JOIN thread_meta s ON s.thread_id = COALESCE(NULLIF(m.alias_to, ''), m.thread_id)
             WHERE m.thread_id IN ({placeholders}) AND s.ctx_input_tokens IS NOT NULL"
        ))?;
        let rows = stmt.query_map(rusqlite::params_from_iter(ids.iter()), |row| {
            Ok((
                row.get::<_, String>(0)?,
                thread_persistence::LatestContextUsage {
                    input_tokens: u64::try_from(row.get::<_, i64>(1)?).unwrap_or(0),
                    model: row.get(2)?,
                    provider: row.get(3)?,
                    recorded_at: row.get::<_, Option<String>>(4)?.unwrap_or_default(),
                },
            ))
        })?;
        rows.collect::<rusqlite::Result<HashMap<_, _>>>()
            .map_err(Into::into)
    })
}

/// Returns the most recently modified thread whose ID starts with `prefix`.
///
/// Ordering and the limit are applied in SQL, so this stays a single indexed
/// lookup instead of a directory scan. Syncs incrementally first, so the answer
/// can lag on-disk reality by at most [`SYNC_INTERVAL`].
///
/// # Errors
/// Returns an error when the cache cannot be opened, synced, or queried.
pub fn latest_thread_id_with_prefix(prefix: &str) -> Result<Option<String>> {
    with_conn(|conn| {
        sync_if_stale(conn, SyncScope::Meta)?;
        conn.prepare_cached(
            "SELECT thread_id FROM thread_meta
             WHERE thread_id LIKE ?1 ESCAPE '\\'
             ORDER BY mtime_ns DESC, thread_id ASC LIMIT 1",
        )?
        .query_row([format!("{}%", escape_like(prefix))], |row| row.get(0))
        .optional()
        .map_err(Into::into)
    })
}

/// Which run kinds a thread browse query returns.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ThreadKindFilter {
    /// Every thread, including subagent and helper runs.
    #[default]
    All,
    /// Threads started directly by a user (`origin_kind IS NULL`).
    TopLevel,
    /// Delegated subagent runs.
    Subagent,
    /// Internal helper runs (title, tldr, handoff, `read_thread`, ...).
    Helper,
    /// Orchestrator worker threads ([`WORKER_SQL`]).
    Worker,
}

impl ThreadKindFilter {
    /// Next filter in the cycle, for UI toggles.
    #[must_use]
    pub fn next(self) -> Self {
        match self {
            Self::All => Self::TopLevel,
            Self::TopLevel => Self::Worker,
            Self::Worker => Self::Subagent,
            Self::Subagent => Self::Helper,
            Self::Helper => Self::All,
        }
    }

    /// Short display label.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::TopLevel => "top-level",
            Self::Worker => "workers",
            Self::Subagent => "subagents",
            Self::Helper => "helpers",
        }
    }
}

/// Filters for [`browse_threads`], applied in SQL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadBrowseOptions {
    pub kind: ThreadKindFilter,
    /// Exact `root_path` match, as returned by [`browse_projects`].
    pub project: Option<String>,
    /// Free-text query over title plus user/assistant text.
    pub query: Option<String>,
    pub limit: usize,
}

impl Default for ThreadBrowseOptions {
    fn default() -> Self {
        Self {
            kind: ThreadKindFilter::default(),
            project: None,
            query: None,
            limit: 500,
        }
    }
}

/// One row of a thread browse query.
#[derive(Debug, Clone, Default)]
pub struct ThreadBrowseRow {
    pub id: String,
    pub title: Option<String>,
    pub root_path: Option<String>,
    pub origin_kind: Option<String>,
    pub subagent_name: Option<String>,
    pub parent_thread_id: Option<String>,
    pub modified: Option<SystemTime>,
    pub activity_at: Option<String>,
    pub preview: Option<String>,
}

/// Returns thread rows matching `options`, newest first.
///
/// Unlike [`list_threads_cached`] this can include child runs, so callers that
/// browse every persisted run (monitor) use it instead of the resume-oriented
/// top-level list.
///
/// # Errors
/// Returns an error when the cache cannot be opened, synced, or queried.
pub fn browse_threads(options: &ThreadBrowseOptions) -> Result<Vec<ThreadBrowseRow>> {
    with_conn(|conn| {
        sync_if_stale(conn, SyncScope::Full)?;

        let mut sql = String::from(
            "SELECT thread_id, mtime_ns, title, root_path, origin_kind,
                    subagent_name, parent_thread_id, activity_at, preview
             FROM thread_meta WHERE 1=1",
        );
        let mut sql_params: Vec<SqlValue> = Vec::new();

        match options.kind {
            ThreadKindFilter::All => {}
            ThreadKindFilter::TopLevel => sql.push_str(" AND origin_kind IS NULL"),
            ThreadKindFilter::Subagent => sql.push_str(" AND origin_kind = 'subagent'"),
            ThreadKindFilter::Helper => sql.push_str(" AND origin_kind LIKE 'helper:%'"),
            ThreadKindFilter::Worker => {
                sql.push_str(" AND ");
                sql.push_str(WORKER_SQL);
            }
        }
        if let Some(project) = options
            .project
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
        {
            sql.push_str(" AND root_path = ?");
            sql_params.push(SqlValue::Text(project.to_string()));
        }
        if let Some(query) = options
            .query
            .as_deref()
            .map(str::trim)
            .filter(|q| !q.is_empty())
        {
            let Some(fts_query) = fts_query::or_prefix_match(query) else {
                return Ok(Vec::new());
            };
            sql.push_str(" AND doc_id IN (SELECT rowid FROM thread_fts WHERE thread_fts MATCH ?)");
            sql_params.push(SqlValue::Text(fts_query));
        }
        sql.push_str(" ORDER BY mtime_ns DESC, thread_id ASC LIMIT ?");
        sql_params.push(SqlValue::Integer(
            i64::try_from(options.limit.max(1)).unwrap_or(i64::MAX),
        ));

        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(sql_params), |row| {
            Ok(ThreadBrowseRow {
                id: row.get(0)?,
                modified: system_time_from_nanos(row.get(1)?),
                title: row.get(2)?,
                root_path: row.get(3)?,
                origin_kind: row.get(4)?,
                subagent_name: row.get(5)?,
                parent_thread_id: row.get(6)?,
                activity_at: row.get(7)?,
                preview: row.get(8)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    })
}

/// Returns the distinct `root_path` values present in the cache with their
/// thread counts, most recently active first, for project filter pickers.
///
/// # Errors
/// Returns an error when the cache cannot be opened, synced, or queried.
pub fn browse_projects() -> Result<Vec<(String, usize)>> {
    with_conn(|conn| {
        sync_if_stale(conn, SyncScope::Meta)?;
        let mut stmt = conn.prepare_cached(
            "SELECT root_path, COUNT(*) FROM thread_meta
             WHERE root_path IS NOT NULL AND root_path <> ''
             GROUP BY root_path ORDER BY MAX(mtime_ns) DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                usize::try_from(row.get::<_, i64>(1)?).unwrap_or(0),
            ))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    })
}

/// Searches threads via the FTS index: relevance-ranked when a query is
/// given, newest-first otherwise. Active-thread exclusion happens before
/// limiting, date filters apply to event-derived activity, and previews come
/// from stored metadata.
///
/// # Errors
/// Returns an error when the cache cannot be opened, synced, or queried.
pub fn search_threads_indexed(options: &ThreadSearchOptions) -> Result<Vec<ThreadSearchResult>> {
    with_conn(|conn| {
        sync_if_stale(conn, SyncScope::Full)?;
        search_threads_with(conn, options)
    })
}

fn search_threads_with(
    conn: &Connection,
    options: &ThreadSearchOptions,
) -> Result<Vec<ThreadSearchResult>> {
    let normalized_query = options
        .query
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty());
    let limit = options.limit.max(1);

    let matching: Option<HashMap<String, f64>> = match normalized_query {
        Some(query) => Some(matching_thread_scores(conn, query)?),
        None => None,
    };
    if matching.as_ref().is_some_and(HashMap::is_empty) {
        return Ok(Vec::new());
    }

    let mut stmt = conn.prepare_cached(
        "SELECT thread_id, title, root_path, activity_at, preview, mtime_ns
         FROM thread_meta WHERE origin_kind IS NULL
         ORDER BY mtime_ns DESC, thread_id ASC",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, Option<String>>(3)?,
            row.get::<_, Option<String>>(4)?,
            row.get::<_, i64>(5)?,
        ))
    })?;

    let now_ns = recency::now_unix_nanos();
    let mut results: Vec<(f64, ThreadSearchResult)> = Vec::new();
    for row in rows {
        let (thread_id, title, root_path, activity_at, preview, mtime_ns) = row?;
        if options
            .exclude_thread_id
            .as_ref()
            .is_some_and(|excluded| excluded == &thread_id)
        {
            continue;
        }
        let rank = match &matching {
            Some(scores) => match scores.get(&thread_id) {
                Some(relevance) => relevance * recency::decay(mtime_ns, now_ns),
                None => continue,
            },
            // Unfiltered listing stays newest-first; the scan order already
            // encodes that, so every row carries the same rank.
            None => 0.0,
        };
        if !matches_date_filters(
            activity_at.as_deref(),
            options.date,
            options.date_start,
            options.date_end,
        ) {
            continue;
        }
        results.push((
            rank,
            ThreadSearchResult {
                thread_id,
                title,
                root_path,
                activity_at,
                preview: preview.unwrap_or_default(),
            },
        ));
    }

    // Stable sort over the mtime-ordered scan keeps recency as the tiebreaker
    // for equal relevance, including the unfiltered listing.
    results.sort_by(|a, b| b.0.total_cmp(&a.0));
    results.truncate(limit);
    Ok(results.into_iter().map(|(_, result)| result).collect())
}

/// Searches tool calls via indexed tool rows, honoring `limit` in SQL before
/// materializing results.
///
/// # Errors
/// Returns an error when the cache cannot be opened, synced, or queried.
pub fn search_thread_tools_indexed(
    options: &ThreadToolSearchOptions,
) -> Result<Vec<ThreadToolMatch>> {
    with_conn(|conn| {
        sync_if_stale(conn, SyncScope::Full)?;
        search_thread_tools_with(conn, options)
    })
}

fn search_thread_tools_with(
    conn: &Connection,
    options: &ThreadToolSearchOptions,
) -> Result<Vec<ThreadToolMatch>> {
    let mut sql = String::from(
        "SELECT t.thread_id, m.title, t.tool_use_id, t.tool_name, t.tool_ts, t.status,
                t.args_summary, t.error_code, t.error_message, t.error_details
         FROM thread_tool t JOIN thread_meta m ON m.thread_id = t.thread_id
         WHERE m.origin_kind IS NULL",
    );
    let mut sql_params: Vec<SqlValue> = Vec::new();
    if let Some(tool_name) = options
        .tool_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        sql.push_str(" AND lower(t.tool_name) = ?");
        sql_params.push(SqlValue::Text(tool_name.to_ascii_lowercase()));
    }
    if options.failed_only {
        sql.push_str(" AND t.status = 'failed'");
    }
    if let Some(date) = options.date {
        sql.push_str(" AND t.tool_date = ?");
        sql_params.push(SqlValue::Text(date.to_string()));
    }
    if let Some(start) = options.date_start {
        sql.push_str(" AND t.tool_date >= ?");
        sql_params.push(SqlValue::Text(start.to_string()));
    }
    if let Some(end) = options.date_end {
        sql.push_str(" AND t.tool_date <= ?");
        sql_params.push(SqlValue::Text(end.to_string()));
    }
    sql.push_str(" ORDER BY t.tool_ts DESC, t.thread_id ASC, t.tool_use_id ASC LIMIT ?");
    sql_params.push(SqlValue::Integer(
        i64::try_from(options.limit.max(1)).unwrap_or(i64::MAX),
    ));

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(sql_params), |row| {
        Ok(ThreadToolMatch {
            thread_id: row.get(0)?,
            title: row.get(1)?,
            tool_use_id: row.get(2)?,
            tool_name: row.get(3)?,
            tool_ts: row.get(4)?,
            status: row.get(5)?,
            args_summary: row.get(6)?,
            error_code: row.get(7)?,
            error_message: row.get(8)?,
            error_details: row.get(9)?,
        })
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

/// `(thread_id, source_modified)` pair fed to export-status computation.
pub type ThreadExportSource = (String, Option<SystemTime>);

/// Returns `(thread_id, source_modified)` pairs for top-level threads for
/// export-status computation without writing the cache, or `None` when the
/// cache is missing or from another schema version.
///
/// Unchanged files are answered from the cache; only new/changed files read
/// their canonical meta line.
///
/// # Errors
/// Returns an error when the cache or the threads directory cannot be read.
pub fn export_status_sources() -> Result<Option<Vec<ThreadExportSource>>> {
    let path = db_path();
    if !path.exists() {
        return Ok(None);
    }
    let conn = Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.execute_batch("PRAGMA busy_timeout=5000;")?;
    if read_meta(&conn, "schema_version")?.as_deref() != Some(SCHEMA_VERSION) {
        return Ok(None);
    }

    let mut cached: HashMap<String, (i64, i64, bool)> = HashMap::new();
    {
        let mut stmt =
            conn.prepare("SELECT thread_id, mtime_ns, size, origin_kind FROM thread_meta")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                (
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Option<String>>(3)?.is_none(),
                ),
            ))
        })?;
        for row in rows {
            let (thread_id, value) = row?;
            cached.insert(thread_id, value);
        }
    }

    let files = thread_persistence::list_thread_files(&config::paths::threads_dir())?;
    let mut sources = Vec::with_capacity(files.len());
    for file in &files {
        let mtime_ns = mtime_nanos(file.modified);
        let size = i64::try_from(file.size).unwrap_or(i64::MAX);
        match cached.get(&file.id) {
            Some(&(cached_mtime, cached_size, top_level))
                if cached_mtime == mtime_ns && cached_size == size =>
            {
                if top_level {
                    sources.push((file.id.clone(), file.modified));
                }
            }
            _ => {
                let thread = thread_persistence::thread_summary_from_file(file);
                if !thread.is_child_run() {
                    sources.push((thread.id, thread.modified));
                }
            }
        }
    }
    Ok(Some(sources))
}

/// Counts cached thread metadata rows for status display.
///
/// # Errors
/// Returns an error when the cache is missing or cannot be read.
pub fn meta_row_count() -> Result<usize> {
    let path = db_path();
    let conn = Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.execute_batch("PRAGMA busy_timeout=5000;")?;
    let count: i64 = conn.query_row("SELECT COUNT(*) FROM thread_meta", [], |row| row.get(0))?;
    Ok(usize::try_from(count).unwrap_or(usize::MAX))
}

/// Incrementally syncs the cache from on-disk thread files.
///
/// Every thread file is enumerated with a cheap stat. What is then read from a
/// new or `(mtime,size)`-changed thread depends on `scope`: [`SyncScope::Meta`]
/// reads one line, [`SyncScope::Full`] also re-reads and re-tokenizes the whole
/// transcript. Rows for deleted threads are removed.
fn sync_scoped(conn: &Connection, scope: SyncScope) -> Result<ThreadCacheSyncSummary> {
    let files = thread_persistence::list_thread_files(&config::paths::threads_dir())
        .context("enumerate thread files for native thread index")?;
    let mut summary = ThreadCacheSyncSummary {
        files_enumerated: files.len(),
        ..ThreadCacheSyncSummary::default()
    };

    let mut cached: HashMap<String, CachedThread> = HashMap::new();
    {
        let mut stmt = conn.prepare("SELECT thread_id, doc_id, mtime_ns, size FROM thread_meta")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                CachedThread {
                    doc_id: row.get::<_, i64>(1)?,
                    mtime_ns: row.get::<_, i64>(2)?,
                    size: row.get::<_, i64>(3)?,
                },
            ))
        })?;
        for row in rows {
            let (thread_id, token) = row?;
            cached.insert(thread_id, token);
        }
    }

    let tx = conn.unchecked_transaction()?;
    let mut seen = HashSet::with_capacity(files.len());
    for file in &files {
        seen.insert(file.id.clone());
        let mtime_ns = mtime_nanos(file.modified);
        let size = i64::try_from(file.size).unwrap_or(i64::MAX);
        let previous = cached.get(&file.id);
        if previous.is_some_and(|c| c.mtime_ns == mtime_ns && c.size == size) {
            continue;
        }
        summary.metas_read += 1;
        index_thread_metadata(&tx, file, mtime_ns, size)?;
        summary.rows_upserted += 1;
    }
    for (thread_id, entry) in cached.iter().filter(|(id, _)| !seen.contains(*id)) {
        delete_thread_rows(&tx, thread_id, entry.doc_id)?;
        summary.rows_removed += 1;
    }
    write_meta(&tx, "schema_version", SCHEMA_VERSION)?;
    tx.commit()?;

    if scope == SyncScope::Full {
        summary.contents_indexed = sync_content(conn)?;
    }

    // Recorded here, at the single point where a sync actually completes, so no
    // caller can advance one clock without the other. A full sync refreshed
    // metadata too, so it satisfies both windows; a metadata sync must never
    // advance the full one.
    let stamp = (conn_key(conn), Instant::now());
    if scope == SyncScope::Full {
        *LAST_SYNC.lock().unwrap_or_else(PoisonError::into_inner) = Some(stamp.clone());
    }
    *LAST_META_SYNC
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(stamp);
    Ok(summary)
}

/// Rebuilds derived content (preview, `activity_at`, FTS text, tool rows) for
/// every thread whose content watermark lags its metadata, and returns how many
/// were rebuilt.
///
/// Split out of the metadata pass because this is the only corpus-proportional
/// work in the index: it re-reads and re-tokenizes an entire transcript, so a
/// busy multi-megabyte thread costs ~90ms here versus ~1ms for its metadata.
/// Only search and browse read what it produces, so the read paths that need
/// just [`SUMMARY_COLUMNS`] must not pay for it.
fn sync_content(conn: &Connection) -> Result<usize> {
    let stale: Vec<(String, i64, i64, i64)> = {
        let mut stmt = conn.prepare(
            "SELECT thread_id, doc_id, mtime_ns, size FROM thread_meta
             WHERE content_mtime_ns IS NOT mtime_ns OR content_size IS NOT size",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    if stale.is_empty() {
        return Ok(0);
    }

    let tx = conn.unchecked_transaction()?;
    let mut indexed = 0usize;
    for (thread_id, doc_id, mtime_ns, size) in &stale {
        index_thread_content(&tx, thread_id, *doc_id, *mtime_ns, *size)?;
        indexed += 1;
    }
    tx.commit()?;
    Ok(indexed)
}

/// Full sync: metadata for changed threads plus any lagging content.
fn sync(conn: &Connection) -> Result<ThreadCacheSyncSummary> {
    sync_scoped(conn, SyncScope::Full)
}

/// Cached identity + change token for one indexed thread.
struct CachedThread {
    doc_id: i64,
    mtime_ns: i64,
    size: i64,
}

/// Upserts one thread's metadata columns, reading its meta line and the
/// context reading in its last 256 KiB.
///
/// Deliberately does not touch `preview`, `activity_at`, FTS or tool rows: all
/// of those need the whole transcript parsed, and no [`SUMMARY_COLUMNS`] reader
/// uses them. Leaving the content watermark alone is what marks the row for
/// [`sync_content`] to pick up later.
fn index_thread_metadata(
    conn: &Connection,
    file: &thread_persistence::ThreadFileMeta,
    mtime_ns: i64,
    size: i64,
) -> Result<()> {
    let thread = thread_persistence::thread_summary_from_file(file);
    let modified_at = thread.modified.map(format_system_time);
    let context = thread_persistence::read_latest_context_usage_at(&file.path)
        .unwrap_or_else(|error| {
            tracing::warn!(thread = %file.id, error = %format!("{error:#}"), "Thread context read failed while indexing");
            None
        });
    let (ctx_input, ctx_model, ctx_provider, ctx_recorded_at) = match context {
        Some(c) => (
            i64::try_from(c.input_tokens).ok(),
            c.model,
            c.provider,
            Some(c.recorded_at),
        ),
        None => (None, None, None, None),
    };

    conn.execute(
        "INSERT INTO thread_meta(
            thread_id, mtime_ns, size, title, root_path, handoff_from, origin_kind,
            parent_thread_id, subagent_name, modified_at, alias_to, worker_topic,
            ctx_input_tokens, ctx_model, ctx_provider, ctx_recorded_at
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
         ON CONFLICT(thread_id) DO UPDATE SET
           mtime_ns=excluded.mtime_ns, size=excluded.size, title=excluded.title,
           root_path=excluded.root_path, handoff_from=excluded.handoff_from,
           origin_kind=excluded.origin_kind, parent_thread_id=excluded.parent_thread_id,
           subagent_name=excluded.subagent_name, modified_at=excluded.modified_at,
           alias_to=excluded.alias_to, worker_topic=excluded.worker_topic,
           ctx_input_tokens=excluded.ctx_input_tokens, ctx_model=excluded.ctx_model,
           ctx_provider=excluded.ctx_provider, ctx_recorded_at=excluded.ctx_recorded_at",
        params![
            thread.id,
            mtime_ns,
            size,
            thread.title,
            thread.root_path,
            thread.handoff_from,
            thread.origin_kind,
            thread.parent_thread_id,
            thread.subagent_name,
            modified_at,
            thread.alias_to,
            thread.worker_topic,
            ctx_input,
            ctx_model,
            ctx_provider,
            ctx_recorded_at,
        ],
    )?;
    Ok(())
}

/// Rebuilds one thread's derived content and advances its content watermark.
///
/// This is the expensive half: it parses every event in the transcript, builds
/// the searchable text and preview, and replaces the thread's FTS document and
/// tool rows. `doc_id` is reused so `thread_meta.doc_id` and `thread_fts` rowids
/// stay aligned across re-indexes.
fn index_thread_content(
    conn: &Connection,
    thread_id: &str,
    doc_id: i64,
    mtime_ns: i64,
    size: i64,
) -> Result<()> {
    let title: Option<String> = conn.query_row(
        "SELECT title FROM thread_meta WHERE doc_id = ?1",
        [doc_id],
        |row| row.get(0),
    )?;
    let events = thread_persistence::load_thread_events(thread_id).unwrap_or_default();

    let activity_at = thread_persistence::latest_event_timestamp(&events)
        .map(|dt| dt.to_rfc3339_opts(SecondsFormat::Secs, true));
    let preview = preview_from_events(&events, title.as_deref());
    let text = searchable_text(&events);

    conn.execute(
        "UPDATE thread_meta SET
           activity_at = COALESCE(?2, modified_at), preview = ?3,
           content_mtime_ns = ?4, content_size = ?5
         WHERE doc_id = ?1",
        params![doc_id, activity_at, preview, mtime_ns, size],
    )?;

    conn.execute("DELETE FROM thread_fts WHERE rowid = ?1", [doc_id])?;
    conn.execute("DELETE FROM thread_tool WHERE thread_id = ?1", [thread_id])?;
    conn.execute(
        "INSERT INTO thread_fts(rowid, title, text) VALUES(?1, ?2, ?3)",
        params![doc_id, title.as_deref().unwrap_or(""), text],
    )?;

    {
        let mut insert_tool = conn.prepare_cached(
            "INSERT INTO thread_tool(
                thread_id, tool_use_id, tool_name, tool_ts, tool_date, status,
                args_summary, error_code, error_message, error_details
             ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )?;
        for row in tool_rows(&events) {
            insert_tool.execute(params![
                thread_id,
                row.tool_use_id,
                row.tool_name,
                row.tool_ts,
                row.tool_date,
                row.status,
                row.args_summary,
                row.error_code,
                row.error_message,
                row.error_details,
            ])?;
        }
    }
    Ok(())
}

fn delete_thread_rows(conn: &Connection, thread_id: &str, doc_id: i64) -> Result<()> {
    conn.execute("DELETE FROM thread_meta WHERE doc_id = ?1", [doc_id])?;
    conn.execute("DELETE FROM thread_fts WHERE rowid = ?1", [doc_id])?;
    conn.execute("DELETE FROM thread_tool WHERE thread_id = ?1", [thread_id])?;
    Ok(())
}

/// Exports transcripts for threads the index knows about.
///
/// The index supplies the candidate list (cheap and already ordered); whether
/// each one needs writing is decided from the files on disk, the same rule
/// `zdx threads export` uses. Nothing about export freshness is stored in
/// `threads.sqlite`, so wiping that cache — as a `SCHEMA_VERSION` bump does —
/// cannot invent a backlog for the memory indexer to chew through.
fn export_threads_from_cache(
    conn: &Connection,
    force: bool,
) -> Result<thread_export::ThreadExportSummary> {
    // A format bump is the only thing that forces a full pass; per-thread
    // freshness is decided by comparing the `.md` to its `.jsonl`.
    let options = thread_export::ThreadExportOptions {
        force: force || !thread_export::exports_match_current_format(),
        dry_run: false,
    };

    let candidates: Vec<(String, i64)> = {
        let mut stmt =
            conn.prepare("SELECT thread_id, mtime_ns FROM thread_meta WHERE origin_kind IS NULL")?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };

    let mut summary = thread_export::ThreadExportSummary::default();
    let mut thread_ids = HashSet::with_capacity(candidates.len());

    for (thread_id, mtime_ns) in candidates {
        let source_modified = system_time_from_nanos(mtime_ns);
        thread_ids.insert(thread_id.clone());
        match thread_export::export_one_incremental(&thread_id, source_modified, options) {
            Ok(thread_export::ExportAction::Exported) => summary.exported += 1,
            Ok(thread_export::ExportAction::Skipped) => summary.skipped += 1,
            Err(_) => summary.failed += 1,
        }
    }

    thread_export::remove_orphan_exports(&thread_ids, false, &mut summary)?;
    if summary.failed == 0 {
        thread_export::write_format_stamp();
    }
    Ok(summary)
}

/// Returns thread ids whose title or user/assistant text matches the query,
/// mapped to a positive relevance score (higher is better).
///
/// Matching is an OR of FTS token-prefix phrases, so a multi-word query
/// typically matches most of the corpus; `bm25` is what separates a thread
/// that is actually about the query from one that merely contains a common
/// word. A LIKE substring fallback over titles runs when FTS finds nothing.
fn matching_thread_scores(conn: &Connection, query: &str) -> Result<HashMap<String, f64>> {
    let words: Vec<&str> = query.split_whitespace().filter(|w| !w.is_empty()).collect();
    if words.is_empty() {
        return Ok(HashMap::new());
    }

    let Some(fts_query) = fts_query::or_prefix_match(query) else {
        return Ok(HashMap::new());
    };
    let mut scores: HashMap<String, f64> = {
        let mut stmt = conn.prepare_cached(
            "SELECT m.thread_id, -bm25(thread_fts) FROM thread_fts
             JOIN thread_meta AS m ON m.doc_id = thread_fts.rowid
             WHERE thread_fts MATCH ?1",
        )?;
        let rows = stmt.query_map([&fts_query], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?))
        });
        match rows {
            Ok(rows) => rows.collect::<rusqlite::Result<HashMap<_, _>>>()?,
            // Malformed FTS queries fall through to the LIKE path.
            Err(_) => HashMap::new(),
        }
    };

    if scores.is_empty() {
        let mut stmt = conn
            .prepare_cached("SELECT thread_id FROM thread_meta WHERE title LIKE ?1 ESCAPE '\\'")?;
        for word in &words {
            let pattern = format!("%{}%", escape_like(word));
            let rows = stmt.query_map([&pattern], |row| row.get::<_, String>(0))?;
            for row in rows {
                // Title substring hits carry no relevance signal; score by how
                // many query words a title matched.
                *scores.entry(row?).or_insert(0.0) += 1.0;
            }
        }
    }
    Ok(scores)
}

#[derive(Debug)]
struct ToolRow {
    tool_use_id: String,
    tool_name: String,
    tool_ts: Option<String>,
    tool_date: Option<String>,
    status: String,
    args_summary: String,
    error_code: Option<String>,
    error_message: Option<String>,
    error_details: Option<String>,
}

fn tool_rows(events: &[ThreadEvent]) -> Vec<ToolRow> {
    let mut pending: HashMap<String, ToolRow> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut rows = Vec::new();

    for event in events {
        match event {
            ThreadEvent::ToolUse {
                id,
                name,
                input,
                ts,
                ..
            } => {
                order.push(id.clone());
                pending.insert(
                    id.clone(),
                    ToolRow {
                        tool_use_id: id.clone(),
                        tool_name: name.clone(),
                        tool_ts: Some(ts.clone()),
                        tool_date: date_from_rfc3339(ts),
                        status: "pending".to_string(),
                        args_summary: thread_persistence::summarize_tool_args(input),
                        error_code: None,
                        error_message: None,
                        error_details: None,
                    },
                );
            }
            ThreadEvent::ToolResult {
                tool_use_id,
                output,
                ok,
                ..
            } => {
                let Some(mut row) = pending.remove(tool_use_id) else {
                    continue;
                };
                row.status = if *ok { "ok" } else { "failed" }.to_string();
                let (error_code, error_message, error_details) =
                    thread_persistence::extract_tool_error(output);
                row.error_code = error_code;
                row.error_message = error_message;
                row.error_details = error_details;
                rows.push(row);
            }
            _ => {}
        }
    }

    for id in order {
        if let Some(row) = pending.remove(&id) {
            rows.push(row);
        }
    }
    rows
}

fn searchable_text(events: &[ThreadEvent]) -> String {
    let mut text = String::new();
    for event in events {
        if let ThreadEvent::Message {
            role, text: body, ..
        } = event
            && (role == "user" || role == "assistant")
        {
            let trimmed = body.trim();
            if trimmed.is_empty() {
                continue;
            }
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(trimmed);
        }
    }
    text
}

fn preview_from_events(events: &[ThreadEvent], title: Option<&str>) -> String {
    for event in events {
        if let ThreadEvent::Message { role, text, .. } = event
            && role == "assistant"
        {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return thread_persistence::truncate_preview(trimmed);
            }
        }
    }
    title
        .map(thread_persistence::truncate_preview)
        .unwrap_or_default()
}

fn matches_date_filters(
    activity_at: Option<&str>,
    date: Option<NaiveDate>,
    date_start: Option<NaiveDate>,
    date_end: Option<NaiveDate>,
) -> bool {
    if date.is_none() && date_start.is_none() && date_end.is_none() {
        return true;
    }
    let Some(activity_date) = activity_at
        .and_then(|raw| DateTime::parse_from_rfc3339(raw).ok())
        .map(|dt| dt.with_timezone(&Utc).date_naive())
    else {
        return false;
    };
    if date.is_some_and(|date| activity_date != date) {
        return false;
    }
    if date_start.is_some_and(|start| activity_date < start) {
        return false;
    }
    if date_end.is_some_and(|end| activity_date > end) {
        return false;
    }
    true
}

fn date_from_rfc3339(raw: &str) -> Option<String> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.with_timezone(&Utc).date_naive().to_string())
}

fn open(path: &Path) -> Result<Connection> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).context("create cache directory")?;
    }
    match try_open(path) {
        Ok(conn) => Ok(conn),
        Err(err) if is_corruption(&err) => {
            remove_db_files(path);
            try_open(path).context("recreate native thread cache")
        }
        Err(err) => Err(err),
    }
}

fn try_open(path: &Path) -> Result<Connection> {
    let conn = open_configured(path)?;
    // No `integrity_check`/`quick_check` here: both scan every page, which
    // costs tens of seconds once the cache reaches a few hundred MB. The
    // schema reads below fail with a corruption code on a broken file, which
    // is what `is_corruption` recovers from.
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS cache_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
    )?;
    let conn = if read_meta(&conn, "schema_version")?.as_deref() == Some(SCHEMA_VERSION) {
        conn
    } else {
        // Replace the file rather than dropping tables: a dropped 700MB FTS
        // table leaves its pages on the freelist, so the rebuilt cache would
        // keep the old file size forever.
        drop(conn);
        remove_db_files(path);
        open_configured(path)?
    };
    conn.execute_batch(CREATE_SQL)?;
    Ok(conn)
}

/// Opens the index read-only for observe-only mode: never creates, migrates,
/// or recreates it. With no `-wal` file nobody has it open for writing, so
/// it is opened `immutable` (`SQLite` then creates no `-wal`/`-shm` files);
/// otherwise it is read through the writer's WAL. A missing index or one
/// built by another schema version is an error, not a rebuild.
fn open_observed(path: &Path) -> Result<Connection> {
    use rusqlite::OpenFlags;

    if !path.exists() {
        bail!(
            "the thread index {} is not built yet (it is built by the engine service or `zdx threads reindex`)",
            path.display()
        );
    }
    let wal = path.with_extension("sqlite-wal");
    let mode = if wal.exists() {
        "mode=ro"
    } else {
        "immutable=1"
    };
    let uri = format!("{}?{mode}", crate::observe::sqlite_uri(path));
    let conn = Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("open the thread index {} read-only", path.display()))?;
    conn.execute_batch("PRAGMA busy_timeout=5000;")?;
    let version = read_meta(&conn, "schema_version")?;
    if version.as_deref() != Some(SCHEMA_VERSION) {
        bail!(
            "the thread index {} has schema {} and this zdx reads {SCHEMA_VERSION}; it is rebuilt by the engine service or `zdx threads reindex`",
            path.display(),
            version.as_deref().unwrap_or("none")
        );
    }
    Ok(conn)
}

fn open_configured(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path)?;
    conn.execute_batch(
        "PRAGMA busy_timeout=5000; PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;",
    )?;
    Ok(conn)
}

fn remove_db_files(path: &Path) {
    let _ = fs::remove_file(path);
    let _ = fs::remove_file(path.with_extension("sqlite-wal"));
    let _ = fs::remove_file(path.with_extension("sqlite-shm"));
}

fn is_corruption(err: &anyhow::Error) -> bool {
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

fn read_meta(conn: &Connection, key: &str) -> Result<Option<String>> {
    let exists: bool = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='cache_meta'",
        [],
        |row| row.get::<_, i64>(0).map(|count| count > 0),
    )?;
    if !exists {
        return Ok(None);
    }
    conn.query_row("SELECT value FROM cache_meta WHERE key = ?1", [key], |r| {
        r.get::<_, String>(0)
    })
    .optional()
    .map_err(Into::into)
}

fn write_meta(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO cache_meta(key, value) VALUES(?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        (key, value),
    )?;
    Ok(())
}

fn escape_like(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

fn mtime_nanos(modified: Option<SystemTime>) -> i64 {
    modified
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |d| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX))
}

fn system_time_from_nanos(nanos: i64) -> Option<SystemTime> {
    if nanos <= 0 {
        return None;
    }
    u64::try_from(nanos)
        .ok()
        .map(|nanos| SystemTime::UNIX_EPOCH + Duration::from_nanos(nanos))
}

fn format_system_time(time: SystemTime) -> String {
    let datetime: DateTime<Utc> = time.into();
    datetime.to_rfc3339_opts(SecondsFormat::Secs, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::thread_persistence::ThreadSearchOptions;

    /// A metadata sync deliberately skips FTS/tool indexing, so a search that
    /// runs afterwards in the same process must still bring content up to date.
    /// If the two scopes ever shared one freshness clock, the cheap sync would
    /// satisfy the search's window and silently return no hits.
    #[test]
    fn search_indexes_content_even_after_a_metadata_sync() {
        let _home = crate::test_support::temp_zdx_home();

        let thread_id = format!("scope-split-{}", uuid::Uuid::new_v4());
        let mut thread = thread_persistence::Thread::with_id(thread_id.clone()).unwrap();
        thread
            .append(&ThreadEvent::user_message("findablesentinel token"))
            .unwrap();

        // Cheap pass: metadata lands, content intentionally does not.
        let summary = with_conn(|conn| sync_scoped(conn, SyncScope::Meta)).unwrap();
        assert_eq!(summary.contents_indexed, 0, "meta scope indexes no content");
        assert!(
            list_all_threads_cached()
                .unwrap()
                .iter()
                .any(|t| t.id == thread_id),
            "metadata sync makes the thread listable"
        );

        // The search path must not be satisfied by the metadata clock.
        let hits = search_threads_indexed(&ThreadSearchOptions {
            query: Some("findablesentinel".to_string()),
            ..Default::default()
        })
        .unwrap();
        assert!(
            hits.iter().any(|hit| hit.thread_id == thread_id),
            "search must index content that the metadata pass skipped"
        );
    }

    /// The content watermark is what carries a thread from the cheap pass to
    /// the expensive one; a row that has never been content-indexed has NULL
    /// watermarks and must compare as stale.
    #[test]
    fn a_never_indexed_row_counts_as_content_stale() {
        let _home = crate::test_support::temp_zdx_home();

        let thread_id = format!("watermark-{}", uuid::Uuid::new_v4());
        let mut thread = thread_persistence::Thread::with_id(thread_id.clone()).unwrap();
        thread.append(&ThreadEvent::user_message("body")).unwrap();

        with_conn(|conn| sync_scoped(conn, SyncScope::Meta)).unwrap();
        let stale: i64 = with_conn(|conn| {
            conn.query_row(
                "SELECT count(*) FROM thread_meta
                 WHERE thread_id = ?1
                   AND (content_mtime_ns IS NOT mtime_ns OR content_size IS NOT size)",
                [&thread_id],
                |row| row.get(0),
            )
            .map_err(Into::into)
        })
        .unwrap();
        assert_eq!(stale, 1, "NULL watermarks must select as stale");

        let indexed = with_conn(sync_content).unwrap();
        assert!(indexed >= 1, "content pass picks up the stale row");

        let still_stale: i64 = with_conn(|conn| {
            conn.query_row(
                "SELECT count(*) FROM thread_meta
                 WHERE thread_id = ?1
                   AND (content_mtime_ns IS NOT mtime_ns OR content_size IS NOT size)",
                [&thread_id],
                |row| row.get(0),
            )
            .map_err(Into::into)
        })
        .unwrap();
        assert_eq!(still_stale, 0, "content pass advances the watermark");
    }

    fn usage_event(input: u64, model: &str, provider: &str) -> ThreadEvent {
        ThreadEvent::usage(
            thread_persistence::Usage::new(input, 7, 0, 0),
            Some(model.to_string()),
            Some(provider.to_string()),
            None,
            None,
        )
    }

    /// An index built by the previous schema is replaced on open, and the
    /// rebuilt rows carry each thread's context reading: its own, the
    /// aliased thread's for an alias, none for a thread without one.
    #[test]
    fn a_schema_bump_rebuilds_rows_with_context_readings() {
        let _home = crate::test_support::temp_zdx_home();
        let path = db_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        {
            let old = Connection::open(&path).unwrap();
            old.execute_batch(
                "CREATE TABLE cache_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 INSERT INTO cache_meta VALUES ('schema_version', '6');
                 CREATE TABLE thread_meta (doc_id INTEGER PRIMARY KEY, thread_id TEXT NOT NULL UNIQUE,
                     mtime_ns INTEGER NOT NULL, size INTEGER NOT NULL);
                 INSERT INTO thread_meta VALUES (1, 'stale-row', 0, 0);",
            )
            .unwrap();
        }
        reset_cache_for_test();

        let id = |p: &str| format!("{p}-{}", uuid::Uuid::new_v4());
        let (known, none, alias) = (id("ctx-known"), id("ctx-none"), id("ctx-alias"));
        let mut thread = thread_persistence::Thread::with_id(known.clone()).unwrap();
        thread
            .append(&usage_event(900, "old-model", "example"))
            .unwrap();
        thread
            .append(&usage_event(1200, "example-model", "example"))
            .unwrap();
        thread_persistence::Thread::with_id(none.clone())
            .unwrap()
            .append(&ThreadEvent::user_message("no usage"))
            .unwrap();
        let mut mirror = thread_persistence::Thread::with_id(alias.clone()).unwrap();
        mirror.set_alias(Some(known.clone())).unwrap();

        let listed = list_recent_threads_cached(50).unwrap();
        assert!(
            listed.iter().all(|t| t.id != "stale-row"),
            "old rows are gone"
        );
        let readings = context_readings_for_ids(&[&known, &none, &alias]).unwrap();
        assert_eq!(readings.len(), 2, "{readings:?}");
        for id in [&known, &alias] {
            let r = &readings[id.as_str()];
            assert_eq!(r.input_tokens, 1200);
            assert_eq!(r.model.as_deref(), Some("example-model"));
            assert_eq!(r.provider.as_deref(), Some("example"));
        }
        assert!(
            !readings.contains_key(&none),
            "no reading is absent, not zero"
        );
    }

    /// The list's readings come from the index: a write after the last sync
    /// shows only after the next sync, never by reading the file per row.
    #[test]
    fn context_readings_come_from_the_index_not_the_file() {
        let _home = crate::test_support::temp_zdx_home();
        let thread_id = format!("ctx-indexed-{}", uuid::Uuid::new_v4());
        let mut thread = thread_persistence::Thread::with_id(thread_id.clone()).unwrap();
        thread
            .append(&usage_event(500, "example-model", "example"))
            .unwrap();
        with_conn(|conn| sync_scoped(conn, SyncScope::Meta)).unwrap();

        thread
            .append(&usage_event(800, "example-model", "example"))
            .unwrap();
        let before = context_readings_for_ids(&[&thread_id]).unwrap();
        assert_eq!(before[&thread_id].input_tokens, 500);

        with_conn(|conn| sync_scoped(conn, SyncScope::Meta)).unwrap();
        let after = context_readings_for_ids(&[&thread_id]).unwrap();
        assert_eq!(after[&thread_id].input_tokens, 800);
    }
}
