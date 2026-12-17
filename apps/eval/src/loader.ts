import { createHmac, randomBytes } from "node:crypto";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import {
  type BenchmarkCaseDetail,
  type BenchmarkCaseSummary,
  type BenchmarkRun,
  type LoadError,
  type RunTiming,
  type Verdict,
  type ViewportConfig,
  normalizeVerdict,
  parseModelSpec,
  resolveInsideDir,
} from "./schema";

export interface LoadedCaseRecord {
  caseDir: string;
  caseFile: string;
  detail: BenchmarkCaseDetail;
  inlineOutputs: Map<string, string>;
}

export interface WorkspaceSnapshot {
  dataDir: string;
  casesDir: string;
  dataDirExists: boolean;
  casesDirExists: boolean;
  cases: LoadedCaseRecord[];
  errors: LoadError[];
}

const legacyKey = randomBytes(32);

export function expandHome(inputPath: string): string {
  if (inputPath === "~") return os.homedir();
  if (inputPath.startsWith("~/")) {
    return path.join(os.homedir(), inputPath.slice(2));
  }
  return path.resolve(inputPath);
}

async function pathExists(target: string): Promise<boolean> {
  try {
    await fs.access(target);
    return true;
  } catch {
    return false;
  }
}

async function findCaseFiles(casesDir: string): Promise<string[]> {
  const results: string[] = [];

  async function walk(dir: string, depth: number): Promise<void> {
    if (depth > 3) return;
    let entries;
    try {
      entries = await fs.readdir(dir, { withFileTypes: true });
    } catch {
      return;
    }

    const hasCaseJson = entries.some((entry) => entry.isFile() && entry.name === "case.json");
    if (hasCaseJson) {
      results.push(path.join(dir, "case.json"));
      return;
    }

    for (const entry of entries) {
      if (entry.isDirectory() && !entry.name.startsWith(".")) {
        await walk(path.join(dir, entry.name), depth + 1);
      }
    }
  }

  await walk(casesDir, 0);
  results.sort();
  return results;
}

function asFiniteNumber(val: unknown): number | undefined {
  return typeof val === "number" && Number.isFinite(val) ? val : undefined;
}

function normalizeTiming(raw: unknown): RunTiming {
  if (!raw || typeof raw !== "object") return {};
  const obj = raw as Record<string, unknown>;
  const timing: RunTiming = {};
  const total = asFiniteNumber(obj.total_ms) ?? asFiniteNumber(obj.duration_ms);
  if (total !== undefined) timing.total_ms = total;
  const ttft = asFiniteNumber(obj.ttft_ms);
  if (ttft !== undefined) timing.ttft_ms = ttft;
  const tokensIn = asFiniteNumber(obj.tokens_in);
  if (tokensIn !== undefined) timing.tokens_in = tokensIn;
  const tokensOut = asFiniteNumber(obj.tokens_out);
  if (tokensOut !== undefined) timing.tokens_out = tokensOut;
  const cost = asFiniteNumber(obj.cost_usd);
  if (cost !== undefined) timing.cost_usd = cost;
  return timing;
}

function normalizeSettings(raw: unknown): Record<string, string | number | boolean> {
  if (!raw || typeof raw !== "object") return {};
  const out: Record<string, string | number | boolean> = {};
  for (const [k, v] of Object.entries(raw as Record<string, unknown>)) {
    if (typeof v === "string" || typeof v === "number" || typeof v === "boolean") {
      out[k] = v;
    }
  }
  return out;
}

function normalizeViewport(raw: unknown): ViewportConfig | undefined {
  if (!raw || typeof raw !== "object") return undefined;
  const obj = raw as Record<string, unknown>;
  const width = asFiniteNumber(obj.width);
  const height = asFiniteNumber(obj.height);
  if (!width || !height || width < 200 || height < 200) return undefined;
  return {
    width: Math.round(width),
    height: Math.round(height),
    preset: typeof obj.preset === "string" ? obj.preset : undefined,
  };
}

const RUN_STATUSES = new Set(["queued", "running", "completed", "failed", "canceled"]);

