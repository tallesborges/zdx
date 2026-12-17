import { afterEach, describe, expect, test } from "bun:test";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { collectHtmlArtifacts } from "../src/artifacts";
import { type ExplorerBackend, ExplorerEventCollector, NativeExplorerBackend } from "../src/explorer";
import { JudgeService } from "../src/judge";
import { ExperimentService, type ModelCatalog } from "../src/runner";
import { createServer } from "../src/server";
import { parseModelSpec } from "../src/schema";
import { buildCallView, requestEvidence } from "../src/trace";
import { fakeCompletionResolve, fakeResolve, launch } from "./fakes";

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
      { id: "provider-b:model-beta", display_name: "Beta", provider: "provider-b" },
    ];
  },
};

// Writes into $ZDX_HOME/artifacts/threads/<thread> like the role does.
function htmlBackend(zdxHome: string, write: (model: string, dir: string) => Promise<void>): ExplorerBackend & { calls: Array<Record<string, unknown>> } {
  const calls: Array<Record<string, unknown>> = [];
  return {
    id: "html-fake",
    env: { ...process.env, ZDX_HOME: zdxHome },
    calls,
    resolve: fakeResolve,
    async run(req) {
      calls.push({ ...req });
      const dir = path.join(req.runDir, "runtime", "artifacts", "threads", req.threadId!);
      await write(req.model, dir);
      const c = new ExplorerEventCollector(null, req.artifactDir ?? null);
      c.handle({ type: "tool_input_completed", id: "w", name: "write", input: { file_path: "$ZDX_ARTIFACT_DIR/page.html" } });
      c.handle({ type: "tool_completed", id: "w", result: { ok: true, data: { resolved_file_path: path.join(dir, "page.html") } } });
      c.handle({ type: "turn_finished", status: "completed", final_text: `Wrote ${path.join(dir, "page.html")}` });
      return { obs: c.finish(), durationMs: 5, exitCode: 0 };
    },
  } as ExplorerBackend & { calls: Array<Record<string, unknown>> };
}

