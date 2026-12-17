import { randomBytes, randomInt } from "node:crypto";
import fs from "node:fs/promises";
import path from "node:path";
import { collectChild, modelSpec, trialEnv } from "./backend";
import { EXPLORER_EVENT_FILTER, type ExplorerBackend, type ExplorerObservation, type ResolvedInput } from "./explorer";
import { collectHtmlArtifacts, threadArtifactDir, zdxHomeDir } from "./artifacts";
import { type LoadedCaseRecord, loadCase, loadWorkspace, updateCaseFile } from "./loader";
import { UNTRACED_PROVIDERS, finalizeTrace, inspectCapture, removeTraceDir, runTraceDir } from "./trace";
import { bundledSkill, digest, skillText, stageSkill, type HtmlSkill } from "./instructions";
import type { RunInput } from "./schema";
import { type Preparer, ZdxPreparer } from "./prepare";
import {
  type ConfigInput,
  type RunPayload,
  type TaskSpec,
  WRITE_TOOLS,
  buildPayloads,
  decisionAnswer,
  inputFingerprint,
  normalizeTask,
  payloadHash,
} from "./task";
import { SetupStore } from "./setups";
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

export const NATIVE_ORACLE_PROFILE = {
  id: "zdx-native-oracle-v1",
  label: "native ZDX Oracle",
  tools: ["read", "grep", "glob", "fetch_webpage", "web_search", "read_thread", "thread_search"],
  zdx_flags: ["--no-thread", "--root <root>", "exec", "--subagent oracle", "-m <model>"],
  context: "oracle role prompt (built-in definition; no AGENTS.md or memory index)",
  read_tracking: "partial: read-tool calls only; grep and glob output is not counted",
};

export const SUPPORTED_ROLES = ["explorer", "html-artifact-specialist", "oracle"] as const;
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

export interface ModelPricing {
  input: number;
  output: number;
  cache_read: number;
  cache_write: number;
}

export interface ModelInfo {
  id: string;
  display_name: string;
  provider: string;
  reasoning?: boolean;
  subscription?: boolean;
  pricing?: ModelPricing;
}

// List-price estimate from the model registry (USD per million tokens).
// Subscription routes and unpriced models stay unknown, and so does a run
// whose provider left the prompt usage of a response unreported: a missing
// count is never priced as zero.
export function estimateCost(info: ModelInfo | undefined, usage: ExplorerObservation["usage"]): { cost_usd?: number; cost_basis: string } {
  if (!usage || usage.requests === 0) return { cost_basis: "no usage reported" };
  const missing = (usage.completed ?? 0) - usage.requests;
  if (missing > 0) return { cost_basis: `usage missing for ${missing} response${missing > 1 ? "s" : ""}` };
  if (!info) return { cost_basis: "model not in registry" };
  if (info.subscription) return { cost_basis: "subscription (not billed per token)" };
  const p = info.pricing;
  if (!p || !(p.input > 0 || p.output > 0)) return { cost_basis: "no price in registry" };
  const cost = (usage.input * p.input + usage.cache_read * p.cache_read + usage.cache_write * p.cache_write + usage.output * p.output) / 1_000_000;
  return { cost_usd: Math.round(cost * 1e6) / 1e6, cost_basis: "registry list price" };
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
      .map((m) => {
        const price = (m.pricing ?? {}) as Record<string, unknown>;
        const num = (v: unknown) => (typeof v === "number" && Number.isFinite(v) ? v : 0);
        return {
          id: String(m.id),
          display_name: typeof m.display_name === "string" ? m.display_name : String(m.id),
          provider: typeof m.provider === "string" ? m.provider : String(m.id).split(":")[0],
          reasoning: typeof m.reasoning === "boolean" ? m.reasoning : undefined,
          subscription: m.subscription === true,
          pricing: { input: num(price.input), output: num(price.output), cache_read: num(price.cache_read), cache_write: num(price.cache_write) },
        };
      });
    this.cache = { at: Date.now(), models };
    return models;
  }
}

export interface ExperimentInput {
  title?: string;
  prompt?: string;
  root: string | null;
  runs: Array<RunInput & ConfigInput>;
  confirm: boolean;
  capture_requests?: boolean;
  repeats?: number;
  role?: string;
  skill_hash?: string;
  skill_case?: string;
  blind?: boolean;
  // The general shape: a frozen task and the hash of the payload the user
  // reviewed (`POST /api/experiments/preview`).
  task?: unknown;
  payload_hash?: string;
  setup_id?: string;
  include_original?: boolean;
}