function normalizeRunExecution(r: Record<string, unknown>): Partial<BenchmarkRun> {
  const out: Partial<BenchmarkRun> = {};
  if (typeof r.status === "string" && RUN_STATUSES.has(r.status)) {
    out.status = r.status as BenchmarkRun["status"];
  }
  if (typeof r.error === "string" && r.error.trim()) out.error = r.error;
  if (typeof r.provider === "string" && r.provider.trim()) out.provider = r.provider;
  if (typeof r.started_at === "string") out.started_at = r.started_at;
  if (typeof r.finished_at === "string") out.finished_at = r.finished_at;
  if (typeof r.steps === "number" && Number.isFinite(r.steps)) out.steps = r.steps;
  if (Array.isArray(r.files_read)) {
    out.files_read = r.files_read
      .filter((f): f is Record<string, unknown> => Boolean(f) && typeof f === "object")
      .filter((f) => typeof f.path === "string")
      .map((f) => ({
        path: String(f.path),
        ranges: Array.isArray(f.ranges) ? f.ranges.map(String) : [],
        ...(f.outside_root === true ? { outside_root: true } : {}),
      }));
  }
  if (r.tool_counts && typeof r.tool_counts === "object") {
    out.tool_counts = Object.fromEntries(
      Object.entries(r.tool_counts as Record<string, unknown>).filter(([, v]) => typeof v === "number"),
    ) as Record<string, number>;
  }
  if (typeof r.bash_commands === "number") out.bash_commands = r.bash_commands;
  if (typeof r.retries === "number") out.retries = r.retries;
  if (typeof r.alias === "string" && /^[A-Z]$/.test(r.alias)) out.alias = r.alias;
  if (Array.isArray(r.effort_retries)) out.effort_retries = r.effort_retries.map(String);
  if (Array.isArray(r.evidence)) out.evidence = r.evidence.filter((e) => e && typeof e === "object");
  if (Array.isArray(r.served_by)) out.served_by = r.served_by.filter((v): v is string => typeof v === "string");
  if (typeof r.thinking_source === "string") out.thinking_source = r.thinking_source;
  if (r.trace && typeof r.trace === "object") out.trace = r.trace as Record<string, unknown>;
  if (r.artifact && typeof r.artifact === "object") out.artifact = r.artifact as Record<string, unknown>;
  if (Array.isArray(r.files_written)) {
    out.files_written = r.files_written.filter((w): w is Record<string, unknown> => Boolean(w) && typeof w === "object" && typeof (w as Record<string, unknown>).path === "string") as BenchmarkRun["files_written"];
  }
  if (typeof r.zdx_thread === "string") out.zdx_thread = r.zdx_thread;
  if (typeof r.engine_thinking === "string") out.engine_thinking = r.engine_thinking;
  if (typeof r.thinking_requested === "string") out.thinking_requested = r.thinking_requested;
  if (typeof r.fidelity === "string" && ["new", "exact", "reconstructed", "edited"].includes(r.fidelity)) out.fidelity = r.fidelity;
  if (typeof r.cost_basis === "string") out.cost_basis = r.cost_basis;
  if (r.usage && typeof r.usage === "object") {
    out.usage = Object.fromEntries(Object.entries(r.usage as Record<string, unknown>).filter(([, v]) => typeof v === "number")) as Record<string, number>;
  }
  if (r.reference === true) out.reference = true;
  if (r.original_input === "saved" || r.original_input === "not saved") out.original_input = r.original_input;
  if (r.route && typeof r.route === "object") {
    const route = r.route as Record<string, unknown>;
    if (typeof route.model === "string" && typeof route.destination === "string") {
      out.route = { model: route.model, destination: route.destination, destination_id: typeof route.destination_id === "string" ? route.destination_id : "" };
    }
  }
  if (typeof r.decision_calls === "number") out.decision_calls = r.decision_calls;
  for (const k of ["config", "trial", "trials"] as const) {
    if (typeof r[k] === "number" && Number.isInteger(r[k])) out[k] = r[k] as number;
  }
  if (Array.isArray(r.search_exposed)) {
    out.search_exposed = r.search_exposed.filter((p): p is string => typeof p === "string");
  }
  if (typeof r.read_tracking === "string") out.read_tracking = r.read_tracking;
  return out;
}

