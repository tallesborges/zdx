// Run with a built zdx. No checkout assets, real account, service or network provider.
import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";

const home = await fs.realpath(await fs.mkdtemp(path.join(os.tmpdir(), "eval-check-")));
const profile = path.join(home, ".zdx");
const data = path.join(home, ".zdx-eval");
const legacy = path.join(home, ".zbench/cases/synthetic");
const marker = randomUUID();
const bin = path.join(home, "bin/zdx");
const trace = path.join(home, "unwanted-trace");
const metrics = path.join(home, "unwanted-stream");
const env = { PATH: process.env.PATH, HOME: home, ZDX_HOME: profile, TMPDIR: home, ZDX_DEBUG_TRACE: trace, ZDX_DEBUG_STREAM: metrics };
let calls = 0;
let hold = false;
let renewed = false;
const blocked = Promise.withResolvers<void>();
const provider = Bun.serve({
  hostname: "127.0.0.1", port: 0,
  async fetch(req) {
    calls++;
    if (hold) await blocked.promise;
    const body = await req.json();
    if (req.headers.get("authorization") === "Bearer local-renewal") renewed = true;
    const write = body.tools?.some((tool: any) => tool.function.name === "write") &&
      !body.messages.some((msg: any) => msg.role === "tool");
    const answer = body.tools?.length ? "A synthetic answer." : JSON.stringify({
      parts: [{ part: "Reply", verdict: "yes", quote: "A synthetic answer." }], rating: 4, summary: "Answered.",
    });
    const delta = write ? { tool_calls: [{ index: 0, type: "function", id: "call_page", function: {
      name: "write", arguments: JSON.stringify({ file_path: "$ZDX_ARTIFACT_DIR/page.html", content: `<h1>${marker}</h1>` }),
    } }] } : { content: answer };
    const chunk = (delta: unknown, finish_reason: string | null) => `data: ${JSON.stringify({
      id: "test", object: "chat.completion.chunk", choices: [{ index: 0, delta, finish_reason }],
    })}\n\n`;
    return new Response(chunk(delta, null) + chunk({}, write ? "tool_calls" : "stop") + "data: [DONE]\n\n",
      { headers: { "Content-Type": "text/event-stream" } });
  },
});

async function eventually<T>(read: () => Promise<T | null>): Promise<T> {
  for (let i = 0; i < 200; i++) {
    const value = await read();
    if (value != null) return value;
    await Bun.sleep(50);
  }
  throw new Error("Eval did not settle");
}

