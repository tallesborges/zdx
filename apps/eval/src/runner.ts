import { randomBytes, randomInt } from "node:crypto";
import fs from "node:fs/promises";
import path from "node:path";
import { collectChild, modelSpec, trialEnv } from "./backend";
import { EXPLORER_EVENT_FILTER, type ExplorerBackend, type ExplorerObservation } from "./explorer";
import { collectHtmlArtifacts, threadArtifactDir, zdxHomeDir } from "./artifacts";
import { type LoadedCaseRecord, loadCase, loadWorkspace, updateCaseFile } from "./loader";
import { UNTRACED_PROVIDERS, finalizeTrace, inspectCapture, removeTraceDir, runTraceDir } from "./trace";
import { bundledSkill, digest, skillText, stageSkill, type HtmlSkill } from "./instructions";
import type { RunInput } from "./schema";
import { WorkspaceError, resolveWorkspaceRoot } from "./workspace";

// Tool list and context as verified in zdx's bundled explorer definition and
// `subagents::render_prompt`: the system prompt is the role body as a
// template, and the explorer body uses no context vars, so it carries no
// AGENTS.md, memory index, or environment block.
export const NATIVE_EXPLORER_PROFILE = {
  id: "zdx-native-explorer-v1",
  label: "native ZDX Explorer",
  tools: ["read", "grep", "glob", "bash", "web_search", "fetch_webpage", "thread_search", "read_thread"],
  zdx_flags: ["--no-thread", "--root <root>", "exec", "--subagent explorer", "-m <model>"],
  context: "explorer role prompt only (no AGENTS.md, memory index, or environment block)",
  read_tracking: "partial: read-tool calls only; bash, grep, and glob output is not counted",
};

export const NATIVE_HTML_PROFILE = {
  id: "zdx-native-html-artifact-specialist-v1",
  label: "native ZDX html-artifact-specialist",
  tools: ["read", "write", "edit", "glob", "grep", "bash", "read_thread", "thread_search", "memory_search", "web_search", "fetch_webpage", "ask_media"],
  zdx_flags: ["--thread zbench-<case>-<run>", "--root <root>", "exec", "--subagent html-artifact-specialist", "-m <model>"],
  context: "Built-in: project instructions, safety rules, html-artifacts skill, design guidance and diagram guide. Custom roles can differ.",
  read_tracking: "partial: read-tool calls only; bash, grep, and glob output is not counted",
};

export const SUPPORTED_ROLES = ["explorer", "html-artifact-specialist"] as const;
export type SupportedRole = (typeof SUPPORTED_ROLES)[number];

export function zbenchThreadId(caseId: string, runId: string): string {
  return `zbench-${caseId}-${runId}`.replace(/[^A-Za-z0-9._-]/g, "-").slice(0, 120);
}

export const RUN_LIMITS = {
  maxRuns: 4,
  maxRepeats: 4,
  // Runs at once per experiment (at most one per model); the rest wait.
  concurrency: 4,
  maxPromptChars: 100_000,
};

const THINKING_LEVELS = new Set(["", "off", "low", "medium", "high", "xhigh", "max"]);

export interface ModelInfo {
  id: string;
  display_name: string;
  provider: string;
  reasoning?: boolean;
}

export interface ModelCatalog {
  list(): Promise<ModelInfo[]>;
}

export class ZdxModelCatalog implements ModelCatalog {
  private bin: string;
  private cache: { at: number; models: ModelInfo[] } | null = null;

  constructor(bin = process.env.ZDX_BIN!) {
    this.bin = bin;
  }

