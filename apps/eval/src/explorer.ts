import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { collectChild, modelSpec, trialEnv } from "./backend";

export const EXPLORER_EVENT_FILTER = [
  "turn_finished",
  "assistant_completed",
  "tool_input_completed",
  "tool_completed",
  "usage_update",
  "error",
  "provider_retry",
  "notice",
];

// Same role resolution as invoke_subagent: `exec --subagent <role>` renders
// the role's own prompt template and uses the role's tools and background
// setting. Without a thread id the run is not saved (`--no-thread`); with one
// it is saved under that id, which also gives the run its own
// `$ZDX_HOME/artifacts/threads/<id>` artifact folder.
// `--debug-trace <dir>` is a top-level flag and must come before `exec`.
export function nativeExplorerArgs(
  bin: string,
  root: string,
  spec: string,
  promptFile: string,
  traceDir?: string,
  opts: { role?: string; threadId?: string } = {},
): string[] {
  return [
    bin,
    ...(traceDir ? ["--debug-trace", traceDir] : []),
    ...(opts.threadId ? ["--thread", opts.threadId] : ["--no-thread"]),
    "--root",
    root,
    "exec",
    "--subagent",
    opts.role ?? "explorer",
    "-m",
    spec,
    "--filter",
    EXPLORER_EVENT_FILTER.join(","),
    "--prompt-file",
    promptFile,
  ];
}

export interface ToolCallRecord {
  id: string;
  name: string;
  summary: string;
  ok?: boolean;
  outside_root?: boolean;
}

export interface FileReadRecord {
  path: string;
  ranges: string[];
  outside_root?: boolean;
}

export interface FileWriteRecord {
  path: string;
  abs: string;
  tool: string;
  in_artifact_dir: boolean;
}

export interface ExplorerObservation {
  answer: string | null;
  turn_status?: string;
  errors: string[];
  retries: number;
  effort_retries?: string[];
  tokens_in?: number;
  tokens_out?: number;
  ttft_ms?: number;
  served_by: string[];
  tool_counts: Record<string, number>;
  tool_calls: ToolCallRecord[];
  files_read: FileReadRecord[];
  files_written: FileWriteRecord[];
  bash_commands: number;
}

function displayPath(abs: string, root: string | null): { path: string; outside_root: boolean } {
  if (root) {
    const rel = path.relative(root, abs);
    if (rel && !rel.startsWith("..") && !path.isAbsolute(rel)) return { path: rel, outside_root: false };
    if (rel === "") return { path: ".", outside_root: false };
  }
  const home = os.homedir();
  const shown = abs === home || abs.startsWith(home + path.sep) ? `~${abs.slice(home.length)}` : abs;
  return { path: shown, outside_root: true };
}

function resolveToolPath(raw: string, root: string | null): string {
  let p = raw.trim();
  if (p === "~") p = os.homedir();
  else if (p.startsWith("~/")) p = path.join(os.homedir(), p.slice(2));
  if (!path.isAbsolute(p)) p = path.join(root ?? "/", p);
  return path.normalize(p);
}

function clipText(s: string, max = 160): string {
  const one = s.replace(/\s+/g, " ").trim();
  return one.length > max ? `${one.slice(0, max - 1)}…` : one;
}

// Builds per-run facts from the exec event stream. Only what an event shows
// is recorded; anything a tool did without saying so stays unknown.
export class ExplorerEventCollector {
  private root: string | null;
  private artifactDir: string | null;
  private pending = new Map<string, { name: string; input: Record<string, unknown> }>();
  private reads = new Map<string, FileReadRecord>();
  private lastAssistant: string | null = null;
  private sawUsage = false;
  obs: ExplorerObservation = {
    answer: null,
    errors: [],
    retries: 0,
    served_by: [],
    tool_counts: {},
    tool_calls: [],
    files_read: [],
    files_written: [],
    bash_commands: 0,
  };

  constructor(root: string | null, artifactDir: string | null = null) {
    this.root = root;
    this.artifactDir = artifactDir;
  }

