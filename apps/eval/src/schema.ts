import path from "node:path";
import type { HtmlSkill } from "./instructions";

export type ThinkingLevel = "off" | "low" | "medium" | "high" | "xhigh" | "max";

export interface ViewportConfig {
  width: number;
  height: number;
  preset?: string;
}

export interface RunTiming {
  total_ms?: number;
  ttft_ms?: number;
  tokens_in?: number;
  tokens_out?: number;
  cost_usd?: number;
}

export interface RunRating {
  score?: number;
  label?: string;
  notes?: string;
}

export interface Verdict {
  winner: string | null;
  status: "decided" | "tie" | "pending";
  summary: string;
  updated_at?: string;
  ratings: Record<string, RunRating>;
}

export interface FileRead {
  path: string;
  ranges: string[];
  outside_root?: boolean;
}

export type RunStatus = "queued" | "running" | "completed" | "failed" | "canceled";

export interface RunInput {
  name?: string;
  model: string;
  thinking?: string;
  instructions?: string;
}

export interface RequestEvidence {
  skill?: "verified" | "mismatch" | "unverified";
  skill_sha256?: string;
  system_sha256?: string;
  tools_sha256?: string;
  // The reasoning setting a captured request carried: a named level
  // (`reasoning_effort`, `reasoning.effort`, `output_config.effort`, or
  // Gemini's `thinkingConfig.thinkingLevel`), or Gemini's token budget
  // (`thinkingConfig.thinkingBudget`, which can be 0). A budget is not
  // turned into a level.
  effort?: string;
  thinking_budget?: number;
}

export interface BenchmarkRun {
  id: string;
  label: string;
  model: string;
  thinking?: string;
  fast?: boolean;
  subagent?: string;
  spec?: string;
  settings: Record<string, string | number | boolean>;
  timing: RunTiming;
  artifact_file?: string;
  output_file?: string;
  has_artifact: boolean;
  has_output: boolean;
  thread_ref?: string;
  notes?: string;
  status?: RunStatus;
  error?: string;
  provider?: string;
  started_at?: string;
  finished_at?: string;
  steps?: number;
  files_read?: FileRead[];
  search_exposed?: string[];
  read_tracking?: string;
  tool_counts?: Record<string, number>;
  bash_commands?: number;
  retries?: number;
  effort_retries?: string[];
  evidence?: RequestEvidence[];
  alias?: string;
  served_by?: string[];
  thinking_source?: string;
  trace?: Record<string, unknown>;
  config?: number;
  trial?: number;
  trials?: number;
  artifact?: Record<string, unknown>;
  files_written?: Array<{ path: string; tool?: string; in_artifact_dir?: boolean }>;
  zdx_thread?: string;
  engine_thinking?: string;
  thinking_requested?: string;
  fidelity?: string;
  cost_basis?: string;
  usage?: Record<string, number>;
  reference?: boolean;
  // The original answer: whether the input it answered was saved for the judge.
  original_input?: "saved" | "not saved";
  // Where the run was sent, as reviewed: the account-qualified model and the
  // destination without a path, query or credentials.
  route?: { model: string; destination: string; destination_id: string };
  decision_calls?: number;
}

export interface BenchmarkCaseSummary {
  id: string;
  legacy?: boolean;
  title: string;
  role: string;
  created_at?: string;
  tags: string[];
  run_count: number;
  artifact_count: number;
  verdict_status: "decided" | "tie" | "pending";
  winner_id: string | null;
  winner_label: string | null;
  models: string[];
  kind?: "experiment";
  active?: boolean;
}

// Two shapes: older restricted-reader cases carry a snapshot; native Explorer
// cases carry only the root (or none) with `mode`.
export interface ExperimentWorkspace {
  source_root: string | null;
  mode?: "root" | "empty-folder" | "trial-folder";
  snapshot_dir?: string;
  scope_hash?: string;
  file_count?: number;
  total_bytes?: number;
  ignore_source?: string;
  excluded?: Record<string, number>;
}

export interface ToolProfile {
  id: string;
  label: string;
  tools: string[];
  zdx_flags: string[];
  read_tracking: string;
  context?: string;
  backend?: string;
}