  async list(): Promise<ModelInfo[]> {
    if (this.cache && Date.now() - this.cache.at < 5 * 60_000) return this.cache.models;
    const proc = Bun.spawn({ cmd: [this.bin, "models", "list", "--json"], stdout: "pipe", stderr: "ignore" });
    const [text, , code] = await collectChild(proc);
    if (code !== 0) throw new Error(`zdx models list failed (exit ${code}).`);
    const raw = JSON.parse(text) as Array<Record<string, unknown>>;
    const models = raw
      .filter((m) => typeof m.id === "string")
      .map((m) => ({
        id: String(m.id),
        display_name: typeof m.display_name === "string" ? m.display_name : String(m.id),
        provider: typeof m.provider === "string" ? m.provider : String(m.id).split(":")[0],
        reasoning: typeof m.reasoning === "boolean" ? m.reasoning : undefined,
      }));
    this.cache = { at: Date.now(), models };
    return models;
  }
}

export interface ExperimentInput {
  title?: string;
  prompt: string;
  root: string | null;
  runs: RunInput[];
  confirm: boolean;
  capture_requests?: boolean;
  repeats?: number;
  role?: string;
  skill_hash?: string;
  skill_case?: string;
  blind?: boolean;
}

function blindAliases(count: number, repeats: number) {
  const aliases: string[] = [];
  for (let t = 0; t < repeats; t++) {
    const letters = Array.from({ length: count }, (_, i) => String.fromCharCode(65 + count * t + i));
    for (let i = 0; i < count; i++) aliases[i * repeats + t] = letters.splice(randomInt(letters.length), 1)[0];
  }
  return aliases;
}

// Runs each lane's tasks one after another; lanes run in parallel with at
// most `limit` tasks in flight overall.
async function runLanes(lanes: Array<Array<() => Promise<void>>>, limit: number): Promise<void> {
  let free = limit;
  const waiting: Array<() => void> = [];
  const acquire = () =>
    free > 0 ? (free -= 1, Promise.resolve()) : new Promise<void>((resolve) => waiting.push(resolve));
  const release = () => {
    const next = waiting.shift();
    if (next) next();
    else free += 1;
  };
  const results = await Promise.allSettled(
    lanes.map(async (lane) => {
      for (const task of lane) {
        await acquire();
        try {
          await task();
        } finally {
          release();
        }
      }
    }),
  );
  if (results.some(result => result.status === "rejected")) {
    throw new Error("Cannot save run status. Check the private store before restarting Eval.");
  }
}

function progressPatch(obs: ExplorerObservation): Record<string, unknown> {
  return {
    steps: obs.tool_calls.length,
    tool_counts: obs.tool_counts,
    files_read: obs.files_read,
    bash_commands: obs.bash_commands,
  };
}

export class ExperimentService {
  private dataDir: string;
  private legacyDir?: string;
  private legacy = new Map<string, LoadedCaseRecord>();
  private backend: ExplorerBackend;
  private catalog: ModelCatalog;
  private zdxHome?: string;
  private active = new Map<string, { controllers: AbortController[]; done: Promise<void> }>();
  private closing = false;

  constructor(opts: { dataDir: string; backend: ExplorerBackend; catalog: ModelCatalog; zdxHome?: string; legacyDir?: string }) {
    this.dataDir = path.resolve(opts.dataDir);
    this.legacyDir = opts.legacyDir;
    this.backend = opts.backend;
    this.catalog = opts.catalog;
    this.zdxHome = opts.zdxHome ?? this.zdxEnv().ZDX_EVAL_PROFILE ?? this.zdxEnv().ZDX_HOME;
  }

  get casesDir(): string {
    return path.join(this.dataDir, "cases");
  }

  // Environment zdx runs with; used to find its ZDX_HOME.
  private zdxEnv(): Record<string, string | undefined> {
    return (this.backend as { env?: Record<string, string | undefined> }).env ?? process.env;
  }

  protectedRoots() {
    return { dataDir: this.dataDir, zdxHome: this.zdxHome, legacyDir: this.legacyDir };
  }

  listModels(): Promise<ModelInfo[]> {
    return this.catalog.list();
  }