function normalizeExperiment(obj: Record<string, unknown>): Partial<BenchmarkCaseDetail> {
  if (obj.kind !== "experiment") return {};
  const out: Partial<BenchmarkCaseDetail> = { kind: "experiment" };
  if (obj.blind === true) out.blind = true;
  if (typeof obj.zdx_version === "string") out.zdx_version = obj.zdx_version;
  if (Array.isArray(obj.configurations)) out.configurations = obj.configurations;
  if (obj.html_skill && typeof obj.html_skill === "object") out.html_skill = obj.html_skill as BenchmarkCaseDetail["html_skill"];
  if (obj.workspace && typeof obj.workspace === "object") {
    out.workspace = obj.workspace as BenchmarkCaseDetail["workspace"];
  } else {
    out.workspace = null;
  }
  if (typeof obj.repeats === "number" && Number.isInteger(obj.repeats)) out.repeats = obj.repeats;
  if (obj.request_capture && typeof obj.request_capture === "object") {
    out.request_capture = obj.request_capture as Record<string, unknown>;
  }
  if (obj.tool_profile && typeof obj.tool_profile === "object") {
    out.tool_profile = obj.tool_profile as BenchmarkCaseDetail["tool_profile"];
  }
  if (typeof obj.preset === "string") out.preset = obj.preset;
  if (typeof obj.task_kind === "string") out.task_kind = obj.task_kind;
  if (typeof obj.criteria === "string") out.criteria = obj.criteria;
  if (obj.source && typeof obj.source === "object") out.source = obj.source as Record<string, unknown>;
  if (obj.tools && typeof obj.tools === "object") out.tools = obj.tools as BenchmarkCaseDetail["tools"];
  out.judgments = Array.isArray(obj.judgments)
    ? (obj.judgments.filter((j) => j && typeof j === "object") as BenchmarkCaseDetail["judgments"])
    : [];
  out.judge_metrics = Array.isArray(obj.judge_metrics)
    ? (obj.judge_metrics.filter((m) => m && typeof m === "object") as BenchmarkCaseDetail["judge_metrics"])
    : [];
  return out;
}

const caseLocks = new Map<string, Promise<unknown>>();

// Serializes read-modify-write updates of one case.json within this process.
export async function updateCaseFile<T>(
  caseFile: string,
  mutate: (json: Record<string, unknown>) => T | Promise<T>,
): Promise<T> {
  const previous = caseLocks.get(caseFile) ?? Promise.resolve();
  const next = previous.catch(() => undefined).then(async () => {
    const json = JSON.parse(await fs.readFile(caseFile, "utf8")) as Record<string, unknown>;
    const result = await mutate(json);
    const tmpFile = `${caseFile}.tmp.${process.pid}.${Date.now()}.${Math.random().toString(16).slice(2)}`;
    await fs.writeFile(tmpFile, JSON.stringify(json, null, 2) + "\n", { mode: 0o600, flag: "wx" });
    await fs.rename(tmpFile, caseFile);
    return result;
  });
  caseLocks.set(caseFile, next);
  try {
    return await next;
  } finally {
    if (caseLocks.get(caseFile) === next) caseLocks.delete(caseFile);
  }
}

