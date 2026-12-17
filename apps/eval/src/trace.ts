import fs from "node:fs/promises";
import path from "node:path";
import { digest } from "./instructions";
import type { RequestEvidence } from "./schema";

// ZDX `--debug-trace <dir>` writes `<name>_<ms>_<n>_request.json` (the exact
// body the zdx client serialized) and `<name>_<ms>_<n>_response.sse` per
// provider request. No headers are written. zbench keeps the request bodies,
// deletes the raw response streams after the run, and only reads files that
// match this pattern inside the run's own trace folder.
const REQUEST_RE = /^([A-Za-z0-9_]{1,32})_(\d{1,16})_(\d{1,9})_request\.json$/;
const RESPONSE_RE = /^([A-Za-z0-9_]{1,32})_(\d{1,16})_(\d{1,9})_response\.sse$/;
const MAX_REQUEST_BYTES = 25 * 1024 * 1024;

export const TRACE_DIR_NAME = "trace";

export const UNTRACED_PROVIDERS = new Set(["google-antigravity"]);

export interface TraceCallFile {
  file: string;
  ms: number;
  n: number;
  request_bytes: number;
  // null: ZDX wrote no response stream; undefined: not known (stream deleted
  // without a manifest record).
  response_bytes: number | null | undefined;
}

export interface TraceFinalizeResult {
  status: "captured" | "empty";
  calls: TraceCallFile[];
  request_bytes: number;
  responses_deleted: number;
}

export function runTraceDir(caseDir: string, runId: string): string {
  return path.join(caseDir, "runs", runId, TRACE_DIR_NAME);
}

const MANIFEST = "zbench-manifest.json";

// Response streams are deleted after a run; the manifest keeps whether each
// request had one and its size.
async function readManifest(dir: string): Promise<Record<string, number | null> | null> {
  try {
    if (!(await fs.lstat(path.join(dir, MANIFEST))).isFile()) return null;
    const m = JSON.parse(await fs.readFile(path.join(dir, MANIFEST), "utf8"));
    return m && typeof m.responses === "object" ? m.responses : null;
  } catch {
    return null;
  }
}

async function traceExists(dir: string): Promise<boolean> {
  for (const part of [path.dirname(path.dirname(dir)), path.dirname(dir), dir]) {
    const info = await fs.lstat(part).catch((err) => {
      if (err.code !== "ENOENT") throw err;
      return null;
    });
    if (!info) return false;
    if (!info.isDirectory()) throw new Error("Unsafe trace directory.");
  }
  return true;
}

async function listCalls(dir: string): Promise<{ calls: TraceCallFile[]; responses: string[] }> {
  if (!(await traceExists(dir))) return { calls: [], responses: [] };
  const names = await fs.readdir(dir);
  const sizes = new Map<string, number>();
  for (const name of names) {
    if (!REQUEST_RE.test(name) && !RESPONSE_RE.test(name)) continue;
    const st = await fs.lstat(path.join(dir, name)).catch(() => null);
    if (st?.isFile()) sizes.set(name, st.size);
  }
  const manifest = await readManifest(dir);
  const calls: TraceCallFile[] = [];
  for (const [name, size] of sizes) {
    const m = REQUEST_RE.exec(name);
    if (!m) continue;
    const response = name.replace(/_request\.json$/, "_response.sse");
    calls.push({
      file: name,
      ms: Number(m[2]),
      n: Number(m[3]),
      request_bytes: size,
      response_bytes: sizes.has(response)
        ? sizes.get(response)!
        : manifest && name in manifest
          ? manifest[name]
          : undefined,
    });
  }
  calls.sort((a, b) => a.n - b.n || a.ms - b.ms);
  return { calls, responses: [...sizes.keys()].filter((n) => RESPONSE_RE.test(n)) };
}

// After a run: delete raw response streams, make request files owner-only,
// and return what was captured.
export async function finalizeTrace(dir: string): Promise<TraceFinalizeResult> {
  const listed = await listCalls(dir);
  const responses = listed.responses;
  const old = await readManifest(dir);
  // Before a manifest exists, a request without a stream file had no response.
  const calls = listed.calls.map((c) => ({ ...c, response_bytes: c.response_bytes ?? old?.[c.file] ?? null }));
  for (const name of responses) await fs.unlink(path.join(dir, name));
  if (calls.length) {
    const responsesByRequest = Object.fromEntries(calls.map((c) => [c.file, c.response_bytes]));
    const file = path.join(dir, MANIFEST);
    const temp = `${file}.${crypto.randomUUID()}`;
    await fs.writeFile(temp, JSON.stringify({ responses: responsesByRequest }), { mode: 0o600, flag: "wx" });
    await fs.rename(temp, file);
  }
  for (const c of calls) await fs.chmod(path.join(dir, c.file), 0o600);
  if (calls.length || responses.length) await fs.chmod(dir, 0o700);
  return {
    status: calls.length ? "captured" : "empty",
    calls,
    request_bytes: calls.reduce((s, c) => s + c.request_bytes, 0),
    responses_deleted: responses.length,
  };
}