  // Returns true when the event changed visible progress.
  handle(ev: Record<string, unknown>): boolean {
    switch (ev.type) {
      case "tool_input_completed": {
        const name = String(ev.name ?? "").toLowerCase();
        const input = ev.input && typeof ev.input === "object" ? (ev.input as Record<string, unknown>) : {};
        this.pending.set(String(ev.id), { name, input });
        this.obs.tool_counts[name] = (this.obs.tool_counts[name] ?? 0) + 1;
        if (name === "bash") this.obs.bash_commands += 1;
        this.obs.tool_calls.push({ id: String(ev.id), name, summary: this.summarize(name, input) });
        return true;
      }
      case "tool_completed": {
        const id = String(ev.id);
        const result = ev.result && typeof ev.result === "object" ? (ev.result as Record<string, unknown>) : {};
        const ok = result.ok === true;
        const call = this.obs.tool_calls.find((c) => c.id === id);
        if (call) call.ok = ok;
        const pending = this.pending.get(id);
        if (pending && ok && pending.name === "read" && typeof pending.input.file_path === "string") {
          const abs = resolveToolPath(pending.input.file_path, this.root);
          const shown = displayPath(abs, this.root);
          const offset = Number(pending.input.offset);
          const limit = Number(pending.input.limit);
          const range = Number.isFinite(offset) || Number.isFinite(limit)
            ? `${Number.isFinite(offset) ? offset : 1}${Number.isFinite(limit) ? `+${limit}` : ""}`
            : "start";
          const rec = this.reads.get(shown.path) ?? { path: shown.path, ranges: [], ...(shown.outside_root ? { outside_root: true } : {}) };
          rec.ranges.push(range);
          this.reads.set(shown.path, rec);
          this.obs.files_read = [...this.reads.values()];
        }
        if (pending && ok && (pending.name === "write" || pending.name === "edit")) {
          // The tool reports the path it actually wrote, after `$VAR` expansion.
          const data = result.data && typeof result.data === "object" ? (result.data as Record<string, unknown>) : {};
          const raw = typeof data.resolved_file_path === "string" ? data.resolved_file_path : typeof pending.input.file_path === "string" ? resolveToolPath(pending.input.file_path, this.root) : null;
          if (raw) {
            const abs = path.normalize(raw);
            const inArtifacts = Boolean(this.artifactDir && (abs === this.artifactDir || abs.startsWith(this.artifactDir + path.sep)));
            const shown = inArtifacts ? `artifacts/${path.relative(this.artifactDir!, abs)}` : displayPath(abs, this.root).path;
            if (!this.obs.files_written.some((w) => w.abs === abs)) {
              this.obs.files_written.push({ path: shown, abs, tool: pending.name, in_artifact_dir: inArtifacts });
            }
          }
        }
        this.pending.delete(id);
        return true;
      }
      case "usage_update": {
        this.sawUsage = true;
        this.obs.tokens_in =
          (this.obs.tokens_in ?? 0) +
          (Number(ev.input_tokens) || 0) +
          (Number(ev.cache_read_input_tokens) || 0) +
          (Number(ev.cache_creation_input_tokens) || 0);
        this.obs.tokens_out = (this.obs.tokens_out ?? 0) + (Number(ev.output_tokens) || 0);
        if (this.obs.ttft_ms === undefined && typeof ev.ttft_ms === "number") this.obs.ttft_ms = ev.ttft_ms;
        if (typeof ev.model === "string" && ev.model) {
          const served = `${ev.provider ? `${String(ev.provider)}:` : ""}${ev.model}`;
          if (!this.obs.served_by.includes(served)) this.obs.served_by.push(served);
        }
        return false;
      }
      case "assistant_completed":
        if (typeof ev.text === "string") this.lastAssistant = ev.text;
        return false;
      case "turn_finished":
        if (typeof ev.final_text === "string" && ev.final_text.trim()) this.obs.answer = ev.final_text;
        if (typeof ev.status === "string") this.obs.turn_status = ev.status;
        return true;
      case "error":
        this.obs.errors.push(clipText(`${String(ev.kind ?? "error")}: ${String(ev.message ?? "")}`, 400));
        return true;
      case "provider_retry":
        this.obs.retries += 1;
        return false;
      case "notice": {
        const retry = String(ev.message ?? "").match(/Retrying once at thinking level "([a-z]+)"/i);
        if (retry) (this.obs.effort_retries ??= []).push(retry[1]);
        return false;
      }
      default:
        return false;
    }
  }

  finish(): ExplorerObservation {
    if (this.obs.answer === null && this.lastAssistant?.trim()) this.obs.answer = this.lastAssistant;
    if (!this.sawUsage) {
      delete this.obs.tokens_in;
      delete this.obs.tokens_out;
    }
    return this.obs;
  }

  private summarize(name: string, input: Record<string, unknown>): string {
    const s = (v: unknown) => (typeof v === "string" ? v : Array.isArray(v) ? v.join(", ") : "");
    if (name === "read" || name === "glob" || name === "grep") {
      const target = s(input.file_path) || s(input.path) || s(input.paths);
      const shown = target ? displayPath(resolveToolPath(target.split(", ")[0], this.root), this.root).path : "";
      const pattern = s(input.pattern);
      return clipText([shown, pattern && `"${pattern}"`].filter(Boolean).join(" "));
    }
    if (name === "bash") return clipText(s(input.command));
    if (name === "web_search") return clipText(s(input.objective) || s(input.search_queries));
    if (name === "fetch_webpage") return clipText(s(input.url));
    if (name === "thread_search") return clipText(s(input.query) || s(input.date));
    if (name === "read_thread") return clipText(s(input.thread_id));
    return clipText(JSON.stringify(input));
  }
}

