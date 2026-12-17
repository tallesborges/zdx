import { afterEach, describe, expect, test } from "bun:test";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import {
  type ExplorerBackend,
  ExplorerEventCollector,
  type ExplorerRunRequest,
  type ExplorerRunResult,
  type ResolveRequest,
  execFlags,
} from "../src/explorer";
import { buildImportedTask, importOptions, type ThreadInfo } from "../src/importer";
import { JudgeService } from "../src/judge";
import type { Preparer } from "../src/prepare";
import { ExperimentService, type ModelCatalog, blindAliases, decisionAnswer, estimateCost } from "../src/runner";
import { createServer } from "../src/server";
import { composeUser, historicalAnswer, normalizeTask, splitByTemplate } from "../src/task";
import { fakeCompletionResolve, fakeResolve, fakeRoute } from "./fakes";
import { runError } from "../src/backend";

const tempDirs: string[] = [];
async function tmp(prefix: string) {
  const dir = await fs.realpath(await fs.mkdtemp(path.join(os.tmpdir(), prefix)));
  tempDirs.push(dir);
  return dir;
}
afterEach(async () => {
  while (tempDirs.length) await fs.rm(tempDirs.pop()!, { recursive: true, force: true });
});

const TOOLS = ["bash", "read", "grep", "telegram", "create_thread", "invoke_subagent"];
const TLDR = "Rules first.\n\n<transcript>\n{{TRANSCRIPT}}\n</transcript>\n\nRules last.\n";

const catalog: ModelCatalog = {
  async list() {
    return [
      { id: "provider-a:model-alpha", display_name: "Alpha", provider: "provider-a", reasoning: true,
        pricing: { input: 2, output: 8, cache_read: 0.5, cache_write: 2.5 } },
      { id: "provider-b:model-beta", display_name: "Beta", provider: "provider-b", reasoning: false, subscription: true },
      // Two named accounts of one subscription provider.
      { id: "provider-c@work:model-gamma", display_name: "Gamma (work)", provider: "provider-c", reasoning: true, subscription: true },
      { id: "provider-c@home:model-gamma", display_name: "Gamma (home)", provider: "provider-c", reasoning: true, subscription: true },
    ];
  },
};

// Stands in for `zdx eval-prepare` with synthetic answers. The real one is
// covered by the Rust integration test and tests/installed.ts.
class FakePreparer implements Preparer {
  asked: Array<Record<string, unknown>> = [];
  constructor(private threads: Record<string, ThreadInfo> = {}) {}
  async ask<T>(request: Record<string, unknown>): Promise<T> {
    this.asked.push(request);
    const r = request as Record<string, string>;
    if (r.op === "baseline") {
      return {
        default_model: "provider-a:model-alpha", default_thinking: "medium", tools: TOOLS,
        helpers: [
          { kind: "tldr", config_key: "tldr_model", spec: "provider-a:model-alpha", model: "provider-a:model-alpha", thinking: "low", thinking_source: "helper default (low)", default_rule: "low", caller_thinking: "medium", template: TLDR },
          { kind: "read_thread", config_key: "read_thread_model", spec: "provider-a:model-alpha", model: "provider-a:model-alpha", thinking: "medium", thinking_source: "inherits", default_rule: "inherit", caller_thinking: "medium", template: "<goal>\n{{GOAL}}\n</goal>\n{{THREAD_CONTENT}}" },
          { kind: "handoff", config_key: "handoff_model", spec: "provider-a:model-alpha", model: "provider-a:model-alpha", thinking: "low", thinking_source: "helper default (low)", default_rule: "low", caller_thinking: "medium", template: "{{CAPABILITIES}}|{{THREAD_CONTENT}}|{{NEXT_MESSAGE}}" },
        ],
        roles: [{ name: "explorer", model: "provider-a:model-alpha", thinking: "low", source: "built-in" }],
      } as T;
    }
    if (r.op === "render") {
      const prompt = r.kind === "tldr"
        ? r.template.replace("{{TRANSCRIPT}}", r.transcript.trim())
        : r.kind === "read_thread"
          ? r.template.replace("{{THREAD_CONTENT}}", r.transcript).replace("{{GOAL}}", r.goal)
          : r.template.replace("{{CAPABILITIES}}", r.capabilities).replace("{{THREAD_CONTENT}}", r.transcript).replace("{{NEXT_MESSAGE}}", r.goal);
      return { prompt: prompt.trim() } as T;
    }
    if (r.op === "thread") {
      const info = this.threads[r.thread_id];
      if (!info) throw new Error("Thread not found");
      return info as T;
    }
    if (r.op === "role") {
      return { system_prompt: "SYNTH ORCHESTRATOR PROMPT", tools: ["Create_Thread", "Telegram"], notes: ["Single turn."], model: "provider-a:model-alpha", thinking: "low", surface: "exec" } as T;
    }
    throw new Error(`unexpected op ${r.op}`);
  }
}

class ScriptedBackend implements ExplorerBackend {
  readonly id = "scripted";
  calls: ExplorerRunRequest[] = [];
  resolved: ResolveRequest[] = [];
  constructor(private events: (req: ExplorerRunRequest) => Array<Record<string, unknown>>) {}
  async resolve(req: ResolveRequest) {
    this.resolved.push(req);
    return fakeResolve(req);
  }
  async run(req: ExplorerRunRequest): Promise<ExplorerRunResult> {
    this.calls.push(req);
    const c = new ExplorerEventCollector(null, null, Boolean(req.exec?.stop));
    for (const ev of this.events(req)) c.handle(ev);
    const obs = c.finish();
    return { obs, durationMs: 25, exitCode: 0, error: obs.answer || obs.tool_inputs?.length ? undefined : "no answer" };
  }
}

const usage = { type: "usage_update", input_tokens: 1000, output_tokens: 200, cache_read_input_tokens: 400, cache_creation_input_tokens: 0, model: "model-alpha", provider: "provider-a" };

function turn(text: string, over: Record<string, unknown> = {}) {
  return { text, context: null, sent: text, has_context: false, has_input_note: false, ts: "t", answer: null, models: [], tool_uses: [], ...over };
}