// Which wording a run used, so a comparison shows it as varied or fixed.
function variantSetting(kind: TaskSpec["kind"], payload: RunPayload): Record<string, string> | undefined {
  if (kind === "custom" || kind === "decision") {
    return { system: payload.variant.system ? `own ${digest(payload.system ?? "").slice(0, 8)}` : payload.system === null ? "none" : "shared" };
  }
  if (kind === "helper") return { rules: payload.variant.template ? `own ${digest(payload.user).slice(0, 8)}` : "production" };
  return undefined;
}

export { decisionAnswer };

// One letter per shown result: A to Q at most (4 setups × 4 runs, plus the
// original answer). Each trial takes the next block of letters, shuffled,
// so a letter tells the trial but not the setup. Indexed like the runs:
// `config * repeats + trial`, the original answer at `setups * repeats`.
export function blindAliases(setups: number, repeats: number, reference: boolean): string[] {
  const aliases: string[] = [];
  let next = 0;
  for (let t = 0; t < repeats; t++) {
    const slots = Array.from({ length: setups }, (_, i) => i * repeats + t);
    if (t === 0 && reference) slots.push(setups * repeats);
    const letters = slots.map((_, k) => String.fromCharCode(65 + next + k));
    next += slots.length;
    for (const slot of slots) aliases[slot] = letters.splice(randomInt(letters.length), 1)[0];
  }
  return aliases;
}

// The text of the messages a run sends, as zdx resolved them.
function messagesText(resolved: ResolvedInput): string {
  return resolved.messages.map((m) => {
    const content = m.content as unknown;
    if (typeof content === "string") return content;
    if (Array.isArray(content)) {
      return content.map((b) => (b && typeof b === "object" && typeof (b as { text?: unknown }).text === "string" ? (b as { text: string }).text : "")).filter(Boolean).join("\n\n");
    }
    return JSON.stringify(content);
  }).join("\n\n");
}

