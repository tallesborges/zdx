import { afterEach, describe, expect, test } from "bun:test";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { collectChild, ZdxBackend } from "../src/backend";
import {
  EXPLORER_EVENT_FILTER,
  type ExplorerBackend,
  ExplorerEventCollector,
  type ExplorerRunRequest,
  type ExplorerRunResult,
  NativeExplorerBackend,
} from "../src/explorer";
import { osascriptArgs } from "../src/picker";
import { ExperimentService, type ModelCatalog } from "../src/runner";
import { createServer } from "../src/server";
import { WorkspaceError, resolveWorkspaceRoot } from "../src/workspace";
import { fakeResolve, launch } from "./fakes";

const tempDirs: string[] = [];

async function tmp(prefix: string): Promise<string> {
  const dir = await fs.realpath(await fs.mkdtemp(path.join(os.tmpdir(), prefix)));
  tempDirs.push(dir);
  return dir;
}

afterEach(async () => {
  while (tempDirs.length) await fs.rm(tempDirs.pop()!, { recursive: true, force: true });
});

const catalog: ModelCatalog = {
  async list() {
    return [
      { id: "provider-a:model-alpha", display_name: "Alpha", provider: "provider-a" },
      { id: "provider-b:model-beta", display_name: "Beta", provider: "provider-b" },
    ];
  },
};

class ScriptedExplorer implements ExplorerBackend {
  readonly id = "scripted-explorer";
  calls: ExplorerRunRequest[] = [];
  resolve = fakeResolve;
  constructor(private events: (req: ExplorerRunRequest) => Array<Record<string, unknown>>, private exitCode = 0) {}
  async run(req: ExplorerRunRequest): Promise<ExplorerRunResult> {
    this.calls.push(req);
    const c = new ExplorerEventCollector(req.rootIsEmptyDir ? null : req.root);
    for (const ev of this.events(req)) if (c.handle(ev)) req.onProgress?.(c.obs);
    const obs = c.finish();
    const error = this.exitCode !== 0 ? `zdx exited with code ${this.exitCode}: ${obs.errors.at(-1) ?? ""}` : obs.answer ? undefined : "Explorer returned no answer.";
    return { obs, durationMs: 42, exitCode: this.exitCode, error };
  }
}

function toolEvents(id: string, name: string, input: Record<string, unknown>, ok = true) {
  return [
    { type: "tool_input_completed", id, name, input },
    { type: "tool_completed", id, result: ok ? { ok: true, data: {} } : { ok: false, error: { code: "x", message: "y" } } },
  ];
}

describe("root folder checks", () => {
  test("refuses home, filesystem root, zbench data dir, ZDX home, and relative paths", async () => {
    const dataDir = await tmp("zb-data-");
    const zdxHome = await tmp("zb-zdxhome-");
    for (const bad of [os.homedir(), "/", dataDir, zdxHome, "relative/path", path.join(dataDir, "missing")]) {
      await expect(resolveWorkspaceRoot(bad, { dataDir, zdxHome })).rejects.toThrow(WorkspaceError);
    }
    const ok = await tmp("zb-root-");
    expect(await resolveWorkspaceRoot(ok, { dataDir, zdxHome })).toBe(ok);
  });
});