async function verifyOpening(mode: "default" | "disabled" | "env" | "failure" | "missing" | "headless") {
  const root = path.join(home, `browser test ${mode}`);
  const tools = path.join(root, "bin");
  const file = path.join(root, ".zdx-eval/open.html");
  const callsFile = path.join(root, "opener.log");
  await fs.mkdir(tools, { recursive: true });
  // A private PATH prevents even a regression in --no-open from launching the real desktop.
  await fs.symlink(process.execPath, path.join(tools, "bun"));
  if (mode !== "missing") {
    const name = process.platform === "darwin" ? "open" : "xdg-open";
    await fs.writeFile(path.join(tools, name), `#!/usr/bin/env bun
const fs = require("node:fs");
const link = process.env.HOME + "/.zdx-eval/open.html";
const valid = process.argv.length === 3 && process.argv[2] === link &&
  !process.env.ZDX_EVAL_PROFILE && !process.env.SYNTHETIC_SECRET &&
  (fs.statSync(link).mode & 0o777) === 0o600 && fs.readFileSync(link, "utf8").includes("location.replace");
fs.appendFileSync(process.env.HOME + "/opener.log", valid ? "ready\\n" : "invalid\\n");
console.error("untrusted opener output");
process.exit(${mode === "failure" ? 1 : 0});
`, { mode: 0o700 });
  }
  const app = Bun.spawn([bin, "eval", ...(mode === "disabled" ? ["--no-open", "--port", "0"] : [])], {
    cwd: root, env: { HOME: root, PATH: tools, TMPDIR: root, SYNTHETIC_SECRET: marker,
      ...(mode === "headless" ? { SSH_CONNECTION: "synthetic" } : { DISPLAY: ":99" }),
      ...(mode === "env" ? { ZDX_NO_BROWSER: "1" } : {}) }, stdout: "pipe", stderr: "pipe",
  });
  let output = "";
  const collect = async (stream: ReadableStream<Uint8Array>) => {
    for await (const chunk of stream) output += new TextDecoder().decode(chunk);
  };
  const logs = Promise.all([collect(app.stdout), collect(app.stderr)]);
  try {
    const opened = mode === "default" || mode === "failure";
    await eventually(async () => {
      assert.equal(app.exitCode, null, "Eval stopped while opening the browser");
      if (opened && !await Bun.file(callsFile).exists()) return null;
      if (mode !== "default" && !output.includes("Open ~/.zdx-eval/open.html")) return null;
      return true;
    });
    const html = await fs.readFile(file, "utf8");
    const [, base, code] = html.match(/(http:\/\/127\.0\.0\.1:\d+)\/#([a-f0-9]{64})/) ?? [];
    assert(base && code);
    const unlock = () => fetch(`${base}/api/session`, { method: "POST", body: "{}",
      headers: { "X-Zbench-Token": code, Origin: base, "Content-Type": "application/json" } });
    const { token } = await (await unlock()).json();
    assert(token && (await unlock()).status === 403);
    assert.equal((await fetch(`${base}/api/status`, { headers: { "X-Zbench-Token": token } })).status, 200);
    app.kill("SIGINT");
    assert.equal(await eventually(async () => app.exitCode), 0);
    await logs;
    assert(!output.includes(code) && !output.includes(token) && !output.includes("untrusted opener output"));
    if (mode === "failure" || mode === "missing") assert.match(output, /Could not open the browser/);
    if (mode === "default") assert(!output.includes("Could not open"));
    assert.equal(await fs.readFile(callsFile, "utf8").catch(() => ""), opened ? "ready\n" : "");
  } finally {
    if (app.exitCode == null) app.kill();
    await app.exited;
  }
}

async function verify(config: string) {
  const app = Bun.spawn([bin, "eval", "--no-open"], { cwd: home, env: { ...env,
    GITHUB_COPILOT_BASE_URL: `http://127.0.0.1:${provider.port}`, ZDX_GO: path.join(home, "bin/zdx-go"),
  }, stdout: "pipe", stderr: "inherit" });
  try {
    const link = path.join(data, "open.html");
    const [base, code] = await eventually(async () => {
      assert.equal(app.exitCode, null, "Eval exited before startup");
      const html = await fs.readFile(link, "utf8").catch(() => "");
      return html.match(/(http:\/\/127\.0\.0\.1:\d+)\/#([a-f0-9]{64})/)?.slice(1) ?? null;
    });
    assert.equal((await fs.stat(link)).mode & 0o777, 0o600);
    assert.equal((await fs.stat(data)).mode & 0o777, 0o700);
    const other = Bun.spawn([bin, "eval", "--no-open"], { cwd: home, env, stdout: "ignore", stderr: "pipe" });
    try {
      assert.notEqual(await eventually(async () => other.exitCode), 0);
      assert.match(await new Response(other.stderr).text(), /store is busy/);
    } finally { if (other.exitCode == null) other.kill(); }
    const request = (url: string, token: string, payload?: unknown) => fetch(`${base}/api/${url}`, {
      method: payload ? "POST" : "GET", body: payload ? JSON.stringify(payload) : undefined,
      headers: { "X-Zbench-Token": token, Origin: base, "Content-Type": "application/json" },
    });
    const shell = await (await fetch(base)).text();
    assert(!shell.includes(code) && !shell.includes(marker));
    assert.equal((await request("cases", code)).status, 403);
    const { token } = await (await request("session", code, {})).json();
    assert(token && token !== code);
    assert.equal((await request("session", code, {})).status, 403);
    const api = async (route: string, payload?: unknown) => {
      const response = await request(route, token, payload);
      assert.equal(response.ok, true, `${route} returned ${response.status}`);
      return response.json();
    };
    const old = (await api("cases")).cases.find((item: any) => item.legacy);
    assert(old && !old.id.includes(marker));
    const saved = (await api(`cases/${old.id}`)).case;
    assert.equal(saved.prompt, marker);
    assert(!saved.runs[0].id.includes(marker));
    assert.equal((await request(`cases/${marker}`, token)).status, 404);
    assert.equal(await (await request(`cases/${old.id}/runs/${saved.runs[0].id}/output`, token)).text(), "sample");
    assert.equal((await request(`cases/${old.id}/reveal`, token, {})).status, 409);
    const model = "proxy:sample";
    assert((await api("models")).models.some((m: any) => m.id === model));
    const skill = await api("html-skill");
    const trial = { prompt: marker, runs: [{ model }], root: null };
    assert.equal((await request("experiments", token, trial)).status, 400);
    assert.equal(calls, 0);
    const complete = (id: string) => eventually(async () => {
      const result = (await api(`cases/${id}`)).case;
      return result.active ? null : result;
    });
    const { id } = await api("experiments", { ...trial, confirm: true });
    assert.match(id, /^[a-f0-9]{32}$/);
    const explorer = await complete(id);
    assert.equal(explorer.runs[0].status, "completed", explorer.runs[0].error);
    const judge = { metric_id: "fit", model };
    const preview = await api(`cases/${id}/judge/preview`, judge);
    assert.equal(calls, 1);
    await api(`cases/${id}/judge`, { ...judge, payload_hash: preview.payload_hash, confirm: true });
    const judged = await complete(id);
    assert.equal(judged.judgments[0].results["run-1"].status, "done");
    assert.equal(calls, 2);
    const html = { ...trial, confirm: true, role: "html-artifact-specialist", blind: true,
      skill_hash: skill.hash, capture_requests: true,
      runs: ["Diagram", "Table"].map((instructions) => ({ model, instructions })) };
    const rejectOverride = async (role: string, expected: RegExp) => {
      const input = role === "explorer" ? { ...trial, confirm: true }
        : { ...html, blind: false, capture_requests: false, runs: html.runs.slice(0, 1) };
      const rejected = await complete((await api("experiments", input)).id);
      assert.equal(calls, 2, "an unreviewed prompt reached the provider");
      assert.equal(rejected.runs[0].status, "failed");
      assert.match(rejected.runs[0].error, expected);
    };
    await fs.mkdir(path.join(profile, "subagents"));
    for (const role of ["explorer", html.role]) {
      const file = path.join(profile, "subagents", `${role}.md`);
      await fs.writeFile(file, "---\ndescription: Override from filename\n---\nSynthetic replacement");
      await rejectOverride(role, /built-in role/);
      await fs.unlink(file);
    }
    await fs.rmdir(path.join(profile, "subagents"));
    const userSkill = path.join(profile, "skills/html-artifacts");
    await fs.mkdir(userSkill, { recursive: true });
    await fs.writeFile(path.join(userSkill, "SKILL.md"), "---\nname: html-artifacts\ndescription: Test override\n---\nSynthetic replacement");
    await rejectOverride(html.role, /staged HTML skill/);
    await fs.rm(path.join(profile, "skills"), { recursive: true });
    await fs.writeFile(path.join(profile, "config.toml"), `${config}\n[skills.sources]\nzdx_project=false\n`);
    await rejectOverride(html.role, /staged HTML skill/);
    await fs.writeFile(path.join(profile, "config.toml"), config);
    const run = await api("experiments", html);
    const blind = await complete(run.id);
    assert(blind.blind && !blind.configurations);
    const page = `cases/${run.id}/runs/A/artifact`;
    assert.equal((await request(page, "wrong")).status, 403);
    assert((await (await request(page, token)).text()).includes(marker));
    await api(`cases/${run.id}/reveal`, {});
    const revealed = await complete(run.id);
    for (const result of revealed.runs) {
      assert.equal(result.status, "completed", result.error);
      assert.equal(result.evidence.length, 2);
      assert(result.evidence.every((e: any) => e.skill === "verified"));
      const dir = path.join(data, "cases", run.id, "runs", result.id);
      assert((await fs.readdir(path.join(dir, "runtime/threads"))).some(name => name.endsWith(".jsonl")));
      assert(!(await fs.readdir(path.join(dir, "trace"))).some(name => name.endsWith(".sse")));
    }
    assert.equal((await api(`cases/${run.id}/requests/remove`, {})).removed_runs, 2);
    assert.equal(calls, 6);
    assert.deepEqual(await fs.readdir(profile), ["config.toml"]);
    const oauth = path.join(profile, "oauth.json");
    const credentials = JSON.stringify({ "github-copilot": { type: "oauth", access: "expired", refresh: "dummy", expires: 0 } });
    await fs.writeFile(oauth, credentials, { mode: 0o600 });
    const copilot = (await api("models")).models.find((m: any) => m.id.startsWith("github-copilot:gemini-"));
    assert(copilot, "expected a Copilot chat-completions route in the registry");
    const refreshed = await api("experiments", { ...trial, runs: [{ model: copilot.id }], confirm: true });
    const result = (await complete(refreshed.id)).runs[0];
    assert.equal(result.status, "completed", result.error);
    assert.equal(renewed, true);
    assert.equal(await fs.readFile(oauth, "utf8"), credentials);
    assert(!(await fs.readdir(data, { recursive: true })).some(name => name.endsWith("oauth.json")));
    const indexed = Bun.spawnSync([bin, "threads", "list", "--all"], { cwd: home, env });
    assert.equal(indexed.exitCode, 0);
    assert(!indexed.stdout.includes(marker));
    for (const name of await fs.readdir(profile, { recursive: true })) {
      const file = path.join(profile, name);
      if ((await fs.stat(file)).isFile()) assert(!(await fs.readFile(file)).includes(marker));
    }
    await assert.rejects(fs.stat(trace), { code: "ENOENT" });
    await assert.rejects(fs.stat(metrics), { code: "ENOENT" });
    assert(!(await fs.readFile(bin)).includes("pricing-comparison-card"));
    assert(!(await fs.readdir(data, { recursive: true })).some(file => file.endsWith(".sse") || file.endsWith("_request.json")));
    hold = true;
    const pending = await api("experiments", { ...trial, confirm: true, repeats: 2, capture_requests: true });
    await eventually(async () => calls === 8 ? true : null);
    app.kill("SIGTERM");
    await eventually(async () => app.exitCode);
    const final = await Bun.file(path.join(data, "cases", pending.id, "case.json")).json();
    assert.deepEqual(final.runs.map((r: any) => r.status), ["canceled", "canceled"]);
    assert.equal(calls, 8);
  } finally {
    blocked.resolve();
    if (app.exitCode === null) app.kill("SIGTERM");
    const exit = await app.exited;
    assert(!(await new Response(app.stdout).text()).includes(marker));
    assert.equal(exit, 0);
  }
}

try {
  await fs.mkdir(path.dirname(bin));
  await fs.copyFile(path.resolve(process.argv[2]), bin);
  await fs.writeFile(path.join(home, "bin/zdx-go"), `#!/usr/bin/env bun
const request = await Bun.stdin.json();
if (process.argv.slice(2).join(" ") !== "auth helper" || request.op !== "refresh" ||
    request.provider !== "github-copilot" || process.env.ZDX_HOME !== process.env.HOME + "/.zdx" ||
    process.env.ZDX_DEBUG_TRACE || process.env.ZDX_DEBUG_STREAM) process.exit(1);
console.log(JSON.stringify({ protocol: 1, credentials: { access: "local-renewal", expires: Date.now() + 3600000 } }));
`, { mode: 0o700 });
  await fs.mkdir(profile);
  const config = `[providers.github_copilot]\nenabled=true\nbase_url="http://127.0.0.1:${provider.port}"\n[providers.custom.proxy]\nbase_url="http://127.0.0.1:${provider.port}/v1"\napi_key="synthetic"\nmodels=["sample"]\n`;
  await fs.writeFile(path.join(profile, "config.toml"), config);
  await fs.mkdir(legacy, { recursive: true });
  const original = JSON.stringify({ id: marker, prompt: marker, runs: [{ id: marker, output: "sample" }] });
  await fs.writeFile(path.join(legacy, "case.json"), original);
  const unsafe = path.join(home, "unsafe");
  await fs.mkdir(unsafe);
  const rejectStore = async () => {
    const child = Bun.spawn([bin, "eval", "--no-open"], { cwd: home, env: { ...env, HOME: unsafe }, stderr: "pipe" });
    try {
      assert.notEqual(await eventually(async () => child.exitCode), 0);
      assert.match(await new Response(child.stderr).text(), /owner-only|repository/);
    } finally { if (child.exitCode == null) child.kill(); }
  };
  await fs.symlink(profile, path.join(unsafe, ".zdx-eval"));
  await rejectStore();
  await fs.unlink(path.join(unsafe, ".zdx-eval"));
  await fs.mkdir(path.join(unsafe, ".git"));
  await rejectStore();
  for (const mode of ["default", "disabled", "env", "failure", "missing", "headless"] as const) {
    await verifyOpening(mode);
  }
  console.log("Browser checks passed: default, --no-open, ZDX_NO_BROWSER, failure, missing and headless.");
  await verify(config);
  assert.equal(await fs.readFile(path.join(legacy, "case.json"), "utf8"), original);
  assert.equal(await fs.readFile(path.join(profile, "config.toml"), "utf8"), config);
  await assert.rejects(fs.stat(path.join(data, "open.html")), { code: "ENOENT" });
  console.log("Installed Eval passed: bootstrap, locking, legacy reads, Explorer, judge, blind HTML, traces and isolation.");
} finally {
  provider.stop(true);
  await fs.rm(home, { recursive: true, force: true });
}