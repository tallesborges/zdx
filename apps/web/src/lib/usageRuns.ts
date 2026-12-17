import type { PromptBytes, PromptPeak, RunUsage, UsageRequestDetail, UsageResponse } from "./types";

/**
 * Usage dashboard helpers for the run-kind rows and a request's prompt
 * parts. Formatting and lookup only: totals, peaks, and the request facts
 * come from `/api/usage` and `/api/usage/request` (`zdx_engine` usage_report
 * and usage_request). Byte sizes are what ZDX assembled; they are never
 * turned into tokens here.
 */

export const KIND_LABELS: Record<RunUsage["kind"], string> = {
  agent: "agent",
  profile: "profile",
  worker: "worker",
  subagent: "subagent",
  helper: "helper",
  other: "other",
  unknown: "unknown",
};

export function runTitle(row: Pick<RunUsage, "kind" | "name">): string {
  if (row.name) return row.name;
  if (row.kind === "agent") return "Direct threads";
  if (row.kind === "worker") return "Workers";
  if (row.kind === "unknown") return "Not in thread index";
  return KIND_LABELS[row.kind];
}

/** Stable identity of a run row across windows and days. */
export function runKey(row: Pick<RunUsage, "kind" | "name">): string {
  return `${row.kind}:${row.name ?? ""}`;
}

/** The whole locator of a peak: two peaks name one request only when all of
 *  it matches (same-size requests differ by thread, line, or day). */
export function peakKey(peak: PromptPeak): string {
  return `${peak.thread_id}:${peak.line}:${peak.day ?? "-"}:${peak.prompt_tokens}`;
}

/** Whether `detail` is the answer for `peak`, so an answer for an earlier
 *  peak is never shown (or opened) under a newer one. */
export function detailMatches(
  detail: Pick<UsageRequestDetail, "thread_id" | "line" | "day" | "prompt_tokens">,
  peak: PromptPeak,
): boolean {
  return (
    detail.thread_id === peak.thread_id &&
    detail.line === peak.line &&
    detail.day === peak.day &&
    detail.prompt_tokens === peak.prompt_tokens
  );
}

/** The run rows of the whole window, or of one UTC day (empty when idle). */
export function runsFor(data: Pick<UsageResponse, "by_run" | "by_run_daily">, day: number | null): RunUsage[] {
  if (day === null) return data.by_run;
  return data.by_run_daily.find((d) => d.day === day)?.by_run ?? [];
}

/** Rows that had prompt input, largest input first (ties keep server order). */
export function inputRows(rows: RunUsage[]): RunUsage[] {
  return rows
    .map((row, index) => ({ row, index }))
    .filter(({ row }) => row.prompt_tokens > 0)
    .sort((a, b) => b.row.prompt_tokens - a.row.prompt_tokens || a.index - b.index)
    .map(({ row }) => row);
}

export type PartKey = Exclude<keyof PromptBytes, "images">;

export const PART_LABELS: Record<PartKey, string> = {
  system: "System + guidance",
  tools: "Tool definitions",
  runtime: "Runtime snapshot",
  messages: "Messages",
  tool_results: "Tool results",
  // Only the running turn's reasoning is measured; see the detail note.
  reasoning: "Reasoning, this turn",
  helper_rules: "Helper rules",
  helper_goal: "Caller goal",
  helper_transcript: "Target transcript",
  helper_capabilities: "Capability list",
};

const PART_ORDER = Object.keys(PART_LABELS) as PartKey[];

export interface PartRow {
  key: PartKey;
  label: string;
  bytes: number;
  /** Change from the previous request's same part; null when it has no sizes. */
  change: number | null;
}

/** Non-zero parts, largest first; with `previous`, each part's change. */
export function partRows(bytes: PromptBytes, previous?: PromptBytes | null): PartRow[] {
  return PART_ORDER.map((key) => ({
    key,
    label: PART_LABELS[key],
    bytes: bytes[key] ?? 0,
    change: previous ? (bytes[key] ?? 0) - (previous[key] ?? 0) : null,
  }))
    .filter((row) => row.bytes > 0 || (row.change !== null && row.change !== 0))
    .sort((a, b) => b.bytes - a.bytes || PART_ORDER.indexOf(a.key) - PART_ORDER.indexOf(b.key));
}

export function totalBytes(bytes: PromptBytes): number {
  return PART_ORDER.reduce((sum, key) => sum + (bytes[key] ?? 0), 0);
}

/** Decimal kilobytes and megabytes, as file sizes read. */
export function byteSize(n: number): string {
  const abs = Math.abs(n);
  if (abs >= 1_000_000) return `${(n / 1_000_000).toFixed(1)} MB`;
  if (abs >= 10_000) return `${Math.round(n / 1_000)} kB`;
  if (abs >= 1_000) return `${(n / 1_000).toFixed(1)} kB`;
  return `${n} B`;
}

/** A signed change with a real minus sign; "no change" for zero. */
export function signed(n: number, format: (n: number) => string = (v) => v.toLocaleString("en-US")): string {
  if (n === 0) return "no change";
  return `${n > 0 ? "+" : "−"}${format(Math.abs(n))}`;
}

export function contextText(fill: number | undefined): string {
  if (fill === undefined) return "unknown";
  const pct = fill * 100;
  if (pct > 0 && pct < 1) return "<1%";
  return `${Math.round(pct)}%`;
}

/** What the request detail says about its previous request. */
export function previousText(detail: Pick<UsageRequestDetail, "previous">): string {
  const previous = detail.previous;
  if (!previous) return "first request";
  return signed(previous.change_tokens);
}

/** A request that answered 404 `Request not found`: the report's locator no
 *  longer matches a request (refreshing the report gives a current one). */
export function isStaleRequest(status: number, message: string): boolean {
  return status === 404 && message === "Request not found";
}

/** Why a detail could not load, in the reader's terms. */
export function detailError(status: number, message: string): string {
  if (isStaleRequest(status, message)) {
    return "This request no longer matches the report. Refresh to load the current numbers.";
  }
  if (status === 404) return "This thread is no longer available.";
  if (status === 400) return "This request cannot be opened.";
  if (status === 503) return "This server cannot open single requests yet.";
  return message || "Could not load this request.";
}
