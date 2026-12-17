import { collectChild } from "./backend";
import { WorkspaceError } from "./workspace";

// `zdx eval-prepare`: production builders, read-only. It runs with Eval's
// own environment: `ZDX_HOME` is the private app folder (anything a builder
// writes lands there) and `ZDX_EVAL_PROFILE` is the profile it reads.
export interface Preparer {
  ask<T = Record<string, unknown>>(request: Record<string, unknown>): Promise<T>;
}

export class ZdxPreparer implements Preparer {
  private bin: string;
  private env: Record<string, string | undefined>;
  private cache = new Map<string, { at: number; value: unknown }>();

  constructor(opts: { bin?: string; env?: Record<string, string | undefined> } = {}) {
    this.bin = opts.bin ?? process.env.ZDX_BIN!;
    this.env = opts.env ?? process.env;
  }

  async ask<T = Record<string, unknown>>(request: Record<string, unknown>): Promise<T> {
    const key = request.op === "baseline" && !request.root ? "baseline" : "";
    const hit = key ? this.cache.get(key) : undefined;
    if (hit && Date.now() - hit.at < 60_000) return hit.value as T;
    const env: Record<string, string | undefined> = { ...this.env, ZDX_LOG: "off" };
    for (const name of ["ZDX_DEBUG_TRACE", "ZDX_DEBUG_STREAM", "ZDX_EVAL_SKILL_SHA256", "ZDX_THREAD_ID", "ZDX_ARTIFACT_DIR", "ZDX_MEMORY_ROOT"]) delete env[name];
    const proc = Bun.spawn({
      cmd: [this.bin, "eval-prepare"],
      stdin: new Blob([JSON.stringify(request)]),
      stdout: "pipe",
      stderr: "pipe",
      env,
    });
    const [out] = await collectChild(proc);
    let reply: Record<string, unknown>;
    try {
      reply = JSON.parse(out);
    } catch {
      throw new WorkspaceError("ZDX could not prepare this input.", 502);
    }
    if (typeof reply.error === "string") {
      throw new WorkspaceError(reply.error.slice(0, 400), reply.error === "Thread not found" ? 404 : 400);
    }
    if (key) this.cache.set(key, { at: Date.now(), value: reply });
    return reply as T;
  }
}
