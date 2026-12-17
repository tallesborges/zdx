import fs from "node:fs/promises";
import path from "node:path";
import type { ResolvedInput } from "./explorer";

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

// A failed run's error as stored and shown: zdx's own message, never raw
// provider output. An Eval child (`ZDX_EVAL_PROFILE`) writes error events
// with credentials redacted, URLs cut to their host, and without the
// response body. stderr is used only when zdx failed before any error event
// (before sending anything), and then only its last line, with the same
// URL rule.
export function runError(code: number | null, errors: string[], stderr: string): string {
  if (errors.length) return `zdx exited with code ${code}: ${redactUrls(errors.at(-1)!).slice(0, 1200)}`;
  const last = stderr.replace(/\x1b\[[0-9;]*m/g, "").trim().split("\n").at(-1)?.trim();
  return `zdx exited with code ${code}${last ? ` before sending anything: ${redactUrls(last).slice(0, 300)}` : ""}`;
}

// Every http(s) URL cut to scheme, host and port; a path, query, or
// credentials become `/…`. Same rule as zdx's `eval_inputs::redact_urls`.
export function redactUrls(text: string): string {
  return text.replace(/https?:\/\/[^\s()<>"'`,]+/g, (match) => {
    const raw = match.replace(/[.:;]+$/, "");
    let shown = "[url]";
    try {
      const url = new URL(raw);
      const hidden = url.username || url.password || url.search || url.hash || (url.pathname && url.pathname !== "/");
      if (url.hostname) shown = `${url.protocol}//${url.host}${hidden ? "/…" : ""}`;
    } catch {
      // Not a URL: the placeholder stays.
    }
    return shown + match.slice(raw.length);
  });
}

export interface CompletionRequest {
  model: string;
  thinking?: string;
  prompt: string;
  // Private per-run directory: holds the prompt file and the empty root the
  // model process runs in.
  runDir: string;
  step: number;
  // The reviewed input digest: zdx refuses to send anything else.
  expect?: string;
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
  // What `complete` would send for this request (`zdx exec --eval-resolve`),
  // and where. Nothing is sent.
  resolve(req: Omit<CompletionRequest, "signal" | "expect">): Promise<ResolvedInput>;
}

export function modelSpec(model: string, thinking?: string): string {
  return thinking ? `${model}@${thinking}` : model;
}

// Fixed flags for every call: no saved thread, no tools, and no system prompt
// or context composition (AGENTS.md/CLAUDE.md, memory, skills, runtime context).
// `check` is Eval's input gate, as for trials.
export function zdxArgs(bin: string, emptyRoot: string, spec: string, promptFile: string, check?: { resolve: string } | { expect: string }): string[] {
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
    ...(check && "resolve" in check ? ["--eval-resolve", check.resolve] : []),
    ...(check && "expect" in check ? ["--eval-expect", check.expect] : []),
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

  private async prepare(req: Omit<CompletionRequest, "signal" | "expect">, name: string) {
    const promptDir = path.join(req.runDir, "prompts");
    const emptyRoot = path.join(req.runDir, "empty-root");
    await fs.mkdir(promptDir, { recursive: true });
    await fs.mkdir(emptyRoot, { recursive: true });
    const promptFile = path.join(promptDir, name);
    await fs.writeFile(promptFile, req.prompt, { mode: 0o600 });
    return { emptyRoot, promptFile };
  }

  async resolve(req: Omit<CompletionRequest, "signal" | "expect">): Promise<ResolvedInput> {
    const { emptyRoot, promptFile } = await this.prepare(req, "resolve.txt");
    const out = path.join(req.runDir, "resolved.json");
    const proc = Bun.spawn({
      cmd: zdxArgs(this.bin, emptyRoot, modelSpec(req.model, req.thinking), promptFile, { resolve: out }),
      cwd: emptyRoot,
      stdin: this.env.ZDX_EVAL_PROFILE ? 0 : "ignore",
      stdout: "pipe",
      stderr: "pipe",
      env: trialEnv(this.env, req.runDir),
    });
    const [stdout, stderr, code] = await collectChild(proc);
    const resolved = await fs.readFile(out, "utf8").then((text) => JSON.parse(text) as ResolvedInput).catch(() => null);
    if (!resolved || typeof resolved.digest !== "string") {
      throw new Error(`ZDX could not prepare this call. ${runError(code, parseZdxEvents(stdout).errors, stderr)}`);
    }
    return resolved;
  }

  async complete(req: CompletionRequest): Promise<CompletionResult> {
    const { emptyRoot, promptFile } = await this.prepare(req, `step-${String(req.step).padStart(2, "0")}.txt`);

    const started = performance.now();
    let proc;
    try {
      req.signal.throwIfAborted();
      proc = Bun.spawn({
        cmd: zdxArgs(this.bin, emptyRoot, modelSpec(req.model, req.thinking), promptFile, req.expect ? { expect: req.expect } : undefined),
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
      error = runError(code, parsed.errors, stderr);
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
