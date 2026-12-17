import { createHash } from "node:crypto";
import type { Preparer } from "./prepare";
import { WorkspaceError } from "./workspace";

// One experiment's frozen input. Every preset is a starting point for the
// same shape: what Eval sends, how, and what a good answer does.
export const PRESETS = [
  "custom",
  "read_thread",
  "tldr",
  "handoff",
  "explorer",
  "oracle",
  "html-artifact-specialist",
  "orchestrator",
] as const;
export type Preset = (typeof PRESETS)[number];

// How a run is sent:
// - custom: your system prompt (or none) and user message, tools as chosen.
// - helper: the production helper input, no system prompt, no tools.
// - role: native `exec --subagent <role>` (the role renders its own prompt).
// - decision: a frozen system prompt and tools offered but never run.
export type TaskKind = "custom" | "helper" | "role" | "decision";
export type HelperKind = "read_thread" | "tldr" | "handoff";
export type ToolMode = "none" | "offer" | "run";
export type Fidelity = "new" | "exact" | "reconstructed" | "edited";

export interface ContextItem {
  label: string;
  kind: "text" | "file";
  content: string;
}

export interface HelperParts {
  kind: HelperKind;
  template: string;
  transcript: string;
  goal: string;
  capabilities: string;
  // A replayed helper input kept byte for byte when no template split
  // reproduces it; template variants are then not available.
  exact_input?: string;
}

export interface TaskSource {
  kind: "manual" | "preset" | "thread" | "case";
  fidelity: Fidelity;
  thread_id?: string;
  case_id?: string;
  origin_kind?: string | null;
  title?: string;
  notes: string[];
  // The replayed turn: which user message, and the models and answer that
  // followed it in the saved thread.
  turn?: number;
  models_used?: string[];
  original_answer?: string;
  // The input that answer replied to, frozen at import and never edited:
  // the original answer is judged against this, not the current task.
  // `notes` say what of it was not saved.
  original_input?: OriginalInput;
  imported_at?: string;
}

export interface OriginalInput {
  system: string | null;
  user: string;
  notes: string[];
}

export interface TaskSpec {
  preset: Preset;
  kind: TaskKind;
  system: string | null;
  user: string;
  context: ContextItem[];
  helper?: HelperParts;
  runtime_context?: string | null;
  tools: { mode: ToolMode; names: string[] };
  criteria: string;
  source: TaskSource;
  baseline?: { model?: string; thinking?: string; thinking_source?: string; config_key?: string; default_rule?: "low" | "inherit"; caller_thinking?: string };
}

export interface ConfigInput {
  name?: string;
  model: string;
  thinking?: string;
  system?: string;
  template?: string;
  instructions?: string;
}

export const TASK_LIMITS = {
  maxSystem: 400_000,
  maxUser: 400_000,
  maxContextItems: 12,
  maxContextChars: 1_000_000,
  maxTranscript: 3_000_000,
  maxCriteria: 4_000,
  maxTemplate: 100_000,
};

// Tools a custom run may execute. The rest can only be offered: their calls
// are recorded and never run (`exec --stop-at-tool-calls`). Telegram,
// orchestrator controls, subagents and skill scripts never run from Eval.
export const RUNNABLE_TOOLS = new Set([
  "read", "grep", "glob", "bash", "edit", "write", "apply_patch", "web_search", "fetch_webpage", "todo_write", "git", "gh_api",
]);

// Tools that can change files. In a custom run they run only in a private
// empty folder per trial, never in a folder you choose.
export const WRITE_TOOLS = new Set(["bash", "edit", "write", "apply_patch"]);

const KIND_OF: Record<Preset, TaskKind> = {
  custom: "custom",
  read_thread: "helper",
  tldr: "helper",
  handoff: "helper",
  explorer: "role",
  oracle: "role",
  "html-artifact-specialist": "role",
  orchestrator: "decision",
};

function text(value: unknown, max: number, label: string): string {
  if (value === undefined || value === null) return "";
  if (typeof value !== "string") throw new WorkspaceError(`${label} must be text.`);
  if (value.includes("\0")) throw new WorkspaceError(`${label} contains a NUL byte.`);
  if (value.length > max) throw new WorkspaceError(`${label} is too long (${max.toLocaleString("en-US")} characters at most).`);
  return value;
}

function strings(value: unknown): string[] {
  return Array.isArray(value) ? value.filter((v): v is string => typeof v === "string").slice(0, 40) : [];
}

function originalInput(value: unknown): OriginalInput | undefined {
  if (!value || typeof value !== "object") return undefined;
  const v = value as Record<string, unknown>;
  if (typeof v.user !== "string") return undefined;
  return {
    system: typeof v.system === "string" ? text(v.system, TASK_LIMITS.maxSystem, "Original system prompt") : null,
    user: text(v.user, TASK_LIMITS.maxTranscript, "Original input"),
    notes: strings(v.notes).map((n) => n.slice(0, 400)),
  };
}