  async listCases() {
    const snapshot = await loadWorkspace(this.dataDir, this.legacyDir);
    this.legacy = new Map(snapshot.cases.filter(c => c.detail.legacy).map(c => [c.detail.id, c]));
    return snapshot;
  }

  async readCase(id: string) {
    return this.legacy.get(id) ?? loadCase(this.dataDir, id);
  }

  async htmlSkill(previous?: string) {
    if (previous) {
      const detail = (await this.readCase(previous))?.detail;
      const saved = detail?.blind ? undefined : detail?.html_skill;
      if (!saved) throw new WorkspaceError("Saved instruction baseline unavailable.", 409);
      const { header, body, charts, diagrams } = saved;
      if (saved.hash !== digest(JSON.stringify([header, body, charts, diagrams]))) {
        throw new WorkspaceError("The saved skill or references changed.", 409);
      }
      return saved;
    }
    return bundledSkill(zdxHomeDir(this.zdxEnv()));
  }

  checkRoot(input: string): Promise<string> {
    return resolveWorkspaceRoot(input, this.protectedRoots());
  }

  async create(input: ExperimentInput): Promise<{ id: string }> {
    if (input.confirm !== true) throw new WorkspaceError("Launch needs explicit confirmation.");
    const prompt = typeof input.prompt === "string" ? input.prompt.trim() : "";
    if (!prompt) throw new WorkspaceError("Prompt is empty.");
    if (prompt.length > RUN_LIMITS.maxPromptChars) throw new WorkspaceError("Prompt is too long.");
    if (!Array.isArray(input.runs) || input.runs.length < 1 || input.runs.length > RUN_LIMITS.maxRuns) {
      throw new WorkspaceError(`Choose 1 to ${RUN_LIMITS.maxRuns} configurations.`);
    }
    const role = (input.role ?? "explorer") as SupportedRole;
    if (!SUPPORTED_ROLES.includes(role)) throw new WorkspaceError(`Unsupported role: ${String(input.role)}`);
    const isHtml = role === "html-artifact-specialist";
    const repeats = input.repeats === undefined ? 1 : Number(input.repeats);
    if (!Number.isInteger(repeats) || repeats < 1 || repeats > RUN_LIMITS.maxRepeats) {
      throw new WorkspaceError(`Runs per configuration must be 1 to ${RUN_LIMITS.maxRepeats}.`);
    }

    const models = await this.catalog.list();
    const byId = new Map(models.map((m) => [m.id, m]));
    const variants = input.skill_hash !== undefined || input.runs.some((r) => r?.instructions !== undefined);
    const names = new Set<string>();
    const runs = input.runs.map((r, i) => {
      if (!r || typeof r.model !== "string") throw new WorkspaceError("Choose a model for each configuration.");
      const info = byId.get(String(r.model));
      if (!info) throw new WorkspaceError(`Unknown model: ${String(r.model)}`);
      const thinking = typeof r.thinking === "string" ? r.thinking : "";
      if (!THINKING_LEVELS.has(thinking)) throw new WorkspaceError(`Unknown thinking level: ${thinking}`);
      if (info.reasoning === false && thinking && thinking !== "off") throw new WorkspaceError(`${info.id} does not support reasoning levels.`);
      const name = typeof r.name === "string" ? r.name.trim() : undefined;
      if (name !== undefined) {
        if (!name || name.length > 60 || names.has(name.toLowerCase())) throw new WorkspaceError("Use distinct configuration names of 1 to 60 characters.");
        names.add(name.toLowerCase());
      }
      const instructions = typeof r.instructions === "string" ? r.instructions.trim() : undefined;
      if (variants && (!instructions || instructions.length > RUN_LIMITS.maxPromptChars || instructions.includes("\0"))) {
        throw new WorkspaceError("Provide 1 to 100,000 characters of HTML instructions per configuration.");
      }
      return { index: i, info, name, thinking: thinking || undefined, instructions };
    });

    const root =
      typeof input.root === "string" && input.root.trim() ? await this.checkRoot(input.root) : null;
    if (variants && (!isHtml || root)) throw new WorkspaceError("Instruction variants require the HTML specialist with no root folder.");
    const skill = variants ? await this.htmlSkill(input.skill_case) : undefined;
    if (skill && skill.hash !== input.skill_hash) {
      throw new WorkspaceError("The bundled skill changed. Review the installed baseline before launching.", 409);
    }
    const blind = input.blind === true;
    if (blind && (!isHtml || runs.length < 2)) throw new WorkspaceError("Blind review requires at least two HTML configurations.");
    const aliases = blind ? blindAliases(runs.length, repeats) : [];
    const version = await this.backend.version?.();

    const created = new Date();
    const title = (input.title?.trim() || prompt.split("\n")[0]).slice(0, 80);
    const id = randomBytes(16).toString("hex");
    const caseDir = path.join(this.casesDir, id);
    await fs.mkdir(this.casesDir, { recursive: true, mode: 0o700 });
    await fs.mkdir(caseDir, { mode: 0o700 });

    // Without a chosen folder, Explorer starts in an empty folder in the case
    // store, never in the server's cwd or the home folder.
    const runRoot = root ?? path.join(caseDir, "empty-root");
    if (!root && !skill) await fs.mkdir(runRoot, { recursive: true, mode: 0o700 });

    const labelCounts = new Map<string, number>();
    const caseJson = {
      id,
      title,
      role,
      kind: "experiment",
      created_at: created.toISOString(),
      tags: [role, root ? "root" : "no-root"],
      prompt,
      zdx_version: version,
      blind,
      html_skill: skill,
      configurations: runs.map(({ name, info, thinking, instructions }) => ({ name, model: info.id, thinking, instructions })),
      tool_profile: { ...(isHtml ? NATIVE_HTML_PROFILE : NATIVE_EXPLORER_PROFILE), backend: this.backend.id },
      request_capture: input.capture_requests === true
        ? {
            enabled: true,
            method: "zdx --debug-trace <run>/trace",
            kept: "request bodies as serialized by the zdx client (no headers)",
            response_streams: "deleted after each run",
          }
        : { enabled: false },
      workspace: root ? { source_root: root, mode: "root" } : { source_root: null, mode: skill ? "trial-folder" : "empty-folder" },
      repeats,
      runs: runs.flatMap((r) => {
        const base = r.name ?? `${r.info.display_name}${r.thinking ? ` @${r.thinking}` : ""}`;
        const n = (labelCounts.get(base) ?? 0) + 1;
        labelCounts.set(base, n);
        const configLabel = n > 1 ? `${base} #${n}` : base;
        return Array.from({ length: repeats }, (_, t) => ({
          id: `run-${r.index * repeats + t + 1}`,
          ...(isHtml ? { zdx_thread: zbenchThreadId(id, `run-${r.index * repeats + t + 1}`) } : {}),
          label: repeats > 1 ? `${configLabel} · ${t + 1}/${repeats}` : configLabel,
          config: r.index + 1,
          alias: aliases[r.index * repeats + t],
          settings: skill ? { instructions: digest(skillText(skill, r.instructions!)) } : undefined,
          trial: t + 1,
          trials: repeats,
          model: r.info.id,
          thinking: r.thinking,
          thinking_source: r.thinking ? "requested" : "role default",
          provider: r.info.provider,
          status: "queued",
          timing: {},
          read_tracking: "partial",
          ...(input.capture_requests === true
            ? { trace: { status: UNTRACED_PROVIDERS.has(r.info.provider) ? "unsupported-route" : "pending" } }
            : {}),
        }));
      }),
      verdict: { winner: null, summary: "", ratings: {} },
    };
    const caseFile = path.join(caseDir, "case.json");
    await fs.writeFile(caseFile, JSON.stringify(caseJson, null, 2) + "\n", { mode: 0o600 });

    const controllers = caseJson.runs.map(() => new AbortController());
    // One lane per model ID: its runs (every trial, and every setting that
    // uses the same model) go one after another; different models overlap.
    const laneOf = new Map<string, Array<{ run: (typeof caseJson.runs)[number]; i: number }>>();
    caseJson.runs
      .map((run, i) => ({ run, i }))
      .sort((a, b) => a.run.trial - b.run.trial || a.run.config - b.run.config)
      .forEach((item) => {
        const lane = laneOf.get(item.run.model) ?? [];
        lane.push(item);
        laneOf.set(item.run.model, lane);
      });
    if (this.closing) throw new WorkspaceError("Eval is stopping.", 503);
    const done = runLanes(
      [...laneOf.values()].map((lane) => lane.map(({ run, i }) => () =>
        this.executeRun({
          caseDir,
          caseFile,
          runId: run.id,
          model: run.model,
          thinking: run.thinking,
          prompt,
          root: skill ? path.join(caseDir, "runs", run.id, "root") : runRoot,
          skill,
          instructions: runs[run.config - 1].instructions,
          rootIsEmptyDir: !root,
          capture: input.capture_requests === true,
          role,
          threadId: (run as { zdx_thread?: string }).zdx_thread,
          signal: controllers[i].signal,
        }).catch(() => this.patchRun(caseFile, run.id, {
          status: "failed", error: "Local files or trace cleanup failed. Check permissions before restarting Eval.",
          ...(input.capture_requests ? { trace: { status: "cleanup-failed" } } : {}),
        })),
      )),
      RUN_LIMITS.concurrency,
    );
    this.active.set(id, { controllers, done });
    const release = () => this.active.delete(id);
    void done.then(release, release);
    return { id };
  }