export interface ExplorerRunRequest {
  model: string;
  thinking?: string;
  prompt: string;
  root: string;
  rootIsEmptyDir: boolean;
  runDir: string;
  traceDir?: string;
  skillDigest?: string;
  role?: string;
  threadId?: string;
  artifactDir?: string;
  signal: AbortSignal;
  onProgress?: (obs: ExplorerObservation) => void;
}

export interface ExplorerRunResult {
  obs: ExplorerObservation;
  durationMs: number;
  exitCode: number | null;
  error?: string;
}

export interface ExplorerBackend {
  readonly id: string;
  version?(): Promise<string>;
  run(req: ExplorerRunRequest): Promise<ExplorerRunResult>;
}

export class NativeExplorerBackend implements ExplorerBackend {
  readonly id = "zdx-native-explorer";
  private bin: string;
  readonly env: Record<string, string | undefined>;

  constructor(opts: { bin?: string; env?: Record<string, string | undefined> } = {}) {
    this.bin = opts.bin ?? process.env.ZDX_BIN!;
    this.env = opts.env ?? process.env;
  }

  async version(): Promise<string> {
    const process = Bun.spawn({ cmd: [this.bin, "--version"], stdout: "pipe", stderr: "ignore", env: this.env });
    const [text, , code] = await collectChild(process);
    return code === 0 ? text.trim() : "unknown";
  }

  async run(req: ExplorerRunRequest): Promise<ExplorerRunResult> {
    await fs.mkdir(req.runDir, { recursive: true, mode: 0o700 });
    const promptFile = path.join(req.runDir, "prompt.txt");
    await fs.writeFile(promptFile, req.prompt, { mode: 0o600 });
    const eventsFile = path.join(req.runDir, "events.jsonl");
    const collector = new ExplorerEventCollector(req.rootIsEmptyDir ? null : req.root, req.artifactDir ?? null);

    const started = performance.now();
    // Capture is only on when this run asked for it, never from an inherited
    // ZDX_DEBUG_TRACE. umask 077 keeps trace files owner-only as zdx writes them.
    const env = trialEnv(this.env, req.runDir);
    if (req.skillDigest) env.ZDX_EVAL_SKILL_SHA256 = req.skillDigest;
    const args = nativeExplorerArgs(this.bin, req.root, modelSpec(req.model, req.thinking), promptFile, req.traceDir, {
      role: req.role,
      threadId: req.threadId,
    });
    let proc;
    try {
      req.signal.throwIfAborted();
      proc = Bun.spawn({
        cmd: ["/bin/sh", "-c", 'umask 077; exec "$@"', "zbench-explorer", ...args],
        cwd: req.root,
        stdin: this.env.ZDX_EVAL_PROFILE ? 0 : "ignore",
        stdout: "pipe",
        stderr: "pipe",
        env,
      });
    } catch (err) {
      return {
        obs: collector.finish(),
        durationMs: 0,
        exitCode: null,
        error: `Could not start zdx: ${err instanceof Error ? err.message : String(err)}`,
      };
    }
    const handleLine = async (line: string) => {
      const trimmed = line.trim();
      if (!trimmed.startsWith("{")) return;
      let ev: Record<string, unknown>;
      try {
        ev = JSON.parse(trimmed);
      } catch {
        return;
      }
      await fs.appendFile(eventsFile, trimmed + "\n", { mode: 0o600 });
      if (collector.handle(ev)) req.onProgress?.(collector.obs);
    };
    const [, stderr, code] = await collectChild(proc, req.signal, async stream => {
      const decoder = new TextDecoder();
      let buffer = "";
      for await (const chunk of stream) {
        buffer += decoder.decode(chunk, { stream: true });
        let nl: number;
        while ((nl = buffer.indexOf("\n")) !== -1) {
          await handleLine(buffer.slice(0, nl));
          buffer = buffer.slice(nl + 1);
        }
      }
      buffer += decoder.decode();
      if (buffer) await handleLine(buffer);
    });
    const durationMs = Math.round(performance.now() - started);
    const obs = collector.finish();

    let error: string | undefined;
    if (req.signal.aborted) error = "Canceled.";
    else if (code !== 0) {
      const last = stderr.replace(/\x1b\[[0-9;]*m/g, "").trim().split("\n").at(-1);
      error = `zdx exited with code ${code}${obs.errors.length ? `: ${obs.errors.at(-1)}` : last ? `: ${last}` : ""}`;
    } else if (!obs.answer) error = obs.errors.at(-1) ?? "Explorer returned no answer.";
    return { obs, durationMs, exitCode: code, error };
  }
}
