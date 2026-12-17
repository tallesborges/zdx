// Run with built zdx and zdx-go. Only isolated homes, fake desktop and local providers.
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
const go = path.resolve(process.argv[3]);
const tools = path.join(home, "tools");
const trace = path.join(home, "unwanted-trace");
const metrics = path.join(home, "unwanted-stream");
const env = { PATH: process.env.PATH, HOME: home, ZDX_HOME: profile, TMPDIR: home, ZDX_DEBUG_TRACE: trace, ZDX_DEBUG_STREAM: metrics };
let calls = 0;
const bodies: any[] = [];
let hold = false;
let renewed = false;
let blocked = Promise.withResolvers<void>();
const provider = Bun.serve({
  hostname: "127.0.0.1", port: 0,
  async fetch(req) {
    calls++;
    if (hold) await blocked.promise;
    const body = await req.json();
    bodies.push(body);
    if (req.headers.get("authorization") === "Bearer local-renewal") renewed = true;
    // A provider error that echoes a credential and carries a raw body.
    if (JSON.stringify(body.messages).includes("SYNTH-FAIL")) {
      return Response.json({ error: { message: "rejected sk-SYNTHETICKEY0123456789 echoed", type: "invalid_request_error" },
        raw: `RAW-${marker}` }, { status: 400 });
    }
    const write = body.tools?.some((tool: any) => tool.function.name === "write") &&
      !body.messages.some((msg: any) => msg.role === "tool");
    if (body.tools?.some((tool: any) => /^create_thread$/i.test(tool.function.name))) {
      const call = { tool_calls: [{ index: 0, type: "function", id: "call_worker", function: {
        name: body.tools.find((tool: any) => /^create_thread$/i.test(tool.function.name)).function.name,
        arguments: JSON.stringify({ prompt: `worker ${marker}` }),
      } }] };
      return new Response(`data: ${JSON.stringify({ id: "t", object: "chat.completion.chunk", choices: [{ index: 0, delta: call, finish_reason: null }] })}\n\n` +
        `data: ${JSON.stringify({ id: "t", object: "chat.completion.chunk", choices: [{ index: 0, delta: {}, finish_reason: "tool_calls" }] })}\n\ndata: [DONE]\n\n`,
        { headers: { "Content-Type": "text/event-stream" } });
    }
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

async function service(action: string, args: string[] = [], error?: RegExp, searchPath = tools) {
  const proc = Bun.spawn([bin, "service", action, "eval", "--json", ...args], {
    cwd: home, stdin: "ignore", stdout: "pipe", stderr: "pipe",
    env: { HOME: home, ZDX_HOME: path.join(home, "control-profile"), ZDX_GO: go, PATH: searchPath, DISPLAY: ":99" },
  });
  const [out, err, code] = await Promise.all([new Response(proc.stdout).text(), new Response(proc.stderr).text(), proc.exited]);
  assert(![marker, home, "http://", "instance", "token"].some(text => (out + err).includes(text)), "private service output");
  assert.equal(code, error ? 1 : 0, err);
  if (error) assert.match(err, error);
  return JSON.parse(out);
}

async function verifyControl() {
  await fs.mkdir(tools);
  await fs.symlink(process.execPath, path.join(tools, "bun"));
  await fs.writeFile(path.join(tools, "launchctl"), `#!/bin/sh\n: > "$HOME/unexpected-launchctl"; exit 1\n`, { mode: 0o700 });
  await fs.writeFile(path.join(tools, process.platform === "darwin" ? "open" : "xdg-open"), `#!/bin/sh
test "$#" = 1 && test "$1" = "$HOME/.zdx-eval/open.html" && test -f "$1" || exit 3
printf opened >> "$HOME/desktop"
`, { mode: 0o700 });
  assert.equal((await service("status")).status, "stopped");
  await assert.rejects(fs.stat(data), { code: "ENOENT" });
  await service("start", [], /Bun/, path.join(home, "missing"));
  const child = Bun.spawn([bin, "eval", "--no-open"], { cwd: home, env, stdout: "ignore", stderr: "pipe" });
  try {
    await eventually(async () => await Bun.file(path.join(data, "open.html")).exists() ? true : null);
    assert.equal((await service("status")).pid, child.pid);
    assert.equal((await service("start")).pid, child.pid);
    assert.equal((await service("stop")).status, "stopped");
    assert.equal(await child.exited, 0);
    assert.equal((await service("stop")).status, "stopped");
  } finally {
    if (child.exitCode == null) child.kill();
    await child.exited;
  }
  const crashed = Bun.spawn([bin, "eval", "--no-open"], { cwd: home, env, stdout: "ignore", stderr: "pipe" });
  try {
    await eventually(async () => (await fs.lstat(path.join(data, "ctl")).catch(() => null))?.isSocket() ? true : null);
  } finally {
    crashed.kill("SIGKILL");
    await crashed.exited;
  }
  assert.equal((await service("status")).status, "stopped");
  try {
    const running = await service("start");
    assert.equal(running.browser, "opened");
    assert.equal((await service("status")).pid, running.pid);
    assert.equal((await service("start")).pid, running.pid);
    assert.equal(await fs.readFile(path.join(home, "desktop"), "utf8"), "opened");
    const all = Bun.spawnSync([bin, "service", "status", "--json"], { cwd: home,
      env: { HOME: home, ZDX_HOME: path.join(home, "control-profile"), ZDX_GO: go, PATH: tools } });
    assert.equal(all.exitCode, 0);
    assert.deepEqual(JSON.parse(all.stdout.toString()).services.map((s: any) => s.service), ["bot", "scheduler", "engine"]);
    assert.equal((await service("status")).pid, running.pid);
  } finally {
    assert.equal((await service("stop")).status, "stopped");
  }
  await assert.rejects(fs.stat(path.join(home, "unexpected-launchctl")), { code: "ENOENT" });
  assert.equal(calls, 0);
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
    // Every launch carries the hash of the reviewed payload.
    const launch = async (input: Record<string, unknown>) => {
      const { payload_hash } = await api("experiments/preview", input);
      return api("experiments", { ...input, payload_hash, confirm: true });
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
    // A launch without a reviewed payload is refused, even in the legacy shape.
    assert.equal((await request("experiments", token, { ...trial, confirm: true })).status, 409);
    assert.equal(calls, 0);
    const complete = (id: string) => eventually(async () => {
      const result = (await api(`cases/${id}`)).case;
      return result.active ? null : result;
    });
    const reviewed = await api("experiments/preview", trial);
    assert(reviewed.texts[reviewed.payloads[0].system].length > 0, "the explorer role prompt is shown");
    assert(reviewed.payloads[0].tools.names.length > 0, "the explorer tools are shown");
    // The review names the account-qualified model and where it goes,
    // without the address's path.
    assert.deepEqual([reviewed.payloads[0].route.model, reviewed.payloads[0].route.destination], [model, `http://127.0.0.1:${provider.port}/…`]);
    assert(!JSON.stringify(reviewed).includes(`${provider.port}/v1`), "the review showed the address's path");
    assert.equal(calls, 0, "a review sends nothing");
    const { id } = await launch(trial);
    assert.match(id, /^[a-f0-9]{32}$/);
    const explorer = await complete(id);
    assert.equal(explorer.runs[0].status, "completed", explorer.runs[0].error);
    const judge = { metric_id: "fit", model };
    const preview = await api(`cases/${id}/judge/preview`, judge);
    assert.equal(preview.route.model, model);
    assert.equal(calls, 1);
    hold = true;
    await api(`cases/${id}/judge`, { ...judge, payload_hash: preview.payload_hash, confirm: true });
    await eventually(async () => calls === 2 ? true : null);
    assert.equal((await service("stop", [], /busy/)).busy, true);
    assert.equal((await service("status")).pid, app.pid);
    hold = false;
    blocked.resolve();
    blocked = Promise.withResolvers<void>();
    const judged = await complete(id);
    assert.equal(judged.judgments[0].results["run-1"].status, "done");
    assert.equal(calls, 2);
    // Only the custom provider's URL changes after review: neither a trial
    // nor a judge call is sent, to the new address or the old one.
    let movedCalls = 0;
    const moved = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch() {
      movedCalls++;
      return new Response("unexpected", { status: 500 });
    } });
    try {
      const trialReview = await api("experiments/preview", trial);
      const judgeReview = await api(`cases/${id}/judge/preview`, judge);
      await fs.writeFile(path.join(profile, "config.toml"), config.replace(`127.0.0.1:${provider.port}/v1`, `127.0.0.1:${moved.port}/v1`));
      assert.equal((await request("experiments", token, { ...trial, payload_hash: trialReview.payload_hash, confirm: true })).status, 409);
      assert.equal((await request(`cases/${id}/judge`, token, { ...judge, payload_hash: judgeReview.payload_hash, confirm: true })).status, 409);
      const again = await api("experiments/preview", trial);
      assert.equal(again.payloads[0].route.destination, `http://127.0.0.1:${moved.port}/…`);
      assert.notEqual(again.payloads[0].route.destination_id, trialReview.payloads[0].route.destination_id);
      assert.equal(movedCalls, 0, "a private request reached the new address");
      assert.equal(calls, 2, "a request was sent after the route changed");
    } finally {
      moved.stop(true);
      await fs.writeFile(path.join(profile, "config.toml"), config);
    }
    const html = { ...trial, role: "html-artifact-specialist", blind: true,
      skill_hash: skill.hash, capture_requests: true,
      runs: ["Diagram", "Table"].map((instructions) => ({ model, instructions })) };
    // A custom role or skill that would take the built-in's place is found
    // when ZDX resolves the review, before anything is sent.
    const rejectOverride = async (role: string, expected: RegExp) => {
      const input = role === "explorer" ? trial
        : { ...html, blind: false, capture_requests: false, runs: html.runs.slice(0, 1) };
      const rejected = await request("experiments/preview", token, input);
      assert.equal(rejected.status, 400);
      assert.match((await rejected.json()).error, expected);
      assert.equal(calls, 2, "an unreviewed prompt reached the provider");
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
    const run = await launch(html);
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
    const refreshed = await launch({ ...trial, runs: [{ model: copilot.id }] });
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
    const pending = await launch({ ...trial, repeats: 2, capture_requests: true });
    await eventually(async () => calls === 8 ? true : null);
    assert.equal((await service("stop", [], /busy/)).busy, true);
    assert.equal((await service("status")).pid, app.pid);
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

// Every fingerprint of a folder: path, size, and modification time.
async function fingerprint(dir: string) {
  const out: string[] = [];
  for (const name of (await fs.readdir(dir, { recursive: true })).sort()) {
    const stat = await fs.stat(path.join(dir, name));
    if (stat.isFile()) out.push(`${name}:${stat.size}:${stat.mtimeMs}`);
  }
  return out;
}

// The general workflows against the real binary: a custom prompt, a ZDX
// helper replayed from a saved thread with the same request body production
// sends, and an orchestrator decision whose tool call never runs.
async function verifyWorkflows(config: string) {
  const project = path.join(home, "synthetic-project");
  await fs.mkdir(project, { recursive: true });
  const thread = [
    { type: "meta", schema_version: 1, title: "Synthetic plan", root_path: project, ts: "2026-01-01T00:00:00Z" },
    { type: "message", role: "user", text: `plan ${marker}`, ts: "2026-01-01T00:00:01Z" },
    { type: "message", role: "assistant", text: "The synthetic plan.", ts: "2026-01-01T00:00:02Z" },
  ].map((line) => JSON.stringify(line)).join("\n") + "\n";
  // Production on its own copy of the profile: the TLDR helper as the bot runs it.
  const prod = path.join(home, "production-home");
  await fs.mkdir(path.join(prod, "threads"), { recursive: true });
  await fs.writeFile(path.join(prod, "config.toml"), `tldr_model = "proxy:sample"\n${config}`);
  await fs.writeFile(path.join(prod, "threads", "source-thread.jsonl"), thread);
  const generate = Bun.spawn([bin, "--root", project, "engine", "thread-op", "--protocol", "2"], {
    cwd: project, env: { PATH: process.env.PATH, HOME: home, ZDX_HOME: prod, TMPDIR: home }, stdin: "pipe", stdout: "pipe", stderr: "pipe",
  });
  generate.stdin.write(JSON.stringify({ op: "generate", kind: "tldr", root: project, thread_id: "source-thread" }) + "\n");
  generate.stdin.end();
  assert.equal(await generate.exited, 0);
  const production = bodies.at(-1);
  assert(production.messages[0].content.includes(marker) && !production.tools, "production TLDR body");
  const child = (await fs.readdir(path.join(prod, "threads"))).find((name) => name !== "source-thread.jsonl")!;
  await fs.mkdir(path.join(profile, "threads"));
  await fs.writeFile(path.join(profile, "threads", "source-thread.jsonl"), thread);
  await fs.copyFile(path.join(prod, "threads", child), path.join(profile, "threads", child));
  const before = await fingerprint(profile);

  const app = Bun.spawn([bin, "eval", "--no-open"], { cwd: home, env: { ...env, ZDX_GO: path.join(home, "bin/zdx-go") }, stdout: "pipe", stderr: "inherit" });
  try {
    const [base, code] = await eventually(async () => {
      const html = await fs.readFile(path.join(data, "open.html"), "utf8").catch(() => "");
      return html.match(/(http:\/\/127\.0\.0\.1:\d+)\/#([a-f0-9]{64})/)?.slice(1) ?? null;
    });
    const headers = (token: string) => ({ "X-Zbench-Token": token, Origin: base, "Content-Type": "application/json" });
    const { token } = await (await fetch(`${base}/api/session`, { method: "POST", body: "{}", headers: headers(code) })).json();
    const api = async (route: string, payload?: unknown, method = payload ? "POST" : "GET") => {
      const res = await fetch(`${base}/api/${route}`, { method, body: payload ? JSON.stringify(payload) : undefined, headers: headers(token) });
      const json = await res.json();
      assert.equal(res.ok, true, `${route}: ${JSON.stringify(json)}`);
      return json;
    };
    const run = async (input: Record<string, unknown>) => {
      const preview = await api("experiments/preview", input);
      const sent = calls;
      const { id } = await api("experiments", { ...input, payload_hash: preview.payload_hash, confirm: true });
      const done = await eventually(async () => {
        const result = (await api(`cases/${id}`)).case;
        return result.active ? null : result;
      });
      return { preview, done, requests: bodies.slice(sent) };
    };
    const baseline = await api("baseline");
    assert(baseline.helpers.some((h: any) => h.kind === "tldr" && h.template.startsWith("Write a TLDR")));
    assert.equal(calls, bodies.length);
    const callsBefore = calls;

    // Replay the exact helper input and the same TLDR rebuilt from the thread.
    const inspect = await api("import/inspect", { thread_id: child.replace(/\.jsonl$/, "") });
    assert.deepEqual(inspect.options.map((o: any) => [o.use, o.fidelity]), [["exact", "exact"]]);
    assert.equal(calls, callsBefore, "inspecting sends nothing");
    for (const [threadId, use, fidelity] of [[child.replace(/\.jsonl$/, ""), "exact", "exact"], ["source-thread", "tldr", "reconstructed"]]) {
      const { setup } = await api("import", { thread_id: threadId, use, confirm: true });
      const { preview, done, requests } = await run({ task: setup.task, setup_id: setup.id, root: null,
        runs: [{ name: "Current", model: "proxy:sample", thinking: "low" }], include_original: use === "exact" });
      assert.equal(preview.task.source.fidelity, fidelity);
      assert.equal(done.runs[0].status, "completed", done.runs[0].error);
      assert.equal(requests.length, 1);
      // Both runs key the provider cache on their own new thread id.
      const sent = structuredClone(requests[0]);
      const expected = structuredClone(production);
      assert(typeof sent.prompt_cache_key === "string" && typeof expected.prompt_cache_key === "string");
      delete sent.prompt_cache_key;
      delete expected.prompt_cache_key;
      assert.deepEqual(sent, expected, `${use} replay sends the production request body`);
      if (use === "exact") assert(done.runs.some((r: any) => r.reference && r.status === "completed"));
    }

    // Custom: the system prompt is the system message, never the user's.
    const custom = await run({ root: null, task: { preset: "custom", system: `SYSTEM ${marker}`, user: "USER QUESTION",
      context: [{ label: "notes", kind: "text", content: "CONTEXT BODY" }], criteria: "One line." },
      runs: [{ model: "proxy:sample" }] });
    assert.equal(custom.done.runs[0].status, "completed", custom.done.runs[0].error);
    const [customBody] = custom.requests;
    assert.equal(customBody.messages[0].role, "system");
    assert(JSON.stringify(customBody.messages[0]).includes(`SYSTEM ${marker}`));
    const userText = JSON.stringify(customBody.messages.filter((m: any) => m.role === "user"));
    assert(userText.includes("USER QUESTION") && userText.includes("CONTEXT BODY") && !userText.includes("SYSTEM "));
    assert(!customBody.tools?.length, "custom runs send no tools by default");

    // Decision: tools are offered, the call is recorded, nothing runs.
    const decision = await run({ root: null, task: { preset: "orchestrator", system: "ORCHESTRATOR RULES", user: "please start a worker",
      tools: { mode: "offer", names: ["create_thread", "telegram"] } }, runs: [{ model: "proxy:sample" }] });
    assert.equal(decision.requests.length, 1, "the turn ends at the tool call");
    assert.deepEqual(decision.requests[0].tools.map((t: any) => t.function.name.toLowerCase()).sort(), ["create_thread", "telegram"]);
    assert.equal(decision.done.runs[0].status, "completed", decision.done.runs[0].error);
    const answer = await (await fetch(`${base}/api/cases/${decision.done.id}/runs/run-1/output`, { headers: { "X-Zbench-Token": token } })).text();
    assert(answer.includes("create_thread") && answer.includes(`worker ${marker}`));

    // Custom tools: exactly the chosen tools are sent (no background job
    // tools), and each trial starts in its own new folder.
    const tooled = await run({ root: null, repeats: 2, task: { preset: "custom", user: "List the files.", tools: { mode: "run", names: ["read", "bash"] } },
      runs: [{ model: "proxy:sample" }] });
    assert.equal(tooled.requests.length, 2);
    for (const body of tooled.requests) {
      assert.deepEqual(body.tools.map((t: any) => t.function.name.toLowerCase()).sort(), ["bash", "read"]);
      assert(!JSON.stringify(body.tools).includes("\"background\""), "bash offered background execution");
    }
    for (const runId of ["run-1", "run-2"]) {
      assert((await fs.stat(path.join(data, "cases", tooled.done.id, "runs", runId, "root"))).isDirectory());
    }

    // The review is bound to what ZDX resolves: a project file that changes
    // the role prompt after review blocks the launch before any request.
    const htmlRoot = path.join(home, "html-project");
    await fs.mkdir(htmlRoot, { recursive: true });
    const htmlInput = { prompt: "Build a page.", role: "html-artifact-specialist", root: htmlRoot, runs: [{ model: "proxy:sample" }] };
    const first = await api("experiments/preview", htmlInput);
    assert.deepEqual([first.workspace.mode, first.workspace.root, first.workspace.sequential], ["root", htmlRoot, true]);
    assert(first.workspace.write_tools.includes("write"), "the review names the tools that can change the folder");
    await fs.writeFile(path.join(htmlRoot, "AGENTS.md"), `Project rule ${marker}-agents\n`);
    const sentBefore = calls;
    const stale = await fetch(`${base}/api/experiments`, { method: "POST", headers: headers(token),
      body: JSON.stringify({ ...htmlInput, payload_hash: first.payload_hash, confirm: true }) });
    assert.equal(stale.status, 409);
    assert.equal(calls, sentBefore, "a changed role prompt reached the provider");
    const second = await api("experiments/preview", htmlInput);
    assert(second.texts[second.payloads[0].system].includes(`${marker}-agents`), "project instructions are in the review");
    await fs.rm(htmlRoot, { recursive: true });

    // Provider errors: zdx's message with the credential redacted, never the
    // raw body. With request capture on, the raw error stays in the trace.
    const caseText = async (id: string, skip?: string) => {
      const dir = path.join(data, "cases", id);
      let text = "";
      for (const name of await fs.readdir(dir, { recursive: true })) {
        const file = path.join(dir, name);
        if ((skip && name.includes(skip)) || !(await fs.stat(file)).isFile()) continue;
        text += await fs.readFile(file, "utf8");
      }
      return text;
    };
    const failing = { root: null, task: { preset: "custom", user: "SYNTH-FAIL please" }, runs: [{ model: "proxy:sample" }] };
    const failed = await run(failing);
    assert.equal(failed.done.runs[0].status, "failed");
    assert.match(failed.done.runs[0].error, /HTTP 400: rejected \[redacted\] echoed/);
    const stored = await caseText(failed.done.id);
    assert(!stored.includes(`RAW-${marker}`) && !stored.includes("SYNTHETICKEY"), "a raw provider error was stored");
    const traced = await run({ ...failing, capture_requests: true });
    assert(!(await caseText(traced.done.id, "trace")).includes(`RAW-${marker}`));
    const diagnostics = path.join(data, "cases", traced.done.id, "runs/run-1/trace/diagnostics.jsonl");
    assert((await fs.readFile(diagnostics, "utf8")).includes(`RAW-${marker}`));
    assert.equal((await fs.stat(diagnostics)).mode & 0o077, 0);
    await api(`cases/${traced.done.id}/requests/remove`, {});
    assert(!(await caseText(traced.done.id)).includes(`RAW-${marker}`));

    assert.deepEqual(await fingerprint(profile), before, "Eval wrote to the profile");
    for (const dir of [path.join(data, "setups"), path.join(data, "cases")]) assert.equal((await fs.stat(dir)).mode & 0o777, 0o700);
  } finally {
    app.kill("SIGINT");
    assert.equal(await app.exited, 0);
    assert(!(await new Response(app.stdout).text()).includes(marker));
  }
  for (const name of await fs.readdir(profile, { recursive: true })) {
    const file = path.join(profile, name);
    if ((await fs.stat(file)).isFile() && !name.startsWith("threads/")) assert(!(await fs.readFile(file)).includes(marker), name);
  }
  await fs.rm(path.join(profile, "threads"), { recursive: true });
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
  await verifyControl();
  console.log("Eval controls passed: foreground and detached, duplicate start, stale socket and launchd isolation.");
  await verify(config);
  await verifyWorkflows(config);
  console.log("Workflows passed: custom prompt, exact and rebuilt TLDR replays equal to production, a decision whose tool call never ran, exactly the chosen tools in per-trial folders, a launch refused after its role prompt changed, and redacted provider errors.");
  assert.equal(await fs.readFile(path.join(legacy, "case.json"), "utf8"), original);
  assert.equal(await fs.readFile(path.join(profile, "config.toml"), "utf8"), config);
  await assert.rejects(fs.stat(path.join(data, "open.html")), { code: "ENOENT" });
  console.log("Installed Eval passed: bootstrap, locking, legacy reads, Explorer, judge, blind HTML, traces and isolation.");
} finally {
  provider.stop(true);
  await fs.rm(home, { recursive: true, force: true });
}