function thread(over: Partial<ThreadInfo> = {}): ThreadInfo {
  return {
    id: "synthetic-source", title: "Synthetic work", origin_kind: null, subagent_name: null, parent_thread_id: null,
    persistent_profile: null, root: null, root_exists: false,
    user_messages: [turn("plan the synthetic work", { answer: "The plan.", models: ["provider-a:model-alpha"] })],
    assistant_messages: 1, tool_calls: 0, final_answer: "The plan.", models_used: ["provider-a:model-alpha"],
    tokens_in: 10, tokens_out: 5, model_override: null, thinking_override: null,
    transcript: "### You\nplan the synthetic work", handoff_transcript: "### You\nplan", capabilities: "Skills:\n- synthetic", event_count: 3,
    ...over,
  };
}

describe("task inputs", () => {
  test("keeps the system prompt apart from the user message and drops fields a preset does not send", () => {
    const custom = normalizeTask({
      preset: "custom", system: "SYSTEM RULES", user: "Do the task.",
      context: [{ label: "notes <x>", kind: "file", content: "alpha\n" }, { label: "", content: "  " }],
      tools: { mode: "offer", names: ["Telegram", "create_thread"] }, criteria: "short",
    }, TOOLS);
    expect(custom.system).toBe("SYSTEM RULES");
    expect(composeUser(custom)).toBe("Do the task.\n\n<context name=\"notes  x \">\nalpha\n</context>");
    expect(composeUser(custom)).not.toContain("SYSTEM RULES");
    expect(custom.tools).toEqual({ mode: "offer", names: ["telegram", "create_thread"] });

    const helper = normalizeTask({ preset: "tldr", system: "smuggled", user: "smuggled", tools: { mode: "run", names: ["bash"] },
      helper: { template: TLDR, transcript: "t" } }, TOOLS);
    expect(helper.system).toBeNull();
    expect(helper.user).toBe("");
    expect(helper.tools).toEqual({ mode: "none", names: [] });

    expect(() => normalizeTask({ preset: "custom", user: "x", tools: { mode: "run", names: ["telegram"] } }, TOOLS)).toThrow(/does not run telegram/);
    expect(() => normalizeTask({ preset: "custom", user: "x", tools: { mode: "run", names: ["invoke_subagent"] } }, TOOLS)).toThrow(/Offer it instead/);
    expect(() => normalizeTask({ preset: "custom", user: "x", tools: { mode: "offer", names: ["unknown_tool"] } }, TOOLS)).toThrow(/Unknown tool/);
    expect(() => normalizeTask({ preset: "nope" }, TOOLS)).toThrow(/Unknown preset/);
    const decision = normalizeTask({ preset: "orchestrator", user: "m", tools: { mode: "run", names: ["create_thread"] } }, TOOLS);
    expect(decision.tools.mode).toBe("offer");
  });

  test("exec flags match the shape of a ZDX child run, with background execution off", () => {
    expect(execFlags({ tools: [], stop: false })).toEqual(["--no-system-prompt", "--no-tools", "--no-background-commands"]);
    expect(execFlags({ systemFile: "/s", tools: ["bash"], stop: true })).toEqual(["--effective-system-prompt-file", "/s", "--tools", "bash", "--no-background-commands", "--stop-at-tool-calls"]);
  });

  test("a saved helper input splits back into template parts only when it round-trips", () => {
    const input = TLDR.replace("{{TRANSCRIPT}}", "### You\nhello </transcript> inside").trim();
    expect(splitByTemplate(TLDR, input)).toEqual({ TRANSCRIPT: "### You\nhello </transcript> inside" });
    expect(splitByTemplate(TLDR, "Different rules\n<transcript>\nx\n</transcript>")).toBeNull();
    const handoff = "{{CAPABILITIES}}|{{THREAD_CONTENT}}|{{NEXT_MESSAGE}}";
    expect(splitByTemplate(handoff, "caps|a|b|goal")).toEqual({ CAPABILITIES: "caps", THREAD_CONTENT: "a|b", NEXT_MESSAGE: "goal" });
  });

  test("a stopped run is compared on its text and the calls it made", () => {
    const text = decisionAnswer("Starting a worker.", [{ name: "create_thread", input: { prompt: "p" } }]);
    expect(text).toContain("Starting a worker.");
    expect(text).toContain("`create_thread`");
    expect(text).toContain("\"prompt\": \"p\"");
    expect(decisionAnswer(null, [])).toContain("No tool calls");
  });

  test("cost is a registry list-price estimate, unknown otherwise, and never prices missing usage as zero", async () => {
    const [priced, sub] = await catalog.list();
    const u = { input: 1_000_000, cache_read: 1_000_000, cache_write: 0, output: 500_000, requests: 1, completed: 1 };
    expect(estimateCost(priced, u)).toEqual({ cost_usd: 6.5, cost_basis: "registry list price" });
    expect(estimateCost(sub, u).cost_usd).toBeUndefined();
    expect(estimateCost(sub, u).cost_basis).toMatch(/subscription/);
    expect(estimateCost(undefined, u).cost_basis).toMatch(/not in registry/);
    expect(estimateCost(priced, undefined).cost_basis).toMatch(/no usage/);
    expect(estimateCost(priced, { ...u, completed: 3 })).toEqual({ cost_basis: "usage missing for 2 responses" });
  });

  test("usage counts prompts, not stream fragments or timing-only records", () => {
    const c = new ExplorerEventCollector(null);
    for (const ev of [
      { type: "usage_update", input_tokens: 2, output_tokens: 1, cache_read_input_tokens: 100, cache_creation_input_tokens: 10, ttft_ms: 80 },
      { type: "usage_update", input_tokens: 0, output_tokens: 9, cache_read_input_tokens: 0, cache_creation_input_tokens: 0 },
      { type: "usage_update", input_tokens: 0, output_tokens: 0, cache_read_input_tokens: 0, cache_creation_input_tokens: 0, duration_ms: 900, ttft_ms: 70 },
      { type: "usage_update", input_tokens: 0, output_tokens: 4, cache_read_input_tokens: 110, cache_creation_input_tokens: 0, duration_ms: 400 },
    ]) c.handle(ev);
    expect(c.finish().usage).toEqual({ input: 2, cache_read: 210, cache_write: 10, output: 14, requests: 2, completed: 2 });
    expect(c.obs.ttft_ms).toBe(80);
    const timingOnly = new ExplorerEventCollector(null);
    timingOnly.handle({ type: "usage_update", input_tokens: 0, output_tokens: 0, duration_ms: 50 });
    expect(timingOnly.finish().usage).toBeUndefined();
  });

  test("blind letters cover 4 setups × 4 runs plus the original, one per result", () => {
    const aliases = blindAliases(4, 4, true);
    const shown = [...Array(16).keys(), 16].map((i) => aliases[i]);
    expect(new Set(shown).size).toBe(17);
    expect(shown.every((a) => /^[A-Q]$/.test(a))).toBe(true);
    const firstTrial = [0, 4, 8, 12, 16].map((i) => aliases[i]).sort();
    expect(firstTrial).toEqual(["A", "B", "C", "D", "E"]);
    expect(new Set(blindAliases(2, 1, false).filter(Boolean))).toEqual(new Set(["A", "B"]));
  });
});

