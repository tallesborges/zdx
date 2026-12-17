import { randomBytes } from "node:crypto";
import { fstatSync, lstatSync, statSync, rmSync, renameSync, writeFileSync } from "node:fs";
import { createServer as createControl, type Socket } from "node:net";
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
let browser = "opening";
const instance = randomBytes(16).toString("hex");
// The launcher holds the store lock on stdin. A relative bind also works
// when the absolute store path exceeds the Unix socket path limit.
const controlPath = "../ctl";
const control = createControl(socket => {
  socket.setTimeout(2000, () => socket.destroy());
  socket.on("error", () => socket.destroy());
  socket.write(JSON.stringify({ protocol: 1, instance, pid: process.pid, uptime_secs: Math.floor(process.uptime()),
    busy: server.busy, browser: server.authenticated ? "authenticated" : browser }) + "\n");
  let request = "";
  socket.on("data", chunk => {
    request += chunk.toString();
    if (request.length > 64) return socket.destroy();
    if (!request.includes("\n")) return;
    socket.pause();
    if (stopping || request !== `stop ${instance}\n`) return socket.end("refused\n");
    if (server.busy) return socket.end("busy\n");
    void stop(socket);
  });
});

function listen() {
  const stale = lstatSync(controlPath, { throwIfNoEntry: false });
  if (stale && !stale.isSocket()) throw new Error("Invalid Eval control socket.");
  if (stale) rmSync(controlPath);
  return new Promise<void>((resolve, reject) => {
    control.once("error", reject);
    control.listen(controlPath, () => resolve());
  });
}

async function openBrowser() {
  const mac = process.platform === "darwin";
  const headless = mac ? Boolean(process.env.SSH_CONNECTION) : !process.env.DISPLAY && !process.env.WAYLAND_DISPLAY;
  const manual = "Open ~/.zdx-eval/open.html in a browser on this computer.";
  if (process.argv.includes("--no-open") || process.env.ZDX_NO_BROWSER !== undefined || headless) {
    browser = "manual";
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
    if (await child.exited === 0) {
      browser = "opened";
      return;
    }
  } catch {
    // A desktop opener is optional, even on a machine with a display.
  }
  browser = "failed";
  if (!stopping) console.warn(`Could not open the browser. ${manual}`);
}

async function stop(request?: Socket) {
  if (stopping) return;
  stopping = true;
  // Close admission in the same event-loop turn as the busy check.
  const stopped = server.stop(true);
  if (control.listening) {
    control.close();
    if (lstatSync(controlPath, { throwIfNoEntry: false })?.isSocket()) rmSync(controlPath);
  }
  rmSync(link, { force: true });
  if (request) await new Promise<void>(resolve => {
    request.once("close", resolve);
    request.end("stopping\n", resolve);
  });
  await stopped;
  rmSync(app, { recursive: true, force: true });
  process.exit();
}
for (const signal of ["SIGINT", "SIGTERM", "SIGHUP"] as const) process.once(signal, () => void stop());

if (!(await server.ready)) {
  console.error("Private store recovery failed. Check its permissions before restarting Eval.");
  process.exitCode = 1;
  await stop();
} else if (!stopping) {
  const url = `http://127.0.0.1:${server.port}/#${bootstrap}`;
  writeFileSync("open.html", `<!doctype html><meta name="referrer" content="no-referrer"><title>ZDX Eval</title><script>location.replace("${url}")</script>`, { mode: 0o600, flag: "wx" });
  renameSync("open.html", link);
  try {
    await listen();
  } catch {
    console.error("Cannot open the private Eval control socket. Check the store permissions.");
    process.exitCode = 1;
    await stop();
  }
  console.log(`ZDX Eval on 127.0.0.1:${server.port}. Ctrl+C to stop.`);
  void openBrowser();
}