export async function removeTraceDir(dir: string): Promise<boolean> {
  if (!(await traceExists(dir))) return false;
  await fs.rm(dir, { recursive: true, force: true });
  return true;
}

type Json = unknown;

export interface ViewBlock {
  kind: "text" | "tool_call" | "tool_result" | "other";
  label?: string;
  text: string;
}

export interface ViewMessage {
  role: string;
  blocks: ViewBlock[];
  raw: Json;
}

export interface CallView {
  index: number;
  file: string;
  request_bytes: number;
  response_captured: boolean | null;
  route: "anthropic-messages" | "chat-completions" | "responses" | "gemini" | "unknown";
  model: string | null;
  system: { text: string; source: string; blocks: number } | null;
  messages: ViewMessage[];
  tools: Array<{ name: string; description: string; schema: Json }>;
  settings: Record<string, Json>;
  raw: string;
}

function str(v: unknown): string {
  if (typeof v === "string") return v;
  return JSON.stringify(v, null, 2) ?? "";
}

function textOfParts(parts: unknown): string {
  if (typeof parts === "string") return parts;
  if (!Array.isArray(parts)) return str(parts);
  return parts
    .map((p) => (p && typeof p === "object" && typeof (p as { text?: unknown }).text === "string" ? (p as { text: string }).text : str(p)))
    .join("\n\n");
}

function blocksFromContent(content: unknown): ViewBlock[] {
  if (typeof content === "string") return [{ kind: "text", text: content }];
  if (!Array.isArray(content)) return content == null ? [] : [{ kind: "other", text: str(content) }];
  return content.map((b): ViewBlock => {
    const o = (b ?? {}) as Record<string, unknown>;
    const type = String(o.type ?? "");
    if (typeof o.text === "string" && (type === "text" || type === "input_text" || type === "output_text" || !type)) {
      return { kind: "text", text: o.text };
    }
    if (type === "tool_use") return { kind: "tool_call", label: String(o.name ?? ""), text: str(o.input) };
    if (type === "tool_result") return { kind: "tool_result", label: String(o.tool_use_id ?? ""), text: textOfParts(o.content) };
    if (o.functionCall) {
      const fc = o.functionCall as Record<string, unknown>;
      return { kind: "tool_call", label: String(fc.name ?? ""), text: str(fc.args) };
    }
    if (o.functionResponse) {
      const fr = o.functionResponse as Record<string, unknown>;
      return { kind: "tool_result", label: String(fr.name ?? ""), text: str(fr.response) };
    }
    return { kind: "other", label: type || undefined, text: str(o) };
  });
}

function viewMessage(m: unknown): ViewMessage {
  const o = (m ?? {}) as Record<string, unknown>;
  const type = typeof o.type === "string" ? o.type : "";
  if (type === "function_call") {
    return { role: "assistant", blocks: [{ kind: "tool_call", label: String(o.name ?? ""), text: str(o.arguments) }], raw: m };
  }
  if (type === "function_call_output") {
    return { role: "tool", blocks: [{ kind: "tool_result", label: String(o.call_id ?? ""), text: str(o.output) }], raw: m };
  }
  const role = String(o.role ?? (type || "unknown"));
  const blocks = blocksFromContent(o.content ?? o.parts);
  if (Array.isArray(o.tool_calls)) {
    for (const tc of o.tool_calls as Array<Record<string, unknown>>) {
      const fn = (tc.function ?? {}) as Record<string, unknown>;
      blocks.push({ kind: "tool_call", label: String(fn.name ?? ""), text: str(fn.arguments) });
    }
  }
  if (role === "tool" && blocks.length && typeof o.tool_call_id === "string") {
    blocks.forEach((b) => {
      b.kind = "tool_result";
      b.label = String(o.tool_call_id);
    });
  }
  return { role, blocks, raw: m };
}

function detectRoute(body: Record<string, unknown>): CallView["route"] {
  if (Array.isArray(body.contents)) return "gemini";
  if (Array.isArray(body.input) || typeof body.instructions === "string") return "responses";
  if (!Array.isArray(body.messages)) return "unknown";
  if (body.system !== undefined) return "anthropic-messages";
  const msgs = body.messages as Array<Record<string, unknown>>;
  const tools = Array.isArray(body.tools) ? (body.tools as Array<Record<string, unknown>>) : [];
  if (msgs.some((m) => m?.role === "system" || m?.role === "developer" || m?.role === "tool" || Array.isArray(m?.tool_calls))) return "chat-completions";
  if (tools.some((t) => t.function)) return "chat-completions";
  if (tools.some((t) => t.input_schema)) return "anthropic-messages";
  return "chat-completions";
}

