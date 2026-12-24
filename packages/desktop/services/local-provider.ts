/**
 * Local Provider — RepoProvider implementation for repositories on the
 * user's local filesystem.
 *
 * Delegates RPC calls to the local crab-desktop-agent (stdio JSON-RPC),
 * file change monitoring to the shared metadata-worker owner, and file
 * system mutations to `node:fs`. This is the default provider when no
 * SSH prefix is present in the repo_id.
 */

import * as fs from "node:fs";
import * as path from "node:path";
import { shell } from "./host";

import { fullCapabilities, noCapabilities, type CapabilitySet, type RepositoryRuntime } from "./repo-capabilities";
import { GitWorkspace, checkpointReason } from "./git-workspace";
import { Agent } from "./agent";
import { captureFilePublications, writeTextAtomically } from "./file-write";
import { readTextFile } from "./file-read";
import { localFileWatchers } from "./local-file-watcher";
import {
  BaseProvider,
  FsCreateResult,
  FsDeleteResult,
  FsReadResult,
  FsRenameResult,
  FsWriteResult,
} from "./repo-provider";

export class LocalProvider extends BaseProvider {
  private agent: Agent;
  private watchers = new Map<string, Promise<() => Promise<void>>>();
  private readonly onRuntime = (event: RepositoryRuntime) => {
    const nativeSessionId = this.agent.repositorySession(event.repoId);
    void this.capabilities(event.repoId).then(capabilities => {
      if (this.agent.repositorySession(event.repoId) !== nativeSessionId) return;
      this.emit("capabilities-changed", { type: "capabilities-changed", repoId: event.repoId, nativeSessionId, capabilities, error: event.error });
    });
  };

  constructor(agent: Agent) {
    super();
    this.agent = agent;
    agent.on("repository-runtime", this.onRuntime);
  }

  // ── Core RPC dispatch ──────────────────────────────────────────

  async request(method: string, params: Record<string, unknown>): Promise<unknown> {
    const started = Date.now();
    if (/^(workspace_|git_|conflict_|open_local)/.test(method)) console.error(`DIAG service ${method} start`);
    try {
      const value = await this.requestLogged(method, params);
      if (method.startsWith("workspace_") || method.startsWith("git_")) console.error(`DIAG service ${method} ok ${Date.now() - started}ms`);
      return value;
    } catch (error) {
      console.error(`DIAG service ${method} failed ${Date.now() - started}ms ${String(error).slice(0, 400)}`);
      throw error;
    }
  }

  private async requestLogged(method: string, params: Record<string, unknown>): Promise<unknown> {
    const repoId = String(params.repo_id);
    const root = this.agent.worktreePath(repoId);
    const reason = checkpointReason(method, params);
    if (root && (reason || method.startsWith("workspace_") || params.preview)) {
      const session = this.agent.repositorySession(repoId);
      if (!session || (params.native_session_id && params.native_session_id !== session)) throw new Error("Reopen this repository.");
      const git = new GitWorkspace(root);
      switch (method) {
        case "workspace_preview": {
          const kind = params.kind === "publish" || params.kind === "push" ? params.kind : "checkout";
          const preview = await git.preview(kind, String(params.target), String(params.remote ?? "origin"));
          return { ...preview, session };
        }
        case "workspace_checkpoint": return git.checkpoint(params.agent ? "agent" : "manual");
        case "workspace_recovery": return git.checkpoints();
        case "workspace_compare": return git.compare(String(params.ref), params.other ? String(params.other) : undefined);
        case "workspace_restore": {
          await git.restore(String(params.ref), String(params.path));
          this.emit("fs/changed", { type: "fs/changed", repoPath: repoId });
          return { restored: params.path };
        }
      }
      if (params.preview) {
        const { preview, ...payload } = params;
        const expected = preview as { tip: string; base: string; target: string };
        const kind = method === "git_checkout" ? "checkout" : method === "crab_push_structured" ? "publish" : "push";
        const name = kind === "publish" ? "HEAD" : String(params.ref_name ?? params.branch);
        const tips = await git.tips(kind, name, String(params.remote ?? "origin"));
        if (tips.tip !== expected.tip || tips.base !== expected.base || tips.target !== expected.target) throw new Error("The branch moved. Review the preview again.");
        params = payload;
      }
      if (reason) await git.checkpoint(reason, reason === "delete" ? String(params.name) : undefined);
      params = { ...params, native_session_id: session };
    }
    if (method !== "git_status_porcelain" || !root) return this.agent.request(method, params);
    const physical = await fs.promises.realpath(root);
    const snapshot = captureFilePublications(physical);
    let owned: Set<string>;
    let result: { entries: Array<{ path: string; code: string }> };
    try { result = await this.agent.request(method, params) as typeof result; }
    finally { owned = await snapshot.finish(); }
    return { ...result, entries: result.entries.filter(entry => entry.code !== "??" || !owned.has(path.join(physical, entry.path))) };
  }