describe("explorer event collector", () => {
  test("records only what events show; unknown stays unknown", () => {
    const root = "/synthetic/project";
    const c = new ExplorerEventCollector(root);
    for (const ev of [
      ...toolEvents("1", "read", { file_path: "src/app.ts" }),
      ...toolEvents("2", "read", { file_path: "/synthetic/project/src/app.ts", offset: 40, limit: 20 }),
      ...toolEvents("3", "read", { file_path: "/etc/hosts" }),
      ...toolEvents("4", "read", { file_path: "missing.ts" }, false),
      ...toolEvents("5", "bash", { command: "cat src/util.ts" }),
      ...toolEvents("6", "Grep", { pattern: "port", paths: ["src"] }),
      { type: "assistant_completed", text: "interim" },
      { type: "turn_finished", status: "completed", final_text: "Final answer." },
    ]) c.handle(ev);
    const obs = c.finish();
    expect(obs.answer).toBe("Final answer.");
    expect(obs.files_read).toEqual([
      { path: "src/app.ts", ranges: ["start", "40+20"] },
      { path: "/etc/hosts", ranges: ["start"], outside_root: true },
    ]);
    expect(obs.tool_counts).toEqual({ read: 4, bash: 1, grep: 1 });
    expect(obs.bash_commands).toBe(1);
    expect(obs.tokens_in).toBeUndefined();
    expect(obs.tokens_out).toBeUndefined();
    expect(obs.tool_calls.find((t) => t.id === "4")?.ok).toBe(false);
  });

  test("sums reported usage and falls back to the last assistant text", () => {
    const c = new ExplorerEventCollector(null);
    c.handle({ type: "usage_update", input_tokens: 10, output_tokens: 2, cache_read_input_tokens: 5, cache_creation_input_tokens: 0, model: "m", provider: "p", ttft_ms: 33 });
    c.handle({ type: "usage_update", input_tokens: 4, output_tokens: 1, cache_read_input_tokens: 0, cache_creation_input_tokens: 0, model: "m", provider: "p" });
    c.handle({ type: "assistant_completed", text: "last text" });
    const obs = c.finish();
    expect(obs).toMatchObject({ tokens_in: 19, tokens_out: 3, ttft_ms: 33, served_by: ["p:m"], answer: "last text" });
  });
});

