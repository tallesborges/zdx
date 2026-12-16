import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { collectChild } from "./backend";

export type FolderPickResult = { path: string } | { canceled: true };

export interface FolderPicker {
  pick(defaultLocation?: string): Promise<FolderPickResult>;
}

// AppleScript run with `osascript`. The default location arrives as an
// argument, never inside the script text.
export const CHOOSE_FOLDER_SCRIPT = [
  "on run argv",
  "activate",
  'set promptText to "Choose a workspace folder for ZDX Eval"',
  "if (count of argv) > 0 then",
  "set f to choose folder with prompt promptText default location (POSIX file (item 1 of argv) as alias)",
  "else",
  "set f to choose folder with prompt promptText",
  "end if",
  "return POSIX path of f",
  "end run",
];

export function osascriptArgs(defaultLocation?: string): string[] {
  const args = ["osascript"];
  for (const line of CHOOSE_FOLDER_SCRIPT) args.push("-e", line);
  if (defaultLocation) args.push(defaultLocation);
  return args;
}

export async function existingDefaultLocation(input: unknown): Promise<string | undefined> {
  if (typeof input !== "string" || !input.trim()) return undefined;
  let p = input.trim();
  if (p === "~") p = os.homedir();
  else if (p.startsWith("~/")) p = path.join(os.homedir(), p.slice(2));
  if (!path.isAbsolute(p)) return undefined;
  try {
    const st = await fs.stat(p);
    return st.isDirectory() ? p : undefined;
  } catch {
    return undefined;
  }
}

export class MacFolderPicker implements FolderPicker {
  async pick(defaultLocation?: string): Promise<FolderPickResult> {
    const proc = Bun.spawn({ cmd: osascriptArgs(defaultLocation), stdout: "pipe", stderr: "pipe", stdin: "ignore" });
    const [stdout, stderr, code] = await collectChild(proc);
    if (code !== 0) {
      if (stderr.includes("-128")) return { canceled: true };
      throw new Error(`Folder picker failed: ${stderr.trim().split("\n").at(-1) ?? `exit ${code}`}`);
    }
    const picked = stdout.trim();
    if (!picked) return { canceled: true };
    return { path: picked.length > 1 ? picked.replace(/\/+$/, "") : picked };
  }
}
