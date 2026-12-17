/**
 * Response types for the zdx bot's Mini App API, served by the Go gateway
 * (apps/gateway/internal/miniapp) from the engine's views. All endpoints are
 * GET and read-only, except artifact feedback.
 */

export type Json = null | boolean | number | string | Json[] | { [k: string]: Json };

/* ---------------------------------- threads --------------------------------- */

export interface ThreadResponse {
  id: string;
  title: string;
  total_messages: number;
  /** Counted before live `tool_running` entries are appended, so this can be
   *  lower than `activity.length` while tools are in flight. */
  total_events: number;
  /** `t.me` link to the bound Telegram topic, derived from the resolved id so
   *  it is present even when the client asked for `active`. Null for TUI/CLI
   *  threads and plain DMs. */
  telegram_link: string | null;
  /** Cursor to send as `after` on the next poll; items at or above it have not
   *  been delivered yet. */
  cursor: number;
  /** True when `activity` holds only items at or after the requested `after`
   *  cursor, so it must be merged into the existing transcript. */
  partial: boolean;
  /** A reply delivery started recently and has no outcome yet; keep polling
   *  so its pending warning is replaced by the outcome. */
  delivering?: boolean;
  /** Orchestrator that owns this thread as a worker, when it has one. */
  parent_thread_id: string | null;
  /** Title of `parent_thread_id`, resolved server-side. */
  parent_title: string | null;
  /** Workers owned by this thread (live plus recovered from lineage). Gates the
   *  Workers tab without fetching the list first. */
  worker_count: number;
  /** Shared live status of a turn running on this thread in any process, or
   *  null when none runs. Keep polling while it is set. */
  run: RunStatus | null;
  activity: ThreadActivity[];
}

/**
 * Shared live status of one running turn (`zdx_engine::agent_activity::RunStatus`).
 * The ages are observations: a quiet tool or a long model stream can leave
 * `seconds_since_activity` high while the run is healthy. Never label a run
 * stuck from them.
 */
export interface RunStatus {
  /** `tool` while a call runs, else `waiting` | `thinking` | `answering` |
   *  `retrying` | `working`. */
  state: string;
  /** One display line, e.g. `bash: cargo test (+1 more)` or `waiting for model`. */
  label: string;
  started_at: string;
  turn_elapsed_secs: number | null;
  /** Seconds since the run emitted any agent event. Null for older markers. */
  seconds_since_activity: number | null;
  /** Seconds since the run's process last wrote its heartbeat. Shows the
   *  process is alive, not that the run makes progress. */
  seconds_since_heartbeat: number | null;
  running_tools: number;
  finished_tools: number;
}

export type WorkerStatus =
  | "queued"
  | "running"
  | "completed"
  | "failed"
  | "cancelled"
  | "unknown";

export interface WorkersResponse {
  workers: WorkerItem[];
}

export interface WorkerItem {
  thread_id: string;
  title: string;
  status: WorkerStatus;
  /** False when the row was recovered from persisted lineage after a restart.
   *  Those rows know the worker existed and nothing else: `status` is
   *  "unknown" and every progress field is null. Never render them as settled. */
  live: boolean;
  queue_depth: number;
  root_path: string | null;
  /** Trailing component of `root_path`, for a compact project label. */
  project: string | null;
  /** Live status of the worker's running turn, from its run marker. */
  run: RunStatus | null;
  last_error: string | null;
  /** Time since the worker thread's last write ("12m", "3h"), when known. */
  age: string | null;
  /** `t.me` link to the worker's mirror topic, when it has one. */
  telegram_link: string | null;
}

export interface ThreadListResponse {
  threads: ThreadListItem[];
}

export interface ThreadListItem {
  id: string;
  title: string;
  root_path: string | null;
  /** Trailing component of `root_path`, for a compact project label. */
  project: string | null;
  /** Time since the thread's last write ("12m", "3h", "2d"). */
  age: string | null;
  /** `t.me` link to the bound Telegram topic. Null for TUI/CLI threads and
   *  plain DMs, which have no linkable topic. */
  telegram_link: string | null;
  /** Worker counts when this thread is an orchestrator, else null. */
  workers: WorkerRollup | null;
  /** Whether this thread is an orchestrator worker. Drives the `worker` badge. */
  is_worker: boolean;
  /** Live status when a turn is running on this thread. */
  run: RunStatus | null;
}