describe("native explorer experiments", () => {
  test("every run gets the same prompt and root; facts are saved per run", async () => {
    const dataDir = await tmp("zb-data-");
    const root = await tmp("zb-root-");
    const backend = new ScriptedExplorer((req) => [
      ...toolEvents("1", "read", { file_path: "README.md" }),
      { type: "usage_update", input_tokens: 100, output_tokens: 20, cache_read_input_tokens: 0, cache_creation_input_tokens: 0, model: req.model.split(":")[1], provider: req.model.split(":")[0] },
      { type: "turn_finished", status: "completed", final_text: `Answer from ${req.model}` },
    ]);
    const service = new ExperimentService({ dataDir, backend, catalog });
    const { id } = await launch(service, {
      prompt: "Where is the entry point?",
      root,
      runs: [{ model: "provider-a:model-alpha", thinking: "high" }, { model: "provider-b:model-beta" }],
      confirm: true,
    });
    await service.waitIdle(id);

    expect(backend.calls.map((c) => [c.prompt, c.root, c.rootIsEmptyDir])).toEqual([
      ["Where is the entry point?", root, false],
      ["Where is the entry point?", root, false],
    ]);
    const byModel = Object.fromEntries(backend.calls.map((c) => [c.model, c.thinking]));
    expect(byModel).toEqual({ "provider-a:model-alpha": "high", "provider-b:model-beta": undefined });
    const caseDir = path.join(dataDir, "cases", id);
    const json = JSON.parse(await fs.readFile(path.join(caseDir, "case.json"), "utf8"));
    expect(json.tool_profile.id).toBe("zdx-native-explorer-v1");
    expect(json.workspace).toEqual({ source_root: root, mode: "root", write_tools: ["bash"], sequential: true });
    expect(json.runs[0]).toMatchObject({ status: "completed", thinking_source: "requested", files_read: [{ path: "README.md", ranges: ["start"] }], steps: 1, timing: { total_ms: 42, tokens_in: 100, tokens_out: 20 }, served_by: ["provider-a:model-alpha"] });
    expect(json.runs[1].thinking_source).toBe("role default");
    expect(await fs.readFile(path.join(caseDir, json.runs[1].output_file), "utf8")).toBe("Answer from provider-b:model-beta");
    expect(json.runs[0].output_file).not.toBe(json.runs[1].output_file);
  });

  test("no root starts each trial in its own empty folder inside the case, and missing usage stays unknown", async () => {
    const dataDir = await tmp("zb-data-");
    const backend = new ScriptedExplorer(() => [{ type: "turn_finished", status: "completed", final_text: "ok" }]);
    const service = new ExperimentService({ dataDir, backend, catalog });
    const { id } = await launch(service, { prompt: "p", root: null, runs: [{ model: "provider-a:model-alpha" }], repeats: 2, confirm: true });
    await service.waitIdle(id);
    const caseDir = path.join(dataDir, "cases", id);
    expect(backend.calls.map((c) => c.root)).toEqual([path.join(caseDir, "runs", "run-1", "root"), path.join(caseDir, "runs", "run-2", "root")]);
    expect(backend.calls[0].rootIsEmptyDir).toBe(true);
    expect(await fs.readdir(backend.calls[0].root)).toEqual([]);
    const json = JSON.parse(await fs.readFile(path.join(caseDir, "case.json"), "utf8"));
    expect(json.workspace).toEqual({ source_root: null, mode: "private-per-trial", write_tools: [], sequential: false });
    expect(json.runs[0].timing).toEqual({ total_ms: 42 });
  });

  test("rejects unconfirmed launches, unknown models, and refused roots; records failures", async () => {
    const dataDir = await tmp("zb-data-");
    const failing = new ScriptedExplorer(() => [{ type: "error", kind: "http_status", message: "HTTP 401: synthetic" }], 1);
    const service = new ExperimentService({ dataDir, backend: failing, catalog });
    await expect(launch(service, { prompt: "p", root: null, runs: [{ model: "provider-a:model-alpha" }], confirm: false })).rejects.toThrow(/confirmation/);
    await expect(launch(service, { prompt: "p", root: null, runs: [{ model: "x:y" }], confirm: true })).rejects.toThrow(/Unknown model/);
    await expect(launch(service, { prompt: "p", root: os.homedir(), runs: [{ model: "provider-a:model-alpha" }], confirm: true })).rejects.toThrow(/home/);
    expect(failing.calls).toHaveLength(0);

    const { id } = await launch(service, { prompt: "p", root: null, runs: [{ model: "provider-a:model-alpha" }], confirm: true });
    await service.waitIdle(id);
    const json = JSON.parse(await fs.readFile(path.join(dataDir, "cases", id, "case.json"), "utf8"));
    expect(json.runs[0].status).toBe("failed");
    expect(json.runs[0].error).toContain("401");
    expect(json.runs[0].output_file).toBeUndefined();
  });

  test("marks runs left running by a stopped server as interrupted", async () => {
    const dataDir = await tmp("zb-data-");
    const trace = path.join(dataDir, "cases/old/runs/run-1/trace");
    await fs.mkdir(trace, { recursive: true });
    await fs.writeFile(path.join(trace, "sample_1_0_request.json"), "{}");
    await fs.writeFile(path.join(trace, "sample_1_0_response.sse"), "data: sample");
    await fs.writeFile(path.join(dataDir, "cases/old/case.json"), JSON.stringify({ id: "old", kind: "experiment", runs: [{ id: "run-1", status: "running", trace: { status: "pending" } }] }));
    const service = new ExperimentService({ dataDir, backend: new ScriptedExplorer(() => []), catalog });
    expect(await service.recoverInterrupted()).toBe(1);
    expect(await service.recoverInterrupted()).toBe(0);
    expect(await fs.readdir(trace)).not.toContain("sample_1_0_response.sse");
    expect(await fs.readdir(trace)).toContain("sample_1_0_request.json");
  });
});

