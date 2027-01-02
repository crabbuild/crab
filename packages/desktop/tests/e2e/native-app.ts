import { webkit, type BrowserType } from "@playwright/test";
import { fork } from "node:child_process";
import { once } from "node:events";
import { copyFileSync, existsSync, mkdirSync } from "node:fs";
import path from "node:path";
import { createInterface } from "node:readline";

const desktop = path.resolve(__dirname, "../..");
const fixture = path.join(desktop, "tests/fixtures/terminal-recovery");

export function nativeExecutable() {
  if (process.env.CRAB_PACKAGED_APP !== undefined) return process.env.CRAB_PACKAGED_APP;
  const os = process.platform;
  if (os !== "darwin" && os !== "linux" && os !== "win32") throw new Error(`Unsupported desktop platform: ${os}`);
  const platform = { darwin: "mac", linux: "linux", win32: "win" }[os];
  const file = platform === "mac" ? "Crab.app/Contents/MacOS/Crab" : platform === "win" ? "Crab.exe" : "Crab";
  return path.join(desktop, "release/native-shell", platform + "-" + process.arch, file);
}

export async function buildTerminalFixture(root: string) {
  const { build } = await import("vite");
  const outDir = path.join(root, "ui");
  await build({ root: fixture, configFile: path.join(desktop, "vite.config.ts"), publicDir: false,
    logLevel: "error", build: { outDir, emptyOutDir: true }, define: { FIXTURE_ROOT: JSON.stringify(root) } });
  copyFileSync(path.join(desktop, "dist-services/bridge.js"), path.join(outDir, "bridge.js"));
}

type Host = typeof import("../../services/host");
// service-test.cjs exposes the registered callbacks only to the test process.
type TestHost = Host & { registrations: Map<string, Parameters<Host["ipcMain"]["handle"]>[1]> };

type Options = { executablePath: string; args?: string[]; env?: NodeJS.ProcessEnv; fixtureRoot?: string; browserType?: BrowserType };
async function launch({ executablePath, args = [], env = process.env, fixtureRoot, browserType = webkit }: Options) {
  const profile = fixtureRoot ? path.join(fixtureRoot, "profile") : args.find(a => a.startsWith("--user-data-dir="))?.slice(16);
  if (!profile) throw new Error("An isolated user-data directory is required");
  mkdirSync(profile, { recursive: true });
  const resources = fixtureRoot ? desktop : path.resolve(path.dirname(executablePath), process.platform === "darwin" ? "../Resources" : "resources");
  const main = fixtureRoot ? path.join(fixture, "main.cjs") : path.join(resources, "dist-services/main.cjs");
  if (!existsSync(main)) throw new Error("Build Crab Desktop before running integration tests");
  const browser = await browserType.launch();
  const page = await browser.newPage({ viewport: { width: 1280, height: 820 } });
  if (fixtureRoot) await page.addInitScript(() => {
    // Ghostty rasterizes glyphs on an offscreen canvas. Observe the font
    // accepted by WebKit when painting, including rejected CSS declarations.
    const seen = new Set<string>();
    const paint = CanvasRenderingContext2D.prototype.fillText;
    CanvasRenderingContext2D.prototype.fillText = function (...args) {
      if (!seen.has(this.font)) { seen.add(this.font); performance.mark("glyph:" + this.font); }
      return paint.apply(this, args);
    };
  });
  const child = fork(main, [executablePath, profile, ...args], {
    execPath: fixtureRoot ? process.execPath : path.join(resources, process.platform === "win32" ? "node.exe" : "node"),
    execArgv: ["--require", path.join(__dirname, "service-test.cjs")],
    cwd: resources, env, stdio: ["pipe", "pipe", "pipe", "ipc"],
  });
  child.stderr!.pipe(process.stderr);
  const exit = once(child, "exit").then(() => browser.close());
  const lines = createInterface({ input: child.stdout! });
  try {
    const [url] = await Promise.race([once(lines, "line"), exit.then(() => { throw new Error("Service exited during launch"); })]);
    if (!url.startsWith("http://127.0.0.1:")) throw new Error("Invalid service startup response");
    await page.goto(url);
  } catch (error) {
    child.kill();
    await browser.close();
    throw error;
  }
  // Native quit asks the renderer to flush the session and report unsaved
  // edits before the host tears down the service.
  const requestClose = () => page.evaluate(() => new Promise<string>(resolve => {
    // A repository refresh can publish the command catalog during shutdown.
    const postMessage = (message: string) => { if (!message.startsWith("catalog:")) resolve(message); };
    Object.defineProperty(window, "nsh", { value: { postMessage }, configurable: true });
    window.dispatchEvent(new Event("crab:close-request"));
  }));
  let sequence = 0;
  return {
    requestClose,
    process: () => child,
    firstWindow: async () => page,
    windows: () => page.isClosed() ? [] : [page],
    waitForEvent: (_event: "close") => exit,
    evaluate<T, A>(fn: (host: TestHost, arg: A) => T, arg?: A) {
      const id = ++sequence;
      return new Promise<Awaited<T>>((resolve, reject) => {
        const closed = () => { clear(); reject(new Error("Service exited")); };
        const receive = (reply: { id: number; error?: string; value: Awaited<T> }) => {
          if (reply.id !== id) return;
          clear();
          if (reply.error) reject(new Error(reply.error));
          else resolve(reply.value);
        };
        const clear = () => { child.off("exit", closed); child.off("message", receive); };
        child.on("message", receive).once("exit", closed);
        child.send({ id, source: String(fn), arg });
      });
    },
    async close({ persist = false } = {}) {
      try {
        if (page.isClosed()) return;
        if (persist) {
          const action = await requestClose();
          if (action !== "close") throw new Error(`Unexpected native close response: ${action}`);
        }
        await page.close({ runBeforeUnload: !persist });
      } finally {
        child.stdin!.end();
        const kill = setTimeout(() => child.kill("SIGKILL"), 15000);
        try { await exit; } finally { clearTimeout(kill); }
      }
    },
  };
}

export const desktopApp = { launch };
export type NativeApplication = Awaited<ReturnType<typeof launch>>;
