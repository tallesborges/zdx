import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import type { FileWriteRecord } from "./explorer";

export const ARTIFACT_LIMITS = {
  maxHtmlBytes: 5 * 1024 * 1024,
  maxHtmlFiles: 20,
  maxDepth: 3,
};

export type ArtifactStatus = "captured" | "ambiguous" | "missing" | "outside" | "no-folder";

export interface ArtifactRecord {
  status: ArtifactStatus;
  primary?: string;
  html_files: Array<{ name: string; bytes: number; copied: boolean; mtime?: number }>;
  other_files: number;
  source_dir: string;
  html_written_outside?: string[];
  note?: string;
}

export function zdxHomeDir(env: Record<string, string | undefined> = process.env): string {
  return env.ZDX_HOME?.trim() ? path.resolve(env.ZDX_HOME) : path.join(os.homedir(), ".zdx");
}

// Same rule as zdx `artifact_dir_for_thread`: `$ZDX_HOME/artifacts/threads/<id>`.
export async function threadArtifactDir(threadId: string, env?: Record<string, string | undefined>): Promise<string> {
  const home = zdxHomeDir(env);
  const real = await fs.realpath(home).catch(() => home);
  return path.join(real, "artifacts", "threads", threadId);
}

function shown(p: string): string {
  const home = os.homedir();
  return p === home || p.startsWith(home + path.sep) ? `~${p.slice(home.length)}` : p;
}

async function walk(dir: string, base: string, depth: number, out: Array<{ rel: string; abs: string; size: number; mtime: number }>) {
  if (depth > ARTIFACT_LIMITS.maxDepth) return;
  let entries;
  try {
    entries = await fs.readdir(dir, { withFileTypes: true });
  } catch {
    return;
  }
  for (const e of entries) {
    const abs = path.join(dir, e.name);
    const st = await fs.lstat(abs).catch(() => null);
    if (!st || st.isSymbolicLink()) continue;
    if (st.isDirectory()) await walk(abs, base, depth + 1, out);
    else if (st.isFile()) out.push({ rel: path.relative(base, abs), abs, size: st.size, mtime: st.mtimeMs });
  }
}

function isHtml(name: string): boolean {
  return /\.html?$/i.test(name);
}

// Copies the HTML pages a run left in its own artifact folder into the case.
// Only regular files inside that folder are read (no symlinks); nothing in a
// page is executed here.
export async function collectHtmlArtifacts(opts: {
  artifactDir: string;
  destDir: string;
  answer: string | null;
  written: FileWriteRecord[];
}): Promise<ArtifactRecord> {
  const outsideHtml = opts.written.filter((w) => !w.in_artifact_dir && isHtml(w.abs)).map((w) => shown(w.abs));
  const exists = await fs.stat(opts.artifactDir).then((s) => s.isDirectory()).catch(() => false);
  const base: ArtifactRecord = {
    status: "no-folder",
    html_files: [],
    other_files: 0,
    source_dir: shown(opts.artifactDir),
    ...(outsideHtml.length ? { html_written_outside: outsideHtml } : {}),
  };
  if (!exists) return { ...base, status: outsideHtml.length ? "outside" : "no-folder" };

  const files: Array<{ rel: string; abs: string; size: number; mtime: number }> = [];
  await walk(opts.artifactDir, opts.artifactDir, 0, files);
  const html = files.filter((f) => isHtml(f.rel)).sort((a, b) => a.rel.localeCompare(b.rel));
  const record: ArtifactRecord = { ...base, status: "missing", other_files: files.length - html.length };

  await fs.mkdir(opts.destDir, { recursive: true, mode: 0o700 });
  for (const f of html.slice(0, ARTIFACT_LIMITS.maxHtmlFiles)) {
    const copied = f.size <= ARTIFACT_LIMITS.maxHtmlBytes;
    if (copied) {
      const dest = path.join(opts.destDir, f.rel);
      await fs.mkdir(path.dirname(dest), { recursive: true, mode: 0o700 });
      await fs.copyFile(f.abs, dest);
      await fs.chmod(dest, 0o600);
    }
    record.html_files.push({ name: f.rel, bytes: f.size, copied, mtime: f.mtime });
  }

  const usable = record.html_files.filter((f) => f.copied);
  if (!usable.length) {
    record.status = outsideHtml.length ? "outside" : "missing";
    if (record.html_files.length) record.note = "HTML file too large to copy.";
    return record;
  }
  if (usable.length === 1) {
    record.status = "captured";
    record.primary = usable[0].name;
    return record;
  }
  // Several pages: use the one the answer names, if exactly one is named.
  const answer = opts.answer ?? "";
  const named = usable.filter((f) => answer.includes(path.join(opts.artifactDir, f.name)) || answer.includes(`/${f.name}`));
  if (named.length === 1) {
    record.status = "captured";
    record.primary = named[0].name;
    record.note = `${usable.length} HTML files; showing the one the answer names.`;
  } else {
    record.status = "ambiguous";
    record.primary = [...usable].sort((a, b) => (b.mtime ?? 0) - (a.mtime ?? 0))[0].name;
    record.note = `${usable.length} HTML files and the answer does not name exactly one; showing the newest, ${record.primary}.`;
  }
  return record;
}