// Validates a task from the browser or a saved setup. Fields that do not
// belong to the preset's kind are dropped, so a request cannot smuggle a
// system prompt into a helper run or tools into a decision run.
export function normalizeTask(raw: unknown, knownTools: string[]): TaskSpec {
  if (!raw || typeof raw !== "object") throw new WorkspaceError("Missing task.");
  const t = raw as Record<string, unknown>;
  const preset = String(t.preset) as Preset;
  if (!PRESETS.includes(preset)) throw new WorkspaceError(`Unknown preset: ${String(t.preset)}`);
  const kind = KIND_OF[preset];
  const source = (t.source && typeof t.source === "object" ? t.source : {}) as Record<string, unknown>;
  const fidelity = ["new", "exact", "reconstructed", "edited"].includes(String(source.fidelity)) ? source.fidelity as Fidelity : "new";
  const task: TaskSpec = {
    preset,
    kind,
    system: null,
    user: "",
    context: [],
    tools: { mode: "none", names: [] },
    criteria: text(t.criteria, TASK_LIMITS.maxCriteria, "Success criteria").trim(),
    source: {
      kind: ["manual", "preset", "thread", "case"].includes(String(source.kind)) ? source.kind as TaskSource["kind"] : "manual",
      fidelity,
      thread_id: typeof source.thread_id === "string" ? source.thread_id.slice(0, 200) : undefined,
      case_id: typeof source.case_id === "string" && /^[a-f0-9]{32}$/.test(source.case_id) ? source.case_id : undefined,
      origin_kind: typeof source.origin_kind === "string" ? source.origin_kind.slice(0, 60) : null,
      title: typeof source.title === "string" ? source.title.slice(0, 200) : undefined,
      notes: strings(source.notes).map((n) => n.slice(0, 400)),
      turn: Number.isInteger(source.turn) && Number(source.turn) >= 0 ? Number(source.turn) : undefined,
      models_used: strings(source.models_used).map((n) => n.slice(0, 120)),
      original_answer: typeof source.original_answer === "string" ? text(source.original_answer, TASK_LIMITS.maxUser, "Original answer") : undefined,
      original_input: originalInput(source.original_input),
      imported_at: typeof source.imported_at === "string" ? source.imported_at.slice(0, 40) : undefined,
    },
  };
  if (t.baseline && typeof t.baseline === "object") {
    const b = t.baseline as Record<string, unknown>;
    task.baseline = {
      model: typeof b.model === "string" ? b.model.slice(0, 200) : undefined,
      thinking: typeof b.thinking === "string" ? b.thinking.slice(0, 20) : undefined,
      thinking_source: typeof b.thinking_source === "string" ? b.thinking_source.slice(0, 120) : undefined,
      config_key: typeof b.config_key === "string" ? b.config_key.slice(0, 60) : undefined,
      default_rule: b.default_rule === "inherit" ? "inherit" : b.default_rule === "low" ? "low" : undefined,
      caller_thinking: typeof b.caller_thinking === "string" ? b.caller_thinking.slice(0, 20) : undefined,
    };
  }
  if (kind === "custom" || kind === "decision") {
    const system = text(t.system, TASK_LIMITS.maxSystem, "System prompt");
    task.system = system.trim() ? system : null;
  }
  if (kind !== "helper") task.user = text(t.user, TASK_LIMITS.maxUser, "User message");
  if (kind === "custom") {
    const items = Array.isArray(t.context) ? t.context : [];
    if (items.length > TASK_LIMITS.maxContextItems) throw new WorkspaceError("Too many context items.");
    let total = 0;
    task.context = items.map((item, i) => {
      const c = (item ?? {}) as Record<string, unknown>;
      const content = text(c.content, TASK_LIMITS.maxContextChars, `Context ${i + 1}`);
      total += content.length;
      const label = text(c.label, 120, "Context label").trim().replace(/[\r\n"<>]/g, " ") || `context ${i + 1}`;
      return { label, kind: c.kind === "file" ? "file" as const : "text" as const, content };
    }).filter((c) => c.content.trim());
    if (total > TASK_LIMITS.maxContextChars) throw new WorkspaceError("Context is too long.");
  }
  if (kind === "helper") {
    const h = (t.helper ?? {}) as Record<string, unknown>;
    task.helper = {
      kind: preset as HelperKind,
      template: text(h.template, TASK_LIMITS.maxTemplate, "Template"),
      transcript: text(h.transcript, TASK_LIMITS.maxTranscript, "Transcript"),
      goal: text(h.goal, TASK_LIMITS.maxUser, "Goal"),
      capabilities: text(h.capabilities, TASK_LIMITS.maxUser, "Capabilities"),
      exact_input: typeof h.exact_input === "string" && h.exact_input
        ? text(h.exact_input, TASK_LIMITS.maxTranscript, "Saved input") : undefined,
    };
  }
  if (kind === "decision") {
    task.runtime_context = text(t.runtime_context, TASK_LIMITS.maxUser, "Runtime context") || null;
  }
  const tools = (t.tools ?? {}) as Record<string, unknown>;
  const mode = tools.mode === "offer" || tools.mode === "run" ? tools.mode : "none";
  const names = [...new Set(strings(tools.names).map((n) => n.trim().toLowerCase()).filter(Boolean))];
  if (kind === "custom") {
    task.tools = { mode: names.length ? mode : "none", names: mode === "none" ? [] : names };
  } else if (kind === "decision") {
    task.tools = { mode: "offer", names };
  }
  for (const name of task.tools.names) {
    if (!knownTools.includes(name)) throw new WorkspaceError(`Unknown tool: ${name}`);
    if (task.tools.mode === "run" && !RUNNABLE_TOOLS.has(name)) {
      throw new WorkspaceError(`Eval does not run ${name}. Offer it instead: calls are recorded, never run.`);
    }
  }
  return task;
}

// The user message a custom run sends: the task, then each context item in
// a labelled block. Shown verbatim in the review before anything is sent.
export function composeUser(task: TaskSpec): string {
  const blocks = task.context.map((c) => `<context name="${c.label}">\n${c.content.replace(/\s+$/, "")}\n</context>`);
  return [task.user.replace(/\s+$/, ""), ...blocks].filter(Boolean).join("\n\n");
}

export interface RunPayload {
  config: number;
  name: string;
  spec: string;
  system: string | null;
  user: string;
  tools: { mode: ToolMode | "native"; names: string[] };
  flags: string[];
  variant: { system?: boolean; template?: boolean; instructions?: boolean };
  // The label of this setup's input: a variant that changes a replayed
  // input's wording is edited, whatever the task says.
  fidelity: Fidelity;
  // HTML instruction variants are staged as files, so the payload carries
  // their hash rather than the text.
  instructions_sha256?: string;
}

export function specOf(model: string, thinking?: string) {
  return thinking ? `${model}@${thinking}` : model;
}

// The answer a run that stopped at its tool calls is compared on: its text,
// then each call it made, none of which ran.
export function decisionAnswer(text: string | null, calls: Array<{ name: string; input: unknown }>): string {
  return answerWithCalls(text, calls, "**Tool calls (offered only, not run)**", () => "");
}

// A replayed turn's saved answer: its text, then the calls it made, as the
// saved thread recorded them. A call's saved result says it finished; Eval
// does not know more than that, and with no saved result it says so.
export function historicalAnswer(text: string | null, calls: Array<{ name: string; input: unknown; result?: "ok" | "error" | null }>): string {
  return answerWithCalls(text, calls, "**Tool calls (from the saved thread)**", (c) =>
    c.result === "ok" ? " · saved result: ok" : c.result === "error" ? " · saved result: error" : " · no saved result");
}

function answerWithCalls<T extends { name: string; input: unknown }>(text: string | null, calls: T[], heading: string, status: (call: T) => string): string {
  const parts = [text?.trim() ?? ""];
  if (calls.length) {
    parts.push(`${heading}\n\n${calls.map((c, i) => {
      const body = JSON.stringify(c.input, null, 2) ?? "null";
      return `${i + 1}. \`${c.name}\`${status(c)}\n\n\`\`\`json\n${body.length > 20_000 ? `${body.slice(0, 20_000)}\n…` : body}\n\`\`\``;
    }).join("\n\n")}`);
  } else {
    parts.push("_No tool calls._");
  }
  return parts.filter(Boolean).join("\n\n");
}

function payloadFidelity(task: TaskSpec, variant: RunPayload["variant"]): Fidelity {
  const replay = task.source.fidelity === "exact" || task.source.fidelity === "reconstructed";
  return replay && (variant.system || variant.template || variant.instructions) ? "edited" : task.source.fidelity;
}

// Exactly what each configuration sends. Helper inputs are rendered by
// `zdx eval-prepare` with the production builder, never in this file.
export async function buildPayloads(task: TaskSpec, configs: ConfigInput[], preparer: Preparer): Promise<RunPayload[]> {
  const out: RunPayload[] = [];
  for (const [i, c] of configs.entries()) {
    const spec = specOf(c.model, c.thinking);
    const name = c.name ?? `Setup ${i + 1}`;
    if (task.kind === "helper") {
      const h = task.helper!;
      const template = c.template !== undefined ? text(c.template, TASK_LIMITS.maxTemplate, "Template") : h.template;
      let user: string;
      if (h.exact_input !== undefined && (c.template === undefined || c.template === h.template)) {
        user = h.exact_input;
      } else {
        if (h.exact_input !== undefined && !h.transcript) {
          throw new WorkspaceError("This saved input could not be split into its template parts, so its wording cannot be edited.");
        }
        user = (await preparer.ask<{ prompt: string }>({
          op: "render", kind: h.kind, template, transcript: h.transcript, goal: h.goal, capabilities: h.capabilities,
        })).prompt;
      }
      if (!user.trim()) throw new WorkspaceError("The helper input is empty.");
      const variant = { template: c.template !== undefined && c.template !== h.template };
      out.push({
        config: i + 1, name, spec, system: null, user,
        tools: { mode: "none", names: [] },
        flags: ["--no-system-prompt", "--no-tools", "--no-background-commands"],
        variant,
        fidelity: payloadFidelity(task, variant),
      });
    } else if (task.kind === "role") {
      if (!task.user.trim()) throw new WorkspaceError("Write the task.");
      const variant = { instructions: c.instructions !== undefined };
      out.push({
        config: i + 1, name, spec, system: null, user: task.user.trim(),
        tools: { mode: "native", names: [] },
        flags: ["--subagent", task.preset],
        variant,
        fidelity: payloadFidelity(task, variant),
        ...(c.instructions !== undefined ? { instructions_sha256: createHash("sha256").update(c.instructions).digest("hex") } : {}),
      });
    } else {
      const system = c.system !== undefined ? text(c.system, TASK_LIMITS.maxSystem, "System prompt") : task.system ?? "";
      const base = task.kind === "custom" ? composeUser(task) : task.user.trim();
      if (!base.trim()) throw new WorkspaceError("Write the user message.");
      const user = task.kind === "decision" && task.runtime_context ? `${task.runtime_context}\n\n${base}` : base;
      const { mode, names } = task.tools;
      const flags = [
        system.trim() ? "--effective-system-prompt-file" : "--no-system-prompt",
        ...(names.length && mode !== "none" ? ["--tools", names.join(",")] : ["--no-tools"]),
        "--no-background-commands",
        ...(mode === "offer" && names.length ? ["--stop-at-tool-calls"] : []),
      ];
      const variant = { system: c.system !== undefined && c.system !== (task.system ?? "") };
      out.push({
        config: i + 1, name, spec, system: system.trim() ? system : null, user,
        tools: { mode: names.length ? mode : "none", names },
        flags,
        variant,
        fidelity: payloadFidelity(task, variant),
      });
    }
  }
  return out;
}

// What a run is sent, apart from model and effort: two tasks with the same
// fingerprint send the same input.
export function inputFingerprint(task: TaskSpec): string {
  return createHash("sha256").update(JSON.stringify([
    task.kind, task.preset, task.system, task.user, task.context, task.helper ?? null, task.runtime_context ?? null, task.tools,
  ])).digest("hex");
}

// The hash a launch must carry: everything the review showed and every
// setting that decides what is sent, where it runs, and what is stored.
export function payloadHash(reviewed: unknown): string {
  return createHash("sha256").update(JSON.stringify(reviewed)).digest("hex");
}

// Splits a saved helper input back into its template parts, assuming the
// template's literal text is unchanged. The caller must render the parts
// again and compare: only a byte-for-byte match counts.
export function splitByTemplate(template: string, input: string): Record<string, string> | null {
  const re = /\{\{([A-Z_]+)\}\}/g;
  const literals: string[] = [];
  const names: string[] = [];
  let last = 0;
  for (const m of template.matchAll(re)) {
    literals.push(template.slice(last, m.index));
    names.push(m[1]);
    last = m.index! + m[0].length;
  }
  literals.push(template.slice(last));
  // The child run receives the trimmed prompt.
  const head = literals[0].replace(/^\s+/, "");
  const tail = literals[literals.length - 1].replace(/\s+$/, "");
  if (!input.startsWith(head) || !input.endsWith(tail) || input.length < head.length + tail.length) return null;
  let rest = input.slice(head.length, input.length - tail.length);
  const parts: Record<string, string> = {};
  for (let i = 0; i < names.length; i++) {
    const next = i + 1 < names.length ? literals[i + 1] : null;
    if (next === null) {
      parts[names[i]] = rest;
      break;
    }
    // The transcript can hold anything, so it ends at the last match of the
    // literal that follows it; short fields end at the first.
    const at = names[i] === "THREAD_CONTENT" || names[i] === "TRANSCRIPT" ? rest.lastIndexOf(next) : rest.indexOf(next);
    if (at < 0) return null;
    parts[names[i]] = rest.slice(0, at);
    rest = rest.slice(at + next.length);
  }
  return parts;
}