describe("native explorer backend contract", () => {
  test("event persistence failure reaps a still-running child before rejecting", async () => {
    const dir = await tmp("event-write-");
    const bin = path.join(dir, "fake-zdx");
    await fs.mkdir(path.join(dir, "events.jsonl"));
    await fs.writeFile(bin, `#!/usr/bin/env bun
const fs = require("node:fs");
process.on("SIGTERM", () => {});
fs.writeFileSync("child.pid", String(process.pid));
console.log(JSON.stringify({ type: "notice", message: "started" }));
setTimeout(() => fs.writeFileSync("timed-out", ""), 3000);
`, { mode: 0o700 });
    const job = new NativeExplorerBackend({ bin }).run({
      model: "provider-a:model-alpha", prompt: "synthetic", root: dir,
      rootIsEmptyDir: false, runDir: dir, signal: new AbortController().signal,
    });
    await expect(job).rejects.toThrow(/EISDIR|is a directory/i);
    const pid = Number(await fs.readFile(path.join(dir, "child.pid"), "utf8"));
    expect(() => process.kill(pid, 0)).toThrow(/ESRCH|no such process/i);
    expect(await fs.readdir(dir)).not.toContain("timed-out");
  });

  test("a failed stderr read interrupts a blocked stdout read and preserves the error", async () => {
    const proc = Bun.spawn(["/bin/sleep", "5"], { stdout: "pipe", stderr: "ignore" });
    const failure = new Error("synthetic stderr failure");
    const stderr = new ReadableStream<Uint8Array>({ start(controller) { controller.error(failure); } });
    try {
      await expect(collectChild({ stdout: proc.stdout, stderr, exited: proc.exited,
        exitCode: proc.exitCode, signalCode: proc.signalCode, kill: proc.kill.bind(proc) })).rejects.toBe(failure);
      expect(proc.signalCode).toBe("SIGKILL");
    } finally {
      if (proc.exitCode == null && proc.signalCode == null) proc.kill("SIGKILL");
      await proc.exited;
    }
  });

  test("runs exec --subagent explorer with the chosen root and parses streamed events", async () => {
    const dir = await tmp("zb-fakezdx-");
    const root = await tmp("zb-root-");
    const log = path.join(dir, "log.json");
    const bin = path.join(dir, "fake-zdx");
    await fs.writeFile(
      bin,
      `#!/usr/bin/env bun
const fs = require("node:fs");
const args = process.argv.slice(2);
const prompt = fs.readFileSync(args[args.indexOf("--prompt-file") + 1], "utf8");
fs.writeFileSync(${JSON.stringify(log)}, JSON.stringify({ args, cwd: process.cwd(), prompt }));
const out = (o) => console.log(JSON.stringify(o));
out({ type: "tool_input_completed", id: "t1", name: "read", input: { file_path: "notes.md" } });
out({ type: "tool_completed", id: "t1", result: { ok: true, data: {} } });
out({ type: "usage_update", input_tokens: 12, output_tokens: 3, cache_read_input_tokens: 0, cache_creation_input_tokens: 0, model: "model-alpha", provider: "provider-a" });
out({ type: "turn_finished", status: "completed", final_text: "fake answer", messages: [] });
`,
      { mode: 0o755 },
    );
    const runDir = path.join(dir, "run");
    const res = await new NativeExplorerBackend({ bin }).run({
      model: "provider-a:model-alpha",
      thinking: "low",
      prompt: "synthetic prompt",
      root,
      rootIsEmptyDir: false,
      runDir,
      signal: new AbortController().signal,
    });
    expect(res.error).toBeUndefined();
    expect(res.obs.answer).toBe("fake answer");
    expect(res.obs.files_read).toEqual([{ path: "notes.md", ranges: ["start"] }]);
    const seen = JSON.parse(await fs.readFile(log, "utf8"));
    expect(seen.args).toEqual([
      "--no-thread", "--root", root, "exec", "--subagent", "explorer", "-m", "provider-a:model-alpha@low",
      "--filter", EXPLORER_EVENT_FILTER.join(","), "--prompt-file", path.join(runDir, "prompt.txt"),
    ]);
    expect(await fs.realpath(seen.cwd)).toBe(root);
    expect(seen.prompt).toBe("synthetic prompt");
    expect((await fs.readFile(path.join(runDir, "events.jsonl"), "utf8")).trim().split("\n")).toHaveLength(4);
  });

  test("reports a non-zero exit as a run error", async () => {
    const dir = await tmp("zb-fakezdx-");
    const bin = path.join(dir, "fake-zdx");
    await fs.writeFile(bin, "#!/bin/sh\necho 'Error: no credentials' >&2\nexit 3\n", { mode: 0o755 });
    const res = await new NativeExplorerBackend({ bin }).run({
      model: "m:x", prompt: "p", root: dir, rootIsEmptyDir: false, runDir: path.join(dir, "run"), signal: new AbortController().signal,
    });
    expect(res.error).toContain("code 3");
    expect(res.error).toContain("no credentials");
  });
});