export interface BenchmarkCaseDetail extends BenchmarkCaseSummary {
  configurations?: RunInput[];
  html_skill?: HtmlSkill;
  zdx_version?: string;
  blind?: boolean;
  prompt: string;
  thread_ref?: string;
  viewport?: ViewportConfig;
  runs: BenchmarkRun[];
  verdict: Verdict;
  kind?: "experiment";
  workspace?: ExperimentWorkspace | null;
  tool_profile?: ToolProfile;
  active?: boolean;
  // Judge records stay apart from measured run facts and the personal verdict.
  judgments?: Array<Record<string, unknown>>;
  request_capture?: Record<string, unknown>;
  repeats?: number;
  judge_metrics?: Array<Record<string, unknown>>;
  preset?: string;
  task_kind?: string;
  criteria?: string;
  source?: Record<string, unknown>;
  tools?: { mode: string; names: string[] };
}

export interface LoadError {
  path: string;
  message: string;
}

export interface ParsedModelSpec {
  model: string;
  thinking?: string;
  fast?: boolean;
  subagent?: string;
}

const THINKING_LEVELS = new Set(["off", "low", "medium", "high", "xhigh", "max"]);

export function parseModelSpec(spec: string): ParsedModelSpec {
  let rest = spec.trim();
  let subagent: string | undefined;

  const plusIdx = rest.indexOf("+");
  if (plusIdx !== -1) {
    const rolePart = rest.slice(plusIdx + 1).trim();
    if (rolePart) subagent = rolePart;
    rest = rest.slice(0, plusIdx);
  }

  const suffixStart = rest.indexOf("@", rest.indexOf(":") + 1);
  const model = suffixStart < 0 ? rest : rest.slice(0, suffixStart);
  const parts = suffixStart < 0 ? [] : rest.slice(suffixStart + 1).split("@");
  let thinking: string | undefined;
  let fast: boolean | undefined;

  for (const part of parts) {
    const token = part.trim().toLowerCase();
    if (token === "fast") {
      fast = true;
    } else if (THINKING_LEVELS.has(token)) {
      thinking = token;
    }
  }

  return { model, thinking, fast, subagent };
}

export function resolveInsideDir(baseDir: string, relativePath: string): string | null {
  if (!relativePath || path.isAbsolute(relativePath)) {
    return null;
  }
  const resolvedBase = path.resolve(baseDir);
  const resolvedTarget = path.resolve(resolvedBase, relativePath);
  if (resolvedTarget === resolvedBase) {
    return null;
  }
  if (!resolvedTarget.startsWith(resolvedBase + path.sep)) {
    return null;
  }
  return resolvedTarget;
}

export function normalizeVerdict(raw: unknown, validRunIds: Set<string>): Verdict {
  if (!raw || typeof raw !== "object") {
    return {
      winner: null,
      status: "pending",
      summary: "",
      ratings: {},
    };
  }

  const obj = raw as Record<string, unknown>;
  const rawWinner = typeof obj.winner === "string" ? obj.winner.trim() : "";
  let winner: string | null = null;
  let status: "decided" | "tie" | "pending" = "pending";

  if (rawWinner === "tie") {
    winner = "tie";
    status = "tie";
  } else if (rawWinner && (validRunIds.size === 0 || validRunIds.has(rawWinner))) {
    winner = rawWinner;
    status = "decided";
  } else if (obj.status === "tie") {
    winner = "tie";
    status = "tie";
  }

  const summary = typeof obj.summary === "string" ? obj.summary : "";
  const updated_at = typeof obj.updated_at === "string" && obj.updated_at.trim()
    ? obj.updated_at.trim()
    : undefined;

  const ratings: Record<string, RunRating> = {};
  if (obj.ratings && typeof obj.ratings === "object") {
    for (const [runId, entry] of Object.entries(obj.ratings as Record<string, unknown>)) {
      if (!entry || typeof entry !== "object") continue;
      const r = entry as Record<string, unknown>;
      const rating: RunRating = {};
      if (typeof r.score === "number" && Number.isFinite(r.score)) {
        rating.score = r.score;
      }
      if (typeof r.label === "string" && r.label.trim()) {
        rating.label = r.label.trim();
      }
      if (typeof r.notes === "string" && r.notes.trim()) {
        rating.notes = r.notes.trim();
      }
      ratings[runId] = rating;
    }
  }

  return {
    winner,
    status,
    summary,
    updated_at,
    ratings,
  };
}