/** `/api/threads?kind=` filter: every top-level thread, or workers only. */
export type ThreadListKind = "all" | "workers";

/** Worker counts for one orchestrator. `failed` is its own bucket on purpose:
 *  it is the state the reader has to act on, so it is never folded into
 *  `settled`. `unknown` is lineage-discovered with no live state. */
export interface WorkerRollup {
  total: number;
  running: number;
  queued: number;
  failed: number;
  settled: number;
  unknown: number;
}

export interface ActivityBase {
  /** Source-event index. Has gaps — do not use as an array index. */
  sequence: number;
  /** Preformatted local "HH:MM AM/PM", or "--:--". */
  time: string;
  /** Raw RFC3339 source timestamp. New events retain millisecond precision. */
  ts: string;
}

export interface MessageActivity extends ActivityBase {
  type: "message";
  role: string;
  speaker: "You" | "Z";
  text: string;
  phase?: string;
  /** Files this message sent. Absent when it sent nothing. */
  artifacts?: ArtifactAttachment[];
}

export type ArtifactKind = "image" | "audio" | "video" | "html" | "markdown" | "text" | "other";
export type ArtifactSource = "generated" | "sent" | "both";

/** Inline file on a transcript message. `path` is passed back as `?path=`. */
export interface ArtifactAttachment {
  name: string;
  path: string;
  mime: string;
  kind: ArtifactKind;
  size_bytes: number;
  exists: boolean;
}

/** One row of the thread Artifacts tab. */
export interface ArtifactItem extends ArtifactAttachment {
  /** Opaque id of the file in this thread (`artifact_key`): a lookup id for
   *  `Open artifact` links, not a path and not an authorization. */
  key: string;
  /** Relative to the thread artifact dir when inside it, else null. */
  rel: string | null;
  source: ArtifactSource;
  /** Transcript sequences that referenced this file; empty when never sent. */
  message_sequences: number[];
  /** RFC3339 mtime, when the file exists. */
  modified_at?: string;
}

/** `GET /api/threads/{id}/artifacts/version`: the file as it is now.
 *  `sha256` is the hash of its bytes, the version feedback names. */
export interface ArtifactVersion {
  sha256: string;
  size_bytes: number;
  modified_at: string | null;
}

export interface ArtifactsResponse {
  artifacts: ArtifactItem[];
}

/**
 * `POST /api/threads/{id}/artifacts/feedback` (`FeedbackResponse` in server.rs).
 * The request body is `FeedbackSubmissionPayload` in `lib/annotate.ts`, which
 * mirrors `zdx_engine::core::artifact_feedback::FeedbackSubmission`.
 */
/**
 * `GET /api/threads/{id}/artifacts/image` (`get_thread_artifact_image` in
 * server.rs): the canonical copy's bytes plus its identity headers.
 */
export interface ArtifactImageCopy {
  blob: Blob;
  /** SHA-256 of the original file: the artifact version. */
  sourceSha256: string;
  /** SHA-256 of the copy's bytes: the frame marks refer to. */
  canonicalSha256: string;
  width: number;
  height: number;
  /** The original's upright size; larger than the copy when it was shrunk. */
  sourceWidth: number;
  sourceHeight: number;
}

export interface ArtifactFeedbackResponse {
  /**
   * `queued`: on the chat's queue. `duplicate`: already queued earlier. The
   * queue is in memory: neither means a model has read it yet.
   */
  status: "queued" | "duplicate";
  annotations: number;
  /** Sent although the file changed after annotation. */
  stale: boolean;
}

export interface ReasoningActivity extends ActivityBase {
  type: "reasoning";
  text: string;
  redacted: boolean;
}

export interface ToolUseActivity extends ActivityBase {
  type: "tool_use";
  id: string;
  name: string;
  input: Json;
  /** Input-only view, only on a call with no result in the thread. */
  view?: ToolView;
}

export interface ToolRunningActivity extends ActivityBase {
  type: "tool_running";
  started_at: string;
  id: string;
  name: string;
  summary: string;
  input: Json;
  output_tail: string;
  /** Elapsed time while running; the duration once finished. */
  running_for: string;
  /** Set when the call finished but its round is not in the thread file yet. */
  completed_at?: string;
  ok?: boolean;
  duration_ms?: number;
  /** Display projection from the input alone (head, edit diff). */
  view: ToolView;
}

