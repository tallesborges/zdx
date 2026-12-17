import { afterEach, describe, expect, test } from "bun:test";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { ExplorerEventCollector, type ExplorerBackend, type ExplorerRunRequest, type ExplorerRunResult } from "../src/explorer";
import { ExperimentService, type ModelCatalog } from "../src/runner";
import { createServer } from "../src/server";
import { buildCallView, finalizeTrace, inspectCapture, readTraceSummary, requestEvidence } from "../src/trace";
import { fakeResolve, launch } from "./fakes";

const tempDirs: string[] = [];
afterEach(async () => {
  while (tempDirs.length) await fs.rm(tempDirs.pop()!, { recursive: true, force: true });
});
async function tmp(prefix: string) {
  const d = await fs.realpath(await fs.mkdtemp(path.join(os.tmpdir(), prefix)));
  tempDirs.push(d);
  return d;
}

const catalog: ModelCatalog = {
  async list() {
    return [
      { id: "provider-a:model-alpha", display_name: "Alpha", provider: "provider-a" },
      { id: "google-antigravity:model-g", display_name: "G", provider: "google-antigravity" },
    ];
  },
};

const chatBody = (msgs: unknown[]) => ({
  model: "model-alpha",
  stream: true,
  messages: [{ role: "system", content: "You are Explorer. SYNTH-SYSTEM" }, ...msgs],
  tools: [{ type: "function", function: { name: "read", description: "Read a file", parameters: { type: "object" } } }],
});

// Writes files the way `zdx --debug-trace` does, then answers.
class TracingExplorer implements ExplorerBackend {
  readonly id = "tracing-fake";
  calls: ExplorerRunRequest[] = [];
  resolve = fakeResolve;
  async run(req: ExplorerRunRequest): Promise<ExplorerRunResult> {
    this.calls.push(req);
    if (req.traceDir && !req.model.startsWith("google-antigravity")) {
      const u = { role: "user", content: req.prompt };
      const a = { role: "assistant", tool_calls: [{ id: "c1", type: "function", function: { name: "read", arguments: '{"file_path":"a.ts"}' } }] };
      const t = { role: "tool", tool_call_id: "c1", content: "FILE-CONTENT" };
      await fs.writeFile(path.join(req.traceDir, "model_alpha_1700000000000_0_request.json"), JSON.stringify(chatBody([u])));
      await fs.writeFile(path.join(req.traceDir, "model_alpha_1700000000000_0_response.sse"), "data: {}\n\n");
      await fs.writeFile(path.join(req.traceDir, "model_alpha_1700000000100_1_request.json"), JSON.stringify(chatBody([u, a, t])));
      await fs.writeFile(path.join(req.traceDir, "unrelated.txt"), "ignored");
    }
    const c = new ExplorerEventCollector(null);
    c.handle({ type: "turn_finished", status: "completed", final_text: "answer" });
    return { obs: c.finish(), durationMs: 5, exitCode: 0 };
  }
}