export function buildCallView(body: Record<string, unknown>, meta: TraceCallFile, index: number, raw: string): CallView {
  const route = detectRoute(body);

  let system: CallView["system"] = null;
  let msgs: unknown[] = [];
  const consumed = new Set<string>();
  if (route === "gemini") {
    consumed.add("contents").add("systemInstruction");
    const si = body.systemInstruction as Record<string, unknown> | undefined;
    if (si) system = { text: textOfParts(si.parts), source: "systemInstruction", blocks: Array.isArray(si.parts) ? si.parts.length : 1 };
    msgs = body.contents as unknown[];
  } else if (route === "responses") {
    consumed.add("input").add("instructions");
    const input = Array.isArray(body.input) ? (body.input as Array<Record<string, unknown>>) : [];
    const sys = input.filter((m) => m?.role === "system" || m?.role === "developer");
    const parts = [
      ...(typeof body.instructions === "string" ? [body.instructions] : []),
      ...sys.map((m) => textOfParts(m.content)),
    ];
    if (parts.length) {
      system = {
        text: parts.join("\n\n"),
        source: [typeof body.instructions === "string" ? "instructions" : "", sys.length ? `${sys.length} system/developer input item(s)` : ""].filter(Boolean).join(" + "),
        blocks: parts.length,
      };
    }
    msgs = input.filter((m) => !(m?.role === "system" || m?.role === "developer"));
  } else if (route === "anthropic-messages" || route === "chat-completions") {
    consumed.add("messages").add("system");
    const all = body.messages as Array<Record<string, unknown>>;
    if (body.system !== undefined) {
      system = { text: textOfParts(body.system), source: "system", blocks: Array.isArray(body.system) ? body.system.length : 1 };
      msgs = all;
    } else {
      const sys = all.filter((m) => m?.role === "system" || m?.role === "developer");
      if (sys.length) system = { text: sys.map((m) => textOfParts(m.content)).join("\n\n"), source: `${sys.length} system/developer message(s)`, blocks: sys.length };
      msgs = all.filter((m) => !(m?.role === "system" || m?.role === "developer"));
    }
  }

  consumed.add("tools");
  const tools: CallView["tools"] = [];
  for (const t of Array.isArray(body.tools) ? (body.tools as Array<Record<string, unknown>>) : []) {
    if (Array.isArray(t.functionDeclarations)) {
      for (const f of t.functionDeclarations as Array<Record<string, unknown>>) {
        tools.push({ name: String(f.name ?? ""), description: String(f.description ?? ""), schema: f.parameters ?? null });
      }
    } else if (t.function && typeof t.function === "object") {
      const f = t.function as Record<string, unknown>;
      tools.push({ name: String(f.name ?? ""), description: String(f.description ?? ""), schema: f.parameters ?? null });
    } else {
      tools.push({
        name: String(t.name ?? t.type ?? ""),
        description: String(t.description ?? ""),
        schema: t.input_schema ?? t.parameters ?? null,
      });
    }
  }

  const settings: Record<string, Json> = {};
  for (const [k, v] of Object.entries(body)) if (!consumed.has(k)) settings[k] = v;

  return {
    index,
    file: meta.file,
    request_bytes: meta.request_bytes,
    response_captured: meta.response_bytes === undefined ? null : meta.response_bytes !== null,
    route,
    model: typeof body.model === "string" ? body.model : null,
    system,
    messages: (msgs ?? []).map(viewMessage),
    tools,
    settings,
    raw,
  };
}

async function readRequest(dir: string, call: TraceCallFile): Promise<{ body: Record<string, unknown> | null; raw: string; error?: string }> {
  const file = path.join(dir, call.file);
  const st = await fs.lstat(file);
  if (!st.isFile()) return { body: null, raw: "", error: "Not a regular file." };
  if (st.size > MAX_REQUEST_BYTES) return { body: null, raw: "", error: `Request file is ${st.size} bytes; Eval shows files up to ${MAX_REQUEST_BYTES}.` };
  const raw = await fs.readFile(file, "utf8");
  try {
    const body = JSON.parse(raw);
    return body && typeof body === "object" && !Array.isArray(body)
      ? { body, raw }
      : { body: null, raw, error: "Request body is not a JSON object." };
  } catch {
    return { body: null, raw, error: "Request file is not valid JSON (capture may be partial)." };
  }
}