export interface ToolResultActivity extends ActivityBase {
  type: "tool_result";
  tool_use_id: string;
  ok: boolean;
  duration_ms?: number;
  started_at?: string;
  completed_at?: string;
  /** Raw result envelope, for the JSON view. */
  output: Json;
  /** Display projection of the call (`zdx_types::tool_view`). */
  view: ToolView;
}

/* Mirrors `zdx_types::tool_view`. */

export type ToolOutcome = "pending" | "ok" | "failed" | "timed_out" | "canceled";

export type ToolFactKind = "outcome" | "duration" | "detail";

export interface ToolFact {
  text: string;
  bad: boolean;
  kind: ToolFactKind;
}

export type ToolHead =
  | { kind: "shell"; cwd?: string; label?: string; command: string }
  | { kind: "path"; path: string }
  | { kind: "search"; pattern: string; scope?: string }
  | { kind: "prompt"; agent?: string; prompt: string }
  | { kind: "text"; text: string };

export type ToolBody =
  | { kind: "empty" }
  | { kind: "streams"; streams: { name: string; text: string }[] }
  | { kind: "code"; text: string; first_line: number }
  | {
      kind: "matches";
      files: { path: string; lines: { line: number; text: string; context?: boolean }[] }[];
    }
  | { kind: "paths"; entries: { path: string; dir: boolean }[] }
  | {
      kind: "diff";
      lines: { op: "add" | "del" | "ctx"; text: string }[];
      additions: number;
      deletions: number;
    }
  | { kind: "markdown"; text: string }
  | { kind: "error"; code: string; message: string; details?: string }
  | { kind: "text"; text: string };

export interface ToolView {
  outcome: ToolOutcome;
  head?: ToolHead;
  body: ToolBody;
  status: ToolFact[];
  hint?: ToolFact;
  notes: string[];
  /** Plain details too long for the status line (log paths). */
  info?: string[];
  thread_id?: string;
}

export interface UsageActivity extends ActivityBase {
  type: "usage";
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  model?: string;
  provider?: string;
  duration_ms?: number;
  ttft_ms?: number;
  started_at?: string;
  completed_at?: string;
  /** Context window of the model that served this request. */
  context_limit?: number;
}

export interface NoticeActivity extends ActivityBase {
  type: "notice";
  kind:
    | "refusal"
    | "context_window_exceeded"
    | "output_limit"
    | "output_loop"
    | "turn_failed"
    | "delivery"
    | "posted";
  message: string;
}

export interface InterruptedActivity extends ActivityBase {
  type: "interrupted";
  role: string;
  text: string;
}

export type ThreadActivity =
  | MessageActivity
  | ReasoningActivity
  | ToolUseActivity
  | ToolRunningActivity
  | ToolResultActivity
  | UsageActivity
  | NoticeActivity
  | InterruptedActivity;

export type TrajectorySpanKind = "input" | "model" | "tool";
export type TrajectoryLane = "input" | "model" | "tools";
export type TrajectoryStatus = "ok" | "failed" | "running" | "unknown";
export type TimingQuality = "exact" | "duration" | "unavailable";
export type TurnTimingQuality = "exact" | "partial" | "legacy";

export interface TrajectoryInput {
  sequence: number;
  ts: string;
  text: string;
}

/* Mirrors `zdx_engine::core::thread_trajectory::cache`. The engine derives
 * every cache fact; the Mini App only renders them. Absent fields are unknown. */

/** `reported`: the route always reports cache usage. `observed`: it may omit
 *  it, but this model reported cache tokens in this thread. `not_reported`:
 *  zeros are unknown, not misses (the route gives no cache data, or this
 *  request's read is unknown: see `read_unknown`). */
export type CacheData = "reported" | "observed" | "not_reported";
export type CacheReporting = "reads_and_writes" | "reads" | "unreliable";
export type CacheFlag =
  | "no_cache_data"
  | "read_unknown"
  | "cold_start"
  | "cache_lost"
  | "miss_after_idle"
  | "write_spike";
/** Why one request's cache read is unknown on a route that reports reads. */
export type ReadUnknown = "omitted" | "not_recorded";
export type CacheCause = "first_request" | "model_switch" | "prefix_changed" | "ttl_expired" | "ttl_unknown" | "unknown";

