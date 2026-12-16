import fs from "node:fs/promises";
import path from "node:path";

type Child = Pick<Bun.Subprocess, "exited" | "exitCode" | "signalCode" | "kill"> & {
  stdout: ReadableStream<Uint8Array>;
  stderr?: ReadableStream<Uint8Array>;
};

export async function collectChild(
  proc: Child,
  signal?: AbortSignal,
  consume?: (stream: ReadableStream<Uint8Array>) => Promise<void>,
): Promise<[string, string, number]> {
  let escalation: ReturnType<typeof setTimeout> | undefined;
  const kill = (name: "SIGTERM" | "SIGKILL") => {
    if (proc.exitCode != null || proc.signalCode != null) return;
    try { proc.kill(name); } catch { /* The child can exit between checking and signaling. */ }
  };
  const abort = () => {
    kill("SIGTERM");
    escalation = setTimeout(() => kill("SIGKILL"), 1000);
  };
  if (signal?.aborted) abort();
  else signal?.addEventListener("abort", abort, { once: true });
  try {
    return await Promise.all([
      consume ? consume(proc.stdout).then(() => "") : new Response(proc.stdout).text(),
      new Response(proc.stderr).text(),
      proc.exited,
    ]);
  } catch (error) {
    // A failed reader can leave the child blocked writing to the pipe. Reap
    // it before the caller finalizes traces, without waiting for more output.
    kill("SIGKILL");
    await proc.exited.catch(() => undefined);
    throw error;
  } finally {
    clearTimeout(escalation);
    signal?.removeEventListener("abort", abort);
  }
}

export function trialEnv(env: Record<string, string | undefined>, runDir: string) {
  const runtime = path.join(runDir, "runtime");
  const child: Record<string, string | undefined> = { ...env, ZDX_HOME: runtime, ZDX_LOG: "off" };
  for (const key of ["ZDX_DEBUG_TRACE", "ZDX_DEBUG_STREAM", "ZDX_EVAL_SKILL_SHA256", "ZDX_THREAD_ID", "ZDX_ARTIFACT_DIR", "ZDX_MEMORY_ROOT"]) delete child[key];
  return child;
}

export interface CompletionRequest {
  model: string;
  thinking?: string;
  prompt: string;
  // Private per-run directory: holds the prompt file and the empty root the
  // model process runs in.
  runDir: string;
  step: number;
  signal: AbortSignal;
}

export interface CompletionResult {
  text: string;
  tokensIn: number;
  tokensOut: number;
  ttftMs?: number;
  durationMs: number;
  error?: string;
}

export interface ModelBackend {
  readonly id: string;
  complete(req: CompletionRequest): Promise<CompletionResult>;
}

export function modelSpec(model: string, thinking?: string): string {
  return thinking ? `${model}@${thinking}` : model;
}

// Fixed flags for every call: no saved thread, no tools, and no system prompt
// or context composition (AGENTS.md/CLAUDE.md, memory, skills, runtime context).
export function zdxArgs(bin: string, emptyRoot: string, spec: string, promptFile: string): string[] {
  return [
    bin,
    "--no-thread",
    "--root",
    emptyRoot,
    "exec",
    "--no-tools",
    "--no-system-prompt",
    "-m",
    spec,
    "--filter",
    "assistant_completed,usage_update,error",
    "--prompt-file",
    promptFile,
  ];
}

export function parseZdxEvents(stdout: string): {
  text: string;
  tokensIn: number;
  tokensOut: number;
  ttftMs?: number;
  errors: string[];
} {
  let text = "";
  let tokensIn = 0;
  let tokensOut = 0;
  let ttftMs: number | undefined;
  const errors: string[] = [];
  for (const line of stdout.split("\n")) {
    const trimmed = line.trim();
    if (!trimmed.startsWith("{")) continue;
    let ev: Record<string, unknown>;
    try {
      ev = JSON.parse(trimmed);
    } catch {
      continue;
    }
    if (ev.type === "assistant_completed" && typeof ev.text === "string") {
      text = ev.text;
    } else if (ev.type === "usage_update") {
      tokensIn += Number(ev.input_tokens) || 0;
      tokensIn += Number(ev.cache_read_input_tokens) || 0;
      tokensIn += Number(ev.cache_creation_input_tokens) || 0;
      tokensOut += Number(ev.output_tokens) || 0;
      if (ttftMs === undefined && typeof ev.ttft_ms === "number") ttftMs = ev.ttft_ms;
    } else if (ev.type === "error") {
      errors.push(`${String(ev.kind ?? "error")}: ${String(ev.message ?? "")}`.trim());
    }
  }
  return { text, tokensIn, tokensOut, ttftMs, errors };
}

export class ZdxBackend implements ModelBackend {
  readonly id = "zdx-exec";
  private bin: string;
  private env: Record<string, string | undefined>;

  constructor(opts: { bin?: string; env?: Record<string, string | undefined> } = {}) {
    this.bin = opts.bin ?? process.env.ZDX_BIN!;
    this.env = opts.env ?? process.env;
  }

  async complete(req: CompletionRequest): Promise<CompletionResult> {
    const promptDir = path.join(req.runDir, "prompts");
    const emptyRoot = path.join(req.runDir, "empty-root");
    await fs.mkdir(promptDir, { recursive: true });
    await fs.mkdir(emptyRoot, { recursive: true });
    const promptFile = path.join(promptDir, `step-${String(req.step).padStart(2, "0")}.txt`);
    await fs.writeFile(promptFile, req.prompt, { mode: 0o600 });

    const started = performance.now();
    let proc;
    try {
      req.signal.throwIfAborted();
      proc = Bun.spawn({
        cmd: zdxArgs(this.bin, emptyRoot, modelSpec(req.model, req.thinking), promptFile),
        cwd: emptyRoot,
        stdin: this.env.ZDX_EVAL_PROFILE ? 0 : "ignore",
        stdout: "pipe",
        stderr: "pipe",
        env: trialEnv(this.env, req.runDir),
      });
    } catch (err) {
      return {
        text: "",
        tokensIn: 0,
        tokensOut: 0,
        durationMs: 0,
        error: `Could not start zdx: ${err instanceof Error ? err.message : String(err)}`,
      };
    }

    const [stdout, stderr, code] = await collectChild(proc, req.signal);
    const durationMs = Math.round(performance.now() - started);

    const parsed = parseZdxEvents(stdout);
    let error: string | undefined;
    if (req.signal.aborted) {
      error = "Canceled.";
    } else if (code !== 0 || parsed.errors.length > 0) {
      const cleanStderr = stderr.replace(/\x1b\[[0-9;]*m/g, "").trim();
      const detail = parsed.errors.join("; ") || cleanStderr.split("\n").at(-1);
      error = `zdx exited with code ${code}${detail ? `: ${detail.slice(0, 1500)}` : ""}`;
    } else if (!parsed.text) {
      error = "zdx returned no assistant text.";
    }
    return {
      text: parsed.text,
      tokensIn: parsed.tokensIn,
      tokensOut: parsed.tokensOut,
      ttftMs: parsed.ttftMs,
      durationMs,
      error,
    };
  }
}
