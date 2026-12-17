import type { Preparer } from "./prepare";
import { type HelperKind, type Preset, type TaskSpec, historicalAnswer, splitByTemplate } from "./task";
import { WorkspaceError } from "./workspace";

// Turns one explicitly selected saved thread into a frozen task. Nothing is
// listed or scanned: the user pastes an id, sees the preview, and opts in.

// One saved user message and what answered it before the next one. A tool
// call's `result` is the status of its saved result, or null when the
// thread saved none.
export interface ThreadTurn {
  text: string;
  context: string | null;
  sent: string;
  has_context: boolean;
  has_input_note: boolean;
  ts: string;
  answer?: string | null;
  models?: string[];
  tool_uses?: Array<{ name: string; input: unknown; result?: "ok" | "error" | null }>;
}

export interface ThreadInfo {
  id: string;
  title: string;
  origin_kind: string | null;
  subagent_name: string | null;
  parent_thread_id: string | null;
  persistent_profile: string | null;
  root: string | null;
  root_exists: boolean;
  user_messages: ThreadTurn[];
  assistant_messages: number;
  tool_calls: number;
  final_answer: string | null;
  models_used: string[];
  tokens_in: number;
  tokens_out: number;
  model_override: string | null;
  thinking_override: string | null;
  transcript: string;
  handoff_transcript: string;
  capabilities: string;
  event_count: number;
}

export interface HelperBaseline {
  kind: HelperKind;
  config_key: string;
  spec: string;
  model: string;
  thinking: string;
  thinking_source: string;
  default_rule: "low" | "inherit";
  caller_thinking: string;
  template: string;
}

export interface Baseline {
  default_model: string;
  default_thinking: string;
  helpers: HelperBaseline[];
  roles: Array<{ name: string; model?: string; thinking?: string; source?: string; tools?: string[] | null; error?: string; definition_model?: string | null; override_model?: string | null }>;
  tools: string[];
}

export type ImportUse = "exact" | "decision" | HelperKind;

const HELPER_NAMES: Record<HelperKind, string> = { tldr: "TLDR", handoff: "Handoff", read_thread: "Read Thread" };

const ROLE_PRESETS = new Set(["explorer", "oracle", "html-artifact-specialist"]);

export function helperOrigin(info: ThreadInfo): HelperKind | null {
  const m = info.origin_kind?.match(/^helper:(read_thread|tldr|handoff)$/);
  return (m?.[1] as HelperKind) ?? null;
}

// What a selected thread can be replayed as, with the honest label.
export function importOptions(info: ThreadInfo) {
  const options: Array<{ use: ImportUse; label: string; fidelity: "exact" | "reconstructed"; detail: string }> = [];
  const helper = helperOrigin(info);
  if (helper && info.user_messages.length) {
    options.push({ use: "exact", label: `Replay this ${HELPER_NAMES[helper]} run`, fidelity: "exact",
      detail: "Sends the input this helper run saved, byte for byte. Model and effort are yours to vary." });
  }
  if (info.origin_kind === "subagent" && info.subagent_name && ROLE_PRESETS.has(info.subagent_name) && info.user_messages.length) {
    options.push({ use: "exact", label: `Replay this ${info.subagent_name} task`, fidelity: "reconstructed",
      detail: "The task text is exact. The role prompt is rendered by this ZDX, and native tools run again on current files." });
  }
  if (info.persistent_profile === "orchestrator" && info.user_messages.length) {
    options.push({ use: "decision", label: "Test the orchestrator's decision on a message", fidelity: "reconstructed",
      detail: "One message with its saved runtime context. The system prompt is rendered now; earlier messages are not sent; tools are offered, never run." });
  }
  if (!helper) {
    for (const [use, label] of [["tldr", "TLDR of this thread"], ["handoff", "Handoff from this thread"], ["read_thread", "Read Thread on this thread"]] as const) {
      options.push({ use, label, fidelity: "reconstructed",
        detail: "Built now by the production formatter from the thread as saved. A past run may have seen fewer messages." });
    }
  }
  return options;
}

function helperBaseline(baseline: Baseline, kind: HelperKind): HelperBaseline {
  const found = baseline.helpers.find((h) => h.kind === kind);
  if (!found) throw new WorkspaceError("ZDX did not report this helper's settings.", 502);
  return found;
}