// Setups whose resolved input is the same (model, the effort ZDX runs, and
// every byte sent) cannot differ by setup; requested levels that ZDX runs
// at one level are named.
function sameInputNotes(payloads: RunPayload[], resolved: ResolvedInput[]): string[] {
  const groups = new Map<string, number[]>();
  resolved.forEach((r, i) => groups.set(r.digest, [...(groups.get(r.digest) ?? []), i]));
  const notes: string[] = [];
  for (const group of groups.values()) {
    if (group.length < 2) continue;
    const names = group.map((i) => payloads[i].name).join(" and ");
    const r = resolved[group[0]];
    const specs = new Set(group.map((i) => payloads[i].spec));
    notes.push(specs.size > 1
      ? `${names} ask for ${[...specs].join(" and ")}, but ZDX sends both the same input at the same effort (${r.route.model}, ${r.thinking}).`
      : `${names} send the same input with the same settings.`);
  }
  return notes;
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
  readonly preparer: Preparer;

  constructor(opts: { dataDir: string; backend: ExplorerBackend; catalog: ModelCatalog; zdxHome?: string; legacyDir?: string; preparer?: Preparer }) {
    this.dataDir = path.resolve(opts.dataDir);
    this.legacyDir = opts.legacyDir;
    this.backend = opts.backend;
    this.catalog = opts.catalog;
    this.zdxHome = opts.zdxHome ?? this.zdxEnv().ZDX_EVAL_PROFILE ?? this.zdxEnv().ZDX_HOME;
    this.preparer = opts.preparer ?? new ZdxPreparer({ env: this.zdxEnv() });
    this.setups = new SetupStore(this.dataDir);
  }

  readonly setups: SetupStore;

  // Where a task came from, from what Eval itself saved: the import (by
  // setup id) or the case it reruns. What the browser says about a source
  // (a thread id, the original answer and models, an exact label) is never
  // kept: a replay label, its provenance and its original answer come only
  // from the saved copy, and a replayed input changed since then is edited.
  async provenance(task: TaskSpec, setupId: string | undefined, knownTools: string[]) {
    let raw: unknown;
    if (task.source.kind === "case" && task.source.case_id) {
      const record = await loadCase(this.dataDir, task.source.case_id);
      raw = record ? JSON.parse(await fs.readFile(path.join(record.caseDir, "input", "task.json"), "utf8").catch(() => "null")) : null;
    } else if (task.source.kind === "thread" && setupId) {
      raw = (await this.setups.read(setupId).catch(() => undefined))?.source_task;
    }
    let origin: TaskSpec | undefined;
    try {
      const saved = (raw as { tools?: { names?: unknown } } | null)?.tools?.names;
      if (raw) origin = normalizeTask(raw, [...knownTools, ...(Array.isArray(saved) ? saved.map(String) : [])]);
    } catch {
      origin = undefined;
    }
    const replayClaim = task.source.kind === "thread" || task.source.kind === "case";
    if (!origin) {
      task.source = {
        kind: task.source.kind === "preset" ? "preset" : "manual",
        fidelity: "new",
        notes: replayClaim ? ["Eval has no saved copy of this replay, so it runs as new input."] : task.source.notes,
      };
      return;
    }
    const replay = origin.source.fidelity === "exact" || origin.source.fidelity === "reconstructed";
    const same = inputFingerprint(origin) === inputFingerprint(task);
    task.source = {
      ...origin.source,
      ...(task.source.kind === "case" ? { kind: "case" as const, case_id: task.source.case_id } : {}),
      fidelity: replay && !same ? "edited" : origin.source.fidelity,
    };
  }

  // Current settings, read by ZDX (cached briefly by the preparer).
  baseline() {
    return this.preparer.ask<{
      tools?: string[];
      default_thinking?: string;
      helpers?: Array<{ kind: string; default_rule?: string; caller_thinking?: string }>;
    }>({ op: "baseline" });
  }

  async knownTools(): Promise<string[]> {
    return ((await this.baseline()).tools ?? []).map((t) => t.toLowerCase());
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

  // Builds the frozen task and the exact payload of each configuration, then
  // has ZDX resolve what each one's first request carries. The legacy shape
  // (prompt + role) is a native-role task and needs the same review.
  async plan(input: ExperimentInput) {
    const legacy = input.task === undefined;
    // The legacy shape is a native role: it needs no tool list or helper rule.
    const settings: Awaited<ReturnType<ExperimentService["baseline"]>> = legacy ? {} : await this.baseline();
    const knownTools = (settings.tools ?? []).map((t) => t.toLowerCase());
    const task: TaskSpec = legacy
      ? {
          preset: (input.role ?? "explorer") as TaskSpec["preset"],
          kind: "role",
          system: null,
          user: typeof input.prompt === "string" ? input.prompt : "",
          context: [],
          tools: { mode: "none", names: [] },
          criteria: "",
          source: { kind: "manual", fidelity: "new", notes: [] },
        }
      : normalizeTask(input.task, knownTools);
    await this.provenance(task, input.setup_id, knownTools);
    const role = task.kind === "role" ? task.preset : null;
    if (role && !SUPPORTED_ROLES.includes(role as SupportedRole)) throw new WorkspaceError(`Unsupported role: ${String(role)}`);
    if (task.kind !== "helper") {
      task.user = task.user.trim();
      if (!task.user) throw new WorkspaceError(task.kind === "decision" ? "Write the message to decide on." : "Prompt is empty.");
      if (task.kind === "role" && task.user.length > RUN_LIMITS.maxPromptChars) throw new WorkspaceError("Prompt is too long.");
    }
    if (!Array.isArray(input.runs) || input.runs.length < 1 || input.runs.length > RUN_LIMITS.maxRuns) {
      throw new WorkspaceError(`Choose 1 to ${RUN_LIMITS.maxRuns} configurations.`);
    }
    const repeats = input.repeats === undefined ? 1 : Number(input.repeats);
    if (!Number.isInteger(repeats) || repeats < 1 || repeats > RUN_LIMITS.maxRepeats) {
      throw new WorkspaceError(`Runs per configuration must be 1 to ${RUN_LIMITS.maxRepeats}.`);
    }
    const isHtml = role === "html-artifact-specialist";
    const models = await this.catalog.list();
    const byId = new Map(models.map((m) => [m.id, m]));
    const variants = input.skill_hash !== undefined || input.runs.some((r) => r?.instructions !== undefined);
    const names = new Set<string>();
    const helper = task.kind === "helper" ? settings.helpers?.find((h) => h.kind === task.preset) : undefined;
    const runs = input.runs.map((r, i) => {
      if (!r || typeof r.model !== "string") throw new WorkspaceError("Choose a model for each configuration.");
      const info = byId.get(String(r.model));
      if (!info) throw new WorkspaceError(`Unknown model: ${String(r.model)}`);
      const requested = typeof r.thinking === "string" ? r.thinking : "";
      if (!THINKING_LEVELS.has(requested)) throw new WorkspaceError(`Unknown thinking level: ${requested}`);
      const name = typeof r.name === "string" ? r.name.trim() : undefined;
      if (name !== undefined) {
        if (!name || name.length > 60 || names.has(name.toLowerCase())) throw new WorkspaceError("Use distinct configuration names of 1 to 60 characters.");
        names.add(name.toLowerCase());
      }
      const instructions = typeof r.instructions === "string" ? r.instructions.trim() : undefined;
      if (variants && (!instructions || instructions.length > RUN_LIMITS.maxPromptChars || instructions.includes("\0"))) {
        throw new WorkspaceError("Provide 1 to 100,000 characters of HTML instructions per configuration.");
      }
      const config: ConfigInput = { name, model: info.id, thinking: requested || undefined, instructions };
      if (r.system !== undefined) {
        if (task.kind !== "custom" && task.kind !== "decision") throw new WorkspaceError("Only custom and decision runs take a system prompt per setup.");
        config.system = String(r.system);
      }
      if (r.template !== undefined) {
        if (task.kind !== "helper") throw new WorkspaceError("Only helper runs take a template per setup.");
        config.template = String(r.template);
      }
      // A helper with no explicit level runs at the production default, as
      // your current settings give it (never the browser's copy of them).
      // Elsewhere a blank level is left to ZDX: your default, or the role's.
      if (task.kind === "helper" && !config.thinking) {
        if (!helper) throw new WorkspaceError("ZDX did not report this helper's settings.", 502);
        config.thinking = helper.default_rule === "inherit" ? helper.caller_thinking || "off" : "low";
      }
      const source = requested ? "requested" : task.kind === "helper" ? "helper default" : task.kind === "role" ? "role default" : "your default";
      return { index: i, info, name, requested, thinking: config.thinking, thinking_source: source, instructions, config };
    });
    if (variants && !isHtml) throw new WorkspaceError("Instruction variants require the HTML specialist with no root folder.");

    const wantsRoot = task.kind === "role" || (task.kind === "custom" && task.tools.mode === "run");
    const root =
      wantsRoot && typeof input.root === "string" && input.root.trim() ? await this.checkRoot(input.root) : null;
    if (variants && root) throw new WorkspaceError("Instruction variants require the HTML specialist with no root folder.");
    // A folder you choose is your real folder, shared by every trial. Tools
    // that change files run only in a private empty folder per trial.
    const writers = task.kind === "custom" && task.tools.mode === "run" ? task.tools.names.filter((n) => WRITE_TOOLS.has(n)) : [];
    if (root && writers.length) {
      throw new WorkspaceError(`${writers.join(", ")} can change files, so ${writers.length > 1 ? "they run" : "it runs"} only in a new empty folder per trial. Clear the start folder, or remove ${writers.length > 1 ? "them" : "it"}.`);
    }
    const skill = variants ? await this.htmlSkill(input.skill_case) : undefined;
    if (skill && skill.hash !== input.skill_hash) {
      throw new WorkspaceError("The bundled skill changed. Review the installed baseline before launching.", 409);
    }
    const answer = task.source.original_answer;
    const reference = input.include_original === true && typeof answer === "string" && answer.trim() ? answer : undefined;
    // The input the original answer replied to, frozen at import. Without
    // it the answer is still shown, but nothing judges it against the
    // current (maybe edited) task.
    const original = reference ? task.source.original_input : undefined;
    const blind = input.blind === true;
    if (blind && runs.length + (reference ? 1 : 0) < 2) throw new WorkspaceError("Blind review needs at least two setups.");
    const payloads = await buildPayloads(task, runs.map((r) => r.config), this.preparer);
    const resolved = await this.resolveAll(role, isHtml, payloads, runs, root, skill);
    resolved.forEach((r, i) => {
      const p = payloads[i];
      const sent = r.tools.map((t) => t.name.toLowerCase()).sort();
      if (task.kind === "custom" || task.kind === "decision") {
        const chosen = (p.tools.mode === "none" ? [] : [...p.tools.names]).sort();
        if (JSON.stringify(sent) !== JSON.stringify(chosen)) {
          throw new WorkspaceError(`${p.name}: ZDX would send ${sent.length ? sent.join(", ") : "no tools"}, not the tools you chose (${chosen.join(", ") || "none"}).`, 409);
        }
      }
      if (task.kind === "helper" && (sent.length || r.system !== null)) {
        throw new WorkspaceError(`${p.name}: ZDX would add a system prompt or tools to this helper input.`, 409);
      }
    });
    // Tools in a chosen folder that can change it: trials then run one at a
    // time, and a later trial sees what an earlier one changed.
    const rootWriters = root ? [...new Set(resolved.flatMap((r) => r.tools.map((t) => t.name.toLowerCase()).filter((n) => WRITE_TOOLS.has(n))))] : [];
    const workspace = root
      ? { mode: "root" as const, root, write_tools: rootWriters, sequential: rootWriters.length > 0 }
      : { mode: skill ? "trial-folder" as const : "private-per-trial" as const, root: null, write_tools: [], sequential: false };
    const notes = sameInputNotes(payloads, resolved);
    const hash = payloadHash({
      payloads,
      resolved: resolved.map((r) => r.digest),
      thinking: runs.map((r) => [r.requested, r.thinking ?? null]),
      workspace,
      repeats,
      capture_requests: input.capture_requests === true,
      blind,
      reference: reference ? digest(reference) : null,
      original_input: original ? digest(JSON.stringify(original)) : null,
      skill: skill?.hash ?? null,
      source: task.source,
    });
    return { task, role, isHtml, runs, repeats, root, skill, blind, payloads, resolved, workspace, notes, hash, reference, original, legacy };
  }

  // Runs each setup's command up to its first provider request in a
  // scratch folder (the same folder layout a trial gets) and returns what
  // ZDX would send. Nothing reaches a provider.
  private async resolveAll(
    role: string | null,
    isHtml: boolean,
    payloads: RunPayload[],
    runs: Array<{ info: ModelInfo; thinking?: string; instructions?: string }>,
    root: string | null,
    skill: HtmlSkill | undefined,
  ): Promise<ResolvedInput[]> {
    const scratch = path.join(this.dataDir, "scratch", randomBytes(8).toString("hex"));
    await fs.mkdir(scratch, { recursive: true, mode: 0o700 });
    try {
      return await Promise.all(payloads.map(async (p, i) => {
        const runDir = path.join(scratch, String(i));
        const runRoot = root ?? path.join(runDir, "root");
        await fs.mkdir(runDir, { recursive: true, mode: 0o700 });
        // A staged skill creates its own new root.
        if (!root && !skill) await fs.mkdir(runRoot, { recursive: true, mode: 0o700 });
        let skillDigest: string | undefined;
        if (skill && runs[i].instructions) {
          const text = skillText(skill, runs[i].instructions!);
          await stageSkill(runRoot, skill, text);
          skillDigest = digest([text.trim(), skill.charts, skill.diagrams].join("\0"));
        }
        return this.backend.resolve({
          model: runs[i].info.id,
          thinking: runs[i].thinking,
          prompt: p.user,
          root: runRoot,
          runDir,
          role: role ?? undefined,
          threadId: isHtml || !role ? `zbench-resolve-${randomBytes(6).toString("hex")}` : undefined,
          exec: role ? undefined : { system: p.system, tools: p.tools.mode === "none" ? [] : p.tools.names, stop: p.tools.mode === "offer" },
          skillDigest,
        });
      }));
    } finally {
      await fs.rm(scratch, { recursive: true, force: true });
    }
  }

  async preview(input: ExperimentInput) {
    const plan = await this.plan(input);
    // Every text in full, once: the browser shows what each setup sends.
    const texts: Record<string, string> = {};
    const keep = (text: string | null) => {
      if (text === null) return null;
      const sha = digest(text);
      texts[sha] = text;
      return sha;
    };
    const { original_answer, original_input, ...source } = plan.task.source;
    // Where each setup goes, once per account-qualified model and destination.
    const routes = [...new Map(plan.resolved.map((r) => [`${r.route.model}\0${r.route.destination_id}`, r.route])).values()];
    return {
      payload_hash: plan.hash,
      workspace: plan.workspace,
      routes,
      notes: plan.notes,
      texts,
      payloads: plan.payloads.map((p, i) => {
        const r = plan.resolved[i];
        const run = plan.runs[i];
        const user = messagesText(r);
        return {
          config: p.config, name: p.name, spec: p.spec, flags: p.flags, variant: p.variant, fidelity: p.fidelity,
          instructions_sha256: p.instructions_sha256,
          model: r.model, provider: r.provider, route: r.route,
          thinking: { requested: run.requested || null, source: run.thinking_source, sent: run.thinking ?? null, effective: r.thinking },
          tools: { mode: p.tools.mode, names: r.tools.map((t) => t.name) },
          system: keep(r.system), system_chars: r.system?.length ?? 0,
          user: keep(user), user_chars: user.length,
          tool_defs: keep(r.tools.length ? JSON.stringify(r.tools, null, 2) : null),
          added_by_route: r.added_by_route,
          digest: r.digest,
        };
      }),
      task: { preset: plan.task.preset, kind: plan.task.kind, tools: plan.task.tools, source, criteria: plan.task.criteria },
      // The original answer, and the input it replied to as frozen at
      // import (what the judge reads for it), or null when none was saved.
      reference: plan.reference ? {
        text: keep(plan.reference),
        chars: plan.reference.length,
        input: plan.original ? { system: keep(plan.original.system), user: keep(plan.original.user), notes: plan.original.notes } : null,
      } : null,
    };
  }

  async create(input: ExperimentInput): Promise<{ id: string }> {
    if (input.confirm !== true) throw new WorkspaceError("Launch needs explicit confirmation.");
    if (typeof input.payload_hash !== "string" || !input.payload_hash) {
      throw new WorkspaceError("Review what is sent before launching.", 409);
    }
    const plan = await this.plan(input);
    const { task, role, isHtml, runs, repeats, root, skill, blind, payloads, resolved, workspace, hash, reference, original } = plan;
    if (input.payload_hash !== hash) {
      throw new WorkspaceError("What would be sent changed since you reviewed it. Review it again before launching.", 409);
    }
    const aliases = blind ? blindAliases(runs.length, repeats, Boolean(reference)) : [];
    const version = await this.backend.version?.();

    const created = new Date();
    const label = task.kind === "helper"
      ? `${task.preset === "tldr" ? "TLDR" : task.preset === "handoff" ? "Handoff" : "Read Thread"}${task.source.title ? ` · ${task.source.title}` : ""}`
      : task.user.split("\n")[0];
    const title = (input.title?.trim() || label).slice(0, 80);
    const id = randomBytes(16).toString("hex");
    const caseDir = path.join(this.casesDir, id);
    await fs.mkdir(this.casesDir, { recursive: true, mode: 0o700 });
    await fs.mkdir(caseDir, { mode: 0o700 });
    await fs.mkdir(path.join(caseDir, "input"), { mode: 0o700 });
    const write = (name: string, value: unknown) =>
      fs.writeFile(path.join(caseDir, "input", name), JSON.stringify(value, null, 2) + "\n", { mode: 0o600 });
    // The frozen input: what was reviewed, kept for reruns, audits, and the
    // judge, which reads each result's own request from `payloads.json`. The
    // original answer's entry is the input frozen at import, never the
    // current task; without one, it is marked as not saved.
    await write("task.json", task);
    await write("variants.json", runs.map((r) => ({ system: r.config.system, template: r.config.template })));
    await write("payloads.json", [
      ...payloads.map((p, i) => ({ config: p.config, system: p.system, user: p.user, digest: resolved[i].digest, fidelity: p.fidelity })),
      ...(reference ? [original
        ? { config: runs.length + 1, reference: true, original: true, system: original.system, user: original.user, notes: original.notes }
        : { config: runs.length + 1, reference: true, original: false }] : []),
    ]);
    await write("resolved.json", resolved);

    const profile = role ? { ...(role === "html-artifact-specialist" ? NATIVE_HTML_PROFILE : role === "oracle" ? NATIVE_ORACLE_PROFILE : NATIVE_EXPLORER_PROFILE),
      tools: resolved[0].tools.map((t) => t.name.toLowerCase()) } : {
      id: `zdx-eval-${task.kind}-v1`,
      label: task.kind === "helper" ? `ZDX ${task.preset.replace("_", " ")} helper input`
        : task.kind === "decision" ? "orchestrator decision (tools offered, not run)"
        : task.tools.mode === "run" ? "custom prompt with tools run" : task.tools.mode === "offer" ? "custom prompt, tools offered only" : "custom prompt, no tools",
      tools: task.tools.names,
      zdx_flags: ["--thread <run>", "--root <root>", "exec", ...payloads[0].flags.map((f) => f === "--effective-system-prompt-file" ? "--effective-system-prompt-file <run>/system.txt" : f), "-m <model>"],
      context: task.kind === "helper" ? "production helper input; no system prompt, no tools"
        : task.kind === "decision" ? "frozen orchestrator system prompt and runtime context"
        : "your system prompt and user message; no AGENTS.md, memory, or skills",
      read_tracking: task.tools.mode === "run" ? "partial: read-tool calls only" : "no tools run",
    };
    const tags = [task.preset, ...(task.kind === "role" ? [root ? "root" : "no-root"] : []), ...(task.source.kind === "thread" ? ["replay"] : [])];
    const labelCounts = new Map<string, number>();
    const caseJson = {
      id,
      title,
      role: role ?? task.preset,
      preset: task.preset,
      task_kind: task.kind,
      kind: "experiment",
      created_at: created.toISOString(),
      tags,
      prompt: task.kind === "helper" ? (task.helper?.goal || label).slice(0, RUN_LIMITS.maxPromptChars) : task.user.slice(0, RUN_LIMITS.maxPromptChars),
      criteria: task.criteria,
      source: {
        kind: task.source.kind, fidelity: task.source.fidelity, thread_id: task.source.thread_id, origin_kind: task.source.origin_kind,
        title: task.source.title, notes: task.source.notes, models_used: task.source.models_used, turn: task.source.turn, setup_id: input.setup_id,
      },
      tools: task.tools,
      payload_hash: hash,
      zdx_version: version,
      blind,
      html_skill: skill,
      configurations: runs.map(({ name, info, requested, instructions, config }) => ({
        name, model: info.id, thinking: requested || undefined, instructions,
        ...(config.system !== undefined ? { system_variant: true } : {}),
        ...(config.template !== undefined ? { template_variant: true } : {}),
      })),
      tool_profile: { ...profile, backend: this.backend.id },
      request_capture: input.capture_requests === true
        ? {
            enabled: true,
            method: "zdx --debug-trace <run>/trace",
            kept: "request bodies as serialized by the zdx client (no headers), and raw provider errors",
            response_streams: "deleted after each run",
          }
        : { enabled: false },
      workspace: { source_root: workspace.root, mode: workspace.mode, write_tools: workspace.write_tools, sequential: workspace.sequential },
      repeats,
      runs: runs.flatMap((r) => {
        const base = r.name ?? `${r.info.display_name}${r.thinking ? ` @${r.thinking}` : ""}`;
        const n = (labelCounts.get(base) ?? 0) + 1;
        labelCounts.set(base, n);
        const configLabel = n > 1 ? `${base} #${n}` : base;
        return Array.from({ length: repeats }, (_, t) => ({
          id: `run-${r.index * repeats + t + 1}`,
          // A private thread in the run's own home, like a production child
          // run's: providers that key their cache on it get the same shape.
          ...(isHtml || !role ? { zdx_thread: zbenchThreadId(id, `run-${r.index * repeats + t + 1}`) } : {}),
          label: repeats > 1 ? `${configLabel} · ${t + 1}/${repeats}` : configLabel,
          config: r.index + 1,
          alias: aliases[r.index * repeats + t],
          settings: skill ? { instructions: digest(skillText(skill, r.instructions!)) } : variantSetting(task.kind, payloads[r.index]),
          fidelity: payloads[r.index].fidelity,
          trial: t + 1,
          trials: repeats,
          model: r.info.id,
          thinking: r.thinking,
          thinking_requested: r.requested || undefined,
          thinking_source: r.thinking_source,
          engine_thinking: resolved[r.index].thinking,
          input_digest: resolved[r.index].digest,
          route: resolved[r.index].route,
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
    if (reference) {
      // The saved answer of the replayed turn, compared like any other.
      const refId = `run-${runs.length * repeats + 1}`;
      await fs.mkdir(path.join(caseDir, "runs", refId), { recursive: true, mode: 0o700 });
      await fs.writeFile(path.join(caseDir, "runs", refId, "answer.md"), reference, { mode: 0o600 });
      (caseJson.runs as Array<Record<string, unknown>>).push({
        id: refId, label: "Original run", reference: true, config: runs.length + 1, trial: 1, trials: 1,
        alias: aliases[runs.length * repeats], original_input: original ? "saved" : "not saved",
        model: task.source.models_used?.length === 1 ? task.source.models_used[0] : task.source.models_used?.length ? task.source.models_used.join(" + ") : "not recorded",
        provider: task.source.models_used?.length === 1 ? task.source.models_used[0].split(":")[0] : undefined,
        status: "completed", timing: {}, output_file: `runs/${refId}/answer.md`,
        thinking_source: "not saved",
      });
    }
    const caseFile = path.join(caseDir, "case.json");
    await fs.writeFile(caseFile, JSON.stringify(caseJson, null, 2) + "\n", { mode: 0o600 });

    const executable = caseJson.runs.filter((run) => !(run as { reference?: boolean }).reference);
    const controllers = executable.map(() => new AbortController());
    // One lane per model ID: its runs (every trial, and every setting that
    // uses the same model) go one after another; different models overlap.
    // Trials that share a chosen folder they can change all take one lane.
    const laneOf = new Map<string, Array<{ run: (typeof caseJson.runs)[number]; i: number }>>();
    executable
      .map((run, i) => ({ run, i }))
      .sort((a, b) => a.run.trial - b.run.trial || a.run.config - b.run.config)
      .forEach((item) => {
        const key = workspace.sequential ? "shared-folder" : item.run.model;
        const lane = laneOf.get(key) ?? [];
        lane.push(item);
        laneOf.set(key, lane);
      });
    if (this.closing) throw new WorkspaceError("Eval is stopping.", 503);
    const done = runLanes(
      [...laneOf.values()].map((lane) => lane.map(({ run, i }) => () => {
        const payload = payloads[run.config - 1];
        return this.executeRun({
          caseDir,
          caseFile,
          runId: run.id,
          model: run.model,
          thinking: run.thinking,
          prompt: payload.user,
          // Without a chosen folder, each trial starts in its own new empty
          // folder in the case store.
          root: root ?? path.join(caseDir, "runs", run.id, "root"),
          skill,
          instructions: runs[run.config - 1].instructions,
          rootIsEmptyDir: !root,
          capture: input.capture_requests === true,
          role: role as SupportedRole | null,
          payload,
          expect: resolved[run.config - 1].digest,
          info: runs[run.config - 1].info,
          threadId: (run as { zdx_thread?: string }).zdx_thread,
          signal: controllers[i].signal,
        }).catch(() => this.patchRun(caseFile, run.id, {
          status: "failed", error: "Local files or trace cleanup failed. Check permissions before restarting Eval.",
          ...(input.capture_requests ? { trace: { status: "cleanup-failed" } } : {}),
        }));
      })),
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

  get busy() { return this.active.size > 0; }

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
    // Review scratch folders left by a stopped server hold resolved inputs.
    await fs.rm(path.join(this.dataDir, "scratch"), { recursive: true, force: true });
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
    role: SupportedRole | null;
    payload?: RunPayload;
    info?: ModelInfo;
    skill?: HtmlSkill;
    instructions?: string;
    threadId?: string;
    expect?: string;
    signal: AbortSignal;
  }): Promise<void> {
    if (opts.signal.aborted) {
      await this.patchRun(opts.caseFile, opts.runId, { status: "canceled", finished_at: new Date().toISOString() });
      return;
    }
    const runDir = path.join(opts.caseDir, "runs", opts.runId);
    await fs.mkdir(runDir, { recursive: true, mode: 0o700 });
    if (opts.rootIsEmptyDir && !opts.skill) await fs.mkdir(opts.root, { recursive: true, mode: 0o700 });
    const traceDir = opts.capture ? runTraceDir(opts.caseDir, opts.runId) : undefined;
    const artifactDir = opts.threadId && opts.role === "html-artifact-specialist"
      ? await threadArtifactDir(opts.threadId, trialEnv(this.zdxEnv(), runDir)) : undefined;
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
        role: opts.role ?? undefined,
        exec: opts.role || !opts.payload ? undefined : {
          system: opts.payload.system,
          tools: opts.payload.tools.mode === "none" ? [] : opts.payload.tools.names,
          stop: opts.payload.tools.mode === "offer",
        },
        threadId: opts.threadId,
        artifactDir,
        expect: opts.expect,
        signal: opts.signal,
        onProgress,
      });
      await patching;
      const obs = res.obs;
      const timing: Record<string, number> = { total_ms: res.durationMs };
      if (obs.ttft_ms !== undefined) timing.ttft_ms = obs.ttft_ms;
      if (obs.tokens_in !== undefined) timing.tokens_in = obs.tokens_in;
      if (obs.tokens_out !== undefined) timing.tokens_out = obs.tokens_out;
      const cost = estimateCost(opts.info, obs.usage);
      if (cost.cost_usd !== undefined) timing.cost_usd = cost.cost_usd;
      if (opts.payload?.tools.mode === "offer") {
        obs.answer = decisionAnswer(obs.answer, obs.tool_inputs ?? []);
      }
      patch = {
        ...progressPatch(obs),
        status: opts.signal.aborted ? "canceled" : res.error ? "failed" : "completed",
        finished_at: new Date().toISOString(),
        timing,
        served_by: obs.served_by,
        retries: obs.retries,
        effort_retries: obs.effort_retries,
        cost_basis: cost.cost_basis,
        ...(obs.usage ? { usage: obs.usage } : {}),
        ...(obs.tool_inputs ? { decision_calls: obs.tool_inputs.length } : {}),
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
              opts.rootIsEmptyDir ? "<run>/root" : opts.root,
              "exec",
              ...(opts.role ? ["--subagent", opts.role] : (opts.payload?.flags ?? []).map((f) => f === "--effective-system-prompt-file" ? "--effective-system-prompt-file <run>/system.txt" : f)),
              "-m",
              modelSpec(opts.model, opts.thinking),
              "--filter",
              EXPLORER_EVENT_FILTER.join(","),
              ...(opts.expect ? ["--eval-expect", opts.expect] : []),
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