export interface RequestCache {
  data: CacheData;
  reporting: CacheReporting;
  /** Uncached input + cache read + cache write. */
  prompt_tokens: number;
  /** 0..1; absent without cache data. */
  hit_ratio?: number;
  /** 0..1 of the model's context window. */
  context_fill?: number;
  /** TTL the cache age is checked against: the previous request's TTL. */
  ttl_secs?: number;
  /** Explicit TTL this request asked for; absent: the route default. */
  requested_ttl_secs?: number;
  /** Span key of the previous model request in the thread. */
  previous_key?: string;
  idle_gap_ms?: number;
  cache_age_ms?: number;
  ttl_expired?: boolean;
  expected_read_tokens?: number;
  read_shortfall_tokens?: number;
  model_switch: boolean;
  prefix_key?: string;
  prefix_changed?: boolean;
  /** Set when this request's cache read is unknown; `data` is then `not_reported`. */
  read_unknown?: ReadUnknown;
  flags: CacheFlag[];
  causes: CacheCause[];
}

/** Removed reasoning items per documented reason; zero counts are omitted. */
export interface ReasoningRemovals {
  turn_boundary?: number;
  prefix_mismatch?: number;
  model_mismatch?: number;
  end_user_mismatch?: number;
  organization_mismatch?: number;
  /** A reason ZDX does not recognize. */
  other?: number;
}

/** Counts of the input items the provider reported withholding from the model. `{}`: none. */
export interface InputTransformations {
  removed_reasoning?: ReasoningRemovals;
  /** Entries whose type or action ZDX does not recognize. */
  unrecognized?: number;
}

export interface RequestCost {
  /** List price. */
  usd: number;
  cache_savings_usd: number;
  /** Extra paid for the lost read; only on `cache_lost` / `miss_after_idle`. */
  shortfall_usd?: number;
  /** Flat subscription: `usd` is list price, not spend. */
  subscription: boolean;
}

export interface CacheRollup {
  requests: number;
  reported_requests: number;
  /** Token totals over reported requests only. */
  prompt_tokens: number;
  uncached_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  unreported_prompt_tokens: number;
  hit_ratio?: number;
  flag_counts: Partial<Record<CacheFlag, number>>;
  cost_usd: number;
  /** `cost_usd` without subscription requests. */
  billed_usd: number;
  cache_savings_usd: number;
  shortfall_usd: number;
  unpriced_requests: number;
}

export interface ModelCacheSummary extends CacheRollup {
  provider?: string;
  model?: string;
  reporting: CacheReporting;
  data: CacheData;
  ttl_secs?: number;
  context_limit?: number;
  subscription: boolean;
  /** The write-spike baseline. */
  median_warm_write_tokens?: number;
}

export interface ThreadCache extends CacheRollup {
  /** One row per provider model, in first-use order. */
  models: ModelCacheSummary[];
}

export interface TrajectorySpan {
  key: string;
  kind: TrajectorySpanKind;
  lane: TrajectoryLane;
  turn: number;
  sequence: number;
  result_sequence?: number;
  tool_use_id?: string;
  label: string;
  detail: string;
  status: TrajectoryStatus;
  timing: TimingQuality;
  started_at?: string;
  completed_at?: string;
  start_ms?: number;
  end_ms?: number;
  /** Independently recorded request/tool execution duration. */
  duration_ms?: number;
  /** Width of explicit wall-clock boundaries; provisional for live spans. */
  wall_ms?: number;
  track: number;
  model?: string;
  provider?: string;
  ttft_ms?: number;
  input_tokens?: number;
  output_tokens?: number;
  cache_read_tokens?: number;
  cache_write_tokens?: number;
  live_input?: Json;
  live_output_tail?: string;
  /** Model spans only. */
  cache?: RequestCache;
  /** Model spans with a known price only. */
  cost?: RequestCost;
  /** Model spans only; absent when the response carried no report. */
  input_transformations?: InputTransformations;
  /** Model spans: what ZDX assembled for the request, per part (bytes). */
  prompt_bytes?: PromptBytes;
}

export interface TrajectoryBottleneck {
  key: string;
  kind: TrajectorySpanKind;
  turn: number;
  label: string;
  detail: string;
  status: TrajectoryStatus;
  timing: TimingQuality;
  duration_ms: number;
}

