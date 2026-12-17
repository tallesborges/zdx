import { randomBytes, timingSafeEqual } from "node:crypto";
import fs from "node:fs/promises";
import path from "node:path";
import { ZdxBackend } from "./backend";
import { JudgeService } from "./judge";
import { type FolderPicker, MacFolderPicker, existingDefaultLocation } from "./picker";
import {
  loadCase,
  readRunArtifact,
  readRunOutput,
  reviewCase,
  saveCaseVerdict,
  toCaseSummary,
  updateCaseFile,
} from "./loader";
import { NativeExplorerBackend } from "./explorer";
import { type ExperimentInput, ExperimentService, ZdxModelCatalog } from "./runner";
import { readTraceCall, readTraceSummary, runTraceDir } from "./trace";
import { type ThreadInfo, buildImportedTask, previewThread } from "./importer";
import { normalizeTask } from "./task";
import { WorkspaceError } from "./workspace";

export const APP_CSP = [
  "default-src 'self'",
  "script-src 'self'",
  "style-src 'self' 'unsafe-inline'",
  "img-src 'self' data:",
  "font-src 'self'",
  "connect-src 'self'",
  "frame-src 'self'",
  "object-src 'none'",
  "base-uri 'self'",
  "form-action 'self'",
].join("; ");

// Artifacts render inside a sandbox="" iframe; this CSP adds a second layer
// that blocks all script execution and every external or local network load.
export const ARTIFACT_CSP = [
  "default-src 'none'",
  "style-src 'unsafe-inline'",
  "img-src data:",
  "font-src data:",
  "script-src 'none'",
  "connect-src 'none'",
  "frame-src 'none'",
  "object-src 'none'",
  "media-src 'none'",
  "base-uri 'none'",
  "form-action 'none'",
  "frame-ancestors 'self'",
].join("; ");

export interface ServerOptions {
  dataDir: string;
  port: number;
  publicDir?: string;
  experiments?: ExperimentService;
  judge?: JudgeService;
  folderPicker?: FolderPicker;
  token?: string;
  bootstrap?: string;
  legacyDir?: string;
}

const MUTATING = new Set(["POST", "PUT", "PATCH", "DELETE"]);

// Blocks other sites and DNS-rebinding pages from reaching the local API:
// the Host must be this loopback server, and every state-changing request
// must come from this page's origin with the per-start token.
export function guardRequest(req: Request, port: number, token: string): Response | null {
  const host = `127.0.0.1:${port}`;
  if (req.headers.get("host") !== host) {
    return new Response("Forbidden host", { status: 403 });
  }
  if (req.method === "GET" && PUBLIC_FILES.has(new URL(req.url).pathname)) return null;
  const actual = Buffer.from(req.headers.get("x-zbench-token") ?? "");
  if (!token || actual.length !== token.length || !timingSafeEqual(actual, Buffer.from(token))) {
    return new Response("Start a new Eval session.", { status: 403 });
  }
  if (!MUTATING.has(req.method)) return null;

  const origin = req.headers.get("origin");
  if (origin !== `http://${host}`) {
    return new Response("Forbidden origin", { status: 403 });
  }
  const site = req.headers.get("sec-fetch-site");
  if (site && site !== "same-origin") {
    return new Response("Forbidden fetch site", { status: 403 });
  }
  if (!(req.headers.get("content-type") ?? "").toLowerCase().startsWith("application/json")) {
    return new Response("Expected application/json", { status: 415 });
  }
  return null;
}

const PUBLIC_FILES = new Set(["/", "/app.js", "/compose.js", "/markdown.js", "/styles.css", "/theme.js"]);

const THEMES = new Set(["dark", "light"]);

// The only UI preference Eval keeps: the theme, owner-only in the store,
// so it survives restarts on a new port.
async function readTheme(dataDir: string): Promise<string> {
  try {
    const file = path.join(dataDir, "preferences.json");
    const stat = await fs.lstat(file);
    if (!stat.isFile() || stat.uid !== process.getuid!()) return "dark";
    const theme = JSON.parse(await fs.readFile(file, "utf8"))?.theme;
    return THEMES.has(theme) ? theme : "dark";
  } catch {
    return "dark";
  }
}