async function parseCaseFile(
  casesDir: string,
  caseFile: string,
): Promise<{ record?: LoadedCaseRecord; error?: LoadError }> {
  const caseDir = path.dirname(caseFile);
  let rawText: string;
  try {
    rawText = await fs.readFile(caseFile, "utf8");
  } catch (err) {
    return {
      error: {
        path: path.relative(casesDir, caseFile),
        message: `Could not read file: ${err instanceof Error ? err.message : String(err)}`,
      },
    };
  }

  let parsed: unknown;
  try {
    parsed = JSON.parse(rawText);
  } catch (err) {
    return {
      error: {
        path: path.relative(casesDir, caseFile),
        message: `Invalid JSON: ${err instanceof Error ? err.message : String(err)}`,
      },
    };
  }

  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    return {
      error: {
        path: path.relative(casesDir, caseFile),
        message: "case.json must contain a JSON object.",
      },
    };
  }

  const obj = parsed as Record<string, unknown>;
  const relDir = path.relative(casesDir, caseDir);
  const derivedId = relDir.split(path.sep).join("--");
  const id = typeof obj.id === "string" && obj.id.trim() ? obj.id.trim() : derivedId;
  const title = typeof obj.title === "string" && obj.title.trim() ? obj.title.trim() : id;
  const role = typeof obj.role === "string" && obj.role.trim() ? obj.role.trim() : "general";
  const created_at =
    typeof obj.created_at === "string" && obj.created_at.trim() ? obj.created_at.trim() : undefined;
  const tags = Array.isArray(obj.tags)
    ? obj.tags.filter((t): t is string => typeof t === "string" && t.trim().length > 0)
    : [];
  const thread_ref =
    typeof obj.thread_ref === "string" && obj.thread_ref.trim() ? obj.thread_ref.trim() : undefined;

  let prompt = typeof obj.prompt === "string" ? obj.prompt : "";
  if (!prompt && typeof obj.prompt_file === "string" && obj.prompt_file.trim()) {
    const promptPath = resolveInsideDir(caseDir, obj.prompt_file.trim());
    if (promptPath && (await pathExists(promptPath)) &&
        (await fs.realpath(promptPath)).startsWith((await fs.realpath(caseDir)) + path.sep)) {
      prompt = await fs.readFile(promptPath, "utf8");
    }
  }

  const rawRuns = Array.isArray(obj.runs) ? obj.runs : [];
  const runs: BenchmarkRun[] = [];
  const inlineOutputs = new Map<string, string>();
  const seenRunIds = new Set<string>();

  for (let i = 0; i < rawRuns.length; i += 1) {
    const item = rawRuns[i];
    if (!item || typeof item !== "object") continue;
    const r = item as Record<string, unknown>;

    const baseRunId =
      typeof r.id === "string" && r.id.trim() ? r.id.trim() : `run-${i + 1}`;
    const runId = seenRunIds.has(baseRunId) ? `${baseRunId}-${i + 1}` : baseRunId;
    seenRunIds.add(runId);

    const specStr = typeof r.spec === "string" && r.spec.trim() ? r.spec.trim() : undefined;
    const specParsed = specStr ? parseModelSpec(specStr) : undefined;

    const model =
      (typeof r.model === "string" && r.model.trim()) || specParsed?.model || "unknown";
    const thinking =
      (typeof r.thinking === "string" && r.thinking.trim()) || specParsed?.thinking;
    const fast = typeof r.fast === "boolean" ? r.fast : specParsed?.fast;
    const subagent =
      (typeof r.subagent === "string" && r.subagent.trim()) || specParsed?.subagent;
    const label =
      typeof r.label === "string" && r.label.trim() ? r.label.trim() : runId;

    const artifactRel =
      typeof r.artifact_file === "string" && r.artifact_file.trim()
        ? r.artifact_file.trim()
        : undefined;
    const artifactAbs = artifactRel ? resolveInsideDir(caseDir, artifactRel) : null;
    const has_artifact = Boolean(artifactAbs && (await pathExists(artifactAbs)));

    const outputRel =
      typeof r.output_file === "string" && r.output_file.trim()
        ? r.output_file.trim()
        : undefined;
    const outputAbs = outputRel ? resolveInsideDir(caseDir, outputRel) : null;
    const hasOutputFile = Boolean(outputAbs && (await pathExists(outputAbs)));
    const inlineOutput = typeof r.output === "string" && r.output.length > 0 ? r.output : undefined;
    if (inlineOutput !== undefined) {
      inlineOutputs.set(runId, inlineOutput);
    }

    runs.push({
      id: runId,
      label,
      model,
      thinking,
      fast,
      subagent,
      spec: specStr,
      settings: normalizeSettings(r.settings),
      timing: normalizeTiming(r.timing),
      artifact_file: has_artifact ? artifactRel : undefined,
      output_file: hasOutputFile ? outputRel : undefined,
      has_artifact,
      has_output: hasOutputFile || inlineOutput !== undefined,
      thread_ref:
        typeof r.thread_ref === "string" && r.thread_ref.trim() ? r.thread_ref.trim() : undefined,
      notes: typeof r.notes === "string" && r.notes.trim() ? r.notes.trim() : undefined,
      ...normalizeRunExecution(r),
    });
  }

  const validRunIds = new Set(runs.map((r) => r.id));
  const verdict = normalizeVerdict(obj.verdict, validRunIds);
  const winnerRun = verdict.winner && verdict.winner !== "tie"
    ? runs.find((r) => r.id === verdict.winner)
    : undefined;

  const detail: BenchmarkCaseDetail = {
    id,
    title,
    role,
    created_at,
    tags,
    run_count: runs.length,
    artifact_count: runs.filter((r) => r.has_artifact).length,
    verdict_status: verdict.status,
    winner_id: verdict.winner,
    winner_label:
      verdict.winner === "tie"
        ? "Tie"
        : winnerRun?.label ?? verdict.winner,
    models: Array.from(new Set(runs.map((r) => r.model))),
    prompt,
    thread_ref,
    viewport: normalizeViewport(obj.viewport),
    runs,
    verdict,
    ...normalizeExperiment(obj),
  };
  detail.active =
    runs.some((r) => r.status === "queued" || r.status === "running") ||
    (detail.judgments ?? []).some((j) => (j as { status?: string }).status === "running");

  return {
    record: {
      caseDir,
      caseFile,
      detail,
      inlineOutputs,
    },
  };
}