describe("trace files", () => {
  test("builds a view of a chat-completions body without changing it", () => {
    const body = chatBody([{ role: "user", content: "hi" }]);
    const raw = JSON.stringify(body);
    const view = buildCallView(body, { file: "f", ms: 1, n: 0, request_bytes: raw.length, response_bytes: null }, 0, raw);
    expect(view.route).toBe("chat-completions");
    expect(view.system).toEqual({ text: "You are Explorer. SYNTH-SYSTEM", source: "1 system/developer message(s)", blocks: 1 });
    expect(view.messages.map((m) => m.role)).toEqual(["user"]);
    expect(view.tools.map((t) => t.name)).toEqual(["read"]);
    expect(view.settings).toEqual({ model: "model-alpha", stream: true });
    expect(view.raw).toBe(raw);
    expect(view.response_captured).toBe(false);
  });

  test("reads anthropic, responses, and gemini shapes", () => {
    const meta = { file: "f", ms: 1, n: 0, request_bytes: 1, response_bytes: 1 };
    const anth = buildCallView(
      { model: "m", max_tokens: 10, system: [{ type: "text", text: "S1" }, { type: "text", text: "S2" }], messages: [{ role: "user", content: [{ type: "tool_result", tool_use_id: "x", content: [{ type: "text", text: "R" }] }] }], tools: [{ name: "read", input_schema: {} }] },
      meta, 0, "",
    );
    expect(anth.route).toBe("anthropic-messages");
    expect(anth.system?.text).toBe("S1\n\nS2");
    expect(anth.messages[0].blocks[0]).toEqual({ kind: "tool_result", label: "x", text: "R" });
    const resp = buildCallView({ model: "m", instructions: "INSTR", input: [{ type: "function_call", name: "read", arguments: "{}" }, { type: "function_call_output", call_id: "c", output: "OUT" }] }, meta, 0, "");
    expect(resp.route).toBe("responses");
    expect(resp.system?.text).toBe("INSTR");
    expect(resp.messages.map((m) => m.blocks[0].kind)).toEqual(["tool_call", "tool_result"]);
    const gem = buildCallView({ systemInstruction: { parts: [{ text: "G" }] }, contents: [{ role: "user", parts: [{ text: "q" }] }], tools: [{ functionDeclarations: [{ name: "read" }] }] }, meta, 0, "");
    expect(gem.route).toBe("gemini");
    expect(gem.system?.text).toBe("G");
    expect(gem.tools[0].name).toBe("read");
  });

  test("reads the reasoning a Gemini request sent: a level or a budget as sent, never one from the other", async () => {
    const meta = { file: "f", ms: 1, n: 0, request_bytes: 1, response_bytes: null };
    // Bodies shaped like zdx's Gemini serializer (`generationConfig.thinkingConfig`).
    const gemini = (thinkingConfig?: Record<string, unknown>) => ({
      contents: [{ role: "user", parts: [{ text: "q" }] }],
      generationConfig: { maxOutputTokens: 1024, ...(thinkingConfig ? { thinkingConfig } : {}) },
    });
    const sent = (body: Record<string, unknown>) => {
      const e = requestEvidence(buildCallView(body, meta, 0, ""));
      return { effort: e.effort, thinking_budget: e.thinking_budget };
    };
    expect(sent(gemini({ thinkingLevel: "medium", includeThoughts: true }))).toEqual({ effort: "medium", thinking_budget: undefined });
    expect(sent(gemini({ thinkingBudget: 8192, includeThoughts: true }))).toEqual({ effort: undefined, thinking_budget: 8192 });
    expect(sent(gemini({ thinkingBudget: 0 }))).toEqual({ effort: undefined, thinking_budget: 0 });
    // Cloud Code Assist wraps the same config under `request`.
    expect(sent({ model: "m", project: "p", request: gemini({ thinkingBudget: 1024 }) })).toEqual({ effort: undefined, thinking_budget: 1024 });
    // Nothing captured stays unknown, and an odd value is not read as one.
    expect(sent(gemini())).toEqual({ effort: undefined, thinking_budget: undefined });
    expect(sent(gemini({ thinkingLevel: 3, thinkingBudget: "high" }))).toEqual({ effort: undefined, thinking_budget: undefined });

    // The same from capture files, as a run records them.
    const dir = await tmp("zb-gemini-");
    await fs.writeFile(path.join(dir, "gemini_1_0_request.json"), JSON.stringify(gemini({ thinkingLevel: "high" })));
    await fs.writeFile(path.join(dir, "gemini_2_1_request.json"), JSON.stringify(gemini({ thinkingBudget: 0 })));
    await fs.writeFile(path.join(dir, "gemini_3_2_request.json"), JSON.stringify(gemini()));
    const { calls } = await finalizeTrace(dir);
    const evidence = await inspectCapture(dir, calls);
    expect(evidence.map((e) => [e.effort, e.thinking_budget])).toEqual([["high", undefined], [undefined, 0], [undefined, undefined]]);
  });

  test("finalize deletes response streams, keeps requests owner-only, and summary tracks new messages", async () => {
    const dir = await tmp("zb-trace-");
    await fs.writeFile(path.join(dir, "m_1_0_request.json"), JSON.stringify(chatBody([{ role: "user", content: "q" }])), { mode: 0o644 });
    await fs.writeFile(path.join(dir, "m_1_0_response.sse"), "data: secret-stream\n\n");
    await fs.writeFile(path.join(dir, "m_2_1_request.json"), JSON.stringify(chatBody([{ role: "user", content: "q" }, { role: "assistant", content: "a" }])));
    await fs.symlink("/etc/hosts", path.join(dir, "m_3_2_request.json"));
    const res = await finalizeTrace(dir);
    expect(res.status).toBe("captured");
    expect(res.calls.map((c) => c.file)).toEqual(["m_1_0_request.json", "m_2_1_request.json"]);
    expect(res.calls[0].response_bytes).toBeGreaterThan(0);
    expect(res.responses_deleted).toBe(1);
    expect((await fs.readdir(dir)).sort()).toEqual(["m_1_0_request.json", "m_2_1_request.json", "m_3_2_request.json", "zbench-manifest.json"]);
    expect((await fs.stat(path.join(dir, "m_1_0_request.json"))).mode & 0o077).toBe(0);
    const summary = await readTraceSummary(dir);
    expect(summary.calls.map((c) => [c.messages, c.unchanged_prefix, c.response_captured])).toEqual([[1, 0, true], [2, 1, false]]);
  });
});

