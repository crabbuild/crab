import { readFileSync } from "node:fs";
import { rm } from "node:fs/promises";
import path from "node:path";
import { checkRelease, downloadRelease, installRelease, installerSuffix } from "../native-shell/updates.mjs";
import { app, ipcMain, type BrowserWindow } from "./host";

export interface UpdateState {
  current: string;
  status: "disabled" | "idle" | "checking" | "current" | "available" | "downloading" | "ready" | "error";
  version?: string;
  percent?: number;
  installer: boolean;
  message?: string;
}

const executable = process.argv[2];
// A child of another AppImage may inherit APPIMAGE. Only replace the
// container whose mount actually owns our launcher.
const appImage = process.env.APPDIR && executable === path.join(process.env.APPDIR, "Crab")
  ? process.env.APPIMAGE : undefined;

export function registerUpdater(window: BrowserWindow) {
  const { version: current, updateKey } = JSON.parse(readFileSync(path.join(app.getAppPath(), "package.json"), "utf8"));
  const suffix = installerSuffix(process.platform, process.arch, appImage);
  const installer = process.platform === "win32" || (process.platform === "linux" && !appImage);
  const enabled = Boolean(updateKey && suffix);
  const controller = new AbortController();
  const { signal } = controller;
  let state: UpdateState = { current, installer, status: enabled ? "idle" : "disabled" };
  let candidate: Awaited<ReturnType<typeof checkRelease>>;
  let file: string | undefined;
  let pending: Promise<void> | undefined;

  function publish(next: Omit<UpdateState, "current" | "installer">) {
    state = { current, installer, ...next };
    window.webContents.send("updater:state", state);
  }

  async function check(manual = false) {
    if (!enabled || signal.aborted || ["checking", "downloading", "ready"].includes(state.status)) return;
    const previous = state;
    publish({ status: "checking" });
    try {
      candidate = await checkRelease(current, suffix, updateKey, signal);
      publish(candidate ? { status: "available", version: candidate.version } : { status: "current" });
    } catch {
      // Offline startup should never interrupt a local repository session.
      if (!manual) publish(previous);
      else publish({ status: "error", message: "Could not check for verified updates. Try again later." });
    }
  }

  async function download() {
    if (signal.aborted || state.status !== "available" || !candidate) return;
    const { version } = candidate;
    const progress = (percent: number) => publish({ status: "downloading", percent, version });
    progress(0);
    try {
      file = await downloadRelease(candidate, app.getPath("userData"), signal, progress);
      publish({ status: "ready", version });
    } catch {
      publish({ status: "error", message: "Could not download and verify the update. Check again to retry." });
    }
  }

  ipcMain.handle("updater:state", () => state);
  ipcMain.handle("updater:check", () => check(true));
  ipcMain.handle("updater:download", () => {
    if (!pending) pending = download().finally(() => { pending = undefined; });
    return pending;
  });
  if (enabled) {
    const first = setTimeout(check, 10_000);
    const interval = setInterval(check, 4 * 60 * 60 * 1000);
    window.once("closed", () => { clearTimeout(first); clearInterval(interval); });
  }
  window.once("closed", () => controller.abort());
  return async (install: boolean) => {
    await pending;
    if (!file || !candidate) {
      if (install) throw new Error("No verified update is ready");
      return 0;
    }
    try {
      return install ? await installRelease(file, candidate.hash, executable, appImage) : 0;
    } finally {
      // A separate system installer can still be reading the download.
      if (!install || !installer) await rm(path.dirname(file), { recursive: true, force: true });
    }
  };
}
