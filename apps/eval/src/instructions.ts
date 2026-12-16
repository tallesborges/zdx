import { createHash } from "node:crypto";
import fs from "node:fs/promises";
import path from "node:path";
import { WorkspaceError } from "./workspace";

export function digest(text: string): string {
  return createHash("sha256").update(text).digest("hex");
}

export async function bundledSkill(home: string) {
  const dir = path.join(home, "bundled-skills", "html-artifacts");
  const read = async (file: string) => {
    const target = path.join(dir, file);
    const stat = await fs.lstat(target);
    if (!stat.isFile() || stat.size > 200_000) throw new Error(file);
    return fs.readFile(target, "utf8");
  };
  try {
    const [text, charts, diagrams] = await Promise.all([
      read("SKILL.md"), read("references/charts.md"), read("references/diagrams.md"),
    ]);
    const header = text.match(/^---\r?\n[\s\S]*?\r?\n---\r?\n/)?.[0];
    if (!header || !/^name: html-artifacts\s*$/m.test(header)) throw new Error("Invalid skill");
    const body = text.slice(header.length).trim();
    if (!body) throw new Error("Empty skill");
    return { header, body, charts, diagrams, hash: digest(JSON.stringify([header, body, charts, diagrams])) };
  } catch {
    throw new WorkspaceError("Cannot read bundled html-artifacts and its references. Check the installed ZDX home.");
  }
}

export type HtmlSkill = Awaited<ReturnType<typeof bundledSkill>>;

export function skillText(skill: HtmlSkill, body: string): string {
  return `${skill.header}\n${body.trim()}\n`;
}

export async function stageSkill(root: string, skill: HtmlSkill, text: string) {
  const folder = path.join(root, ".zdx", "skills", "html-artifacts");
  await fs.mkdir(root, { mode: 0o700 });
  await fs.mkdir(path.join(folder, "references"), { mode: 0o700, recursive: true });
  const write = (name: string, content: string) =>
    fs.writeFile(path.join(folder, name), content, { flag: "wx", mode: 0o600 });
  await Promise.all([
    write("SKILL.md", text),
    write("references/charts.md", skill.charts),
    write("references/diagrams.md", skill.diagrams),
  ]);
  return fs.realpath(path.join(folder, "SKILL.md"));
}