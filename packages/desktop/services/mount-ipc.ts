import { execFile } from "node:child_process";
import { readdir, realpath } from "node:fs/promises";
import { isAbsolute, relative, sep, toNamespacedPath } from "node:path";
import { promisify } from "node:util";
import { ipcMain } from "./host";
import type { Agent } from "./agent";

export type MountCommand =
  | { action: "list" }
  | { action: "mount" | "switch"; mountpoint: string; ref: string }
  | { action: "unmount" | "refresh"; mountpoint: string };

export interface MountEntry {
  mountpoint: string;
  backend?: string;
  ref: string;
  state: string;
  read_only: boolean;
}

const run = promisify(execFile);

export function registerMountIpc(crab: string, agent: () => Promise<Agent>) {
  ipcMain.handle("mount:manage", async (_, repoId: string, command: MountCommand) => {
    const path = (await agent()).worktreePath(repoId);
    if (!path) throw new Error("Open a local repository first.");
    const root = await realpath(path);
    // The bundled CLI owns backend selection, readiness checks, control
    // endpoints and daemon lifetime, including across Desktop restarts.
    const execute = async (...args: string[]) => {
      try {
        return (await run(crab, args, { cwd: root, windowsHide: true, timeout: 120_000 })).stdout;
      } catch (error) {
        if (error instanceof Error && "stderr" in error && typeof error.stderr === "string" && error.stderr.trim()) {
          throw new Error(error.stderr.trim(), { cause: error });
        }
        throw error;
      }
    };
    const list = async () => {
      const all: Array<MountEntry & { source: string }> = JSON.parse(await execute("mount", "list", "--json"));
      return all.filter(item => isAbsolute(item.source) && relative(toNamespacedPath(root), toNamespacedPath(item.source)) === "")
        .map(({ mountpoint, backend, ref, state, read_only }) => ({ mountpoint, backend, ref, state, read_only }));
    };
    if (command.action === "list") return list();
    const point = command.mountpoint;
    // The CLI validates unused NFS drive targets before they exist.
    const drive = process.platform === "win32" && /^[A-Za-z]:[\\/]?$/.test(point);
    if (!drive && !isAbsolute(point)) throw new Error("Choose an absolute path to an empty directory.");
    if ("ref" in command && (!command.ref.trim() || command.ref.startsWith("-"))) throw new Error("Enter a valid branch or ref.");
    if (command.action === "mount") {
      const target = drive ? point : await realpath(point);
      const rel = relative(root, target);
      if (!drive && !isAbsolute(rel) && rel !== ".." && !rel.startsWith(".." + sep)) {
        throw new Error("Choose a folder outside this repository.");
      }
      if (process.platform === "win32" && !drive) throw new Error("Enter an unused drive letter (for example, Z:).");
      if (!drive && (await readdir(target)).length) throw new Error("Choose an empty folder.");
      // Omission resolves symbolic HEAD. An explicit --ref HEAD means
      // refs/heads/HEAD to the CLI's mount helper.
      const revision = command.ref === "HEAD" ? [] : ["--ref", command.ref];
      await execute("mount", "--repo", root, "--mountpoint", target, ...revision, "--read-only", "--no-refresh");
    } else {
      const owned = (await list()).find(entry => entry.mountpoint === point);
      if (!owned?.read_only) throw new Error("Select an active read-only mount of this repository.");
      if (command.action === "unmount") await execute("unmount", "-m", point);
      else if (command.action === "refresh") await execute("mount", "refresh", "-m", point);
      else if (command.action === "switch") {
        if (command.ref === "HEAD") throw new Error("Enter the branch name to switch to.");
        await execute("mount", "switch", "-m", point, "--ref", command.ref);
      }
      else throw new Error("Unknown mount action.");
    }
    return list();
  });
}