// Current cases live directly under cases/<id>. No directory walk on a poll.
export async function loadCase(dataDir: string, id: string): Promise<LoadedCaseRecord | undefined> {
  if (!/^[a-zA-Z0-9_-]+$/.test(id)) return;
  const casesDir = path.join(dataDir, "cases");
  const dir = path.join(casesDir, id);
  for (const part of [dataDir, casesDir, dir]) {
    const stat = await fs.lstat(part).catch(() => null);
    if (!stat?.isDirectory() || stat.uid !== process.getuid!()) return;
  }
  const file = path.join(dir, "case.json");
  if (!(await fs.lstat(file).catch(() => null))?.isFile()) return;
  const { record } = await parseCaseFile(casesDir, file);
  return record?.detail.id === id ? record : undefined;
}

export async function loadWorkspace(dataDir: string, legacyDir?: string): Promise<WorkspaceSnapshot> {
  const resolvedDataDir = expandHome(dataDir);
  const casesDir = path.join(resolvedDataDir, "cases");
  const dataDirExists = await pathExists(resolvedDataDir);
  const casesDirExists = await pathExists(casesDir);

  for (const dir of [resolvedDataDir, casesDir]) {
    const stat = await fs.lstat(dir).catch(() => null);
    if (stat && (!stat.isDirectory() || stat.uid !== process.getuid!())) throw new Error("Invalid case store");
  }

  const caseFiles = await findCaseFiles(casesDir);
  const cases: LoadedCaseRecord[] = [];
  const errors: LoadError[] = [];
  const seenIds = new Set<string>();

  for (const file of caseFiles) {
    const { record, error } = await parseCaseFile(casesDir, file).catch(() => ({
      record: undefined, error: { path: path.relative(casesDir, file), message: "Cannot read this case." },
    }));
    if (error) {
      errors.push(error);
      continue;
    }
    if (record) {
      if (seenIds.has(record.detail.id)) {
        errors.push({
          path: path.relative(casesDir, file),
          message: `Duplicate case id "${record.detail.id}".`,
        });
        continue;
      }
      seenIds.add(record.detail.id);
      cases.push(record);
    }
  }

  if (legacyDir) {
    const legacy = await loadWorkspace(legacyDir).catch(() => ({ cases: [], errors: [true] }));
    for (const record of legacy.cases) {
      const { detail, inlineOutputs } = record;
      detail.legacy = true;
      detail.id = `legacy-${createHmac("sha256", legacyKey).update(detail.id).digest("hex")}`;
      detail.active = false;
      for (const [index, run] of detail.runs.entries()) {
        if (/^run-\d{1,3}$/.test(run.id)) continue;
        const id = `saved-${index + 1}`;
        if (detail.verdict.winner === run.id) detail.winner_id = detail.verdict.winner = id;
        if (inlineOutputs.has(run.id)) inlineOutputs.set(id, inlineOutputs.get(run.id)!);
        run.id = id;
      }
      cases.push(record);
    }
    errors.push(...legacy.errors.map(() => ({ path: "Legacy case", message: "Cannot read this saved case." })));
  }

  // Sort newest first by created_at, then by title.
  cases.sort((a, b) => {
    const dateA = a.detail.created_at ?? "";
    const dateB = b.detail.created_at ?? "";
    if (dateA !== dateB) return dateB.localeCompare(dateA);
    return a.detail.title.localeCompare(b.detail.title);
  });

  return {
    dataDir: resolvedDataDir,
    casesDir,
    dataDirExists,
    casesDirExists,
    cases,
    errors,
  };
}

