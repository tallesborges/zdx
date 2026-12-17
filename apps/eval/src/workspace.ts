import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";

export class WorkspaceError extends Error {
  status: number;
  constructor(message: string, status = 400) {
    super(message);
    this.status = status;
  }
}

function isWithin(child: string, parent: string): boolean {
  return child === parent || child.startsWith(parent + path.sep);
}

function expandHome(input: string): string {
  if (input === "~") return os.homedir();
  if (input.startsWith("~/")) return path.join(os.homedir(), input.slice(2));
  return input;
}

async function safeRealpath(p: string): Promise<string | null> {
  try {
    return await fs.realpath(p);
  } catch {
    return null;
  }
}

export interface ProtectedRoots {
  dataDir: string;
  zdxHome?: string;
  legacyDir?: string;
}

export async function resolveWorkspaceRoot(input: string, protectedRoots: ProtectedRoots): Promise<string> {
  const trimmed = input.trim();
  if (!trimmed) throw new WorkspaceError("Workspace path is empty.");
  const expanded = expandHome(trimmed);
  if (!path.isAbsolute(expanded)) {
    throw new WorkspaceError("Use an absolute folder path (or one starting with ~/).");
  }
  const real = await safeRealpath(expanded);
  if (!real) throw new WorkspaceError("Folder not found.");
  const stat = await fs.stat(real);
  if (!stat.isDirectory()) throw new WorkspaceError("Path is not a folder.");

  const home = (await safeRealpath(os.homedir())) ?? os.homedir();
  if (real === path.parse(real).root) throw new WorkspaceError("Refusing the filesystem root.");
  if (isWithin(home, real)) throw new WorkspaceError("Refusing your home folder or a folder that contains it.");

  const blocked: string[] = [
    "/etc",
    "/private/etc",
    "/System",
    "/usr",
    "/bin",
    "/sbin",
    path.join(home, ".ssh"),
    path.join(home, ".gnupg"),
    path.join(home, ".aws"),
    path.join(home, ".config"),
    path.join(home, "Library"),
  ];
  for (const candidate of [protectedRoots.dataDir, protectedRoots.zdxHome, protectedRoots.legacyDir].filter(Boolean) as string[]) {
    blocked.push((await safeRealpath(expandHome(candidate))) ?? path.resolve(expandHome(candidate)));
  }
  for (const b of blocked) {
    if (isWithin(real, b) || isWithin(b, real)) {
      throw new WorkspaceError(`Refusing a protected folder (${b}).`);
    }
  }
  return real;
}