export interface TraceSummary {
  calls: Array<{
    index: number;
    file: string;
    request_bytes: number;
    response_captured: boolean | null;
    model: string | null;
    route: CallView["route"] | null;
    messages: number;
    tools: number;
    system_chars: number | null;
    unchanged_prefix: number;
    error?: string;
  }>;
}

export async function readTraceSummary(dir: string): Promise<TraceSummary> {
  const { calls } = await listCalls(dir);
  const out: TraceSummary["calls"] = [];
  let prevMessages: string[] = [];
  for (const [index, call] of calls.entries()) {
    const { body, raw, error } = await readRequest(dir, call);
    if (!body) {
      out.push({ index, file: call.file, request_bytes: call.request_bytes, response_captured: call.response_bytes === undefined ? null : call.response_bytes !== null, model: null, route: null, messages: 0, tools: 0, system_chars: null, unchanged_prefix: 0, error });
      prevMessages = [];
      continue;
    }
    const view = buildCallView(body, call, index, raw);
    const keys = view.messages.map((m) => JSON.stringify(m.raw));
    let prefix = 0;
    while (prefix < keys.length && prefix < prevMessages.length && keys[prefix] === prevMessages[prefix]) prefix += 1;
    prevMessages = keys;
    out.push({
      index,
      file: call.file,
      request_bytes: call.request_bytes,
      response_captured: call.response_bytes === undefined ? null : call.response_bytes !== null,
      model: view.model,
      route: view.route,
      messages: view.messages.length,
      tools: view.tools.length,
      system_chars: view.system ? view.system.text.length : null,
      unchanged_prefix: prefix,
    });
  }
  return { calls: out };
}

export async function readTraceCall(dir: string, index: number): Promise<CallView | { error: string }> {
  const { calls } = await listCalls(dir);
  const call = calls[index];
  if (!call) return { error: "No such call." };
  const { body, raw, error } = await readRequest(dir, call);
  if (!body) return { error: error ?? "Unreadable request." };
  return buildCallView(body, call, index, raw);
}

// The reasoning setting a captured request carried, as sent: a named level,
// or Gemini's token budget (0 included). Gemini puts it in
// `generationConfig.thinkingConfig`, at the top level for the Gemini API and
// under `request` for Cloud Code Assist. A budget is never turned into a
// level, and a request without either leaves both unknown.
function sentReasoning(settings: Record<string, Json>): { effort?: string; thinking_budget?: number } {
  const at = (value: unknown, ...keys: string[]): unknown =>
    keys.reduce<unknown>((v, k) => (v && typeof v === "object" && !Array.isArray(v) ? (v as Record<string, unknown>)[k] : undefined), value);
  const named = [at(settings, "reasoning_effort"), at(settings, "reasoning", "effort"), at(settings, "output_config", "effort")]
    .find((v) => typeof v === "string");
  const gemini = at(settings, "generationConfig", "thinkingConfig") ?? at(settings, "request", "generationConfig", "thinkingConfig");
  const level = at(gemini, "thinkingLevel");
  const budget = at(gemini, "thinkingBudget");
  return {
    effort: typeof named === "string" ? named : typeof level === "string" ? level : undefined,
    thinking_budget: typeof budget === "number" && Number.isFinite(budget) ? budget : undefined,
  };
}

export function requestEvidence(view: CallView, intended?: { file: string; text: string }): RequestEvidence {
  const system = view.system?.text;
  const evidence: RequestEvidence = {
    system_sha256: system ? digest(system) : undefined,
    tools_sha256: digest(JSON.stringify(view.tools)),
    ...sentReasoning(view.settings),
  };
  if (intended) {
    // Only the native skill block counts. The same text in the task or a tool result is not proof.
    const block = system?.match(/(?:^|\n)# Skill: html-artifacts [^\n]*\n+Skill file: `([^`]+)`\.\n+([\s\S]*?)(?=\n+Every artifact deserves excellent design\.|$)/);
    if (block) evidence.skill_sha256 = digest(`${block[2].trim()}\n`);
    evidence.skill = !system ? "unverified" : block?.[1] === intended.file && evidence.skill_sha256 === digest(intended.text)
      ? "verified" : "mismatch";
  }
  return evidence;
}

export async function inspectCapture(dir: string, calls: TraceCallFile[], intended?: { file: string; text: string }) {
  const evidence: RequestEvidence[] = [];
  for (const [index, call] of calls.entries()) {
    try {
      const { body, raw } = await readRequest(dir, call);
      evidence.push(body ? requestEvidence(buildCallView(body, call, index, raw), intended) : {});
    } catch {
      evidence.push({});
    }
  }
  return evidence;
}