  cancel(caseId: string): boolean {
    const entry = this.active.get(caseId);
    if (!entry) return false;
    for (const c of entry.controllers) c.abort();
    return true;
  }

  async stop() {
    this.closing = true;
    for (const id of this.active.keys()) this.cancel(id);
    await Promise.allSettled([...this.active.values()].map(entry => entry.done));
  }

  async waitIdle(caseId: string): Promise<void> {
    await this.active.get(caseId)?.done;
  }

  isActive(caseId: string): boolean {
    return this.active.has(caseId);
  }

  // Runs left queued or running by a stopped server can never finish.
  async recoverInterrupted(): Promise<number> {
    let fixed = 0;
    let entries: string[] = [];
    try {
      entries = await fs.readdir(this.casesDir);
    } catch {
      return 0;
    }
    for (const name of entries) {
      const caseFile = path.join(this.casesDir, name, "case.json");
      if (!(await fs.lstat(path.dirname(caseFile))).isDirectory() ||
          !(await fs.lstat(caseFile).catch(() => null))?.isFile()) continue;
      let json: Record<string, unknown>;
      try {
        json = JSON.parse(await fs.readFile(caseFile, "utf8"));
      } catch {
        continue;
      }
      if (json.kind !== "experiment" || this.active.has(String(json.id))) continue;
      const runs = Array.isArray(json.runs) ? (json.runs as Array<Record<string, unknown>>) : [];
      const interrupted = (r: Record<string, unknown>) => r.status === "queued" || r.status === "running"
        || (r.trace as { status?: string } | undefined)?.status === "cleanup-failed";
      if (!runs.some(interrupted)) continue;
      // Finalize first: if cleanup fails or stops midway, next launch retries it.
      const cleaned = new Map<string, ReturnType<ExperimentService["traceInfo"]>>();
      for (const r of runs) {
        if (interrupted(r) && r.trace &&
            typeof r.id === "string" && /^run-\d{1,3}$/.test(r.id)) {
          const dir = runTraceDir(path.dirname(caseFile), r.id);
          cleaned.set(r.id, this.traceInfo(await finalizeTrace(dir)));
        }
      }
      await updateCaseFile(caseFile, (j) => {
        for (const r of (j.runs as Array<Record<string, unknown>>) ?? []) {
          if (interrupted(r)) {
            r.status = "failed";
            r.error = "Interrupted: Eval stopped before this run finished.";
            fixed += 1;
            if (r.trace) r.trace = { ...cleaned.get(String(r.id)), interrupted: true };
          }
        }
      });
    }
    return fixed;
  }