describe("request capture in experiments", () => {
  test("opt-in capture per run, inspection API, untraced route, off state, and removal", async () => {
    const dataDir = await tmp("zb-data-");
    const backend = new TracingExplorer();
    const experiments = new ExperimentService({ dataDir, backend, catalog });

    const off = await launch(experiments, { prompt: "p", root: null, runs: [{ model: "provider-a:model-alpha" }], confirm: true });
    await experiments.waitIdle(off.id);
    expect(backend.calls[0].traceDir).toBeUndefined();

    const on = await launch(experiments, {
      prompt: "SYNTH-PROMPT",
      root: null,
      runs: [{ model: "provider-a:model-alpha" }, { model: "google-antigravity:model-g" }],
      confirm: true,
      capture_requests: true,
    });
    await experiments.waitIdle(on.id);
    const caseDir = path.join(dataDir, "cases", on.id);
    const dirs = backend.calls.slice(1).map((c) => c.traceDir).sort();
    expect(dirs).toEqual([path.join(caseDir, "runs/run-1/trace"), path.join(caseDir, "runs/run-2/trace")]);
    expect((await fs.stat(dirs[0]!)).mode & 0o077).toBe(0);
    const json = JSON.parse(await fs.readFile(path.join(caseDir, "case.json"), "utf8"));
    expect(json.request_capture.enabled).toBe(true);
    expect(json.runs[0].trace).toMatchObject({ status: "captured", calls: 2, responses_deleted: 1, missing_responses: 1 });
    expect(json.runs[1].trace.status).toBe("empty");

    const server = createServer({ dataDir, port: 0, token: "tok", experiments });
    const base = `http://127.0.0.1:${server.port}`;
    try {
      const get = (url: string) => fetch(url, { headers: { "X-Zbench-Token": "tok" } });
      const sum = await (await get(`${base}/api/cases/${on.id}/runs/run-1/requests`)).json();
      expect(sum.state).toBe("captured");
      expect(sum.calls.map((c: { messages: number; unchanged_prefix: number }) => [c.messages, c.unchanged_prefix])).toEqual([[1, 0], [3, 1]]);
      const call = await (await get(`${base}/api/cases/${on.id}/runs/run-1/requests/1`)).json();
      expect(call.system.text).toContain("SYNTH-SYSTEM");
      expect(call.messages.map((m: { role: string }) => m.role)).toEqual(["user", "assistant", "tool"]);
      expect(call.messages[2].blocks[0]).toEqual({ kind: "tool_result", label: "c1", text: "FILE-CONTENT" });
      expect((await get(`${base}/api/cases/${on.id}/runs/run-1/requests/9`)).status).toBe(404);
      expect((await get(`${base}/api/cases/${on.id}/runs/..%2F..%2Fx/requests`)).status).toBe(404);

      const offSum = await (await get(`${base}/api/cases/${off.id}/runs/run-1/requests`)).json();
      expect(offSum).toMatchObject({ state: "off", calls: [] });

      const headers = { "Content-Type": "application/json", Origin: base, "X-Zbench-Token": "tok" };
      expect((await fetch(`${base}/api/cases/${on.id}/requests/remove`, { method: "POST", headers: { ...headers, "X-Zbench-Token": "x" }, body: "{}" })).status).toBe(403);
      const removed = await (await fetch(`${base}/api/cases/${on.id}/requests/remove`, { method: "POST", headers, body: "{}" })).json();
      expect(removed.removed_runs).toBe(2);
      await expect(fs.access(dirs[0]!)).rejects.toThrow();
      const after = JSON.parse(await fs.readFile(path.join(caseDir, "case.json"), "utf8"));
      expect(after.runs[0].trace.status).toBe("removed");
      expect(after.runs[0].status).toBe("completed");
      expect(await fs.readFile(path.join(caseDir, after.runs[0].output_file), "utf8")).toBe("answer");
      const gone = await (await get(`${base}/api/cases/${on.id}/runs/run-1/requests`)).json();
      expect(gone).toMatchObject({ state: "removed", calls: [] });
    } finally {
      server.stop(true);
    }
  });

  test("historical experiment cases report no capture", async () => {
    const dataDir = await tmp("zb-data-");
    await fs.mkdir(path.join(dataDir, "cases/old"), { recursive: true });
    await fs.writeFile(path.join(dataDir, "cases/old/case.json"), JSON.stringify({ id: "old", kind: "experiment", role: "explorer", runs: [{ id: "run-1", label: "Old", model: "m:x", status: "completed" }] }));
    const server = createServer({ dataDir, port: 0, token: "tok", experiments: new ExperimentService({ dataDir, backend: new TracingExplorer(), catalog }) });
    try {
      const res = await (await fetch(`http://127.0.0.1:${server.port}/api/cases/old/runs/run-1/requests`, { headers: { "X-Zbench-Token": "tok" } })).json();
      expect(res).toMatchObject({ state: "not-recorded", calls: [] });
    } finally {
      server.stop(true);
    }
  });
});
