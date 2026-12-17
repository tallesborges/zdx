import { afterEach, describe, expect, test } from "bun:test";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { parseModelSpec, resolveInsideDir } from "../src/schema";
import { APP_CSP, ARTIFACT_CSP, createServer } from "../src/server";

const tempDirs: string[] = [];

async function makeTempDir(prefix: string): Promise<string> {
  const dir = await fs.mkdtemp(path.join(os.tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

afterEach(async () => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop();
    if (dir) {
      await fs.rm(dir, { recursive: true, force: true });
    }
  }
});

describe("schema helpers", () => {
  test("parses model spec with thinking, fast, and subagent", () => {
    expect(parseModelSpec("provider-a:model-alpha@high@fast+html-artifact-specialist")).toEqual({
      model: "provider-a:model-alpha",
      thinking: "high",
      fast: true,
      subagent: "html-artifact-specialist",
    });

    expect(parseModelSpec("provider-b:model-beta@low+oracle")).toEqual({
      model: "provider-b:model-beta",
      thinking: "low",
      fast: undefined,
      subagent: "oracle",
    });
  });

  test("blocks path traversal outside base directory", () => {
    const base = "/tmp/zbench-case";
    expect(resolveInsideDir(base, "artifacts/a.html")).toBe(
      path.resolve(base, "artifacts/a.html"),
    );
    expect(resolveInsideDir(base, "../outside.html")).toBeNull();
    expect(resolveInsideDir(base, "/etc/passwd")).toBeNull();
    expect(resolveInsideDir(base, "")).toBeNull();
  });
});

describe("Eval local server", () => {
  const headers = { "X-Zbench-Token": "t" };
  test("broken legacy stores cannot block a healthy listing or a direct case read", async () => {
    const dataDir = await makeTempDir("eval-store-");
    const legacyDir = path.join(dataDir, "invalid-legacy");
    await fs.writeFile(legacyDir, "not a directory");
    const dir = path.join(dataDir, "cases", "healthy");
    await fs.mkdir(dir, { recursive: true });
    const file = path.join(dir, "case.json");
    await fs.writeFile(file, JSON.stringify({ id: "healthy", prompt: "first", runs: [] }));
    const server = createServer({ dataDir, legacyDir, port: 0, token: "t" });
    try {
      const base = `http://127.0.0.1:${server.port}/api/cases`;
      const list = await (await fetch(base, { headers })).json();
      expect(list.cases.map((item: { id: string }) => item.id)).toEqual(["healthy"]);
      expect(list.errors).toHaveLength(1);
      await fs.writeFile(file, JSON.stringify({ id: "healthy", prompt: "second", runs: [] }));
      expect((await (await fetch(`${base}/healthy`, { headers })).json()).case.prompt).toBe("second");
      expect((await fetch(`${base}/bad%2Fhealthy`, { headers })).status).toBe(404);
    } finally { await server.stop(true); }
  });
  test("keeps only the theme preference, owner-only, across restarts on new ports", async () => {
    const dataDir = await makeTempDir("eval-prefs-");
    const write = (port: number, body: unknown, token = "t") => fetch(`http://127.0.0.1:${port}/api/preferences`, {
      method: "PUT", body: JSON.stringify(body),
      headers: { "Content-Type": "application/json", Origin: `http://127.0.0.1:${port}`, "X-Zbench-Token": token },
    });
    const first = createServer({ dataDir, port: 0, token: "t" });
    try {
      const base = `http://127.0.0.1:${first.port}/api/preferences`;
      expect((await fetch(base)).status).toBe(403);
      expect(await (await fetch(base, { headers })).json()).toEqual({ theme: "dark" });
      expect((await write(first.port, { theme: "light" }, "wrong")).status).toBe(403);
      expect((await write(first.port, { theme: "sepia" })).status).toBe(400);
      expect((await write(first.port, { theme: "light", extra: "x" })).status).toBe(200);
    } finally { await first.stop(true); }
    const file = path.join(dataDir, "preferences.json");
    expect(JSON.parse(await fs.readFile(file, "utf8"))).toEqual({ theme: "light" });
    expect((await fs.stat(file)).mode & 0o777).toBe(0o600);
    const second = createServer({ dataDir, port: 0, token: "t" });
    try {
      expect(await (await fetch(`http://127.0.0.1:${second.port}/api/preferences`, { headers })).json()).toEqual({ theme: "light" });
      expect((await fetch(`http://127.0.0.1:${second.port}/theme.js`)).status).toBe(200);
    } finally { await second.stop(true); }
  });
  test("serves useful empty status when data dir does not exist", async () => {
    const tmpBase = await makeTempDir("zbench-empty-");
    const missingDir = path.join(tmpBase, "does-not-exist");
    const server = createServer({ dataDir: missingDir, port: 0, token: "t" });

    try {
      const statusRes = await fetch(`http://127.0.0.1:${server.port}/api/status`, { headers });
      expect(statusRes.status).toBe(200);
      const status = await statusRes.json();
      expect(status.case_count).toBe(0);
      expect(status.data_dir_exists).toBe(false);
      expect(status.isolation.scripts_blocked).toBe(true);
      expect(status.isolation.external_network_blocked).toBe(true);

      const indexRes = await fetch(`http://127.0.0.1:${server.port}/`);
      expect(indexRes.status).toBe(200);
      expect(indexRes.headers.get("content-security-policy")).toBe(`${APP_CSP}; frame-ancestors 'none'`);
    } finally {
      server.stop(true);
    }
  });

  test("loads visual HTML artifact case, enforces artifact isolation CSP, and persists verdict", async () => {
    const dataDir = await makeTempDir("zbench-fixture-");
    const caseDir = path.join(dataDir, "cases", "pricing-comparison-card");
    const artifactsDir = path.join(caseDir, "artifacts");
    await fs.mkdir(artifactsDir, { recursive: true });

    await fs.writeFile(
      path.join(artifactsDir, "alpha.html"),
      `<!doctype html><html><head><style>body{font-family:sans-serif;padding:24px}</style></head><body><h1>Alpha Layout</h1><script>window.__ran = true;</script></body></html>`,
      "utf8",
    );
    await fs.writeFile(
      path.join(artifactsDir, "beta.html"),
      `<!doctype html><html><head><style>body{font-family:serif;padding:24px}</style></head><body><h1>Beta Layout</h1><img src="https://example.invalid/tracker.png" alt="blocked" /></body></html>`,
      "utf8",
    );

    const caseJson = {
      id: "pricing-comparison-card",
      title: "Pricing comparison interactive card",
      role: "html-artifact-specialist",
      created_at: "2026-11-30",
      tags: ["layout", "visual"],
      prompt: "Create a single-page comparison layout for two synthetic service plans.",
      viewport: { width: 1280, height: 800, preset: "desktop" },
      runs: [
        {
          id: "alpha",
          label: "Candidate Alpha",
          spec: "provider-a:model-alpha@medium+html-artifact-specialist",
          settings: { temperature: 0.2 },
          timing: { total_ms: 14200, ttft_ms: 1100, tokens_in: 2100, tokens_out: 1850 },
          artifact_file: "artifacts/alpha.html",
          notes: "Balanced spacing.",
        },
        {
          id: "beta",
          label: "Candidate Beta",
          spec: "provider-b:model-beta@high+html-artifact-specialist",
          timing: { total_ms: 21800, ttft_ms: 1650, tokens_in: 2100, tokens_out: 2300 },
          artifact_file: "artifacts/beta.html",
        },
      ],
      verdict: {
        winner: null,
        summary: "",
        ratings: {},
      },
    };
    await fs.writeFile(path.join(caseDir, "case.json"), JSON.stringify(caseJson, null, 2), "utf8");

    const server = createServer({ dataDir, port: 0, token: "t" });
    const baseUrl = `http://127.0.0.1:${server.port}`;

    try {
      const casesRes = await fetch(`${baseUrl}/api/cases?role=html-artifact-specialist`, { headers });
      expect(casesRes.status).toBe(200);
      const { cases } = await casesRes.json();
      expect(cases).toHaveLength(1);
      expect(cases[0].id).toBe("pricing-comparison-card");
      expect(cases[0].artifact_count).toBe(2);
      expect(cases[0].verdict_status).toBe("pending");

      const detailRes = await fetch(`${baseUrl}/api/cases/pricing-comparison-card`, { headers });
      expect(detailRes.status).toBe(200);
      const { case: detail } = await detailRes.json();
      expect(detail.runs[0].model).toBe("provider-a:model-alpha");
      expect(detail.runs[0].thinking).toBe("medium");
      expect(detail.runs[0].subagent).toBe("html-artifact-specialist");

      // Verify artifact serving & strict isolation headers
      const artRes = await fetch(
        `${baseUrl}/api/cases/pricing-comparison-card/runs/alpha/artifact`, { headers },
      );
      expect(artRes.status).toBe(200);
      expect(artRes.headers.get("content-type")).toBe("text/html; charset=utf-8");
      expect(artRes.headers.get("content-security-policy")).toBe(ARTIFACT_CSP);
      expect(artRes.headers.get("x-content-type-options")).toBe("nosniff");
      expect(artRes.headers.get("referrer-policy")).toBe("no-referrer");
      expect(await artRes.text()).toContain("Alpha Layout");

      // Save personal verdict
      const verdictRes = await fetch(`${baseUrl}/api/cases/pricing-comparison-card/verdict`, {
        method: "PUT",
        headers: { "Content-Type": "application/json", Origin: baseUrl, "X-Zbench-Token": "t" },
        body: JSON.stringify({
          winner: "alpha",
          summary: "Alpha is cleaner and faster at desktop viewport.",
          ratings: {
            alpha: { score: 4.5, label: "preferred", notes: "Clear visual hierarchy." },
            beta: { score: 3, label: "acceptable", notes: "Heavier layout." },
          },
        }),
      });
      expect(verdictRes.status).toBe(200);
      const { verdict } = await verdictRes.json();
      expect(verdict.winner).toBe("alpha");
      expect(verdict.status).toBe("decided");

      // Reload case to verify persistence in case.json
      const afterRes = await fetch(`${baseUrl}/api/cases/pricing-comparison-card`, { headers });
      const { case: afterDetail } = await afterRes.json();
      expect(afterDetail.verdict.winner).toBe("alpha");
      expect(afterDetail.verdict.summary).toBe("Alpha is cleaner and faster at desktop viewport.");
      expect(afterDetail.prompt).toBe(caseJson.prompt);
    } finally {
      server.stop(true);
    }
  });
});