describe("replay imports", () => {
  test("labels each option honestly and verifies an exact helper input", async () => {
    const exactInput = TLDR.replace("{{TRANSCRIPT}}", "### You\nplan").trim();
    const child = thread({ id: "child", origin_kind: "helper:tldr", user_messages: [turn(exactInput, { answer: "You planned.", models: ["provider-a:model-alpha"] })], final_answer: "You planned." });
    expect(importOptions(child).map((o) => [o.use, o.fidelity])).toEqual([["exact", "exact"]]);
    const preparer = new FakePreparer();
    const { task } = await buildImportedTask(preparer, child, { use: "exact" });
    expect(task.source.fidelity).toBe("exact");
    expect(task.helper?.exact_input).toBeUndefined();
    expect(task.helper?.transcript).toBe("### You\nplan");
    expect(task.source.original_answer).toBe("You planned.");
    expect(task.source.original_input).toEqual({ system: null, user: exactInput, notes: [] });

    const drifted = thread({ id: "old", origin_kind: "helper:tldr", user_messages: [turn("Old rules\n<transcript>\nx\n</transcript>")] });
    const kept = (await buildImportedTask(preparer, drifted, { use: "exact" })).task;
    expect(kept.helper?.exact_input).toBe("Old rules\n<transcript>\nx\n</transcript>");
    expect(kept.source.notes.join(" ")).toMatch(/sent exactly as saved/);

    const source = thread();
    expect(importOptions(source).map((o) => o.use)).toEqual(["tldr", "handoff", "read_thread"]);
    await expect(buildImportedTask(preparer, source, { use: "handoff" })).rejects.toThrow(/next message/);
    const handoff = (await buildImportedTask(preparer, source, { use: "handoff", goal: "continue" })).task;
    expect(handoff.source.fidelity).toBe("reconstructed");
    expect(handoff.helper?.transcript).toBe("### You\nplan");
    expect(handoff.source.original_answer).toBeUndefined();
    expect(handoff.source.models_used).toBeUndefined();

    const orch = thread({ id: "telegram--1-topic-2", persistent_profile: "orchestrator", user_messages: [
      turn("first", { answer: "Hello.", models: ["provider-b:model-beta"] }),
      turn("start a worker", { context: "<runtime_context>\nsnapshot\n</runtime_context>", sent: "x", has_context: true, has_input_note: true,
        answer: "Starting it.", models: ["provider-a:model-alpha"], tool_uses: [
          { name: "create_thread", input: { prompt: "do it" }, result: "ok" },
          { name: "telegram", input: { text: "on it" }, result: null },
        ] }),
    ] });
    const decision = (await buildImportedTask(preparer, orch, { use: "decision" })).task;
    expect(decision.kind).toBe("decision");
    expect(decision.user).toBe("start a worker");
    expect(decision.runtime_context).toContain("snapshot");
    expect(decision.tools).toEqual({ mode: "offer", names: ["create_thread", "telegram"] });
    expect(decision.source.notes.join(" ")).toMatch(/1 earlier message is not sent/);
    expect(decision.source.notes.join(" ")).toMatch(/live-worker note/);
    // The thread's own id picks the profile, and its turn gives the answer and models.
    expect(preparer.asked.find((r) => r.op === "role")).toMatchObject({ name: "orchestrator", surface: "telegram", thread_id: "telegram--1-topic-2" });
    expect(decision.source).toMatchObject({ turn: 1, models_used: ["provider-a:model-alpha"] });
    expect(decision.source.original_answer).toContain("Starting it.");
    expect(decision.source.original_answer).toContain("`create_thread`");
    // Saved calls are labelled as the thread recorded them, never as offered
    // or run by Eval; a call without a saved result says so.
    expect(decision.source.original_answer).toContain("**Tool calls (from the saved thread)**");
    expect(decision.source.original_answer).not.toContain("offered only");
    expect(decision.source.original_answer).toContain("`create_thread` · saved result: ok");
    expect(decision.source.original_answer).toContain("`telegram` · no saved result");
    expect(decisionAnswer("", [{ name: "telegram", input: {} }])).toContain("**Tool calls (offered only, not run)**");
    // The input that turn sent is frozen apart from the editable task; its
    // system prompt was not saved and is not replaced by today's.
    expect(decision.source.original_input).toEqual({ system: null, user: "x", notes: [expect.stringMatching(/system prompt that turn was sent was not saved/)] });
    expect(historicalAnswer("t", [{ name: "read", input: {}, result: "error" }])).toContain("`read` · saved result: error");
  });

  test("a continued thread replays its first request against the answer to it, not the last one", async () => {
    const exactInput = TLDR.replace("{{TRANSCRIPT}}", "### You\nplan").trim();
    const resumed = thread({ id: "resumed", origin_kind: "subagent", subagent_name: "explorer", user_messages: [
      turn("find the entry point", { answer: "It is main.ts.", models: ["provider-a:model-alpha"] }),
      turn("now find the tests", { answer: "They are in tests/.", models: ["provider-b:model-beta"] }),
    ], final_answer: "They are in tests/.", models_used: ["provider-a:model-alpha", "provider-b:model-beta"] });
    const role = (await buildImportedTask(new FakePreparer(), resumed, { use: "exact" })).task;
    expect(role.user).toBe("find the entry point");
    expect(role.source).toMatchObject({ turn: 0, models_used: ["provider-a:model-alpha"], original_answer: "It is main.ts." });
    expect(role.source.notes.join(" ")).toMatch(/continued after its first request \(2 user messages\)/);
    const helper = thread({ id: "h", origin_kind: "helper:tldr", user_messages: [turn(exactInput, { answer: "First." }), turn("again", { answer: "Second." })] });
    expect((await buildImportedTask(new FakePreparer(), helper, { use: "exact" })).task.source.original_answer).toBe("First.");
  });
});