  private traceInfo(t: Awaited<ReturnType<typeof finalizeTrace>>) {
    return {
      status: t.status,
      calls: t.calls.length,
      request_bytes: t.request_bytes,
      responses_deleted: t.responses_deleted,
      missing_responses: t.calls.filter((c) => c.response_bytes === null).length,
    };
  }

  // Deletes captured request files for a case and records it. The benchmark,
  // answers, judgments, and verdict stay.
  async removeCapture(caseDir: string, caseFile: string): Promise<number> {
    const json = JSON.parse(await fs.readFile(caseFile, "utf8")) as Record<string, unknown>;
    if (this.active.has(String(json.id))) throw new WorkspaceError("Wait for the runs to finish first.", 409);
    const runs = Array.isArray(json.runs) ? (json.runs as Array<Record<string, unknown>>) : [];
    let removed = 0;
    for (const r of runs) {
      if (typeof r.id !== "string" || !/^run-\d{1,3}$/.test(r.id)) continue;
      if (await removeTraceDir(runTraceDir(caseDir, r.id))) removed += 1;
    }
    const at = new Date().toISOString();
    await updateCaseFile(caseFile, (j) => {
      const rc = (j.request_capture ?? { enabled: false }) as Record<string, unknown>;
      j.request_capture = { ...rc, removed_at: at };
      for (const r of (j.runs as Array<Record<string, unknown>>) ?? []) {
        if (r.trace) r.trace = { status: "removed", removed_at: at };
      }
    });
    return removed;
  }