export interface TrajectoryTurn {
  index: number;
  input?: TrajectoryInput;
  spans: TrajectorySpan[];
  timing: TurnTimingQuality;
  measured: number;
  total: number;
  domain_start_ms?: number;
  domain_end_ms?: number;
  elapsed_ms?: number;
  active_wall_ms?: number;
  span_work_ms?: number;
  concurrent_work_ms?: number;
  model_tracks: number;
  tool_tracks: number;
  /** Absent when the turn has no model requests. */
  cache?: CacheRollup;
}

export interface ThreadTrajectoryReport {
  source_event_count: number;
  observed_at: string;
  turns: TrajectoryTurn[];
  bottlenecks: TrajectoryBottleneck[];
  measured: number;
  total: number;
  exact: number;
  active_wall_ms?: number;
  span_work_ms?: number;
  concurrent_work_ms?: number;
  has_unavailable: boolean;
  /** Thread cache and cost totals. Optional only for older gateway builds. */
  cache?: ThreadCache;
}

/* -------------------------------- workspaces -------------------------------- */

/** Mirrors `zdx_engine::workspace_config` as served by `GET /api/workspaces`. */
export interface WorkspacesResponse {
  workspaces: WorkspaceReport[];
}

export interface WorkspaceReport {
  root: string;
  name: string;
  /** Telegram profile names bound to this directory. */
  profiles: string[];
  /** The bot's own root. */
  current: boolean;
  overlay_path: string;
  has_overlay: boolean;
  /** The overlay is the global config file itself. */
  overlay_is_global: boolean;
  settings: WorkspaceSetting[];
  error: string | null;
}

/**
 * `workspace` = set in this workspace's own overlay; `ancestor` = inherited
 * from a parent directory's overlay.
 */
export type ConfigLayer = "default" | "global" | "workspace" | "ancestor";

export interface ConfigSource {
  layer: ConfigLayer;
  path: string | null;
  label: string;
}

export interface WorkspaceSetting {
  key: string;
  group: string;
  label: string;
  kind: "chat" | "transcription" | "speech" | "toggle" | "modes";
  /** `null` when unset: the runtime default applies. */
  value: string | null;
  /** For a `mode:<name>` value, the spec it resolves to here; `null` when the
   * mode is not configured, and for any other value. */
  resolves_to: string | null;
  source: ConfigSource;
  /** What resetting this workspace's own overlay would fall back to. */
  inherited_value: string | null;
  inherited_source: ConfigSource;
}

/* ---------------------------------- monitor --------------------------------- */

export interface MonitorResponse {
  generated_at: string;
  services: MonitorService[];
  active_agents: MonitorAgent[];
  background_processes: MonitorBackgroundProcess[];
  /** Shared job summaries (`zdx_engine::jobs::JobSummary`). */
  jobs: MonitorJob[];
  /** Set when jobs could not be listed at all (for example before `zdx jobs migrate`). */
  jobs_error: string | null;
  /** Null when the views root's config did not load in time; `config_error` says why. */
  config: MonitorConfig | null;
  config_error: string | null;
  subscriptions: MonitorSubscription[];
  /**
   * Quotas are fetched off the request path, so an empty `subscriptions` means
   * "not fetched yet" under `pending` and "none" only under `ready`/`stale`.
   */
  subscriptions_status: "ready" | "pending" | "stale";
  subscriptions_age: string | null;
}

export interface MonitorService {
  name: string;
  running: boolean;
  installed: boolean;
  pid: number | null;
  uptime: string | null;
}

export interface MonitorAgent {
  pid: number;
  thread_id: string | null;
  parent_thread_id: string | null;
  surface: string | null;
  role: string | null;
  model: string | null;
  provider: string | null;
  account: string | null;
  thinking: string | null;
  uptime: string;
  run: RunStatus;
}

export interface MonitorBackgroundProcess {
  id: string;
  pid: number;
  thread_id: string | null;
  command: string;
  uptime: string;
}

export type JobSchedule =
  | { kind: "manual" }
  | { kind: "recurring"; cron: string }
  | { kind: "once"; run_at: string };