describe("general experiments", () => {
  async function setup(events?: (req: ExplorerRunRequest) => Array<Record<string, unknown>>, threads: Record<string, ThreadInfo> = {}) {
    const dataDir = await tmp("zb-data-");
    const backend = new ScriptedBackend(events ?? ((req) => [usage, { type: "turn_finished", status: "completed", final_text: `answer ${req.model}` }]));
    const preparer = new FakePreparer(threads);
    const experiments = new ExperimentService({ dataDir, backend, catalog, preparer });
    const judge = new JudgeService({ dataDir, backend: { id: "j", resolve: fakeCompletionResolve, complete: async () => ({ text: "{}", tokensIn: 0, tokensOut: 0, durationMs: 0 }) }, catalog });
    const server = createServer({ dataDir, port: 0, token: "tok", experiments, judge });
    const base = `http://127.0.0.1:${server.port}`;
    const headers = { "Content-Type": "application/json", Origin: base, "X-Zbench-Token": "tok" };
    const api = async (route: string, body?: unknown, method = body === undefined ? "GET" : "POST") => {
      const res = await fetch(`${base}/api/${route}`, { method, headers, body: body === undefined ? undefined : JSON.stringify(body) });
      const text = await res.text();
      let json: Record<string, any> = {};
      try { json = JSON.parse(text); } catch { json = { text }; }
      return { status: res.status, json };
    };
    return { dataDir, backend, preparer, experiments, server, api };
  }

  test("custom: the reviewed payload is what runs, and an unreviewed change is refused", async () => {
    const { dataDir, backend, experiments, server, api } = await setup();
    try {
      const input = {
        task: { preset: "custom", system: "BASE SYSTEM", user: "Question?", criteria: "Answers in one line." },
        runs: [{ name: "Base", model: "provider-a:model-alpha", thinking: "high" }, { name: "Terse", model: "provider-a:model-alpha", thinking: "high", system: "TERSE SYSTEM" }],
        root: null, blind: true,
      };
      const preview = await api("experiments/preview", input);
      expect(preview.status).toBe(200);
      const texts = preview.json.texts;
      expect(preview.json.payloads.map((p: any) => [texts[p.system], texts[p.user], p.flags])).toEqual([
        ["BASE SYSTEM", "Question?", ["--effective-system-prompt-file", "--no-tools", "--no-background-commands"]],
        ["TERSE SYSTEM", "Question?", ["--effective-system-prompt-file", "--no-tools", "--no-background-commands"]],
      ]);
      expect(preview.json.payloads.map((p: any) => p.thinking)).toEqual([
        { requested: "high", source: "requested", sent: "high", effective: "high" },
        { requested: "high", source: "requested", sent: "high", effective: "high" },
      ]);
      expect((await api("experiments", { ...input, confirm: true, payload_hash: "stale" })).status).toBe(409);
      const changed = await api("experiments", { ...input, task: { ...input.task, user: "Changed?" }, confirm: true, payload_hash: preview.json.payload_hash });
      expect(changed.status).toBe(409);
      expect(backend.calls).toHaveLength(0);
      const created = await api("experiments", { ...input, confirm: true, payload_hash: preview.json.payload_hash });
      expect(created.status).toBe(201);
      await experiments.waitIdle(created.json.id);
      expect(backend.calls.map((c) => [c.exec?.system, c.prompt, c.role])).toEqual([
        ["BASE SYSTEM", "Question?", undefined],
        ["TERSE SYSTEM", "Question?", undefined],
      ]);
      // Each trial may send only the input reviewed for its setup.
      expect(backend.calls.map((c) => c.expect)).toEqual(preview.json.payloads.map((p: any) => p.digest));
      expect(new Set(backend.calls.map((c) => c.root)).size).toBe(2);
      const json = JSON.parse(await fs.readFile(path.join(dataDir, "cases", created.json.id, "case.json"), "utf8"));
      expect(json.criteria).toBe("Answers in one line.");
      expect(json.runs.map((r: any) => r.settings.system)).toEqual(["shared", expect.stringMatching(/^own /)]);
      expect(json.runs[0].timing.cost_usd).toBeCloseTo((1000 * 2 + 400 * 0.5 + 200 * 8) / 1e6);
      expect(JSON.stringify(json)).not.toContain("TERSE SYSTEM");
      const frozen = JSON.parse(await fs.readFile(path.join(dataDir, "cases", created.json.id, "input", "task.json"), "utf8"));
      expect(frozen.system).toBe("BASE SYSTEM");
      expect((await fs.stat(path.join(dataDir, "cases", created.json.id, "input", "task.json"))).mode & 0o777).toBe(0o600);

      // Blind text review: results by alias only, ratings saved under run ids.
      const blind = (await api(`cases/${created.json.id}`)).json.case;
      expect(blind.blind).toBe(true);
      expect(JSON.stringify(blind)).not.toContain("provider-a");
      expect(blind.criteria).toBe("Answers in one line.");
      const alias = blind.runs[0].id;
      const text = await fetch(`http://127.0.0.1:${server.port}/api/cases/${created.json.id}/runs/${alias}/output`, { headers: { "X-Zbench-Token": "tok" } });
      expect(await text.text()).toMatch(/^answer provider-a/);
      expect((await api(`cases/${created.json.id}/judge/preview`, { metric_id: "criteria", model: "provider-a:model-alpha" })).status).toBe(409);
      const saved = await api(`cases/${created.json.id}/verdict`, { winner: alias, summary: "ok", ratings: { [alias]: { label: "pass", notes: "fine" }, Z: { label: "fail" } } }, "PUT");
      expect(saved.json.verdict.ratings).toEqual({ [alias]: { label: "pass", notes: "fine" } });
      const stored = JSON.parse(await fs.readFile(path.join(dataDir, "cases", created.json.id, "case.json"), "utf8"));
      expect(Object.keys(stored.verdict.ratings)[0]).toMatch(/^run-\d$/);
      await api(`cases/${created.json.id}/reveal`, {});
      const judged = await api(`cases/${created.json.id}/judge/preview`, { metric_id: "criteria", model: "provider-a:model-alpha" });
      expect(judged.status).toBe(200);
      expect(judged.json.calls[0].prompt).toContain("Answers in one line.");
      // The judge reads each result's own input: its system prompt and message.
      const byRun = Object.fromEntries(judged.json.calls.map((c: any) => [c.run_id, c]));
      expect(byRun["run-1"].prompt).toContain("<system_prompt>\nBASE SYSTEM\n</system_prompt>");
      expect(byRun["run-2"].prompt).toContain("<system_prompt>\nTERSE SYSTEM\n</system_prompt>");
      expect(byRun["run-2"].evidence).toEqual({ kind: "sent input", system_chars: 12, user_chars: 9 });
    } finally {
      await server.stop();
    }
  });

  test("decision runs offer tools without running them and record each call", async () => {
    const { backend, experiments, server, api } = await setup(() => [
      { type: "tool_input_completed", id: "t1", name: "create_thread", input: { prompt: "do it" } },
      usage,
      { type: "turn_finished", status: "completed", final_text: "" },
    ]);
    try {
      const input = { task: { preset: "orchestrator", system: "ORCH", user: "please help", runtime_context: "<runtime_context>\nsnap\n</runtime_context>", tools: { mode: "offer", names: ["create_thread", "telegram"] } },
        runs: [{ model: "provider-a:model-alpha" }], root: null };
      const preview = await api("experiments/preview", input);
      expect(preview.json.texts[preview.json.payloads[0].user]).toBe("<runtime_context>\nsnap\n</runtime_context>\n\nplease help");
      expect(preview.json.payloads[0].flags).toContain("--stop-at-tool-calls");
      expect(preview.json.payloads[0].flags).toContain("--no-background-commands");
      expect(preview.json.payloads[0].tools).toEqual({ mode: "offer", names: ["create_thread", "telegram"] });
      const created = await api("experiments", { ...input, confirm: true, payload_hash: preview.json.payload_hash });
      await experiments.waitIdle(created.json.id);
      expect(backend.calls[0].exec).toEqual({ system: "ORCH", tools: ["create_thread", "telegram"], stop: true });
      const detail = (await api(`cases/${created.json.id}`)).json.case;
      expect(detail.runs[0].status).toBe("completed");
      const answer = await fetch(`http://127.0.0.1:${server.port}/api/cases/${created.json.id}/runs/run-1/output`, { headers: { "X-Zbench-Token": "tok" } });
      expect(await answer.text()).toContain("`create_thread`");
    } finally {
      await server.stop();
    }
  });

  test("replay: import saves privately, keeps the label only while unchanged, and compares the original answer", async () => {
    const exact = TLDR.replace("{{TRANSCRIPT}}", "### You\nplan").trim();
    const threads = { child: thread({ id: "child", origin_kind: "helper:tldr", user_messages: [turn(exact, { answer: "You planned.", models: ["provider-a:model-alpha"] })], final_answer: "You planned." }) };
    const { dataDir, backend, preparer, experiments, server, api } = await setup(undefined, threads);
    try {
      const inspect = await api("import/inspect", { thread_id: "child" });
      expect(inspect.json.options[0]).toMatchObject({ use: "exact", fidelity: "exact" });
      expect((await api("import", { thread_id: "child", use: "exact" })).status).toBe(400);
      expect(backend.calls).toHaveLength(0);
      const imported = await api("import", { thread_id: "child", use: "exact", confirm: true });
      expect(imported.status).toBe(201);
      const setup = imported.json.setup;
      const file = path.join(dataDir, "setups", setup.id, "setup.json");
      expect((await fs.stat(file)).mode & 0o777).toBe(0o600);
      expect((await fs.stat(path.dirname(file))).mode & 0o777).toBe(0o700);
      expect(setup.configurations[0]).toMatchObject({ model: "provider-a:model-alpha", thinking: "low" });

      const run = (task: unknown) => ({ task, setup_id: setup.id, runs: [{ name: "Base", model: "provider-a:model-alpha" }], root: null, include_original: true, blind: false });
      const same = await api("experiments/preview", run(setup.task));
      expect(same.json.task.source.fidelity).toBe("exact");
      expect(same.json.texts[same.json.payloads[0].user]).toBe(exact);
      expect(same.json.texts[same.json.reference.text]).toBe("You planned.");
      const edited = await api("experiments/preview", run({ ...setup.task, helper: { ...setup.task.helper, template: `${TLDR}More.` } }));
      expect(edited.json.task.source.fidelity).toBe("edited");
      // A setup with its own rules sends edited input even when the task is exact.
      const variant = await api("experiments/preview", { ...run(setup.task),
        runs: [{ name: "Base", model: "provider-a:model-alpha" }, { name: "Own rules", model: "provider-a:model-alpha", template: `${TLDR}More.` }] });
      expect(variant.json.task.source.fidelity).toBe("exact");
      expect(variant.json.payloads.map((p: any) => p.fidelity)).toEqual(["exact", "edited"]);
      // Provenance comes from the saved import, never from the browser.
      const claimed = { ...setup.task, source: { ...setup.task.source, original_answer: "FORGED", models_used: ["x:forged"] } };
      const kept = await api("experiments/preview", run(claimed));
      expect(kept.json.texts[kept.json.reference.text]).toBe("You planned.");
      expect(kept.json.task.source.models_used).toEqual(["provider-a:model-alpha"]);
      const forged = await api("experiments/preview", { ...run(claimed), setup_id: undefined });
      expect(forged.json.task.source).toMatchObject({ kind: "manual", fidelity: "new" });
      expect(forged.json.task.source.thread_id).toBeUndefined();
      expect(forged.json.reference).toBeNull();

      const created = await api("experiments", { ...run(setup.task), confirm: true, payload_hash: same.json.payload_hash });
      await experiments.waitIdle(created.json.id);
      expect(backend.calls).toHaveLength(1);
      expect(backend.calls[0]).toMatchObject({ prompt: exact, model: "provider-a:model-alpha", thinking: "low", exec: { system: null, tools: [], stop: false } });
      const detail = (await api(`cases/${created.json.id}`)).json.case;
      expect(detail.runs.map((r: any) => [r.label, r.reference ?? false, r.status])).toEqual([["Base", false, "completed"], ["Original run", true, "completed"]]);
      expect(detail.source.thread_id).toBe("child");
      const rerun = await api(`cases/${created.json.id}/input`);
      expect(rerun.json.task.helper.transcript).toBe("### You\nplan");
      const again = await api("experiments/preview", { task: { ...rerun.json.task, source: { ...rerun.json.task.source, kind: "case", case_id: created.json.id } }, runs: [{ model: "provider-b:model-beta" }], root: null });
      expect(again.json.task.source.fidelity).toBe("exact");
      expect(preparer.asked.filter((r) => r.op === "thread")).toHaveLength(2);

      expect((await api("setups")).json.setups).toHaveLength(1);
      const saved = await api("setups", { id: setup.id, title: "Mine", task: { ...setup.task, criteria: "Short." }, configurations: setup.configurations });
      expect(saved.json.setup.task.source.fidelity).toBe("exact");
      const changed = await api("setups", { id: setup.id, title: "Mine", task: { ...setup.task, helper: { ...setup.task.helper, transcript: "other" } }, configurations: [] });
      expect(changed.json.setup.task.source.fidelity).toBe("edited");
      expect(changed.json.setup.task.source.original_answer).toBe("You planned.");
      const fake = await api("setups", { title: "Claimed", task: claimed, configurations: [],
        include_original: false, html: { skill_hash: "a".repeat(64), skill_case: "b".repeat(32) } });
      expect(fake.json.setup.task.source).toMatchObject({ kind: "manual", fidelity: "new" });
      expect(fake.json.setup.task.source.original_answer).toBeUndefined();
      // Instruction mode and its baseline survive a save and reopen.
      const reopened = (await api(`setups/${fake.json.setup.id}`)).json.setup;
      expect(reopened).toMatchObject({ include_original: false, html: { skill_hash: "a".repeat(64), skill_case: "b".repeat(32) } });
      expect((await api(`setups/${setup.id}`, {}, "DELETE")).status).toBe(200);
      expect((await api(`setups/${setup.id}`)).status).toBe(404);
      expect((await api("import/inspect", { thread_id: "missing" })).status).toBe(500);
    } finally {
      await server.stop();
    }
  });

  test("replay: the original answer is judged against the input it replied to, across edits, reruns, and saved setups", async () => {
    const sent = "<runtime_context>\nsnap\n</runtime_context>\n\nstart a worker";
    const threads = { "telegram--1-topic-2": thread({ id: "telegram--1-topic-2", persistent_profile: "orchestrator", user_messages: [
      turn("start a worker", { context: "<runtime_context>\nsnap\n</runtime_context>", sent, has_context: true, answer: "Starting it.",
        models: ["provider-a:model-alpha"], tool_uses: [{ name: "create_thread", input: { prompt: "do it" }, result: "ok" }] }),
    ] }) };
    const { dataDir, experiments, server, api } = await setup(() => [usage, { type: "turn_finished", status: "completed", final_text: "A new answer." }], threads);
    try {
      const imported = (await api("import", { thread_id: "telegram--1-topic-2", use: "decision", confirm: true })).json.setup;
      const edited = { ...imported.task, user: "EDITED request" };
      const run = (task: unknown, setupId: string | undefined = imported.id) => ({ task, setup_id: setupId, root: null, include_original: true,
        runs: [{ name: "New", model: "provider-a:model-alpha" }] });
      const preview = await api("experiments/preview", run(edited));
      expect(preview.json.task.source.fidelity).toBe("edited");
      const ref = preview.json.reference;
      expect(preview.json.texts[ref.text]).toContain("**Tool calls (from the saved thread)**");
      expect(preview.json.texts[ref.input.user]).toBe(sent);
      expect(ref.input.system).toBeNull();
      expect(preview.json.texts[preview.json.payloads[0].user]).toContain("EDITED request");
      // A browser claim about the original input is ignored.
      const forged = await api("experiments/preview", run({ ...edited, source: { ...edited.source, original_input: { system: null, user: "FORGED", notes: [] } } }));
      expect(forged.json.texts[forged.json.reference.input.user]).toBe(sent);

      const launchAndJudge = async (input: Record<string, unknown>) => {
        const reviewed = await api("experiments/preview", input);
        const created = await api("experiments", { ...input, confirm: true, payload_hash: reviewed.json.payload_hash });
        expect(created.status).toBe(201);
        await experiments.waitIdle(created.json.id);
        const judged = await api(`cases/${created.json.id}/judge/preview`, { metric_id: "fit", model: "provider-b:model-beta" });
        expect(judged.status).toBe(200);
        return { id: created.json.id, skipped: judged.json.skipped, calls: Object.fromEntries(judged.json.calls.map((c: any) => [c.run_id, c])) };
      };
      // The new result is judged on what it was sent; the original answer on
      // the input it replied to, never the edited task.
      const first = await launchAndJudge(run(edited));
      expect(first.calls["run-1"].prompt).toContain("EDITED request");
      expect(first.calls["run-2"].evidence).toMatchObject({ kind: "original input", system_chars: 0, user_chars: sent.length });
      expect(first.calls["run-2"].evidence.note).toMatch(/system prompt that turn was sent was not saved/);
      expect(first.calls["run-2"].prompt).toContain(sent);
      expect(first.calls["run-2"].prompt).not.toContain("EDITED");
      expect(first.calls["run-2"].prompt).not.toContain("SYNTH ORCHESTRATOR PROMPT");
      const detail = (await api(`cases/${first.id}`)).json.case;
      expect(detail.runs.find((r: any) => r.reference)).toMatchObject({ original_input: "saved" });
      expect(detail.runs.find((r: any) => r.reference).fidelity).toBeUndefined();

      // Edit & rerun the case: the original input still comes from the import.
      const input = (await api(`cases/${first.id}/input`)).json.task;
      const again = { ...input, user: "EDITED again", source: { ...input.source, kind: "case", case_id: first.id } };
      const rerun = await launchAndJudge(run(again, undefined));
      expect(rerun.calls["run-1"].prompt).toContain("EDITED again");
      expect(rerun.calls["run-2"].prompt).toContain(sent);
      expect(rerun.calls["run-2"].prompt).not.toContain("EDITED");

      // A saved setup keeps it too.
      const resaved = (await api("setups", { id: imported.id, title: "Mine", task: edited, configurations: [] })).json.setup;
      expect(resaved.task.source.original_input.user).toBe(sent);
      const fromSetup = await api("experiments/preview", run(resaved.task));
      expect(fromSetup.json.texts[fromSetup.json.reference.input.user]).toBe(sent);

      // A replay saved without its original input says so, and the judge
      // skips the original answer instead of using the current task.
      const bareSetup = (await api("import", { thread_id: "telegram--1-topic-2", use: "decision", confirm: true })).json.setup;
      const file = path.join(dataDir, "setups", bareSetup.id, "setup.json");
      const record = JSON.parse(await fs.readFile(file, "utf8"));
      delete record.source_task.source.original_input;
      await fs.writeFile(file, JSON.stringify(record));
      const bare = await api("experiments/preview", run({ ...bareSetup.task, user: "EDITED" }, bareSetup.id));
      expect(bare.json.texts[bare.json.reference.text]).toContain("Starting it.");
      expect(bare.json.reference.input).toBeNull();
      const unsaved = await launchAndJudge(run({ ...bareSetup.task, user: "EDITED" }, bareSetup.id));
      expect(unsaved.calls["run-2"]).toBeUndefined();
      expect(unsaved.skipped).toEqual([{ run_id: "run-2", reason: "the input the original answer replied to was not saved" }]);
    } finally {
      await server.stop();
    }
  });

  test("each setup shows its account-qualified model and destination, and a route change after review sends nothing", async () => {
    const { backend, experiments, server, api } = await setup();
    let moved = false;
    backend.resolve = async (req) => {
      const r = await fakeResolve(req);
      if (!moved) return r;
      const route = { ...r.route, destination: "http://127.0.0.1:4999", destination_id: "0000000000004999" };
      return { ...r, route, digest: `${r.digest}-moved` };
    };
    try {
      const input = { task: { preset: "custom", user: "Q" }, root: null,
        runs: [{ name: "Work", model: "provider-c@work:model-gamma" }, { name: "Home", model: "provider-c@home:model-gamma" }] };
      const preview = await api("experiments/preview", input);
      expect(preview.json.payloads.map((p: any) => [p.route.model, p.route.account, p.route.destination])).toEqual([
        ["provider-c@work:model-gamma", "work", fakeRoute("provider-c:x").route.destination],
        ["provider-c@home:model-gamma", "home", fakeRoute("provider-c:x").route.destination],
      ]);
      expect(preview.json.routes.map((r: any) => r.model)).toEqual(["provider-c@work:model-gamma", "provider-c@home:model-gamma"]);
      expect(preview.json.payloads[0].digest).not.toBe(preview.json.payloads[1].digest);
      // The route moves after review: the launch is refused before any trial.
      moved = true;
      expect((await api("experiments", { ...input, confirm: true, payload_hash: preview.json.payload_hash })).status).toBe(409);
      expect(backend.calls).toHaveLength(0);
      moved = false;
      const created = await api("experiments", { ...input, confirm: true, payload_hash: preview.json.payload_hash });
      await experiments.waitIdle(created.json.id);
      expect(backend.calls.map((c) => c.expect).sort()).toEqual(preview.json.payloads.map((p: any) => p.digest).sort());
      const detail = (await api(`cases/${created.json.id}`)).json.case;
      expect(detail.runs.map((r: any) => r.route.model)).toEqual(["provider-c@work:model-gamma", "provider-c@home:model-gamma"]);
    } finally {
      await server.stop();
    }
  });

  test("unsplittable Read Thread and Handoff replays launch their saved input without a goal", async () => {
    const inputs: Record<string, string> = {
      rt: "Older read rules\nSYNTH-GOAL inside the saved text\n### You\nplan",
      ho: "Older handoff rules: continue SYNTH work",
    };
    const threads = {
      rt: thread({ id: "rt", origin_kind: "helper:read_thread", user_messages: [turn(inputs.rt, { answer: "Read answer." })] }),
      ho: thread({ id: "ho", origin_kind: "helper:handoff", user_messages: [turn(inputs.ho, { answer: "Background." })] }),
    };
    const { backend, experiments, server, api } = await setup(undefined, threads);
    try {
      for (const id of ["rt", "ho"]) {
        const imported = await api("import", { thread_id: id, use: "exact", confirm: true });
        expect(imported.status).toBe(201);
        const saved = imported.json.setup;
        expect(saved.task.helper).toMatchObject({ exact_input: inputs[id], goal: "", transcript: "" });
        const input = { task: saved.task, setup_id: saved.id, root: null, include_original: true, runs: [{ name: "Base", model: "provider-a:model-alpha" }] };
        const preview = await api("experiments/preview", input);
        expect(preview.status).toBe(200);
        expect(preview.json.task.source.fidelity).toBe("exact");
        expect(preview.json.texts[preview.json.payloads[0].user]).toBe(inputs[id]);
        expect(preview.json.texts[preview.json.reference.input.user]).toBe(inputs[id]);
        const created = await api("experiments", { ...input, confirm: true, payload_hash: preview.json.payload_hash });
        expect(created.status).toBe(201);
        await experiments.waitIdle(created.json.id);
        expect(backend.calls.at(-1)).toMatchObject({ prompt: inputs[id], exec: { system: null, tools: [], stop: false } });
        // Its wording cannot be varied: no split reproduces it.
        const variant = await api("experiments/preview", { ...input, runs: [{ name: "Own", model: "provider-a:model-alpha", template: "{{THREAD_CONTENT}}" }] });
        expect(variant.status).toBe(400);
        expect(variant.json.error).toMatch(/could not be split/);
      }
    } finally {
      await server.stop();
    }
  });

  test("helpers render through ZDX and run at the production default effort from current settings", async () => {
    const { backend, preparer, experiments, server, api } = await setup();
    try {
      // The browser's copy of the helper rule is ignored: the default comes
      // from the settings ZDX reports (read_thread inherits the caller's medium).
      const task = { preset: "read_thread", helper: { template: "<goal>\n{{GOAL}}\n</goal>\n{{THREAD_CONTENT}}", transcript: "T", goal: "G" },
        baseline: { default_rule: "low", caller_thinking: "max" } };
      const input = { task, runs: [{ model: "provider-a:model-alpha" }, { model: "provider-a:model-alpha", template: "Edited {{GOAL}} {{THREAD_CONTENT}}" }], root: null };
      const preview = await api("experiments/preview", input);
      expect(preview.json.payloads.map((p: any) => [preview.json.texts[p.user], p.spec])).toEqual([
        ["<goal>\nG\n</goal>\nT", "provider-a:model-alpha@medium"],
        ["Edited G T", "provider-a:model-alpha@medium"],
      ]);
      expect(preview.json.payloads[0].thinking).toMatchObject({ requested: null, source: "helper default", sent: "medium" });
      expect(preparer.asked.filter((r) => r.op === "render")).toHaveLength(2);
      const created = await api("experiments", { ...input, confirm: true, payload_hash: preview.json.payload_hash });
      await experiments.waitIdle(created.json.id);
      expect(backend.calls.every((c) => c.exec?.system === null && c.exec?.tools.length === 0)).toBe(true);
    } finally {
      await server.stop();
    }
  });

  test("a launch is refused before anything runs when what ZDX would send changed after review", async () => {
    const { backend, experiments, server, api } = await setup();
    let drift = "";
    backend.resolve = async (req) => fakeResolve({ ...req, exec: req.exec && { ...req.exec, system: `${req.exec.system}${drift}` } });
    try {
      const input = { task: { preset: "custom", system: "RULES", user: "Q" }, runs: [{ model: "provider-a:model-alpha" }], root: null };
      const preview = await api("experiments/preview", input);
      drift = " (a project file changed)";
      const refused = await api("experiments", { ...input, confirm: true, payload_hash: preview.json.payload_hash });
      expect(refused.status).toBe(409);
      expect(backend.calls).toHaveLength(0);
      // The legacy shape needs the same review.
      const legacy = await api("experiments", { prompt: "Where is main?", runs: [{ model: "provider-a:model-alpha" }], root: null, confirm: true });
      expect(legacy.status).toBe(409);
      expect(backend.calls).toHaveLength(0);
      const reviewed = await api("experiments/preview", { prompt: "Where is main?", runs: [{ model: "provider-a:model-alpha" }], root: null });
      expect(reviewed.json.texts[reviewed.json.payloads[0].system]).toBe("Synthetic explorer role prompt");
      expect(JSON.parse(reviewed.json.texts[reviewed.json.payloads[0].tool_defs]).map((t: any) => t.name)).toEqual(["read", "grep", "bash"]);
      const ok = await api("experiments", { prompt: "Where is main?", runs: [{ model: "provider-a:model-alpha" }], root: null, confirm: true, payload_hash: reviewed.json.payload_hash });
      expect(ok.status).toBe(201);
      await experiments.waitIdle(ok.json.id);
      expect(backend.calls).toHaveLength(1);
    } finally {
      await server.stop();
    }
  });

  test("custom tools: ZDX sends exactly the chosen tools, and tools that change files never run in a chosen folder", async () => {
    const { backend, experiments, server, api } = await setup();
    try {
      const project = await tmp("zb-project-");
      const task = { preset: "custom", user: "Look around.", tools: { mode: "run", names: ["read", "bash"] } };
      const inFolder = await api("experiments/preview", { task, runs: [{ model: "provider-a:model-alpha" }], root: project });
      expect(inFolder.status).toBe(400);
      expect(inFolder.json.error).toMatch(/bash can change files/);
      const readOnly = await api("experiments/preview", { task: { ...task, tools: { mode: "run", names: ["read", "grep"] } }, runs: [{ model: "provider-a:model-alpha" }], root: project });
      expect(readOnly.json.workspace).toEqual({ mode: "root", root: project, write_tools: [], sequential: false });

      const input = { task, runs: [{ model: "provider-a:model-alpha" }], root: null, repeats: 2 };
      const preview = await api("experiments/preview", input);
      expect(preview.json.workspace).toMatchObject({ mode: "private-per-trial", root: null });
      expect(preview.json.payloads[0].flags).toEqual(["--no-system-prompt", "--tools", "read,bash", "--no-background-commands"]);
      const created = await api("experiments", { ...input, confirm: true, payload_hash: preview.json.payload_hash });
      await experiments.waitIdle(created.json.id);
      const roots = backend.calls.map((c) => c.root);
      expect(new Set(roots).size).toBe(2);
      expect(roots.every((r) => r.endsWith("/root") && r.includes(created.json.id))).toBe(true);

      // A tool list that differs from the choice (background job tools) stops the review.
      backend.resolve = async (req) => {
        const r = await fakeResolve(req);
        return { ...r, tools: [...r.tools, { name: "background_output", description: "", input_schema: {} }] };
      };
      const extra = await api("experiments/preview", input);
      expect(extra.status).toBe(409);
      expect(extra.json.error).toMatch(/background_output/);
    } finally {
      await server.stop();
    }
  });

  test("setups that ZDX runs the same way are named in the review", async () => {
    const { backend, server, api } = await setup();
    backend.resolve = async (req) => fakeResolve({ ...req, thinking: req.thinking === "xhigh" ? "high" : req.thinking });
    try {
      const preview = await api("experiments/preview", { task: { preset: "custom", user: "Q" }, root: null,
        runs: [{ name: "High", model: "provider-a:model-alpha", thinking: "high" }, { name: "XHigh", model: "provider-a:model-alpha", thinking: "xhigh" }] });
      expect(preview.json.payloads.map((p: any) => [p.thinking.requested, p.thinking.effective])).toEqual([["high", "high"], ["xhigh", "high"]]);
      expect(preview.json.notes).toEqual([expect.stringMatching(/High and XHigh ask for .*@high and .*@xhigh, but ZDX sends both the same input at the same effort/)]);
    } finally {
      await server.stop();
    }
  });
});

describe("error text", () => {
  test("a run error is zdx's redacted error event; stderr only when nothing was sent", () => {
    expect(runError(1, ["http_status: HTTP 400: bad request"], "Error: raw provider body sk-secret")).toBe("zdx exited with code 1: http_status: HTTP 400: bad request");
    expect(runError(2, [], "warning\nError: Eval requires the built-in role.")).toBe("zdx exited with code 2 before sending anything: Error: Eval requires the built-in role.");
    expect(runError(3, [], "")).toBe("zdx exited with code 3");
  });
});
