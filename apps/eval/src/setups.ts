import { randomBytes } from "node:crypto";
import fs from "node:fs/promises";
import path from "node:path";
import { WorkspaceError } from "./workspace";

// Saved setups: a frozen task plus its configurations, kept owner-only in
// the private store (`<store>/setups/<id>/setup.json`). A setup is a
// starting point: loading one never runs anything.
export interface SetupRecord {
  id: string;
  title: string;
  created_at: string;
  updated_at: string;
  task: Record<string, unknown>;
  configurations: Array<Record<string, unknown>>;
  root?: string | null;
  repeats?: number;
  blind?: boolean;
  include_original?: boolean;
  // HTML instruction mode: the per-setup instructions are in the
  // configurations; this is the baseline they were written against.
  html?: { skill_hash: string; skill_case?: string } | null;
  // The task as first imported, so later edits are told apart from the
  // replayed input.
  source_task?: Record<string, unknown>;
}

const MAX_SETUP_BYTES = 8 * 1024 * 1024;

export class SetupStore {
  private dir: string;

  constructor(dataDir: string) {
    this.dir = path.join(path.resolve(dataDir), "setups");
  }

  private async ensure() {
    await fs.mkdir(this.dir, { recursive: true, mode: 0o700 });
    const stat = await fs.lstat(this.dir);
    if (!stat.isDirectory() || stat.uid !== process.getuid!()) throw new WorkspaceError("Invalid setup store.", 500);
  }

  private file(id: string): string {
    if (!/^[a-f0-9]{32}$/.test(id)) throw new WorkspaceError("Setup not found.", 404);
    return path.join(this.dir, id, "setup.json");
  }

  async list() {
    await this.ensure();
    const out: Array<{ id: string; title: string; preset: string; fidelity: string; updated_at: string; source: string }> = [];
    for (const name of await fs.readdir(this.dir)) {
      if (!/^[a-f0-9]{32}$/.test(name)) continue;
      try {
        const record = await this.read(name);
        const task = record.task as { preset?: string; source?: { fidelity?: string; kind?: string } };
        out.push({
          id: record.id,
          title: record.title,
          preset: String(task.preset ?? "custom"),
          fidelity: String(task.source?.fidelity ?? "new"),
          source: String(task.source?.kind ?? "manual"),
          updated_at: record.updated_at,
        });
      } catch {
        // A broken setup is skipped; the others stay usable.
      }
    }
    return out.sort((a, b) => b.updated_at.localeCompare(a.updated_at));
  }

  async read(id: string): Promise<SetupRecord> {
    const file = this.file(id);
    const stat = await fs.lstat(file).catch(() => null);
    if (!stat?.isFile() || stat.uid !== process.getuid!()) throw new WorkspaceError("Setup not found.", 404);
    return JSON.parse(await fs.readFile(file, "utf8"));
  }

  async save(input: Omit<SetupRecord, "id" | "created_at" | "updated_at"> & { id?: string }): Promise<SetupRecord> {
    await this.ensure();
    const now = new Date().toISOString();
    let record: SetupRecord;
    if (input.id) {
      const previous = await this.read(input.id);
      record = { ...previous, ...input, id: previous.id, created_at: previous.created_at, source_task: previous.source_task, updated_at: now };
    } else {
      record = { ...input, id: randomBytes(16).toString("hex"), created_at: now, updated_at: now };
    }
    record.title = String(record.title ?? "").trim().slice(0, 80) || "Untitled setup";
    const body = JSON.stringify(record, null, 2) + "\n";
    if (body.length > MAX_SETUP_BYTES) throw new WorkspaceError("This setup is too large to save.");
    const dir = path.dirname(this.file(record.id));
    await fs.mkdir(dir, { recursive: true, mode: 0o700 });
    const tmp = path.join(dir, `.setup.${randomBytes(6).toString("hex")}`);
    await fs.writeFile(tmp, body, { mode: 0o600, flag: "wx" });
    await fs.rename(tmp, path.join(dir, "setup.json"));
    return record;
  }

  async remove(id: string) {
    const file = this.file(id);
    await this.read(id);
    await fs.rm(path.dirname(file), { recursive: true, force: true });
  }
}