  nativeSession(repoId: string): string | null { return this.agent.repositorySession(repoId); }

  // ── File Watching ──────────────────────────────────────────────

  async watchStart(repoId: string): Promise<void> {
    let pending = this.watchers.get(repoId);
    if (!pending) {
      const root = this.agent.worktreePath(repoId);
      if (!root) throw new Error("The repository has no physical working tree.");
      pending = localFileWatchers.watch(root, () => this.emit("fs/changed", { type: "fs/changed", repoPath: repoId }));
      this.watchers.set(repoId, pending);
    }
    try { await pending; }
    catch (error) { if (this.watchers.get(repoId) === pending) this.watchers.delete(repoId); throw error; }
  }

  async watchStop(repoId: string): Promise<void> {
    const pending = this.watchers.get(repoId);
    if (!pending) return;
    this.watchers.delete(repoId);
    await (await pending)();
  }

  // ── File System Operations ─────────────────────────────────────

  async fsCreate(
    _repoId: string,
    fullPath: string,
    kind: "file" | "directory",
  ): Promise<FsCreateResult> {
    if (kind === "directory") {
      await fs.promises.mkdir(fullPath, { recursive: true });
    } else {
      const dir = path.dirname(fullPath);
      await fs.promises.mkdir(dir, { recursive: true });
      await fs.promises.writeFile(fullPath, "");
    }
    // Emit fs/changed so views refresh even if the file watcher hasn't
    // fired yet (e.g. directory-only creation on some platforms).
    this.emit("fs/changed", { type: "fs/changed" as const, repoPath: _repoId });
    return { path: fullPath, kind };
  }

  async fsRename(
    _repoId: string,
    oldPath: string,
    newPath: string,
  ): Promise<FsRenameResult> {
    const dir = path.dirname(newPath);
    await fs.promises.mkdir(dir, { recursive: true });
    await fs.promises.rename(oldPath, newPath);
    this.emit("fs/changed", { type: "fs/changed" as const, repoPath: _repoId });
    return { oldPath, newPath };
  }

  async fsDelete(
    _repoId: string,
    fullPath: string,
    useTrash?: boolean,
  ): Promise<FsDeleteResult> {
    const shouldTrash = useTrash ?? true;
    if (shouldTrash) {
      await shell.trashItem(fullPath);
    } else {
      const stat = await fs.promises.stat(fullPath);
      if (stat.isDirectory()) {
        await fs.promises.rm(fullPath, { recursive: true, force: true });
      } else {
        await fs.promises.unlink(fullPath);
      }
    }
    this.emit("fs/changed", { type: "fs/changed" as const, repoPath: _repoId });
    return { deleted: fullPath, trash: shouldTrash };
  }

  async fsWrite(
    _repoId: string,
    fullPath: string,
    content: string,
  ): Promise<FsWriteResult> {
    const written = await writeTextAtomically(fullPath, content);
    return { path: fullPath, written };
  }

  async fsRead(
    _repoId: string,
    fullPath: string,
    maxBytes?: number,
  ): Promise<FsReadResult> {
    return readTextFile(fullPath, maxBytes);
  }

  // ── Capabilities ───────────────────────────────────────────────

  async capabilities(repoId: string): Promise<CapabilitySet> {
    // Direct SDK snapshots have no physical workspace for Node filesystem or
    // CLI mutation services, even while their native readers remain available.
    if (!this.agent.hasWorktree(repoId)) return noCapabilities();
    const available = this.agent.repositorySession(repoId) !== null;
    const caps = available ? fullCapabilities() : noCapabilities();
    // Node filesystem services survive sidecar exit, so editor buffers can
    // still save. Native features wait for this repository's recovered session.
    caps.canEdit = true;
    caps.canWatch = true;
    caps.canMaterialize = available && this.agent.supports("file_open", "file_materialize", "file_close");
    caps.canHydrate = available && this.agent.supports("hydrate", "dehydrate");
    caps.canHydrateSelection = available && this.agent.supports("files_materialize");
    caps.canDehydrateSelection = available && this.agent.supports("files_dehydrate");
    caps.canRestoreSelection = available && this.agent.supports("files_restore") && this.agent.supports("git_status_porcelain");
    // desktop's shell.trashItem works on macOS and Windows but is
    // unreliable on Linux (depends on desktop environment).
    caps.canTrash = process.platform !== "linux";
    return caps;
  }

  // ── Lifecycle ──────────────────────────────────────────────────

  async dispose(): Promise<void> {
    this.agent.removeListener("repository-runtime", this.onRuntime);
    await Promise.all([...this.watchers.keys()].map(repoId => this.watchStop(repoId)));
  }
}
