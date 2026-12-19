import { EventEmitter } from "node:events";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { BrowserWindow } from "../services/host";
import { registerUpdater, type UpdateState } from "../services/updater";

const { handlers, check, download, install, directory } = vi.hoisted(() => ({
  handlers: new Map<string, () => unknown>(), check: vi.fn(), download: vi.fn(), install: vi.fn(),
  directory: vi.fn(),
}));
vi.mock("../services/host", () => ({
  app: { getAppPath: directory, getPath: directory },
  ipcMain: { handle: (key: string, fn: () => unknown) => handlers.set(key, fn) },
}));
vi.mock("../native-shell/updates.mjs", () => ({
  checkRelease: check, downloadRelease: download, installRelease: install, installerSuffix: () => "mac-arm64.zip",
}));

let root: string;
const invoke = (action: string) => handlers.get("updater:" + action)!();
const state = () => invoke("state") as UpdateState;
function start(updateKey?: string) {
  writeFileSync(path.join(root, "package.json"), JSON.stringify({ version: "2.1.0", updateKey }));
  const window = Object.assign(new EventEmitter(), { webContents: { send: vi.fn() } });
  const finish = registerUpdater(window as unknown as BrowserWindow);
  return { window, finish };
}
beforeEach(() => {
  vi.useFakeTimers();
  root = mkdtempSync(path.join(tmpdir(), "desktop-updater-"));
  directory.mockReturnValue(root);
});
afterEach(() => {
  vi.useRealTimers();
  handlers.clear();
  vi.resetAllMocks();
  rmSync(root, { recursive: true, force: true });
});

it("keeps local builds offline and reports the installed version", async () => {
  start();
  await vi.advanceTimersByTimeAsync(24 * 3600_000);
  await invoke("check");
  expect(state()).toMatchObject({ current: "2.1.0", status: "disabled" });
  expect(check).not.toHaveBeenCalled();
});

it("offers updates after startup and every four hours without downloading", async () => {
  check.mockResolvedValue({ version: "2.2.0" });
  const { window } = start("pinned");
  await vi.advanceTimersByTimeAsync(9999);
  expect(check).not.toHaveBeenCalled();
  await vi.advanceTimersByTimeAsync(1);
  expect(state()).toMatchObject({ status: "available", version: "2.2.0" });
  expect(window.webContents.send).toHaveBeenLastCalledWith("updater:state", state());
  await vi.advanceTimersByTimeAsync(4 * 3600_000);
  expect(check).toHaveBeenCalledTimes(2);
  expect(download).not.toHaveBeenCalled();
  window.emit("closed");
  expect(vi.getTimerCount()).toBe(0);
});

it("keeps offline launches quiet and reports manual failures without upstream details", async () => {
  check.mockRejectedValue(new Error("internal response"));
  start("pinned");
  await vi.advanceTimersByTimeAsync(10_000);
  expect(state().status).toBe("idle");
  await invoke("check");
  expect(state().status).toBe("error");
  expect(state().message).not.toContain("internal response");
});

it.each([true, false])("applies a staged release only on approved shutdown (install = %s)", async approved => {
  const { window, finish } = start("pinned");
  check.mockResolvedValue({ version: "2.2.0", hash: "digest" });
  const file = path.join(mkdtempSync(path.join(root, "download-")), "installer");
  download.mockResolvedValue(file);
  await invoke("check");
  await Promise.all([invoke("download"), invoke("download")]);
  expect(download).toHaveBeenCalledOnce();
  expect(state().status).toBe("ready");
  window.emit("closed");
  await finish(approved);
  expect(install).toHaveBeenCalledTimes(approved ? 1 : 0);
});