export function toCaseSummary(detail: BenchmarkCaseDetail): BenchmarkCaseSummary {
  const picked = detail.runs.find((r) => r.id === detail.verdict.winner);
  const alias = detail.blind && picked ? picked.alias : undefined;
  return {
    id: detail.id,
    legacy: detail.legacy,
    title: detail.title,
    role: detail.role,
    created_at: detail.created_at,
    tags: detail.tags,
    run_count: detail.run_count,
    artifact_count: detail.artifact_count,
    verdict_status: detail.verdict_status,
    winner_id: alias ?? detail.winner_id,
    winner_label: alias ?? detail.winner_label,
    models: detail.blind ? [] : detail.models,
    kind: detail.kind,
    active: detail.active,
  };
}

// Never send the key, run order, filenames, or partial results to a blind reviewer.
export function reviewCase(detail: BenchmarkCaseDetail) {
  if (!detail.blind) return detail;
  const summary = toCaseSummary(detail);
  const ready = (run: BenchmarkRun) => !detail.active && run.status === "completed";
  const runs = detail.runs.map((run) => ({
    id: run.alias!, label: run.alias!, trial: run.trial,
    has_artifact: ready(run) && run.has_artifact,
    has_output: ready(run) && run.has_output && detail.role !== "html-artifact-specialist",
    status: detail.active ? "queued" : run.status === "completed" ? "completed" : "unavailable",
    timing: {},
  })).sort((a, b) => a.label.localeCompare(b.label));
  const byAlias = new Map(detail.runs.map((r) => [r.id, r.alias]));
  const ratings = Object.fromEntries(Object.entries(detail.verdict.ratings ?? {})
    .map(([id, rating]) => [byAlias.get(id), rating]).filter(([alias]) => alias));
  return {
    ...summary, runs, blind: true, repeats: detail.repeats, prompt: detail.prompt,
    criteria: detail.criteria, preset: detail.preset, task_kind: detail.task_kind,
    title: summary.title, role: summary.role,
    verdict: { ...detail.verdict, winner: summary.winner_id, ratings },
  };
}

export async function readRunArtifact(
  record: LoadedCaseRecord,
  runId: string,
): Promise<string | null> {
  const run = record.detail.runs.find((r) => r.id === runId);
  if (!run?.artifact_file) return null;
  const resolved = resolveInsideDir(record.caseDir, run.artifact_file);
  if (!resolved) return null;
  // Guard against symlinks pointing outside the case directory.
  const realBase = await fs.realpath(record.caseDir);
  const realTarget = await fs.realpath(resolved);
  if (!realTarget.startsWith(realBase + path.sep)) {
    return null;
  }
  return fs.readFile(realTarget, "utf8");
}

export async function readRunOutput(
  record: LoadedCaseRecord,
  runId: string,
): Promise<string | null> {
  const run = record.detail.runs.find((r) => r.id === runId);
  if (!run) return null;
  if (run.output_file) {
    const resolved = resolveInsideDir(record.caseDir, run.output_file);
    if (!resolved) return null;
    const realBase = await fs.realpath(record.caseDir);
    const realTarget = await fs.realpath(resolved);
    if (!realTarget.startsWith(realBase + path.sep)) {
      return null;
    }
    return fs.readFile(realTarget, "utf8");
  }
  return record.inlineOutputs.get(runId) ?? null;
}

export async function saveCaseVerdict(
  record: LoadedCaseRecord,
  input: unknown,
): Promise<Verdict> {
  const validRunIds = new Set(record.detail.runs.map((r) => r.id));
  const normalized = normalizeVerdict(input, validRunIds);
  normalized.updated_at = new Date().toISOString().slice(0, 10);

  await updateCaseFile(record.caseFile, (json) => {
    json.verdict = normalized;
  });

  return normalized;
}