describe("judge backend contract (zdx exec, no tools)", () => {
  test("calls zdx with no tools, no system prompt, no thread, from an empty folder", async () => {
    const dir = await tmp("zb-fakezdx-");
    const log = path.join(dir, "log.json");
    const bin = path.join(dir, "fake-zdx");
    await fs.writeFile(
      bin,
      `#!/usr/bin/env bun
const fs = require("node:fs");
const args = process.argv.slice(2);
const prompt = fs.readFileSync(args[args.indexOf("--prompt-file") + 1], "utf8");
fs.writeFileSync(${JSON.stringify(log)}, JSON.stringify({ args, cwd: process.cwd(), prompt, cwdEntries: fs.readdirSync(process.cwd()) }));
console.log(JSON.stringify({ type: "usage_update", input_tokens: 12, output_tokens: 3, cache_read_input_tokens: 0, cache_creation_input_tokens: 0 }));
console.log(JSON.stringify({ type: "assistant_completed", text: "fake answer" }));
`,
      { mode: 0o755 },
    );
    const backend = new ZdxBackend({ bin });
    const runDir = path.join(dir, "run");
    const res = await backend.complete({
      model: "provider-a:model-alpha",
      thinking: "low",
      prompt: "synthetic prompt",
      runDir,
      step: 1,
      signal: new AbortController().signal,
    });
    expect(res.error).toBeUndefined();
    expect(res.text).toBe("fake answer");
    expect(res.tokensIn).toBe(12);
    const seen = JSON.parse(await fs.readFile(log, "utf8"));
    expect(seen.args.slice(0, 7)).toEqual(["--no-thread", "--root", path.join(runDir, "empty-root"), "exec", "--no-tools", "--no-system-prompt", "-m"]);
    expect(seen.args).toContain("provider-a:model-alpha@low");
    expect(await fs.realpath(seen.cwd)).toBe(await fs.realpath(path.join(runDir, "empty-root")));
    expect(seen.cwdEntries).toEqual([]);
    expect(seen.prompt).toBe("synthetic prompt");
  });

  test("reports a non-zero exit as a run error", async () => {
    const dir = await tmp("zb-fakezdx-");
    const bin = path.join(dir, "fake-zdx");
    await fs.writeFile(bin, "#!/bin/sh\necho 'Error: no credentials' >&2\nexit 3\n", { mode: 0o755 });
    const res = await new ZdxBackend({ bin }).complete({
      model: "m:x",
      prompt: "p",
      runDir: path.join(dir, "run"),
      step: 1,
      signal: new AbortController().signal,
    });
    expect(res.error).toContain("code 3");
    expect(res.error).toContain("no credentials");
  });
});

describe("loopback request guard", () => {
  test("rejects other hosts, other origins, and missing tokens", async () => {
    const dataDir = await tmp("zb-data-");
    const root = await tmp("zb-root-");
    const experiments = new ExperimentService({ dataDir, backend: new ScriptedExplorer(() => []), catalog });
    const server = createServer({ dataDir, port: 0, token: "secret-token", experiments });
    const base = `http://127.0.0.1:${server.port}`;
    const body = JSON.stringify({ path: root });
    const good = { "Content-Type": "application/json", Origin: base, "X-Zbench-Token": "secret-token" };
    try {
      const ok = await fetch(`${base}/api/workspace/check`, { method: "POST", headers: good, body });
      expect(await ok.json()).toEqual({ root });
      const refused = await fetch(`${base}/api/workspace/check`, { method: "POST", headers: good, body: JSON.stringify({ path: os.homedir() }) });
      expect(refused.status).toBe(400);
      expect((await fetch(`${base}/api/workspace/check`, { method: "POST", headers: { ...good, "X-Zbench-Token": "x" }, body })).status).toBe(403);
      expect((await fetch(`${base}/api/workspace/check`, { method: "POST", headers: { ...good, Origin: "https://evil.example" }, body })).status).toBe(403);
      expect((await fetch(`${base}/api/workspace/check`, { method: "POST", headers: { ...good, "Content-Type": "text/plain" }, body })).status).toBe(415);
      expect((await fetch(`${base}/api/workspace/check`, { method: "POST", headers: { ...good, "Sec-Fetch-Site": "cross-site" }, body })).status).toBe(403);
      expect((await fetch(`${base}/api/cases`, { headers: { Host: "evil.example:80" } })).status).toBe(403);
      expect((await fetch(`${base}/api/workspace/scan`, { method: "POST", headers: good, body })).status).toBe(404);
      expect(await (await fetch(`${base}/`)).text()).not.toContain("secret-token");
      for (const route of ["status", "cases", "models", "html-skill", "cases/private/runs/run-1/requests", "cases/private/runs/run-1/artifact"]) {
        expect((await fetch(`${base}/api/${route}`)).status).toBe(403);
      }
    } finally {
      server.stop(true);
    }
  });
});