  private async patchRun(caseFile: string, runId: string, patch: Record<string, unknown>) {
    await updateCaseFile(caseFile, (json) => {
      const runs = (json.runs as Array<Record<string, unknown>>) ?? [];
      const run = runs.find((r) => r.id === runId);
      if (run) Object.assign(run, patch);
    });
  }

  private async executeRun(opts: {
    caseDir: string;
    caseFile: string;
    runId: string;
    model: string;
    thinking?: string;
    prompt: string;
    root: string;
    rootIsEmptyDir: boolean;
    capture: boolean;
    role: SupportedRole;
    skill?: HtmlSkill;
    instructions?: string;
    threadId?: string;
    signal: AbortSignal;
  }): Promise<void> {
    if (opts.signal.aborted) {
      await this.patchRun(opts.caseFile, opts.runId, { status: "canceled", finished_at: new Date().toISOString() });
      return;
    }
    const runDir = path.join(opts.caseDir, "runs", opts.runId);
    await fs.mkdir(runDir, { recursive: true, mode: 0o700 });
    const traceDir = opts.capture ? runTraceDir(opts.caseDir, opts.runId) : undefined;
    const artifactDir = opts.threadId ? await threadArtifactDir(opts.threadId, trialEnv(this.zdxEnv(), runDir)) : undefined;
    if (traceDir) await fs.mkdir(traceDir, { recursive: true, mode: 0o700 });
    const startedAt = new Date();
    await this.patchRun(opts.caseFile, opts.runId, { status: "running", started_at: startedAt.toISOString() });

    let lastPatch = 0;
    let patching = Promise.resolve();
    const onProgress = (obs: ExplorerObservation) => {
      const now = Date.now();
      if (now - lastPatch < 500) return;
      lastPatch = now;
      const patch = progressPatch(obs);
      patching = patching.then(() => this.patchRun(opts.caseFile, opts.runId, patch)).catch(() => undefined);
    };

    let patch: Record<string, unknown>;
    let intended: { file: string; text: string } | undefined;
    try {
      if (opts.skill && opts.instructions) {
        const text = skillText(opts.skill, opts.instructions);
        intended = { file: await stageSkill(opts.root, opts.skill, text), text };
      }
      const res = await this.backend.run({
        model: opts.model,
        thinking: opts.thinking,
        prompt: opts.prompt,
        root: opts.root,
        rootIsEmptyDir: opts.rootIsEmptyDir,
        runDir,
        traceDir,
        skillDigest: intended && opts.skill
          ? digest([intended.text.trim(), opts.skill.charts, opts.skill.diagrams].join("\0")) : undefined,
        role: opts.role,
        threadId: opts.threadId,
        artifactDir,
        signal: opts.signal,
        onProgress,
      });
      await patching;
      const obs = res.obs;
      const timing: Record<string, number> = { total_ms: res.durationMs };
      if (obs.ttft_ms !== undefined) timing.ttft_ms = obs.ttft_ms;
      if (obs.tokens_in !== undefined) timing.tokens_in = obs.tokens_in;
      if (obs.tokens_out !== undefined) timing.tokens_out = obs.tokens_out;
      patch = {
        ...progressPatch(obs),
        status: opts.signal.aborted ? "canceled" : res.error ? "failed" : "completed",
        finished_at: new Date().toISOString(),
        timing,
        served_by: obs.served_by,
        retries: obs.retries,
        effort_retries: obs.effort_retries,
      };
      if (obs.answer) {
        await fs.writeFile(path.join(runDir, "answer.md"), obs.answer, { mode: 0o600 });
        patch.output_file = `runs/${opts.runId}/answer.md`;
      }
      if (res.error) patch.error = res.error;
      if (obs.files_written.length) {
        patch.files_written = obs.files_written.map(({ path: p, tool, in_artifact_dir }) => ({ path: p, tool, in_artifact_dir }));
      }
      if (artifactDir) {
        const artifact = await collectHtmlArtifacts({
          artifactDir,
          destDir: path.join(runDir, "artifacts"),
          answer: obs.answer,
          written: obs.files_written,
        });
        patch.artifact = artifact;
        if (artifact.primary) patch.artifact_file = `runs/${opts.runId}/artifacts/${artifact.primary}`;
      }
      await fs.writeFile(
        path.join(runDir, "provenance.json"),
        JSON.stringify(
          {
            backend: this.backend.id,
            skill_sha256: intended && digest(intended.text),
            argv_template: [
              "zdx",
              ...(opts.threadId ? ["--thread", opts.threadId] : ["--no-thread"]),
              "--root",
              opts.skill ? "<run>/root" : opts.rootIsEmptyDir ? "<case>/empty-root" : opts.root,
              "exec",
              "--subagent",
              opts.role,
              "-m",
              modelSpec(opts.model, opts.thinking),
              "--filter",
              EXPLORER_EVENT_FILTER.join(","),
              "--prompt-file",
              "<run>/prompt.txt",
            ],
            exit_code: res.exitCode,
            started_at: startedAt.toISOString(),
            total_ms: res.durationMs,
            tool_calls: obs.tool_calls,
            errors: obs.errors,
          },
          null,
          2,
        ),
        { mode: 0o600 },
      );
    } catch (err) {
      await patching;
      patch = {
        status: "failed",
        finished_at: new Date().toISOString(),
        error: `Runner error: ${err instanceof Error ? err.message : String(err)}`,
      };
    }
    if (traceDir) {
      const trace = await finalizeTrace(traceDir);
      patch.trace = this.traceInfo(trace);
      patch.evidence = await inspectCapture(traceDir, trace.calls, intended);
    }
    await this.patchRun(opts.caseFile, opts.runId, patch);
  }
}
