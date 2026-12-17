import { randomBytes } from "node:crypto";
import { fstatSync, statSync, rmSync, renameSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { createServer } from "./server";

process.umask(0o077);
const app = path.dirname(import.meta.dir);
const dataDir = path.dirname(app);
const lock = fstatSync(0);
const root = statSync(dataDir);
if (!lock.isDirectory() || lock.dev !== root.dev || lock.ino !== root.ino ||
    !path.basename(app).startsWith(".app-") || app !== process.env.ZDX_HOME ||
    !process.env.ZDX_BIN || !process.env.ZDX_EVAL_PROFILE) {
  throw new Error("Start with zdx eval.");
}

const link = path.join(dataDir, "open.html");
const bootstrap = randomBytes(32).toString("hex");
const server = createServer({ dataDir, port: Number(process.argv[2]), bootstrap,
  legacyDir: path.join(os.homedir(), ".zbench") });
let stopping = false;

async function openBrowser() {
  const mac = process.platform === "darwin";
  const headless = mac ? Boolean(process.env.SSH_CONNECTION) : !process.env.DISPLAY && !process.env.WAYLAND_DISPLAY;
  const manual = "Open ~/.zdx-eval/open.html in a browser on this computer.";
  if (process.argv.includes("--no-open") || process.env.ZDX_NO_BROWSER !== undefined || headless) {
    console.log(manual);
    return;
  }
  // Pass only the local file path, never the fragment, provider keys or store lock.
  const env: Record<string, string> = {};
  for (const key of ["HOME", "PATH", "USER", "LANG", "TMPDIR", "DISPLAY", "WAYLAND_DISPLAY", "XAUTHORITY",
    "XDG_RUNTIME_DIR", "XDG_CURRENT_DESKTOP", "XDG_DATA_DIRS", "XDG_DATA_HOME", "XDG_CONFIG_HOME", "DBUS_SESSION_BUS_ADDRESS"]) {
    if (process.env[key]) env[key] = process.env[key]!;
  }
  try {
    const child = Bun.spawn({ cmd: [mac ? "open" : "xdg-open", link], env,
      cwd: os.homedir(), stdin: "ignore", stdout: "ignore", stderr: "ignore" });
    if (await child.exited === 0) return;
  } catch {
    // A desktop opener is optional, even on a machine with a display.
  }
  if (!stopping) console.warn(`Could not open the browser. ${manual}`);
}

async function stop() {
  if (stopping) return;
  stopping = true;
  rmSync(link, { force: true });
  await server.stop(true);
  rmSync(app, { recursive: true, force: true });
  process.exit();
}
process.once("SIGINT", stop);
process.once("SIGTERM", stop);
process.once("SIGHUP", stop);

if (!(await server.ready)) {
  console.error("Private store recovery failed. Check its permissions before restarting Eval.");
  process.exitCode = 1;
  await stop();
} else if (!stopping) {
  const url = `http://127.0.0.1:${server.port}/#${bootstrap}`;
  writeFileSync("open.html", `<!doctype html><meta name="referrer" content="no-referrer"><title>ZDX Eval</title><script>location.replace("${url}")</script>`, { mode: 0o600, flag: "wx" });
  renameSync("open.html", link);
  console.log(`ZDX Eval on 127.0.0.1:${server.port}. Ctrl+C to stop.`);
  void openBrowser();
}