describe("native folder picker bridge", () => {
  test("returns the chosen path, handles cancel, and needs the page token", async () => {
    const dataDir = await tmp("zb-data-");
    const picked: Array<string | undefined> = [];
    let next: { path: string } | { canceled: true } = { path: "/synthetic/chosen" };
    const folderPicker = {
      async pick(defaultLocation?: string) {
        picked.push(defaultLocation);
        return next;
      },
    };
    const experiments = new ExperimentService({ dataDir, backend: new ScriptedExplorer(() => []), catalog });
    const server = createServer({ dataDir, port: 0, token: "tok", experiments, folderPicker });
    const base = `http://127.0.0.1:${server.port}`;
    const headers = { "Content-Type": "application/json", Origin: base, "X-Zbench-Token": "tok" };
    try {
      const ok = await fetch(`${base}/api/workspace/pick`, { method: "POST", headers, body: JSON.stringify({ current: dataDir }) });
      expect(await ok.json()).toEqual({ path: "/synthetic/chosen" });
      expect(picked).toEqual([dataDir]);

      next = { canceled: true };
      const canceled = await fetch(`${base}/api/workspace/pick`, { method: "POST", headers, body: JSON.stringify({ current: "relative/or/missing" }) });
      expect(await canceled.json()).toEqual({ canceled: true });
      expect(picked[1]).toBeUndefined();

      const noToken = await fetch(`${base}/api/workspace/pick`, {
        method: "POST",
        headers: { "Content-Type": "application/json", Origin: base },
        body: "{}",
      });
      expect(noToken.status).toBe(403);
      const getReq = await fetch(`${base}/api/workspace/pick`, { headers });
      expect(getReq.status).toBe(404);
      expect(picked).toHaveLength(2);
    } finally {
      server.stop(true);
    }
  });

  test("passes the default location as an argument, not script text", () => {
    const args = osascriptArgs('/tmp/a "quoted" folder');
    expect(args[0]).toBe("osascript");
    expect(args.at(-1)).toBe('/tmp/a "quoted" folder');
    expect(args.filter((a, i) => args[i - 1] === "-e").join("\n")).not.toContain("quoted");
  });
});