export type JobStatus =
  | "invalid"
  | "manual"
  | "scheduled"
  | "pending"
  | "due"
  | "expired"
  | "running"
  | "interrupted"
  | "finished";

export type JobOutcome = "succeeded" | "failed" | "retrying" | "missed" | "interrupted";

export interface MonitorJobLastRun {
  run_id: string;
  // `daemon`: a run from before the scheduler was renamed.
  trigger: "manual" | "scheduler" | "daemon";
  outcome: JobOutcome;
  scheduled_for: string | null;
  finished_at: string;
  error: string | null;
  thread_id: string | null;
}

export interface MonitorJob {
  name: string;
  /** `null` when the job file is invalid; `error` says why. */
  schedule: JobSchedule | null;
  status: JobStatus;
  next_run_at: string | null;
  last_run: MonitorJobLastRun | null;
  error: string | null;
}

export interface MonitorConfigModel {
  role: string;
  model: string;
}

export interface MonitorConfig {
  /** The resolved model spec the default runs. */
  model: string;
  /** `mode:<name>` when the default is a mode selection; `null` for a spec. */
  model_mode: string | null;
  thinking: string;
  max_tokens: number | null;
  subagents_enabled: boolean;
  mode_count: number;
  helper_models: MonitorConfigModel[];
  server_enabled: boolean;
  server_port: number;
}

export interface MonitorUsageRow {
  provider: string;
  model: string | null;
  requests: number;
  tokens: number;
  cost_usd: number;
  subscription: boolean;
  estimated: boolean;
}

/** Request and token counts of some usage (`zdx_engine::core::usage_stats::UsageCounts`). */
export interface PeriodCounts {
  requests: number;
  tokens: number;
  /** Tokens without cache reads: input, output, and cache writes. */
  uncached_tokens: number;
  fresh_input_tokens: number;
  output_tokens: number;
}

export interface DailyProviderUsage extends PeriodCounts {
  provider: string;
}

/** One UTC day; a bounded window has every day, idle days at zero. */
export interface MonitorDailyUsage extends PeriodCounts {
  /** UTC day number (days since the Unix epoch). */
  day: number;
  /** Sorted by provider id; empty on an idle day. */
  by_provider: DailyProviderUsage[];
}

/** Token counts of one usage group. */
export interface UsageCounts {
  threads: number;
  tokens: number;
  requests: number;
  input: number;
  output: number;
  cache_read: number;
  cache_write: number;
}

/** Usage of one project (thread root). `project` is null when unknown. */
export interface ProjectUsage extends UsageCounts {
  project: string | null;
}

export type RunKind = "agent" | "profile" | "worker" | "subagent" | "helper" | "other" | "unknown";

/**
 * The largest single prompt of a group: one merged model request. Its
 * thread, file `line`, `day`, and `prompt_tokens` together are the locator
 * `/api/usage/request` must match in full.
 */
export interface PromptPeak {
  /** Uncached input + cache read + cache write, as the provider reported. */
  prompt_tokens: number;
  thread_id: string;
  /** 1-based line of the request's first usage event in the thread file. */
  line: number;
  /** UTC day number; null when the request's time was not recorded. */
  day: number | null;
}

/** Usage of one run kind; `name` is the profile, subagent, or helper name. */
export interface RunUsage extends UsageCounts {
  kind: RunKind;
  name: string | null;
  /** Prompt input of all its requests: uncached input + cache read + write. */
  prompt_tokens: number;
  /** Its largest single prompt; null when no request had prompt tokens. */
  peak: PromptPeak | null;
}

/** The run-kind split of one UTC day of the window. */
export interface DailyRunUsage {
  day: number;
  by_run: RunUsage[];
}

/**
 * UTF-8 byte sizes of what ZDX assembled for one request, per part
 * (`zdx_types::PromptBytes`). Zero parts are left out. Bytes, not tokens.
 */
export interface PromptBytes {
  system?: number;
  tools?: number;
  runtime?: number;
  messages?: number;
  tool_results?: number;
  reasoning?: number;
  helper_rules?: number;
  helper_goal?: number;
  helper_transcript?: number;
  helper_capabilities?: number;
  /** Images, counted (not sized). */
  images?: number;
}

/**
 * `GET /api/usage/request?thread_id=&line=&prompt_tokens=[&day=]`: one model
 * request's prompt facts (`zdx_engine::core::usage_request`). Identifiers and
 * numbers only: no title, text, or paths.
 */