describe("html-artifact-specialist role", () => {
  test("stores isolated skill copies, not prompt suffixes, and replays the saved references", async () => {
    const dataDir = await tmp("zb-data-");
    const home = await tmp("zb-home-");
    const dir = path.join(home, "bundled-skills/html-artifacts");
    await fs.mkdir(path.join(dir, "references"), { recursive: true });
    const original = "---\nname: html-artifacts\ndescription: Example\n---\n\nUse short titles.\n";
    await fs.writeFile(path.join(dir, "SKILL.md"), original);
    for (const file of ["charts", "diagrams"]) await fs.writeFile(path.join(dir, `references/${file}.md`), file);
    const backend = htmlBackend(home, async () => {});
    const service = new ExperimentService({ dataDir, backend, catalog });
    const { body, hash } = await service.htmlSkill();
    const input = {
      role: "html-artifact-specialist", root: null, prompt: "Describe the timetable.", repeats: 2, confirm: true, skill_hash: hash,
      runs: [body, "Show a timeline."].map((instructions, i) => ({ name: `Setup ${i}`, instructions, model: "provider-a:model-alpha", thinking: "medium" })),
    };
    await expect(launch(service, { ...input, root: await tmp("zb-project-") })).rejects.toThrow(/no root/);
    await expect(launch(service, { ...input, role: "explorer" })).rejects.toThrow(/HTML specialist/);
    await expect(launch(service, { ...input, runs: [input.runs[0], input.runs[0]] })).rejects.toThrow(/distinct/);
    const { id } = await launch(service, input);
    await service.waitIdle(id);
    expect(new Set(backend.calls.map((c) => c.root)).size).toBe(4);
    for (const [index, call] of backend.calls.entries()) {
      expect(call).toMatchObject({ prompt: input.prompt, role: input.role, model: input.runs[0].model, thinking: "medium" });
      expect(call.traceDir).toBeUndefined();
      const skillDir = path.join(String(call.root), ".zdx/skills/html-artifacts");
      const text = await fs.readFile(path.join(skillDir, "SKILL.md"), "utf8");
      expect(text).toBe(original.replace(body, input.runs[index % 2].instructions));
      for (const file of ["charts", "diagrams"]) expect(await fs.readFile(path.join(skillDir, `references/${file}.md`), "utf8")).toBe(file);
    }
    expect(await fs.readFile(path.join(dir, "SKILL.md"), "utf8")).toBe(original);
    const caseFile = path.join(dataDir, "cases", id, "case.json");
    expect((await fs.stat(caseFile)).mode & 0o077).toBe(0);
    const record = JSON.parse(await fs.readFile(caseFile, "utf8"));
    expect(record.configurations).toEqual(input.runs);
    expect(record.runs[0].settings.instructions).not.toBe(record.runs[2].settings.instructions);
    await fs.writeFile(path.join(dir, "references/charts.md"), "new");
    await expect(launch(service, input)).rejects.toThrow(/changed/);
    const replay = await launch(service, { ...input, repeats: 1, skill_case: id });
    await service.waitIdle(replay.id);
    expect(replay.id).not.toBe(id);
    expect((await service.htmlSkill(replay.id)).charts).toBe("charts");
  });

  test("only the native block at the intended path proves loading; retries and sent effort stay separate", () => {
    const intended = { file: "/trial/SKILL.md", text: "Use a diagram.\n" };
    const native = `# Skill: html-artifacts (already loaded)\n\nSkill file: \`${intended.file}\`.\n\n${intended.text}`;
    const check = (system: string, settings = {}) => requestEvidence(buildCallView({
      system, messages: [{ role: "user", content: native }], ...settings,
    }, { file: "demo", ms: 1, n: 0, request_bytes: 1, response_bytes: null }, 0, ""), intended);
    expect(check(native, { output_config: { effort: "high" } })).toMatchObject({ skill: "verified", effort: "high" });
    expect(check(native.replace("trial", "other")).skill).toBe("mismatch");
    expect(check(native + "Extra instructions").skill).toBe("mismatch");
    expect(check("Different system").skill).toBe("mismatch");
    expect(check("").skill).toBe("unverified");
    expect(check(native).effort).toBeUndefined();
    const events = new ExplorerEventCollector(null);
    events.handle({ type: "notice", message: 'Retrying once at thinking level "xhigh".' });
    events.handle({ type: "provider_retry" });
    expect(events.finish()).toMatchObject({ retries: 1, effort_retries: ["xhigh"] });
    expect(parseModelSpec("provider@team:alpha@medium")).toMatchObject({ model: "provider@team:alpha", thinking: "medium" });
  });

  test("blind review hides run identities, persists the alias vote and reveals only on request", async () => {
    const dataDir = await tmp("zb-data-");
    const home = await tmp("zb-home-");
    const backend = htmlBackend(home, async (_, dir) => {
      await fs.mkdir(dir, { recursive: true });
      await fs.writeFile(path.join(dir, "private-name.html"), "<p>Preview</p>");
    });
    const experiments = new ExperimentService({ dataDir, backend, catalog });
    const { id } = await launch(experiments, { role: "html-artifact-specialist", root: null, prompt: "Build a page.",
      blind: true, repeats: 2, confirm: true, runs: (await catalog.list()).map((m) => ({ model: m.id, name: m.display_name })) });
    await experiments.waitIdle(id);
    const server = createServer({ dataDir, port: 0, token: "token", experiments });
    const base = `http://127.0.0.1:${server.port}`;
    const url = `${base}/api/cases/${id}`;
    const headers = { Origin: base, "Content-Type": "application/json", "X-Zbench-Token": "token" };
    try {
      const blind = (await (await fetch(url, { headers })).json()).case;
      expect(blind.runs.map((r: { id: string }) => r.id)).toEqual(["A", "B", "C", "D"]);
      expect(JSON.stringify(blind)).not.toMatch(/Alpha|Beta|provider-|run-1|private-name|total_ms|zdx_thread|configurations/);
      for (const route of ["run-1/artifact", "run-1/requests", "A/output", "A/source"]) {
        expect((await fetch(`${url}/runs/${route}`, { headers })).status).toBe(404);
      }
      const preview = await fetch(`${url}/runs/A/artifact`, { headers });
      expect(preview.headers.get("Content-Security-Policy")).toContain("script-src 'none'");
      expect(await preview.text()).toBe("<p>Preview</p>");
      const vote = await fetch(`${url}/verdict`, { method: "PUT", headers, body: JSON.stringify({ winner: "C" }) });
      expect((await vote.json()).verdict.winner).toBe("C");
      expect((await (await fetch(url, { headers })).json()).case.verdict.winner).toBe("C");
      expect((await (await fetch(`${base}/api/cases`, { headers })).json()).cases[0]).toMatchObject({ winner_label: "C", models: [] });
      expect((await fetch(`${url}/reveal`, { method: "POST", body: "{}" })).status).toBe(403);
      expect((await fetch(`${url}/reveal`, { method: "POST", headers, body: "{}" })).ok).toBe(true);
      const revealed = (await (await fetch(url, { headers })).json()).case;
      expect(revealed.runs.find((r: { alias: string }) => r.alias === "C")).toMatchObject({ id: revealed.verdict.winner, trial: 2 });
      expect(revealed.configurations.length).toBe(2);
    } finally {
      server.stop(true);
    }
  });

  test("argv uses --thread and the role; explorer argv is unchanged", () => {
    const b = new NativeExplorerBackend({ bin: "zdx" });
    expect(b).toBeDefined();
    const { nativeExplorerArgs } = require("../src/explorer");
    expect(nativeExplorerArgs("zdx", "/r", "m:x", "/p", undefined, { role: "html-artifact-specialist", threadId: "zbench-c-run-1" }).slice(0, 8)).toEqual([
      "zdx", "--thread", "zbench-c-run-1", "--root", "/r", "exec", "--subagent", "html-artifact-specialist",
    ]);
    expect(nativeExplorerArgs("zdx", "/r", "m:x", "/p").slice(0, 7)).toEqual(["zdx", "--no-thread", "--root", "/r", "exec", "--subagent", "explorer"]);
  });

  test("each run gets its own thread and artifact folder; pages are copied into the case", async () => {
    const dataDir = await tmp("zb-data-");
    const zdxHome = await tmp("zb-zdxhome-");
    const backend = htmlBackend(zdxHome, async (model, dir) => {
      await fs.mkdir(dir, { recursive: true });
      await fs.writeFile(path.join(dir, "page.html"), `<!doctype html><h1>${model}</h1>`);
    });
    const service = new ExperimentService({ dataDir, backend, catalog });
    const { id } = await launch(service, {
      prompt: "Make a page.",
      root: null,
      role: "html-artifact-specialist",
      runs: [{ model: "provider-a:model-alpha" }, { model: "provider-b:model-beta" }],
      repeats: 2,
      confirm: true,
    });
    await service.waitIdle(id);
    const caseDir = path.join(dataDir, "cases", id);
    const json = JSON.parse(await fs.readFile(path.join(caseDir, "case.json"), "utf8"));
    expect(json.role).toBe("html-artifact-specialist");
    expect(json.tool_profile.id).toBe("zdx-native-html-artifact-specialist-v1");
    const threads = json.runs.map((r: { zdx_thread: string }) => r.zdx_thread);
    expect(new Set(threads).size).toBe(4);
    expect(backend.calls.every((c) => c.role === "html-artifact-specialist")).toBe(true);
    for (const r of json.runs) {
      expect(r.artifact.status).toBe("captured");
      expect(r.artifact_file).toBe(`runs/${r.id}/artifacts/page.html`);
      expect(r.files_written).toEqual([{ path: "artifacts/page.html", tool: "write", in_artifact_dir: true }]);
      expect(await fs.readFile(path.join(caseDir, r.artifact_file), "utf8")).toBe(`<!doctype html><h1>${r.model}</h1>`);
      expect(await fs.readFile(path.join(caseDir, r.output_file), "utf8")).toContain("Wrote ");
    }
  });

  test("records missing, ambiguous, and outside-folder states", async () => {
    const zdxHome = await tmp("zb-zdxhome-");
    const outside = await tmp("zb-outside-");
    const dest = await tmp("zb-dest-");
    const dir = path.join(zdxHome, "artifacts/threads/t1");

    expect((await collectHtmlArtifacts({ artifactDir: dir, destDir: dest, answer: null, written: [] })).status).toBe("no-folder");

    await fs.mkdir(dir, { recursive: true });
    await fs.writeFile(path.join(dir, "notes.md"), "x");
    const missing = await collectHtmlArtifacts({ artifactDir: dir, destDir: dest, answer: "done", written: [] });
    expect(missing).toMatchObject({ status: "missing", other_files: 1 });

    const out = await collectHtmlArtifacts({
      artifactDir: dir, destDir: dest, answer: "done",
      written: [{ path: "x", abs: path.join(outside, "page.html"), tool: "write", in_artifact_dir: false }],
    });
    expect(out.status).toBe("outside");

    await fs.writeFile(path.join(dir, "a.html"), "A");
    await new Promise((r) => setTimeout(r, 15));
    await fs.writeFile(path.join(dir, "b.html"), "B");
    await fs.symlink("/etc/hosts", path.join(dir, "link.html"));
    const amb = await collectHtmlArtifacts({ artifactDir: dir, destDir: dest, answer: "two pages", written: [] });
    expect(amb.status).toBe("ambiguous");
    expect(amb.primary).toBe("b.html");
    expect(amb.html_files.map((f) => f.name)).toEqual(["a.html", "b.html"]);
    const named = await collectHtmlArtifacts({ artifactDir: dir, destDir: dest, answer: `See ${path.join(dir, "a.html")}`, written: [] });
    expect(named).toMatchObject({ status: "captured", primary: "a.html" });
  });

  test("rejects unknown roles and the judge refuses html cases", async () => {
    const dataDir = await tmp("zb-data-");
    const zdxHome = await tmp("zb-zdxhome-");
    const backend = htmlBackend(zdxHome, async () => undefined);
    const service = new ExperimentService({ dataDir, backend, catalog });
    await expect(launch(service, { prompt: "p", root: null, role: "reviewer", runs: [{ model: "provider-a:model-alpha" }], confirm: true })).rejects.toThrow(/Unsupported role/);
    const { id } = await launch(service, { prompt: "p", root: null, role: "html-artifact-specialist", runs: [{ model: "provider-a:model-alpha" }], confirm: true });
    await service.waitIdle(id);
    const json = JSON.parse(await fs.readFile(path.join(dataDir, "cases", id, "case.json"), "utf8"));
    expect(json.runs[0].artifact.status).toBe("no-folder");
    const judge = new JudgeService({ dataDir, backend: { id: "x", resolve: fakeCompletionResolve, complete: async () => ({ text: "", tokensIn: 0, tokensOut: 0, durationMs: 0 }) }, catalog });
    await expect(judge.preview(id, { metric_id: "fit", model: "provider-a:model-alpha" })).rejects.toThrow(/rendered pages/);
  });

});