describe("runs per model", () => {
  test("2 models × 3 runs: 6 fresh runs, each model's runs in sequence, models in parallel", async () => {
    const dataDir = await tmp("zb-data-");
    // Alpha is fast, Beta is slow: Alpha 2/3 must start while Beta 1/3 still runs.
    const delay: Record<string, number> = { "provider-a:model-alpha": 20, "provider-b:model-beta": 400 };
    const spans: Array<{ model: string; run: string; thinking?: string; start: number; end: number }> = [];
    const t0 = performance.now();
    const backend: ExplorerBackend = {
      id: "staggered-fake",
      resolve: fakeResolve,
      async run(req) {
        const start = performance.now() - t0;
        await new Promise((r) => setTimeout(r, delay[req.model]));
        spans.push({ model: req.model, run: path.basename(req.runDir), thinking: req.thinking, start, end: performance.now() - t0 });
        const c = new ExplorerEventCollector(null);
        c.handle({ type: "turn_finished", status: "completed", final_text: `answer ${path.basename(req.runDir)}` });
        return { obs: c.finish(), durationMs: delay[req.model], exitCode: 0 };
      },
    };
    const service = new ExperimentService({ dataDir, backend, catalog });
    const { id } = await launch(service, {
      prompt: "same prompt",
      root: null,
      runs: [{ model: "provider-a:model-alpha" }, { model: "provider-b:model-beta", thinking: "high" }],
      repeats: 3,
      confirm: true,
    });
    await service.waitIdle(id);
    const caseDir = path.join(dataDir, "cases", id);
    const json = JSON.parse(await fs.readFile(path.join(caseDir, "case.json"), "utf8"));
    expect(json.runs.map((r: { id: string; label: string }) => [r.id, r.label])).toEqual([
      ["run-1", "Alpha · 1/3"], ["run-2", "Alpha · 2/3"], ["run-3", "Alpha · 3/3"],
      ["run-4", "Beta @high · 1/3"], ["run-5", "Beta @high · 2/3"], ["run-6", "Beta @high · 3/3"],
    ]);
    expect(json.runs.every((r: { status: string }) => r.status === "completed")).toBe(true);
    const answers = await Promise.all(json.runs.map((r: { output_file: string }) => fs.readFile(path.join(caseDir, r.output_file), "utf8")));
    expect(new Set(answers).size).toBe(6);

    for (const model of Object.keys(delay)) {
      const mine = spans.filter((s) => s.model === model).sort((a, b) => a.start - b.start);
      expect(mine).toHaveLength(3);
      for (let k = 1; k < mine.length; k += 1) expect(mine[k].start).toBeGreaterThanOrEqual(mine[k - 1].end);
    }
    expect(spans.filter((s) => s.model === "provider-b:model-beta").every((s) => s.thinking === "high")).toBe(true);
    const alpha2 = spans.find((s) => s.run === "run-2")!;
    const beta1 = spans.find((s) => s.run === "run-4")!;
    expect(alpha2.start).toBeLessThan(beta1.end);
    expect(spans.find((s) => s.run === "run-1")!.start).toBeLessThan(beta1.end);
  });

  test("settings that share a model ID also run one after another", async () => {
    const dataDir = await tmp("zb-data-");
    let inFlight = 0;
    let maxInFlight = 0;
    const backend: ExplorerBackend = {
      id: "same-model-fake",
      resolve: fakeResolve,
      async run() {
        inFlight += 1;
        maxInFlight = Math.max(maxInFlight, inFlight);
        await new Promise((r) => setTimeout(r, 15));
        inFlight -= 1;
        const c = new ExplorerEventCollector(null);
        c.handle({ type: "turn_finished", status: "completed", final_text: "ok" });
        return { obs: c.finish(), durationMs: 15, exitCode: 0 };
      },
    };
    const service = new ExperimentService({ dataDir, backend, catalog });
    const { id } = await launch(service, {
      prompt: "p",
      root: null,
      runs: [{ model: "provider-a:model-alpha", thinking: "low" }, { model: "provider-a:model-alpha", thinking: "high" }],
      repeats: 2,
      confirm: true,
    });
    await service.waitIdle(id);
    expect(maxInFlight).toBe(1);
  });

  test("a failed run does not stop that model's next run", async () => {
    const dataDir = await tmp("zb-data-");
    let n = 0;
    const backend: ExplorerBackend = {
      id: "flaky-fake",
      resolve: fakeResolve,
      async run() {
        n += 1;
        const c = new ExplorerEventCollector(null);
        if (n === 1) return { obs: c.finish(), durationMs: 1, exitCode: 1, error: "zdx exited with code 1: synthetic" };
        c.handle({ type: "turn_finished", status: "completed", final_text: "ok" });
        return { obs: c.finish(), durationMs: 1, exitCode: 0 };
      },
    };
    const service = new ExperimentService({ dataDir, backend, catalog });
    const { id } = await launch(service, { prompt: "p", root: null, runs: [{ model: "provider-a:model-alpha" }], repeats: 3, confirm: true });
    await service.waitIdle(id);
    const json = JSON.parse(await fs.readFile(path.join(dataDir, "cases", id, "case.json"), "utf8"));
    expect(json.runs.map((r: { status: string }) => r.status)).toEqual(["failed", "completed", "completed"]);
  });

  test("rejects bad repeat counts and keeps single runs unlabeled", async () => {
    const dataDir = await tmp("zb-data-");
    const service = new ExperimentService({ dataDir, backend: new ScriptedExplorer(() => [{ type: "turn_finished", status: "completed", final_text: "ok" }]), catalog });
    for (const repeats of [0, 5, 1.5]) {
      await expect(launch(service, { prompt: "p", root: null, runs: [{ model: "provider-a:model-alpha" }], repeats, confirm: true })).rejects.toThrow(/Runs per configuration/);
    }
    const { id } = await launch(service, { prompt: "p", root: null, runs: [{ model: "provider-a:model-alpha" }], confirm: true });
    await service.waitIdle(id);
    const json = JSON.parse(await fs.readFile(path.join(dataDir, "cases", id, "case.json"), "utf8"));
    expect(json.runs.map((r: { label: string }) => r.label)).toEqual(["Alpha"]);
  });

  test("a trace cleanup error does not detach another lane during shutdown", async () => {
    const dataDir = await tmp("lanes-");
    const active = Promise.withResolvers<void>();
    let canceled = false;
    const backend: ExplorerBackend = {
      id: "cleanup-error",
      resolve: fakeResolve,
      async run(req) {
        if (req.model.startsWith("provider-a")) {
          await fs.rmdir(req.traceDir!);
          await fs.writeFile(req.traceDir!, "invalid directory");
        } else {
          active.resolve();
          await new Promise<void>(resolve => req.signal.addEventListener("abort", () => resolve(), { once: true }));
          canceled = true;
        }
        return { obs: new ExplorerEventCollector(null).finish(), durationMs: 1, exitCode: 0 };
      },
    };
    const service = new ExperimentService({ dataDir, backend, catalog });
    const { id } = await launch(service, { prompt: "p", root: null, confirm: true, capture_requests: true,
      runs: [{ model: "provider-a:model-alpha" }, { model: "provider-b:model-beta" }] });
    await active.promise;
    for (let i = 0; i < 100 && (await service.readCase(id))?.detail.runs[0].status !== "failed"; i++) await Bun.sleep(5);
    expect((await service.readCase(id))?.detail.runs[0].trace?.status).toBe("cleanup-failed");
    expect(service.isActive(id)).toBe(true);
    await service.stop();
    expect(canceled).toBe(true);
    expect(service.isActive(id)).toBe(false);
  });

  test("cancel stops queued repeats before they start", async () => {
    const dataDir = await tmp("zb-data-");
    let calls = 0;
    const backend: ExplorerBackend = {
      id: "cancel-fake",
      resolve: fakeResolve,
      async run(req) {
        calls += 1;
        await new Promise<void>((resolve) => req.signal.addEventListener("abort", () => resolve(), { once: true }));
        return { obs: new ExplorerEventCollector(null).finish(), durationMs: 1, exitCode: null, error: "Canceled." };
      },
    };
    const service = new ExperimentService({ dataDir, backend, catalog });
    const { id } = await launch(service, { prompt: "p", root: null, runs: [{ model: "provider-a:model-alpha" }, { model: "provider-b:model-beta" }], repeats: 4, confirm: true });
    await new Promise((r) => setTimeout(r, 50));
    expect(calls).toBe(2);
    service.cancel(id);
    await service.waitIdle(id);
    expect(calls).toBe(2);
    const json = JSON.parse(await fs.readFile(path.join(dataDir, "cases", id, "case.json"), "utf8"));
    expect(json.runs.filter((r: { status: string }) => r.status === "canceled")).toHaveLength(8);
  });
});