export interface UsageRequestDetail {
  thread_id: string;
  /** The locator's line and day, echoed back. */
  line: number;
  day: number | null;
  /** The request's trajectory model span `sequence` (Trajectory links use it). */
  sequence: number;
  span_key: string;
  turn: number;
  label: string;
  model: string | null;
  provider: string | null;
  started_at: string | null;
  prompt_tokens: number;
  input_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  output_tokens: number;
  cache_data: CacheData;
  read_unknown?: ReadUnknown;
  context_fill?: number;
  previous?: {
    sequence: number;
    span_key: string;
    prompt_tokens: number;
    change_tokens: number;
    model_switch: boolean;
    prefix_changed?: boolean;
    prompt_bytes?: PromptBytes;
  };
  /** Absent for requests recorded before ZDX measured their parts. */
  prompt_bytes?: PromptBytes;
}

/**
 * `GET /api/usage?days=N`: recorded tokens in the last N days (UTC), from
 * `zdx_engine::core::usage_report`. Recorded tokens, not provider quota.
 */
export interface UsageResponse {
  days: number;
  requests: number;
  tokens: number;
  input: number;
  output: number;
  cache_read: number;
  cache_write: number;
  billed_usd: number;
  subscription_tokens: number;
  unknown_pricing_rows: number;
  threads_scanned: number;
  by_provider: MonitorUsageRow[];
  by_model: MonitorUsageRow[];
  daily: MonitorDailyUsage[];
  /** The same number of days just before the window. */
  previous: PeriodCounts | null;
  /** Sorted by tokens, descending. */
  by_project: ProjectUsage[];
  /** Sorted by tokens, descending. */
  by_run: RunUsage[];
  /** `by_run` for each day of the window that has usage, ascending. */
  by_run_daily: DailyRunUsage[];
  /** Threads with usage that the thread index does not know. */
  unindexed_threads: number;
  /**
   * Set when the root's config did not load in time: usage without a recorded
   * model is then unattributed (provider `""`).
   */
  config_error: string | null;
}

export interface MonitorQuotaWindow {
  label: string;
  used_percent: number;
  resets_at: string | null;
  scope: string | null;
}

export interface MonitorSubscription {
  provider: string;
  name: string;
  plan: string | null;
  windows: MonitorQuotaWindow[];
  error: string | null;
}

/* ------------------------------------ git ----------------------------------- */

export type GitFileKind = "staged" | "unstaged" | "untracked" | "commit" | "all";

/** Files touched by a history scope (`all` or one commit). */
export interface GitScopeResponse {
  scope: "all" | "commit";
  /** Resolved base revision for `all`, or the commit itself. */
  base: string | null;
  /** For `all`: the main branch the base was taken from (`master`,
   *  `origin/main`). Null for commits, or when no main branch was found. */
  base_ref: string | null;
  /** For `all`: commits on this branch since the base. */
  ahead: number;
  files: GitFile[];
  /** Subset of `files` that are untracked — request those diffs with
   *  `kind=untracked`, since they are not part of any diff. */
  untracked: string[];
}

export interface GitResponse {
  repository: GitRepository;
  worktrees: GitWorktree[];
  files: GitFiles;
  commits: GitCommit[];
}

export interface GitRepository {
  name: string;
  root: string;
  source: "thread" | "bot_root";
  thread_id: string | null;
  branch: string;
  head: string | null;
  upstream: string | null;
  ahead: number;
  behind: number;
  detached: boolean;
  clean: boolean;
}

export interface GitFile {
  path: string;
  status: string;
  original_path?: string;
}

export interface GitFiles {
  staged: GitFile[];
  unstaged: GitFile[];
  untracked: GitFile[];
}

export interface GitWorktree {
  path: string;
  head: string | null;
  branch: string | null;
  current: boolean;
  flags: Array<"detached" | "bare" | "locked" | "prunable">;
}

export interface GitCommit {
  hash: string;
  short_hash: string;
  author: string;
  authored_at: string;
  relative_time: string;
  refs: string;
  subject: string;
}

export interface GitDiffResponse {
  path: string;
  kind: GitFileKind;
  content: string;
  bytes: number;
  lines: number;
  truncated: boolean;
  limit_bytes: number;
}