export async function buildImportedTask(
  preparer: Preparer,
  info: ThreadInfo,
  opts: { use: ImportUse; goal?: string; message_index?: number },
): Promise<{ task: TaskSpec; title: string }> {
  const option = importOptions(info).find((o) => o.use === opts.use);
  if (!option) throw new WorkspaceError("This thread cannot be replayed that way.");
  const baseline = await preparer.ask<Baseline>({ op: "baseline", ...(info.root && info.root_exists ? { root: info.root } : {}) });
  const notes: string[] = [];
  const now = new Date().toISOString();
  const source = {
    kind: "thread" as const,
    fidelity: option.fidelity,
    thread_id: info.id,
    origin_kind: info.origin_kind,
    title: info.title,
    imported_at: now,
    notes,
  };
  if (info.thinking_override) notes.push(`Thread effort override: ${info.thinking_override}.`);
  else notes.push("The original reasoning effort was not saved with the thread.");
  // A replayed turn is compared with what answered that turn, and its
  // models are the ones used before the next user message.
  const replayTurn = (index: number, extra: string) => {
    const turn = info.user_messages[index];
    const models = turn.models ?? [];
    notes.unshift(models.length ? `That turn used ${models.join(", ")}.` : "That turn recorded no model usage.");
    if (index === 0 && info.user_messages.length > 1) {
      notes.push(`This thread continued after its first request (${info.user_messages.length} user messages). Only the first request and the answer to it are used.`);
    }
    if (!turn.answer && !turn.tool_uses?.length) notes.push(`No ${extra} answer was saved for that turn.`);
    return { turn: index, models_used: models };
  };

  const base = { context: [], criteria: "", tools: { mode: "none" as const, names: [] as string[] }, system: null, runtime_context: null };
  const helper = helperOrigin(info);
  if (opts.use === "exact" && helper) {
    const b = helperBaseline(baseline, helper);
    const first = info.user_messages[0];
    const input = first.sent;
    const parts = splitByTemplate(b.template, input);
    let fields = { transcript: "", goal: "", capabilities: "" };
    let exact: string | undefined = input;
    if (parts) {
      fields = {
        transcript: parts.TRANSCRIPT ?? parts.THREAD_CONTENT ?? "",
        goal: parts.GOAL ?? parts.NEXT_MESSAGE ?? "",
        capabilities: parts.CAPABILITIES ?? "",
      };
      const again = await preparer.ask<{ prompt: string }>({ op: "render", kind: helper, template: b.template, ...fields });
      if (again.prompt === input) exact = undefined;
    }
    const turn = replayTurn(0, "helper");
    notes.push(exact === undefined
      ? "The current template reproduces the saved input byte for byte, so its wording can be edited per setup."
      : "The current template does not reproduce the saved input, so it is sent exactly as saved and its wording cannot be edited.");
    notes.push("Helpers send no system prompt and no tools.");
    if (first.answer) notes.push("The answer to that request is kept for reference.");
    const task: TaskSpec = {
      ...base,
      preset: helper,
      kind: "helper",
      user: "",
      helper: { kind: helper, template: b.template, ...(exact === undefined ? fields : { transcript: "", goal: fields.goal, capabilities: "" }), exact_input: exact },
      source: { ...source, ...turn, original_answer: first.answer ?? undefined,
        original_input: first.answer ? { system: null, user: input, notes: [] } : undefined },
      baseline: { model: b.model, thinking: b.thinking, thinking_source: b.thinking_source, config_key: b.config_key, default_rule: b.default_rule, caller_thinking: b.caller_thinking },
    };
    return { task, title: `${HELPER_NAMES[helper]} replay · ${info.title}` };
  }
  if (opts.use === "exact" && info.subagent_name && ROLE_PRESETS.has(info.subagent_name)) {
    const role = baseline.roles.find((r) => r.name === info.subagent_name);
    const first = info.user_messages[0];
    const turn = replayTurn(0, "role");
    notes.push("The role prompt is not saved with a run; this ZDX renders it again.");
    notes.push("Native tools run again against current files and services, so their results can differ.");
    const task: TaskSpec = {
      ...base,
      preset: info.subagent_name as Preset,
      kind: "role",
      user: first.text,
      source: { ...source, ...turn, original_answer: first.answer ?? undefined,
        original_input: first.answer ? { system: null, user: first.text, notes: [] } : undefined },
      baseline: role?.model ? { model: role.model, thinking: role.thinking, thinking_source: "role setting" } : undefined,
    };
    return { task, title: `Replay ${info.subagent_name} · ${info.title}` };
  }
  if (opts.use === "decision") {
    const index = opts.message_index ?? info.user_messages.length - 1;
    const message = info.user_messages[index];
    if (!message) throw new WorkspaceError("Choose a message from this thread.");
    // The thread's own chat picks the orchestrator profile and its saved
    // folder the root; ZDX says when either is missing now.
    const role = await preparer.ask<{ system_prompt: string; tools: string[]; notes: string[]; model: string; thinking: string; surface: string }>({
      op: "role", name: "orchestrator", surface: info.id.startsWith("telegram-") ? "telegram" : "exec", thread_id: info.id,
    });
    const turn = replayTurn(index, "orchestrator");
    notes.push(...role.notes);
    notes.push(message.has_context
      ? "The runtime context block is the one saved with that message."
      : "That message was saved without a runtime context block.");
    if (message.has_input_note) notes.push("That message also carried a live-worker note, which is not replayed.");
    notes.push(`Message ${index + 1} of ${info.user_messages.length}. ${index > 0 ? `${index} earlier message${index > 1 ? "s are" : " is"} not sent.` : ""}`.trim());
    const original = message.answer || message.tool_uses?.length
      ? historicalAnswer(message.answer ?? null, message.tool_uses ?? [])
      : undefined;
    if (original && message.tool_uses?.length) {
      notes.push("The original answer lists the tool calls that turn made, as the thread saved them, with each saved result's status. Their output is not shown.");
    }
    const task: TaskSpec = {
      ...base,
      preset: "orchestrator",
      kind: "decision",
      system: role.system_prompt,
      user: message.text,
      runtime_context: message.context,
      tools: { mode: "offer", names: role.tools.map((t) => t.toLowerCase()) },
      source: { ...source, ...turn, original_answer: original,
        // The message as that turn sent it; the system prompt it was sent
        // was not saved, and the one rendered now is not used in its place.
        original_input: original ? { system: null, user: message.sent,
          notes: ["The system prompt that turn was sent was not saved, so the judge sees the saved message only."] } : undefined },
      baseline: { model: role.model, thinking: role.thinking, thinking_source: `orchestrator profile (${role.surface})` },
    };
    return { task, title: `Decision · ${info.title}` };
  }
  const kind = opts.use as HelperKind;
  const b = helperBaseline(baseline, kind);
  const goal = (opts.goal ?? "").trim();
  if (kind !== "tldr" && !goal) throw new WorkspaceError(kind === "handoff" ? "Write the next message for the handoff." : "Write the goal to answer from the thread.");
  notes.unshift("No earlier run of this helper on this thread is used: there is no original answer to compare.");
  notes.push("Built now by the production formatter from the thread as saved; a past run may have seen fewer messages.");
  notes.push("The transcript holds every saved message, including tool calls and their results and any saved reasoning. Check it in the review before sending.");
  if (kind === "handoff") {
    notes.push(info.root_exists
      ? "Capabilities are listed for the thread's folder as configured now."
      : "The thread's folder is missing, so no capabilities are listed.");
    notes.push("Eval compares the generated background only. Production wraps it in a seed with a header and your message, and starts no topic here.");
  }
  if (kind === "read_thread") notes.push("Production adds 'Parent handoff thread: <id>' to the answer when the thread has one.");
  const task: TaskSpec = {
    ...base,
    preset: kind,
    kind: "helper",
    user: "",
    helper: {
      kind,
      template: b.template,
      transcript: kind === "handoff" ? info.handoff_transcript : info.transcript,
      goal,
      capabilities: kind === "handoff" ? info.capabilities : "",
    },
    source,
    baseline: { model: b.model, thinking: b.thinking, thinking_source: b.thinking_source, config_key: b.config_key, default_rule: b.default_rule, caller_thinking: b.caller_thinking },
  };
  return { task, title: `${HELPER_NAMES[kind]} · ${info.title}` };
}

// A short, private preview of a selected thread for the import dialog.
export function previewThread(info: ThreadInfo) {
  const clip = (s: string, n = 1200) => (s.length > n ? `${s.slice(0, n)}…` : s);
  return {
    id: info.id,
    title: info.title,
    origin_kind: info.origin_kind,
    subagent_name: info.subagent_name,
    persistent_profile: info.persistent_profile,
    root_exists: info.root_exists,
    user_messages: info.user_messages.map((m, i) => ({ index: i, chars: m.text.length, preview: clip(m.text, 280), has_context: m.has_context, ts: m.ts,
      answered: Boolean(m.answer || m.tool_uses?.length), models: m.models ?? [] })),
    assistant_messages: info.assistant_messages,
    tool_calls: info.tool_calls,
    models_used: info.models_used,
    tokens_in: info.tokens_in,
    tokens_out: info.tokens_out,
    transcript_chars: info.transcript.length,
    first_input: info.user_messages[0] ? clip(info.user_messages[0].sent) : "",
    first_answer: info.user_messages[0]?.answer ? clip(info.user_messages[0].answer, 600) : null,
    continued: info.user_messages.length > 1,
    options: importOptions(info),
  };
}