async function writeTheme(dataDir: string, theme: string) {
  await fs.mkdir(dataDir, { recursive: true, mode: 0o700 });
  const tmp = path.join(dataDir, `.preferences.${randomBytes(6).toString("hex")}`);
  await fs.writeFile(tmp, JSON.stringify({ theme }) + "\n", { mode: 0o600, flag: "wx" });
  await fs.rename(tmp, path.join(dataDir, "preferences.json"));
}

const STATIC_MIME: Record<string, string> = {
  ".html": "text/html; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".svg": "image/svg+xml",
  ".json": "application/json; charset=utf-8",
};

function jsonResponse(payload: unknown, status = 200): Response {
  return new Response(JSON.stringify(payload), {
    status,
    headers: {
      "Content-Type": "application/json; charset=utf-8",
      "Cache-Control": "no-store",
      "X-Content-Type-Options": "nosniff",
      "Referrer-Policy": "no-referrer",
    },
  });
}

function textResponse(body: string, status = 200): Response {
  return new Response(body, {
    status,
    headers: {
      "Content-Type": "text/plain; charset=utf-8",
      "Cache-Control": "no-store",
      "X-Content-Type-Options": "nosniff",
      "Referrer-Policy": "no-referrer",
    },
  });
}

export function createServer(options: ServerOptions) {
  const publicDir = options.publicDir ?? path.resolve(import.meta.dir, "../public");
  const token = options.token ?? randomBytes(24).toString("hex");
  let bootstrap = options.bootstrap;
  const experiments =
    options.experiments ??
    new ExperimentService({
      dataDir: options.dataDir,
      legacyDir: options.legacyDir,
      backend: new NativeExplorerBackend(),
      catalog: new ZdxModelCatalog(),
    });
  const judge =
    options.judge ??
    new JudgeService({ dataDir: options.dataDir, backend: new ZdxBackend(), catalog: new ZdxModelCatalog() });
  const ready = experiments.recoverInterrupted().then(() => judge.recoverInterrupted()).then(() => true, () => false);
  const folderPicker = options.folderPicker ?? new MacFolderPicker();
  let pickerOpen = false;

  // Starting points: production settings, explicit thread imports, saved
  // setups, and the frozen input of a case for a rerun. All private.
  async function newRoutes(req: Request, pathname: string): Promise<Response | null> {
    const body = async () => {
      const value = await req.json().catch(() => null);
      if (!value || typeof value !== "object") throw new WorkspaceError("Invalid JSON body");
      return value as Record<string, unknown>;
    };
    try {
      if (pathname === "/api/baseline" && req.method === "GET") {
        return jsonResponse(await experiments.preparer.ask({ op: "baseline" }));
      }
      if (pathname === "/api/prepare/role" && req.method === "POST") {
        const input = await body();
        const name = String(input.name ?? "");
        if (!["explorer", "oracle", "html-artifact-specialist", "orchestrator"].includes(name)) throw new WorkspaceError("Unknown role.");
        const scratch = path.join(options.dataDir, "empty-root");
        await fs.mkdir(scratch, { recursive: true, mode: 0o700 });
        return jsonResponse(await experiments.preparer.ask({
          op: "role", name, ...(name === "orchestrator" ? { surface: input.surface === "exec" ? "exec" : "telegram" } : { root: scratch }),
        }));
      }
      if (pathname === "/api/import/inspect" && req.method === "POST") {
        const input = await body();
        const info = await experiments.preparer.ask<ThreadInfo>({ op: "thread", thread_id: String(input.thread_id ?? "").trim() });
        return jsonResponse(previewThread(info));
      }
      if (pathname === "/api/import" && req.method === "POST") {
        const input = await body();
        if (input.confirm !== true) throw new WorkspaceError("Importing needs explicit confirmation.");
        const info = await experiments.preparer.ask<ThreadInfo>({ op: "thread", thread_id: String(input.thread_id ?? "").trim() });
        const { task, title } = await buildImportedTask(experiments.preparer, info, {
          use: String(input.use ?? "") as Parameters<typeof buildImportedTask>[2]["use"],
          goal: typeof input.goal === "string" ? input.goal : undefined,
          message_index: typeof input.message_index === "number" ? input.message_index : undefined,
        });
        const baseline = task.baseline;
        const setup = await experiments.setups.save({
          title,
          task: task as unknown as Record<string, unknown>,
          source_task: task as unknown as Record<string, unknown>,
          configurations: [{ name: "Current ZDX setting", model: baseline?.model ?? "", thinking: baseline?.thinking ?? "" }],
        });
        return jsonResponse({ setup }, 201);
      }
      if (pathname === "/api/setups" && req.method === "GET") {
        return jsonResponse({ setups: await experiments.setups.list() });
      }
      if (pathname === "/api/setups" && req.method === "POST") {
        const input = await body();
        const tools = await experiments.knownTools();
        const task = normalizeTask(input.task, tools);
        const id = typeof input.id === "string" ? input.id : undefined;
        // The label and provenance of a replay come from the import Eval
        // saved (or the case it reruns), never from the browser.
        await experiments.provenance(task, id, tools);
        const configurations = (Array.isArray(input.configurations) ? input.configurations : []).slice(0, 4).map((c) => {
          const v = (c ?? {}) as Record<string, unknown>;
          const out: Record<string, unknown> = {
            name: String(v.name ?? "").slice(0, 60), model: String(v.model ?? "").slice(0, 200), thinking: String(v.thinking ?? "").slice(0, 10),
          };
          for (const key of ["system", "template", "instructions"]) if (typeof v[key] === "string") out[key] = (v[key] as string).slice(0, 400_000);
          return out;
        });
        // HTML instruction mode and the baseline it was written against.
        const html = input.html && typeof input.html === "object" ? input.html as Record<string, unknown> : null;
        const setup = await experiments.setups.save({
          id, title: String(input.title ?? ""), task: task as unknown as Record<string, unknown>, configurations,
          root: typeof input.root === "string" ? input.root.slice(0, 4096) : null,
          repeats: Number.isInteger(input.repeats) ? Math.min(4, Math.max(1, Number(input.repeats))) : 1,
          blind: input.blind === true,
          include_original: input.include_original !== false,
          html: html && typeof html.skill_hash === "string" && /^[a-f0-9]{64}$/.test(html.skill_hash)
            ? { skill_hash: html.skill_hash, ...(typeof html.skill_case === "string" && /^[a-f0-9]{32}$/.test(html.skill_case) ? { skill_case: html.skill_case } : {}) }
            : null,
        });
        return jsonResponse({ setup }, id ? 200 : 201);
      }
      const setupMatch = pathname.match(/^\/api\/setups\/([a-f0-9]{32})$/);
      if (setupMatch && req.method === "GET") return jsonResponse({ setup: await experiments.setups.read(setupMatch[1]) });
      if (setupMatch && req.method === "DELETE") {
        await experiments.setups.remove(setupMatch[1]);
        return jsonResponse({ removed: true });
      }
      const inputMatch = pathname.match(/^\/api\/cases\/([a-f0-9]{32})\/input$/);
      if (inputMatch && req.method === "GET") {
        const record = await loadCase(options.dataDir, inputMatch[1]);
        if (!record || record.detail.blind) return jsonResponse({ error: "Not available." }, 404);
        const read = (name: string) => fs.readFile(path.join(record.caseDir, "input", name), "utf8").then(JSON.parse).catch(() => null);
        return jsonResponse({ task: await read("task.json"), variants: await read("variants.json") });
      }
    } catch (err) {
      if (err instanceof WorkspaceError) return jsonResponse({ error: err.message }, err.status);
      throw err;
    }
    return null;
  }

  let closing = false;
  let writes = 0;
  const listener = Bun.serve({
    development: false,
    hostname: "127.0.0.1",
    port: options.port,
    async fetch(req: Request, server): Promise<Response> {
      if (closing) return textResponse("Eval is stopping.", 503);
      const url = new URL(req.url);
      const pathname = url.pathname;

      if (server.port === undefined) return new Response("Missing local port", { status: 403 });
      const unlock = pathname === "/api/session" && req.method === "POST";
      const blocked = guardRequest(req, server.port, unlock ? bootstrap ?? "" : token);
      if (blocked) return blocked;
      if (unlock) {
        bootstrap = undefined;
        return jsonResponse({ token });
      }
      // Include the gap between accepting a submission and registering its runs.
      const mutation = MUTATING.has(req.method);
      if (mutation) writes++;
      try {
        if (!(await ready)) return textResponse("Private store recovery failed. Stop Eval and check permissions.", 503);
        const routed = await newRoutes(req, pathname);
        if (routed) return routed;
        if (pathname === "/api/preferences" && req.method === "GET") {
          return jsonResponse({ theme: await readTheme(options.dataDir) });
        }
        if (pathname === "/api/preferences" && req.method === "PUT") {
          const body = (await req.json().catch(() => null)) as { theme?: unknown } | null;
          if (typeof body?.theme !== "string" || !THEMES.has(body.theme)) return jsonResponse({ error: "Expected { theme: \"dark\" | \"light\" }" }, 400);
          await writeTheme(options.dataDir, body.theme);
          return jsonResponse({ theme: body.theme });
        }
        if (pathname === "/api/html-skill" && req.method === "GET") {
          try {
            const { body, hash } = await experiments.htmlSkill();
            return jsonResponse({ body, hash });
          } catch (err) {
            if (err instanceof WorkspaceError) return jsonResponse({ error: err.message }, err.status);
            throw err;
          }
        }
        if (pathname === "/api/models" && req.method === "GET") {
          try {
            return jsonResponse({ models: await experiments.listModels() });
          } catch (err) {
            return jsonResponse({ models: [], error: err instanceof Error ? err.message : String(err) }, 502);
          }
        }

        // Opens the native folder chooser on this Mac and returns the chosen
        // path only. It reads no files; the user still scans and reviews.
        if (pathname === "/api/workspace/pick" && req.method === "POST") {
          if (pickerOpen) return jsonResponse({ error: "A folder picker is already open." }, 409);
          const body = (await req.json().catch(() => null)) as { current?: unknown } | null;
          pickerOpen = true;
          try {
            return jsonResponse(await folderPicker.pick(await existingDefaultLocation(body?.current)));
          } catch (err) {
            return jsonResponse({ error: err instanceof Error ? err.message : String(err) }, 500);
          } finally {
            pickerOpen = false;
          }
        }

        // Checks a root folder before launch. Reads no files.
        if (pathname === "/api/workspace/check" && req.method === "POST") {
          const body = (await req.json().catch(() => null)) as { path?: unknown; role?: unknown } | null;
          if (!body || typeof body.path !== "string") {
            return jsonResponse({ error: "Expected { path }" }, 400);
          }
          try {
            const root = body.path.trim() ? await experiments.checkRoot(body.path) : null;
            return jsonResponse({ root });
          } catch (err) {
            if (err instanceof WorkspaceError) return jsonResponse({ error: err.message }, err.status);
            throw err;
          }
        }

        if (pathname === "/api/experiments/preview" && req.method === "POST") {
          const body = await req.json().catch(() => null);
          if (!body || typeof body !== "object") return jsonResponse({ error: "Invalid JSON body" }, 400);
          try {
            return jsonResponse(await experiments.preview(body as ExperimentInput));
          } catch (err) {
            if (err instanceof WorkspaceError) return jsonResponse({ error: err.message }, err.status);
            throw err;
          }
        }

        if (pathname === "/api/experiments" && req.method === "POST") {
          const body = await req.json().catch(() => null);
          if (!body || typeof body !== "object") return jsonResponse({ error: "Invalid JSON body" }, 400);
          try {
            const created = await experiments.create(body as ExperimentInput);
            return jsonResponse(created, 201);
          } catch (err) {
            if (err instanceof WorkspaceError) return jsonResponse({ error: err.message }, err.status);
            throw err;
          }
        }

        const cancelMatch = pathname.match(/^\/api\/experiments\/([^/]+)\/cancel$/);
        if (cancelMatch && req.method === "POST") {
          const ok = experiments.cancel(decodeURIComponent(cancelMatch[1]));
          return jsonResponse({ canceled: ok }, ok ? 200 : 404);
        }

        // Captured request bodies for one run. Paths come only from the case
        // folder and a run id listed in its case.json; served as JSON data.
        const reqMatch = pathname.match(/^\/api\/cases\/([^/]+)\/runs\/([^/]+)\/requests(?:\/(\d{1,4}))?$/);
        if (reqMatch && req.method === "GET") {
          const record = await experiments.readCase(decodeURIComponent(reqMatch[1]));
          const runId = decodeURIComponent(reqMatch[2]);
          const run = record?.detail.runs.find((r) => r.id === runId);
          if (!record || record.detail.blind || !run || record.detail.kind !== "experiment" || !/^run-\d{1,3}$/.test(runId)) {
            return jsonResponse({ error: "Run not found" }, 404);
          }
          const capture = record.detail.request_capture as Record<string, unknown> | undefined;
          const trace = run.trace as Record<string, unknown> | undefined;
          const state = !capture
            ? "not-recorded"
            : capture.enabled !== true
              ? "off"
              : String(trace?.status ?? "unknown");
          const dir = runTraceDir(record.caseDir, runId);
          if (reqMatch[3] !== undefined) {
            if (state === "off" || state === "not-recorded" || state === "removed") {
              return jsonResponse({ error: "No capture for this run." }, 404);
            }
            const view = await readTraceCall(dir, Number(reqMatch[3]));
            return jsonResponse(view, "error" in view ? 404 : 200);
          }
          const summary =
            state === "off" || state === "not-recorded" || state === "removed" ? { calls: [] } : await readTraceSummary(dir);
          return jsonResponse({ state, capture: capture ?? null, trace: trace ?? null, provider: run.provider ?? null, ...summary });
        }

        const removeMatch = pathname.match(/^\/api\/cases\/([^/]+)\/requests\/remove$/);
        if (removeMatch && req.method === "POST") {
          const record = await loadCase(options.dataDir, decodeURIComponent(removeMatch[1]));
          if (!record || record.detail.kind !== "experiment") return jsonResponse({ error: "Case not found" }, 404);
          try {
            return jsonResponse({ removed_runs: await experiments.removeCapture(record.caseDir, record.caseFile) });
          } catch (err) {
            if (err instanceof WorkspaceError) return jsonResponse({ error: err.message }, err.status);
            throw err;
          }
        }

        const judgeMatch = pathname.match(/^\/api\/cases\/([^/]+)\/judge(\/preview|\/metrics)?$/);
        if (judgeMatch && req.method === "POST") {
          const caseId = decodeURIComponent(judgeMatch[1]);
          const body = (await req.json().catch(() => null)) as Record<string, unknown> | null;
          if (!body || typeof body !== "object") return jsonResponse({ error: "Invalid JSON body" }, 400);
          try {
            if (judgeMatch[2] === "/preview") return jsonResponse(await judge.preview(caseId, body));
            if (judgeMatch[2] === "/metrics") return jsonResponse(await judge.addMetric(caseId, body), 201);
            return jsonResponse(await judge.start(caseId, body), 202);
          } catch (err) {
            if (err instanceof WorkspaceError) return jsonResponse({ error: err.message }, err.status);
            throw err;
          }
        }
        if (pathname === "/api/status" && req.method === "GET") {
          const snapshot = await experiments.listCases();
          const roleCounts = new Map<string, number>();
          for (const rec of snapshot.cases) {
            roleCounts.set(rec.detail.role, (roleCounts.get(rec.detail.role) ?? 0) + 1);
          }
          const roles = Array.from(roleCounts.entries())
            .sort((a, b) => a[0].localeCompare(b[0]))
            .map(([name, count]) => ({ name, count }));

          return jsonResponse({
            data_dir: snapshot.dataDir,
            cases_dir: snapshot.casesDir,
            data_dir_exists: snapshot.dataDirExists,
            cases_dir_exists: snapshot.casesDirExists,
            case_count: snapshot.cases.length,
            roles,
            errors: snapshot.errors,
            isolation: {
              iframe_sandbox: "",
              scripts_blocked: true,
              external_network_blocked: true,
              bind_host: "127.0.0.1",
            },
          });
        }

        if (pathname === "/api/cases" && req.method === "GET") {
          const snapshot = await experiments.listCases();
          const roleFilter = url.searchParams.get("role")?.trim();
          const verdictFilter = url.searchParams.get("verdict")?.trim();

          let cases = snapshot.cases.map((rec) => toCaseSummary(rec.detail));
          if (roleFilter && roleFilter !== "all") {
            cases = cases.filter((c) => c.role === roleFilter);
          }
          if (verdictFilter && verdictFilter !== "all") {
            cases = cases.filter((c) => c.verdict_status === verdictFilter);
          }

          return jsonResponse({
            cases,
            errors: snapshot.errors,
          });
        }

        // /api/cases/:id/runs/:runId/(artifact|source|output)
        const runMatch = pathname.match(
          /^\/api\/cases\/([^/]+)\/runs\/([^/]+)\/(artifact|source|output)$/,
        );
        if (runMatch && req.method === "GET") {
          const caseId = decodeURIComponent(runMatch[1]);
          let runId = decodeURIComponent(runMatch[2]);
          const kind = runMatch[3];

          const record = await experiments.readCase(caseId);
          if (!record) {
            return jsonResponse({ error: "Case not found" }, 404);
          }

          if (record.detail.blind) {
            const run = record.detail.runs.find((r) => r.alias === runId);
            // A page's text reply can name its setup; blind HTML review shows pages only.
            const pagesOnly = record.detail.role === "html-artifact-specialist";
            if (record.detail.active || kind === "source" || (kind === "output" && pagesOnly) || run?.status !== "completed") {
              return textResponse("Unavailable in blind review", 404);
            }
            runId = run.id;
          }
          if (kind === "artifact") {
            const html = await readRunArtifact(record, runId);
            if (html === null) {
              return textResponse("Artifact not found", 404);
            }
            return new Response(html, {
              status: 200,
              headers: {
                "Content-Type": "text/html; charset=utf-8",
                "Content-Security-Policy": ARTIFACT_CSP,
                "X-Content-Type-Options": "nosniff",
                "Referrer-Policy": "no-referrer",
                "Cache-Control": "no-store",
                "Cross-Origin-Resource-Policy": "same-origin",
              },
            });
          }

          if (kind === "source") {
            const html = await readRunArtifact(record, runId);
            if (html === null) {
              return textResponse("Artifact not found", 404);
            }
            return textResponse(html, 200);
          }

          const output = await readRunOutput(record, runId);
          if (output === null) {
            return textResponse("Output not found", 404);
          }
          return textResponse(output, 200);
        }

        const revealMatch = pathname.match(/^\/api\/cases\/([^/]+)\/reveal$/);
        if (revealMatch && req.method === "POST") {
          const record = await loadCase(options.dataDir, decodeURIComponent(revealMatch[1]));
          if (!record?.detail.blind || record.detail.active) return jsonResponse({ error: "Blind review is not ready." }, 409);
          await updateCaseFile(record.caseFile, (json) => { json.blind = false; });
          return jsonResponse({ revealed: true });
        }

        // /api/cases/:id/verdict
        const verdictMatch = pathname.match(/^\/api\/cases\/([^/]+)\/verdict$/);
        if (verdictMatch && req.method === "PUT") {
          const caseId = decodeURIComponent(verdictMatch[1]);
          const record = await loadCase(options.dataDir, caseId);
          if (!record) {
            return jsonResponse({ error: "Case not found" }, 404);
          }
          let body: unknown;
          try {
            body = await req.json();
          } catch {
            return jsonResponse({ error: "Invalid JSON body" }, 400);
          }
          if (record.detail.blind) {
            const { winner, summary, ratings } = (body ?? {}) as { winner?: string; summary?: string; ratings?: Record<string, unknown> };
            const run = record.detail.runs.find((r) => r.alias === winner);
            const shown = record.detail.role === "html-artifact-specialist" ? run?.has_artifact : run?.has_artifact || run?.has_output;
            if (record.detail.active || (winner && winner !== "tie" && (!shown || run?.status !== "completed"))) {
              return jsonResponse({ error: "Choose an available result." }, 400);
            }
            // Ratings come keyed by alias; they are saved under run ids.
            const byAlias = new Map(record.detail.runs.map((r) => [r.alias, r.id]));
            const mapped = Object.fromEntries(Object.entries(ratings && typeof ratings === "object" ? ratings : {})
              .map(([alias, rating]) => [byAlias.get(alias), rating]).filter(([id]) => id));
            const verdict = await saveCaseVerdict(record, { winner: run?.id ?? winner, summary, ratings: mapped });
            const back = new Map(record.detail.runs.map((r) => [r.id, r.alias]));
            return jsonResponse({ verdict: { ...verdict, winner: winner ?? null,
              ratings: Object.fromEntries(Object.entries(verdict.ratings).map(([id, r]) => [back.get(id), r])) } });
          }
          const updated = await saveCaseVerdict(record, body);
          return jsonResponse({ verdict: updated }, 200);
        }

        // /api/cases/:id
        const caseMatch = pathname.match(/^\/api\/cases\/([^/]+)$/);
        if (caseMatch && req.method === "GET") {
          const caseId = decodeURIComponent(caseMatch[1]);
          const record = await experiments.readCase(caseId);
          if (!record) {
            return jsonResponse({ error: "Case not found" }, 404);
          }
          return jsonResponse({ case: reviewCase(record.detail) });
        }

        // Static UI files (strictly inside publicDir)
        if (req.method === "GET" && PUBLIC_FILES.has(pathname)) {
          const relAsset = pathname === "/" ? "index.html" : pathname.replace(/^\/+/, "");
          const resolvedPublic = path.resolve(publicDir);
          const assetPath = path.resolve(resolvedPublic, relAsset);
          if (
            assetPath !== resolvedPublic &&
            assetPath.startsWith(resolvedPublic + path.sep)
          ) {
            try {
              const file = await fs.readFile(assetPath);
              const ext = path.extname(assetPath).toLowerCase();
              return new Response(new Uint8Array(file), {
                status: 200,
                headers: {
                  "Content-Type": STATIC_MIME[ext] ?? "application/octet-stream",
                  "Content-Security-Policy": `${APP_CSP}; frame-ancestors 'none'`,
                  "X-Content-Type-Options": "nosniff",
                  "Referrer-Policy": "no-referrer",
                  "Cache-Control": "no-store",
                },
              });
            } catch {
              // Fall through to 404
            }
          }
        }

        return textResponse("Not found", 404);
      } catch {
        return textResponse("Cannot complete this local request.", 500);
      } finally {
        if (mutation) writes--;
      }
    },
  });
  return {
    port: listener.port,
    ready,
    get busy() { return writes > 0 || experiments.busy || judge.busy; },
    get authenticated() { return !bootstrap; },
    async stop(force = true) {
      closing = true;
      await Promise.all([listener.stop(force), experiments.stop(), judge.stop(), ready]);
    },
  };
}
