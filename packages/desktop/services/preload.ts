import type { DeployProgress } from "./ssh-deployer";
import type { KnownHost } from "./ssh-known-hosts";
import { ipcRenderer } from "../native-shell/bridge.js";
import type { RpcReply } from "./rpc-transport";

type Listener = (event: { method: string; params: unknown }) => void;

const listeners = new Set<Listener>();
ipcRenderer.on("crab:event", (_e: unknown, payload: { method: string; params: unknown }) => {
  for (const l of listeners) l(payload);
});

const api = {
  async detach(view: { title: string }) {
    if (!window.nsh) throw new Error("Native windows are unavailable.");
    const settings = Object.fromEntries(Object.entries(localStorage).filter(([key]) => key === "crab.settings.v1" || key === "crab.termScheme"));
    const key = await ipcRenderer.invoke("native:detach", view, settings);
    window.nsh.postMessage("detach:" + JSON.stringify([key, view.title]));
  },
  paneReady: () => ipcRenderer.invoke("native:ready"),
  rpc: async (method: string, params: unknown): Promise<unknown> => {
    const reply: RpcReply<unknown> = await ipcRenderer.invoke("crab:rpc", method, params);
    // Promise rejection with a plain value preserves code/data through the
    // context bridge; throwing an Error here would discard custom properties.
    if (!reply.ok) return Promise.reject(reply.error);
    return reply.value;
  },
  pickRepoDirectory: () => ipcRenderer.invoke("crab:dialog-open-repo"),
  updater: {
    state: () => ipcRenderer.invoke("updater:state"),
    check: () => ipcRenderer.invoke("updater:check"),
    download: () => ipcRenderer.invoke("updater:download"),
    onState: (show: (state: import("./updater").UpdateState) => void) => {
      const handler = (_event: unknown, state: import("./updater").UpdateState) => show(state);
      ipcRenderer.on("updater:state", handler);
      return () => ipcRenderer.removeListener("updater:state", handler);
    },
  },
  server: {
    command: (command: import("./crab-server").ServerCommand | null) => ipcRenderer.invoke("server:command", command),
    onCode: (show: (code: string) => void) => {
      const handler = (_event: unknown, code: string) => show(code);
      ipcRenderer.on("server:code", handler);
      return () => ipcRenderer.removeListener("server:code", handler);
    },
  },
  pickCloneDestination: () => ipcRenderer.invoke("crab:dialog-select-destination"),
  pickWorktreePath: () => ipcRenderer.invoke("crab:dialog-pick-worktree-path"),
  pickJsonFile: (title?: string) => ipcRenderer.invoke("crab:dialog-pick-json-file", title),
  updateMainSettings: (u: Record<string, unknown>) =>
    ipcRenderer.invoke("crab:main-settings-update", u),
  getNoTelemetryFlag: () => ipcRenderer.invoke("crab:no-telemetry-flag") as Promise<boolean>,
  openLogsFolder: () => ipcRenderer.invoke("crab:open-logs-folder"),
  // File system operations
  fsReveal: async (fullPath: string) => window.nsh?.postMessage("reveal:" + fullPath),
  // Overloaded: fsCreate(fullPath, kind) or fsCreate(repoId, fullPath, kind)
  fsCreate: (...args: [string, "file" | "directory"] | [string, string, "file" | "directory"]) => {
    if (args.length === 3) {
      // New overload: (repoId, fullPath, kind)
      return ipcRenderer.invoke("crab:fs-create", args[0], args[1], args[2]);
    }
    // Legacy: (fullPath, kind)
    return ipcRenderer.invoke("crab:fs-create", args[0], args[1]);
  },
  // Overloaded: fsRename(oldPath, newPath) or fsRename(repoId, oldPath, newPath)
  fsRename: (...args: [string, string] | [string, string, string]) => {
    if (args.length === 3) {
      // New overload: (repoId, oldPath, newPath)
      return ipcRenderer.invoke("crab:fs-rename", args[0], args[1], args[2]);
    }
    // Legacy: (oldPath, newPath)
    return ipcRenderer.invoke("crab:fs-rename", args[0], args[1]);
  },
  // Overloaded: fsDelete(fullPath, useTrash?) or fsDelete(repoId, fullPath, useTrash?)
  fsDelete: (...args: [string, boolean?] | [string, string, boolean?]) => {
    if (args.length >= 2 && typeof args[1] === "string") {
      // New overload: (repoId, fullPath, useTrash?)
      const useTrash = (args as [string, string, boolean?])[2] ?? true;
      return ipcRenderer.invoke("crab:fs-delete", args[0], args[1], useTrash);
    }
    // Legacy: (fullPath, useTrash?)
    const useTrash = (args as [string, boolean?])[1] ?? true;
    return ipcRenderer.invoke("crab:fs-delete", args[0], useTrash);
  },
  fsOpenExternal: (fullPath: string) =>
    ipcRenderer.invoke("crab:fs-open-external", fullPath),
  fsWriteFile: (repoId: string, fullPath: string, content: string, nativeSessionId: string | null) =>
    ipcRenderer.invoke("crab:fs-write-file", repoId, fullPath, content, nativeSessionId),
  fsReadFile: (...args: [string, string, number | undefined, string | null]) =>
    ipcRenderer.invoke("crab:fs-read-file", ...args) as Promise<{ exists: boolean; content: string | null }>,
  // File system watcher
  fsWatchStart: (repoPath: string) =>
    ipcRenderer.invoke("crab:fs-watch-start", repoPath) as Promise<{ watching: boolean; path: string }>,
  fsWatchStop: (repoPath: string) =>
    ipcRenderer.invoke("crab:fs-watch-stop", repoPath) as Promise<{ watching: boolean; path: string }>,
  // Repo capabilities
  getCapabilities: (repoId: string) =>
    ipcRenderer.invoke("crab:repo-get-capabilities", repoId) as Promise<{
      canEdit: boolean;
      canWatch: boolean;
      canStageHunks: boolean;
      canWorktree: boolean;
      canForge: boolean;
      canHydrate: boolean;
      canHydrateSelection?: boolean;
      canDehydrateSelection?: boolean;
      canRestoreSelection?: boolean;
      canSearch: boolean;
      canExec: boolean;
      canTrash: boolean;
    }>,
  // Terminal
  //
  // New object-based API:
  //   termSpawn({ cwd, sessionType?, shell?, env?, startupCommand? })
  //   → Promise<{ id: string; resolvedSessionType: "daemon" | "in-process" }>
  //
  // Legacy positional shim (kept until all call sites migrate):
  //   termSpawn(cwd, shell?, extraEnv?, startupCommand?)
  //   → same return type
  termChecks: (cwd: string, entry?: unknown) => ipcRenderer.invoke("crab:term-checks", cwd, entry),
  termRunHistory: (key: string) => ipcRenderer.invoke("crab:term-restore-state", key, true),
  termWorktrees: (id: string) => ipcRenderer.invoke("crab:term-worktrees", id),
  termStorage: (id: string, file: string) => ipcRenderer.invoke("crab:term-storage", id, file),
  termAttachments: (id: string, contents: string) => ipcRenderer.invoke("crab:term-attachments", id, contents),
  termPatch: (id: string, selection: unknown, apply?: unknown) => ipcRenderer.invoke("crab:term-patch", id, selection, apply),
  termIntegration: (id: string, target: string, source: string, pick: boolean) => ipcRenderer.invoke("crab:term-integration", id, target, source, pick),
  termLiveChanges: (id: string, base?: string) => ipcRenderer.invoke("crab:term-live-changes", id, base),
  termReview: (id: string, base?: string, head?: string) => ipcRenderer.invoke("crab:term-review", id, base, head),
  termAgentMessage: (id: string, owner: string, text?: string, questionId?: string) => ipcRenderer.invoke("crab:term-agent-message", id, owner, text, questionId),
  termAgentAck: (id: string, owner: string) => ipcRenderer.invoke("crab:term-agent-ack", id, owner),
  // JSON transport encodes an undefined array entry as null, which means delete.
  termChatHistory: (key: unknown, turns?: unknown) => ipcRenderer.invoke("crab:term-chat-history", { key, turns }),
  termAgentResult: (id: string, owner: string, attach = false) => ipcRenderer.invoke("crab:term-agent-result", id, owner, attach),
  termAcpCatalog: (agent: string, model?: string) => ipcRenderer.invoke("crab:term-acp-catalog", agent, model),
  termAgentModels: (agent: string) => ipcRenderer.invoke("crab:term-agent-models", agent),
  termAgentCheck: (agent: string, model?: string) => ipcRenderer.invoke("crab:term-agent-check", agent, model),
  termAgentSteer: (id: string, owner: string, text: string, delivery?: import("./acp-chat").AcpDelivery) => ipcRenderer.invoke("crab:term-agent-steer", id, owner, text, delivery),
  termAgentList: () => ipcRenderer.invoke("crab:term-agent-list"),
  termAgentCommand: (type: string, args: string[]) => ipcRenderer.invoke("crab:term-agent-command", type, args),
  termSpawn: (
    cwdOrOpts:
      | string
      | {
          cwd: string;
          helper?: import("./terminal-agent-command").TerminalHelperCommand;
          ownerPath?: string;
          sessionType?: "daemon" | "in-process";
          shell?: string;
          env?: Record<string, string>;
          startupCommand?: string;
        },
    shell?: string,
    extraEnv?: Record<string, string>,
    startupCommand?: string,
  ): Promise<{ id: string; resolvedSessionType: "daemon" | "in-process" }> => {
    const payload = typeof cwdOrOpts === "string"
      ? { cwd: cwdOrOpts, shell, env: extraEnv, startupCommand }
      : cwdOrOpts;
    return ipcRenderer.invoke("crab:term-spawn", payload).then(result => {
      if (result?.ok === false) throw new Error(result.message);
      return result;
    });
  },
  termWrite: (id: string, data: string) => ipcRenderer.invoke("crab:term-write", id, data),
  termResize: (id: string, cols: number, rows: number) => ipcRenderer.invoke("crab:term-resize", id, cols, rows),
  termKill: (id: string) => ipcRenderer.invoke("crab:term-kill", id),
  termListShells: () => ipcRenderer.invoke("crab:term-list-shells") as Promise<string[]>,
  termPoolHint: (cwd: string) => ipcRenderer.invoke("crab:term-pool-hint", cwd),
  termSaveState: (state: { persistenceKey: string; layout: unknown; scrollbackData: Record<string, string> }) =>
    ipcRenderer.invoke("crab:term-save-state", state) as Promise<{ success: boolean; error?: string }>,
  termRestoreState: (persistenceKey: string) =>
    ipcRenderer.invoke("crab:term-restore-state", persistenceKey) as Promise<{ layout: unknown | null; scrollbackData: Record<string, string> }>,
  termNotify: (req: { terminalId: string; title: string; body: string }) =>
    window.nsh?.postMessage("notify:" + JSON.stringify([req.terminalId, req.title, req.body])),
  termLogPath: (sessionId: string) =>
    ipcRenderer.invoke("crab:term-log-path", sessionId) as Promise<{ path: string; exists: boolean; sizeBytes: number }>,
  termLogRead: (sessionId: string) =>
    ipcRenderer.invoke("crab:term-log-read", sessionId) as Promise<{ content: string | null; error: string | null }>,
  termLogList: () =>
    ipcRenderer.invoke("crab:term-log-list") as Promise<Array<{ sessionId: string; path: string; sizeBytes: number; mtimeMs: number }>>,
  termClearSession: (sessionId: string, persistenceKey: string) =>
    ipcRenderer.invoke("crab:term-clear-session", sessionId, persistenceKey) as Promise<{ success: boolean }>,
  termListDaemonSessions: (repoPath: string) =>
    ipcRenderer.invoke("crab:term-list-daemon-sessions", { repoPath }) as Promise<Array<{
      id: string;
      daemonSessionId: string;
      state: string;
      shellState?: string;
      isAlive: boolean;
      pid: number | null;
      initialCwd?: string | null;
      cwd: string | null;
      cols: number;
      rows: number;
      createdAt: number;
      lastDataAt: number;
    }>>,
  termAttachDaemonSession: (daemonSessionId: string, repoPath: string) =>
    ipcRenderer.invoke("crab:term-attach-daemon-session", { daemonSessionId, repoPath }) as Promise<{
      id: string;
      daemonSessionId: string;
      snapshot: string | null;
      cwd: string | null;
      summary: {
        id: string;
        daemonSessionId: string;
        state: string;
        shellState?: string;
        isAlive: boolean;
        pid: number | null;
        initialCwd?: string | null;
        cwd: string | null;
        cols: number;
        rows: number;
        createdAt: number;
        lastDataAt: number;
      };
    }>,
  termKillDaemonSession: (daemonSessionId: string, repoPath: string) =>
    ipcRenderer.invoke("crab:term-kill-daemon-session", { daemonSessionId, repoPath }) as Promise<void>,
  termDetachDaemonSession: (rendererId: string) =>
    ipcRenderer.invoke("crab:term-detach-daemon-session", { rendererId }) as Promise<void>,
  // Reattach to existing daemon sessions for a given repo path.
  // Called by TerminalView on mount to reconnect to persistent sessions.
  termReattachSessions: (repoPath: string) =>
    ipcRenderer.invoke("crab:term-reattach-sessions", { repoPath }) as Promise<Array<{ id: string; snapshot: string | null; cwd: string | null }>>,
  // PTY mode — resolved at startup by mode-selection.ts
  getPtyMode: () =>
    ipcRenderer.invoke("crab:pty-mode") as Promise<{
      resolvedMode: "daemon" | "in-process";
      configuredMode: "auto" | "daemon" | "in-process";
      fallback: { reason: string; error?: string; timestamp: number } | null;
    }>,
  // Subscribe to live PTY mode updates pushed from the main process.
  // Fires when the daemon connects, disconnects, or the circuit breaker
  // changes state. Returns an unsubscribe function.
  onPtyMode: (listener: (mode: { daemonReady: boolean; breakerOpen: boolean; configuredMode: "auto" | "daemon" | "in-process" }) => void) => {
    const handler = (_e: unknown, payload: { daemonReady: boolean; breakerOpen: boolean; configuredMode: "auto" | "daemon" | "in-process" }) =>
      listener(payload);
    ipcRenderer.on("crab:pty-mode-changed", handler);
    return () => { ipcRenderer.removeListener("crab:pty-mode-changed", handler); };
  },
  // PTY daemon diagnostics and upgrade
  daemonDiagnostics: () =>
    ipcRenderer.invoke("crab:daemon-diagnostics") as Promise<unknown>,
  daemonRestart: () =>
    ipcRenderer.invoke("crab:daemon-restart") as Promise<{ success: boolean; killedSessionCount: number; error?: string }>,
  daemonPrepareUpgrade: (opts?: { successorPath?: string }) =>
    ipcRenderer.invoke("crab:daemon-prepare-upgrade", opts) as Promise<{ success: boolean; error?: string }>,
  onTermLogError: (listener: (evt: { sessionId: string; error: string }) => void) => {
    const handler = (_e: unknown, payload: { sessionId: string; error: string }) => listener(payload);
    ipcRenderer.on("crab:term-log-error", handler);
    return () => { ipcRenderer.removeListener("crab:term-log-error", handler); };
  },
  focusTerminal: (id: string | null) => ipcRenderer.invoke("native:terminal-focus", id),
  onTermHelper: (listener: (id: string, args: string[], controller: AbortController) => Promise<unknown> | undefined) => {
    const requests = new Map<number, AbortController>();
    const cancel = (_event: unknown, key: number) => requests.get(key)?.abort();
    const handler = (_event: unknown, key: number, id: string, args: string[]) => {
      const controller = new AbortController();
      const result = listener(id, args, controller);
      if (!result) return;
      requests.set(key, controller);
      void result.then(
        value => ipcRenderer.invoke("native:terminal-reply", key, { value }),
        error => ipcRenderer.invoke("native:terminal-reply", key, { error: JSON.stringify({
          code: typeof error?.code === "string" ? error.code : "REQUEST_FAILED",
          message: error instanceof Error ? error.message : String(error), retryable: false,
          suggestedAction: error?.suggestedAction ?? "Check the selected checkout and command arguments",
        }) }),
      ).finally(() => requests.delete(key));
    };
    ipcRenderer.on("crab:term-helper", handler);
    ipcRenderer.on("crab:term-cancel", cancel);
    return () => {
      ipcRenderer.removeListener("crab:term-helper", handler);
      ipcRenderer.removeListener("crab:term-cancel", cancel);
      for (const controller of requests.values()) controller.abort();
    };
  },
  onTermShow: (listener: (id: string, view: string) => void) => {
    const handler = (_event: unknown, id: string, view: string) => listener(id, view);
    ipcRenderer.on("crab:term-show", handler);
    return () => ipcRenderer.removeListener("crab:term-show", handler);
  },
  onTermData: (listener: (evt: { id: string; data: string }) => void) => {
    const handler = (_e: unknown, payload: { id: string; data: string }) => listener(payload);
    ipcRenderer.on("crab:term-data", handler);
    return () => { ipcRenderer.removeListener("crab:term-data", handler); };
  },
  onTermExit: (listener: (evt: { id: string; exitCode: number; reason?: string }) => void) => {
    const handler = (_e: unknown, payload: { id: string; exitCode: number; reason?: string }) => listener(payload);
    ipcRenderer.on("crab:term-exit", handler);
    return () => { ipcRenderer.removeListener("crab:term-exit", handler); };
  },
  onTermSaveRequest: (listener: () => Promise<void>) => {
    const handler = () => listener();
    ipcRenderer.on("crab:term-save-request", handler);
    return () => { ipcRenderer.removeListener("crab:term-save-request", handler); };
  },
  // Cold restore — emitted by the daemon bridge when a session can be resumed
  // after a crash. The renderer shows a confirm dialog and calls confirm/discard.
  onTermColdRestore: (listener: (evt: {
    id: string;
    savedAt: number;
    sanitizedKeys: string[];
    cwd: string | null;
    cols: number;
    rows: number;
  }) => void) => {
    const handler = (_e: unknown, payload: {
      id: string;
      savedAt: number;
      sanitizedKeys: string[];
      cwd: string | null;
      cols: number;
      rows: number;
    }) => listener(payload);
    ipcRenderer.on("crab:term-cold-restore", handler);
    return () => { ipcRenderer.removeListener("crab:term-cold-restore", handler); };
  },
  termColdRestoreConfirm: (sessionId: string, env: Record<string, string>) =>
    ipcRenderer.invoke("crab:term-cold-restore-confirm", { sessionId, env }) as Promise<void>,
  termColdRestoreDiscard: (sessionId: string) =>
    ipcRenderer.invoke("crab:term-cold-restore-discard", { sessionId }) as Promise<void>,
  // Open a URL in the system browser
  openUrl: (url: string) => ipcRenderer.invoke("crab:open-url", url),
  // Jupyter kernel
  jupyterListKernels: (pythonPath: string) => ipcRenderer.invoke("crab:jupyter-list-kernels", pythonPath),
  jupyterCheck: (pythonPath?: string) => ipcRenderer.invoke("crab:jupyter-check", pythonPath),
  jupyterInstall: (pythonPath: string) => ipcRenderer.invoke("crab:jupyter-install", pythonPath),
  jupyterStart: (id: string, repoId: string, pythonPath: string, target: import("./jupyter-types").KernelTarget) => ipcRenderer.invoke("crab:jupyter-start", id, repoId, pythonPath, target),
  jupyterExecute: (id: string, code: string, requestId: string, cell: number) => ipcRenderer.invoke("crab:jupyter-execute", id, code, requestId, cell),
  jupyterInterrupt: (id: string) => ipcRenderer.invoke("crab:jupyter-interrupt", id),
  jupyterRestart: (id: string) => ipcRenderer.invoke("crab:jupyter-restart", id),
  jupyterShutdown: (id: string) => ipcRenderer.invoke("crab:jupyter-shutdown", id),
  onJupyterOutput: (listener: (evt: import("./jupyter-types").KernelOutput & { id: string }) => void) => {
    const handler = (_e: unknown, payload: any) => listener(payload);
    ipcRenderer.on("crab:jupyter-output", handler);
    return () => { ipcRenderer.removeListener("crab:jupyter-output", handler); };
  },
  onJupyterStatus: (listener: (evt: import("./jupyter-types").KernelStatus) => void) => {
    const handler = (_e: unknown, payload: import("./jupyter-types").KernelStatus) => listener(payload);
    ipcRenderer.on("crab:jupyter-status", handler);
    return () => { ipcRenderer.removeListener("crab:jupyter-status", handler); };
  },
  // Sidecar runners
  sidecarStart: (spec: unknown) => ipcRenderer.invoke("sidecar:start", spec),
  sidecarStop: (id: string) => ipcRenderer.invoke("sidecar:stop", id),
  sidecarStatus: (id?: string) => ipcRenderer.invoke("sidecar:status", id),
  sidecarLogs: (id: string) => ipcRenderer.invoke("sidecar:logs", id),
  // Keychain (secure credential storage)
  // Full keytar-style API: service + account parameters
  keychain: {
    getPassword: (service: string, account: string) =>
      ipcRenderer.invoke("crab:keychain-get-password", service, account) as Promise<string | null>,
    setPassword: (service: string, account: string, password: string) =>
      ipcRenderer.invoke("crab:keychain-set-password", service, account, password),
    deletePassword: (service: string, account: string) =>
      ipcRenderer.invoke("crab:keychain-delete-password", service, account) as Promise<boolean>,
    // Simplified single-key API (uses "crab-desktop" as service)
    set: (key: string, value: string) => ipcRenderer.invoke("crab:keychain-set", key, value),
    get: (key: string) => ipcRenderer.invoke("crab:keychain-get", key) as Promise<string | null>,
    delete: (key: string) => ipcRenderer.invoke("crab:keychain-delete", key),
    has: (key: string) => ipcRenderer.invoke("crab:keychain-has", key) as Promise<boolean>,
  },
  onEvent: (listener: Listener) => {
    listeners.add(listener);
    return () => {
      listeners.delete(listener);
    };
  },

  // ─── SSH Remote Connections ─────────────────────────────────────────
  ssh: {
    listProfiles: () =>
      ipcRenderer.invoke("ssh:list-profiles"),
    saveProfile: (profile: Record<string, unknown>) =>
      ipcRenderer.invoke("ssh:save-profile", profile),
    deleteProfile: (profileId: string) =>
      ipcRenderer.invoke("ssh:delete-profile", profileId),
    connect: (profileId: string) =>
      ipcRenderer.invoke("ssh:connect", profileId),
    disconnect: (profileId: string) =>
      ipcRenderer.invoke("ssh:disconnect", profileId),
    testConnection: (profile: unknown) =>
      ipcRenderer.invoke("ssh:test-connection", profile) as Promise<{ ok: boolean; error?: string }>,
    getStatus: (profileId: string) =>
      ipcRenderer.invoke("ssh:get-status", profileId),
    listKnownHosts: () => ipcRenderer.invoke("ssh:list-known-hosts") as Promise<KnownHost[]>,
    removeKnownHost: (hostname: string, port: number, keyType: string) =>
      ipcRenderer.invoke("ssh:remove-known-host", hostname, port, keyType) as Promise<boolean>,
    // Remote terminal
    openTerminal: (profileId: string, cols: number, rows: number, cwd?: string, resumeId?: string, ownerPath?: string) =>
      ipcRenderer.invoke("ssh:open-terminal", profileId, cols, rows, cwd, resumeId, ownerPath) as Promise<{ terminalId: string }>,
    closeTerminal: (terminalId: string) =>
      ipcRenderer.invoke("ssh:close-terminal", terminalId),
    detachTerminal: (terminalId: string) => ipcRenderer.invoke("ssh:detach-terminal", terminalId),
    terminalResize: (terminalId: string, cols: number, rows: number) =>
      ipcRenderer.invoke("ssh:terminal-resize", terminalId, cols, rows),
    terminalWrite: (terminalId: string, data: string) =>
      ipcRenderer.invoke("ssh:terminal-write", terminalId, data),
    terminalReconnect: (terminalId: string) =>
      ipcRenderer.invoke("ssh:terminal-reconnect", terminalId) as Promise<string>,
    onTerminalData: (listener: (evt: { terminalId: string; data: string }) => void) => {
      const handler = (_e: unknown, payload: { terminalId: string; data: string }) => listener(payload);
      ipcRenderer.on("ssh:terminal-data", handler);
      return () => { ipcRenderer.removeListener("ssh:terminal-data", handler); };
    },
    onTerminalClosed: (listener: (evt: { terminalId: string; profileId: string }) => void) => {
      const handler = (_e: unknown, payload: { terminalId: string; profileId: string }) => listener(payload);
      ipcRenderer.on("ssh:terminal-closed", handler);
      return () => { ipcRenderer.removeListener("ssh:terminal-closed", handler); };
    },
    onTerminalSessionEnded: (listener: (evt: { terminalId: string; profileId: string }) => void) => {
      const handler = (_e: unknown, payload: { terminalId: string; profileId: string }) => listener(payload);
      ipcRenderer.on("ssh:terminal-session-ended", handler);
      return () => { ipcRenderer.removeListener("ssh:terminal-session-ended", handler); };
    },
    onTerminalResumed: (listener: (evt: { terminalId: string; profileId: string }) => void) => {
      const handler = (_e: unknown, payload: { terminalId: string; profileId: string }) => listener(payload);
      ipcRenderer.on("ssh:terminal-resumed", handler);
      return () => { ipcRenderer.removeListener("ssh:terminal-resumed", handler); };
    },
    // Port forwarding
    addForward: (profileId: string, localPort: number, remoteHost: string, remotePort: number, label?: string, autoStart?: boolean) =>
      ipcRenderer.invoke("ssh:add-forward", profileId, localPort, remoteHost, remotePort, label, autoStart) as Promise<{ forwardId: string }>,
    removeForward: (forwardId: string) =>
      ipcRenderer.invoke("ssh:remove-forward", forwardId),
    listForwards: (profileId?: string) =>
      ipcRenderer.invoke("ssh:list-forwards", profileId),
    openForwardBrowser: (forwardId: string) =>
      ipcRenderer.invoke("ssh:open-forward-browser", forwardId),
    onPortForwardDetected: (listener: (evt: { profileId: string; suggestion: { remotePort: number; label: string; remoteHost: string } }) => void) => {
      const handler = (_e: unknown, payload: { profileId: string; suggestion: { remotePort: number; label: string; remoteHost: string } }) => listener(payload);
      ipcRenderer.on("ssh:port-forward-detected", handler);
      return () => { ipcRenderer.removeListener("ssh:port-forward-detected", handler); };
    },
    onPortForwardStatus: (listener: (evt: { forwardId: string; status: string; actualLocalPort?: number; error?: string }) => void) => {
      const handler = (_e: unknown, payload: { forwardId: string; status: string; actualLocalPort?: number; error?: string }) => listener(payload);
      ipcRenderer.on("ssh:port-forward-status", handler);
      return () => { ipcRenderer.removeListener("ssh:port-forward-status", handler); };
    },
    // Remote file browsing
    browsePath: (profileId: string, path: string) =>
      ipcRenderer.invoke("ssh:browse-path", profileId, path) as Promise<{ entries: unknown[]; path: string; hasGitDir: boolean }>,
    homeDir: (profileId: string) =>
      ipcRenderer.invoke("ssh:home-dir", profileId) as Promise<{ path: string }>,
    openAsRepo: (profileId: string, path: string) =>
      ipcRenderer.invoke("ssh:open-as-repo", profileId, path),
    // Remote file editing
    readFile: (profileId: string, path: string) =>
      ipcRenderer.invoke("ssh:read-file", profileId, path) as Promise<{ content: string; path: string; mtime: number; size: number; language: string }>,
    writeFile: (profileId: string, path: string, content: string, expectedMtime?: number) =>
      ipcRenderer.invoke("ssh:write-file", profileId, path, content, expectedMtime) as Promise<{ success: boolean; mtime: number; conflict?: boolean }>,
    createFile: (profileId: string, path: string) =>
      ipcRenderer.invoke("ssh:create-file", profileId, path),
    deleteFile: (profileId: string, path: string) =>
      ipcRenderer.invoke("ssh:delete-file", profileId, path),
    renameFile: (profileId: string, oldPath: string, newPath: string) =>
      ipcRenderer.invoke("ssh:rename-file", profileId, oldPath, newPath),
    // Health alerts
    onHealthAlert: (listener: (evt: { profileId: string; alert: { type: string; severity: string; message: string; value: number; threshold: number } }) => void) => {
      const handler = (_e: unknown, payload: { profileId: string; alert: { type: string; severity: string; message: string; value: number; threshold: number } }) => listener(payload);
      ipcRenderer.on("ssh:health-alert", handler);
      return () => { ipcRenderer.removeListener("ssh:health-alert", handler); };
    },
    onHealthAlertsSnapshot: (listener: (evt: { profileId: string; alerts: Array<{ type: string; severity: string; message: string; value: number; threshold: number }> }) => void) => {
      const handler = (_e: unknown, payload: { profileId: string; alerts: Array<{ type: string; severity: string; message: string; value: number; threshold: number }> }) => listener(payload);
      ipcRenderer.on("ssh:health-alerts-snapshot", handler);
      return () => { ipcRenderer.removeListener("ssh:health-alerts-snapshot", handler); };
    },
    onHealthUpdate: (listener: (evt: { profileId: string; health: unknown }) => void) => {
      const handler = (_e: unknown, payload: { profileId: string; health: unknown }) => listener(payload);
      ipcRenderer.on("ssh:health-update", handler);
      return () => { ipcRenderer.removeListener("ssh:health-update", handler); };
    },
    onBandwidthUpdate: (listener: (evt: { profileId: string; bytesIn: number; bytesOut: number }) => void) => {
      const handler = (_e: unknown, payload: { profileId: string; bytesIn: number; bytesOut: number }) => listener(payload);
      ipcRenderer.on("ssh:bandwidth-update", handler);
      return () => { ipcRenderer.removeListener("ssh:bandwidth-update", handler); };
    },
    onLatencyUpdate: (listener: (evt: { profileId: string; latencyMs: number }) => void) => {
      const handler = (_e: unknown, payload: { profileId: string; latencyMs: number }) => listener(payload);
      ipcRenderer.on("ssh:latency-update", handler);
      return () => { ipcRenderer.removeListener("ssh:latency-update", handler); };
    },
    onHighLatencyMode: (listener: (evt: { profileId: string; enabled: boolean }) => void) => {
      const handler = (_e: unknown, payload: { profileId: string; enabled: boolean }) => listener(payload);
      ipcRenderer.on("ssh:high-latency-mode", handler);
      return () => { ipcRenderer.removeListener("ssh:high-latency-mode", handler); };
    },
    // SSH connection status changes
    onStatusChanged: (listener: (evt: { profileId: string; status: string; error?: string }) => void) => {
      const handler = (_e: unknown, payload: { profileId: string; status: string; error?: string }) => listener(payload);
      ipcRenderer.on("ssh:status-changed", handler);
      return () => { ipcRenderer.removeListener("ssh:status-changed", handler); };
    },
    // SSH config auto-detection (first-run banner)
    onConfigDetected: (listener: (evt: { hostCount: number }) => void) => {
      const handler = (_e: unknown, payload: { hostCount: number }) => listener(payload);
      ipcRenderer.on("ssh:config-detected", handler);
      return () => { ipcRenderer.removeListener("ssh:config-detected", handler); };
    },
    importConfig: () =>
      ipcRenderer.invoke("ssh:import-config"),

    // Enhanced SSH push events
    onTransferProgress: (listener: (payload: { id: string; bytesTransferred: number; speed: number; eta: number }) => void) => {
      const handler = (_e: unknown, payload: { id: string; bytesTransferred: number; speed: number; eta: number }) => listener(payload);
      ipcRenderer.on("ssh:transfer-progress", handler);
      return () => { ipcRenderer.removeListener("ssh:transfer-progress", handler); };
    },
    onTransferStatusChanged: (listener: (payload: { transferId: string; status: string; error?: string }) => void) => {
      const handler = (_e: unknown, payload: { transferId: string; status: string; error?: string }) => listener(payload);
      ipcRenderer.on("ssh:transfer-status-changed", handler);
      return () => { ipcRenderer.removeListener("ssh:transfer-status-changed", handler); };
    },
    getQuality: (profileId: string) =>
      ipcRenderer.invoke("ssh:quality-get", profileId) as Promise<{ level: string; latencyMs: number; bandwidthMbps: number; packetLossPercent: number; measuredAt: number } | null>,
    onQualityChanged: (listener: (payload: { profileId: string; previous: string; current: string; quality: { level: string; latencyMs: number; bandwidthMbps: number; packetLossPercent: number; measuredAt: number } }) => void) => {
      const handler = (_e: unknown, payload: { profileId: string; previous: string; current: string; quality: { level: string; latencyMs: number; bandwidthMbps: number; packetLossPercent: number; measuredAt: number } }) => listener(payload);
      ipcRenderer.on("ssh:quality-changed", handler);
      return () => { ipcRenderer.removeListener("ssh:quality-changed", handler); };
    },
    // Sync pair management (invoke wrappers)
    syncAddPair: (config: { profileId: string; localDir: string; remoteDir: string; ignorePatterns?: string[] }) =>
      ipcRenderer.invoke("ssh:sync-add-pair", config) as Promise<{ syncPairId: string }>,
    syncRemovePair: (syncPairId: string) =>
      ipcRenderer.invoke("ssh:sync-remove-pair", syncPairId),
    syncStart: (syncPairId: string) =>
      ipcRenderer.invoke("ssh:sync-start", syncPairId),
    syncPause: (syncPairId: string) =>
      ipcRenderer.invoke("ssh:sync-pause", syncPairId),
    syncListPairs: (profileId: string) =>
      ipcRenderer.invoke("ssh:sync-list-pairs", profileId),
    syncListConflicts: (syncPairId: string) =>
      ipcRenderer.invoke("ssh:sync-list-conflicts", syncPairId),
    syncResolveConflict: (conflictId: string, resolution: "local" | "remote" | "both") =>
      ipcRenderer.invoke("ssh:sync-resolve-conflict", conflictId, resolution),
    syncValidateLocalDir: (localDir: string, profileId: string) =>
      ipcRenderer.invoke("ssh:sync-validate-local-dir", { localDir, profileId }) as Promise<{ valid: boolean; error?: string }>,

    // Sync status events (on/off pairs)
    onSyncStatus: (listener: (payload: { syncPairId: string; status: string; pendingChanges: number; lastSyncAt: number }) => void) => {
      const handler = (_e: unknown, payload: { syncPairId: string; status: string; pendingChanges: number; lastSyncAt: number }) => listener(payload);
      ipcRenderer.on("ssh:sync-status", handler);
      return () => { ipcRenderer.removeListener("ssh:sync-status", handler); };
    },
    offSyncStatus: () => {
      ipcRenderer.removeAllListeners("ssh:sync-status");
    },
    onSyncFileStatus: (listener: (payload: { syncPairId: string; statuses: Record<string, string> }) => void) => {
      const handler = (_e: unknown, payload: { syncPairId: string; statuses: Record<string, string> }) => listener(payload);
      ipcRenderer.on("ssh:sync-file-status", handler);
      return () => { ipcRenderer.removeListener("ssh:sync-file-status", handler); };
    },
    offSyncFileStatus: () => {
      ipcRenderer.removeAllListeners("ssh:sync-file-status");
    },
    onSyncConflict: (listener: (payload: { id: string; syncPairId: string; filePath: string; localMtime: number; remoteMtime: number }) => void) => {
      const handler = (_e: unknown, payload: { id: string; syncPairId: string; filePath: string; localMtime: number; remoteMtime: number }) => listener(payload);
      ipcRenderer.on("ssh:sync-conflict", handler);
      return () => { ipcRenderer.removeListener("ssh:sync-conflict", handler); };
    },
    offSyncConflict: () => {
      ipcRenderer.removeAllListeners("ssh:sync-conflict");
    },
    onSyncProgress: (listener: (payload: { syncPairId: string; file: string; bytesTransferred: number; totalBytes: number; speed: number }) => void) => {
      const handler = (_e: unknown, payload: { syncPairId: string; file: string; bytesTransferred: number; totalBytes: number; speed: number }) => listener(payload);
      ipcRenderer.on("ssh:sync-progress", handler);
      return () => { ipcRenderer.removeListener("ssh:sync-progress", handler); };
    },
    offSyncProgress: () => {
      ipcRenderer.removeAllListeners("ssh:sync-progress");
    },
    onSyncError: (listener: (payload: { syncPairId: string; error: string }) => void) => {
      const handler = (_e: unknown, payload: { syncPairId: string; error: string }) => listener(payload);
      ipcRenderer.on("ssh:sync-error", handler);
      return () => { ipcRenderer.removeListener("ssh:sync-error", handler); };
    },
    offSyncError: () => {
      ipcRenderer.removeAllListeners("ssh:sync-error");
    },

    // Deploy progress events (on/off pairs)
    onDeployProgress: (listener: (payload: DeployProgress & { profileId: string }) => void) => {
      const handler = (_e: unknown, payload: DeployProgress & { profileId: string }) => listener(payload);
      ipcRenderer.on("ssh:deploy-progress", handler);
      return () => { ipcRenderer.removeListener("ssh:deploy-progress", handler); };
    },
    offDeployProgress: () => {
      ipcRenderer.removeAllListeners("ssh:deploy-progress");
    },

    // Agent capabilities events (on/off pairs)
    onAgentCapabilities: (listener: (payload: { profileId: string; capabilities: import("./ssh-types").AgentCapabilities }) => void) => {
      const handler = (_e: unknown, payload: { profileId: string; capabilities: import("./ssh-types").AgentCapabilities }) => listener(payload);
      ipcRenderer.on("ssh:agent-capabilities", handler);
      return () => { ipcRenderer.removeListener("ssh:agent-capabilities", handler); };
    },
    offAgentCapabilities: () => {
      ipcRenderer.removeAllListeners("ssh:agent-capabilities");
    },
    onAgentUnavailable: (listener: (payload: { profileId: string; reason: string; message: string }) => void) => {
      const handler = (_e: unknown, payload: { profileId: string; reason: string; message: string }) => listener(payload);
      ipcRenderer.on("ssh:agent-unavailable", handler);
      return () => { ipcRenderer.removeListener("ssh:agent-unavailable", handler); };
    },
    offAgentUnavailable: () => {
      ipcRenderer.removeAllListeners("ssh:agent-unavailable");
    },
    onStreamData: (listener: (payload: { streamId: string; data: string }) => void) => {
      const handler = (_e: unknown, payload: { streamId: string; data: string }) => listener(payload);
      ipcRenderer.on("ssh:stream-data", handler);
      return () => { ipcRenderer.removeListener("ssh:stream-data", handler); };
    },
    onStreamEnd: (listener: (payload: { streamId: string; exitCode?: number; error?: string }) => void) => {
      const handler = (_e: unknown, payload: { streamId: string; exitCode?: number; error?: string }) => listener(payload);
      ipcRenderer.on("ssh:stream-end", handler);
      return () => { ipcRenderer.removeListener("ssh:stream-end", handler); };
    },
    onRemoteFileChanged: (listener: (payload: { profileId: string; path: string; event: string }) => void) => {
      const handler = (_e: unknown, payload: { profileId: string; path: string; event: string }) => listener(payload);
      ipcRenderer.on("ssh:remote-file-changed", handler);
      return () => { ipcRenderer.removeListener("ssh:remote-file-changed", handler); };
    },
    onAgentUpgradeAvailable: (listener: (payload: { profileId: string; currentVersion: string; availableVersion: string }) => void) => {
      const handler = (_e: unknown, payload: { profileId: string; currentVersion: string; availableVersion: string }) => listener(payload);
      ipcRenderer.on("ssh:agent-upgrade-available", handler);
      return () => { ipcRenderer.removeListener("ssh:agent-upgrade-available", handler); };
    },
    onScheduledFired: (listener: (payload: { transferId: string; result: string; error?: string }) => void) => {
      const handler = (_e: unknown, payload: { transferId: string; result: string; error?: string }) => listener(payload);
      ipcRenderer.on("ssh:scheduled-fired", handler);
      return () => { ipcRenderer.removeListener("ssh:scheduled-fired", handler); };
    },

    // Drag-and-drop upload to remote directories
    queueDropUpload: (params: { profileId: string; remoteDir: string; files: Array<{ localPath: string; relativePath: string }> }) =>
      ipcRenderer.invoke("ssh:queue-drop-upload", params) as Promise<{ error?: string } | undefined>,

    // Transfer panel operations
    transferList: () => ipcRenderer.invoke("ssh:transfer-list"),
    transferCancel: (transferId: string) => ipcRenderer.invoke("ssh:transfer-cancel", transferId),
    transferHistory: (query: { page: number; pageSize: number; search?: string; sortBy?: string; sortDir?: string; profileId?: string }) =>
      ipcRenderer.invoke("ssh:transfer-history", query),
    transferStats: (profileId: string, period: string) =>
      ipcRenderer.invoke("ssh:transfer-stats", profileId, period),
    transferListScheduled: (profileId: string) =>
      ipcRenderer.invoke("ssh:transfer-list-scheduled", profileId),
    transferSchedule: (params: { profileId: string; direction: string; localPath: string; remotePath: string; scheduledAt: number }) =>
      ipcRenderer.invoke("ssh:transfer-schedule", params),
    transferCancelSchedule: (transferId: string) =>
      ipcRenderer.invoke("ssh:transfer-cancel-schedule", transferId),
    transferCancelBatch: (ids: string[]) =>
      ipcRenderer.invoke("ssh:transfer-cancel-batch", ids),
    transferRetryBatch: (ids: string[]) =>
      ipcRenderer.invoke("ssh:transfer-retry-batch", ids),
    transferClear: (ids: string[]) =>
      ipcRenderer.invoke("ssh:transfer-clear", ids),
    transferGetBandwidth: () =>
      ipcRenderer.invoke("ssh:transfer-get-bandwidth"),
    transferSetBandwidth: (limitKBps: number) =>
      ipcRenderer.invoke("ssh:transfer-set-bandwidth", limitKBps),
    transferSetCompression: (enabled: boolean) =>
      ipcRenderer.invoke("ssh:transfer-set-compression", enabled),
    transferSetAdaptive: (enabled: boolean) =>
      ipcRenderer.invoke("ssh:transfer-set-adaptive", enabled),
  },

  // ─── Workspace ──────────────────────────────────────────────────────
  workspace: {
    open: (rootPath: string) => ipcRenderer.invoke("workspace:open", { rootPath }),
    create: () => ipcRenderer.invoke("workspace:create"),
    close: () => ipcRenderer.invoke("workspace:close"),
    refresh: () => ipcRenderer.invoke("workspace:refresh"),
    updateConfig: (config: Record<string, unknown>) =>
      ipcRenderer.invoke("workspace:update-config", config),
    addFolder: (folderPath?: string) => ipcRenderer.invoke("workspace:add-folder", folderPath ? { folderPath } : undefined),
    removeRepo: (relativePath: string) => ipcRenderer.invoke("workspace:remove-repo", { relativePath }),
    fetchAll: () => ipcRenderer.invoke("workspace:fetch-all"),
    pullAll: () => ipcRenderer.invoke("workspace:pull-all"),
    pickDirectory: () => ipcRenderer.invoke("workspace:pick-directory"),
    onDiscovered: (listener: (payload: { rootPath: string; repos: Array<{ absolutePath: string; relativePath: string; name: string }> }) => void) => {
      const handler = (_e: unknown, payload: { rootPath: string; repos: Array<{ absolutePath: string; relativePath: string; name: string }> }) => listener(payload);
      ipcRenderer.on("workspace:discovered", handler);
      return () => { ipcRenderer.removeListener("workspace:discovered", handler); };
    },
    onStatusUpdate: (listener: (statuses: Array<{ relativePath: string; branch: string | null; dirtyCount: number; ahead: number | null; behind: number | null; error: string | null }>) => void) => {
      const handler = (_e: unknown, payload: Array<{ relativePath: string; branch: string | null; dirtyCount: number; ahead: number | null; behind: number | null; error: string | null }>) => listener(payload);
      ipcRenderer.on("workspace:status-update", handler);
      return () => { ipcRenderer.removeListener("workspace:status-update", handler); };
    },
  },

  // ─── Remote Workspace ───────────────────────────────────────────────────
  remoteWorkspace: {
    discover: (profileId: string, rootPath: string, options?: { maxDepth?: number; excludePatterns?: string[] }) =>
      ipcRenderer.invoke("remote-workspace:discover", { profileId, rootPath, options }),
    open: (profileId: string, rootPath: string, options?: { maxDepth?: number; excludePatterns?: string[] }) =>
      ipcRenderer.invoke("remote-workspace:open", { profileId, rootPath, options }),
    close: (profileId: string) =>
      ipcRenderer.invoke("remote-workspace:close", { profileId }),
    refresh: (profileId: string, rootPath: string, options?: { maxDepth?: number; excludePatterns?: string[] }) =>
      ipcRenderer.invoke("remote-workspace:refresh", { profileId, rootPath, options }),
    onDiscovered: (listener: (payload: { profileId: string; rootPath: string; repos: Array<{ absolute_path: string; relative_path: string; name: string }> }) => void) => {
      const handler = (_e: unknown, payload: { profileId: string; rootPath: string; repos: Array<{ absolute_path: string; relative_path: string; name: string }> }) => listener(payload);
      ipcRenderer.on("remote-workspace:discovered", handler);
      return () => { ipcRenderer.removeListener("remote-workspace:discovered", handler); };
    },
    onStatusUpdate: (listener: (payload: { profileId: string; statuses: Array<{ relative_path: string; branch: string | null; dirty_count: number; ahead: number | null; behind: number | null; error: string | null }>; poll_timestamp: number }) => void) => {
      const handler = (_e: unknown, payload: { profileId: string; statuses: Array<{ relative_path: string; branch: string | null; dirty_count: number; ahead: number | null; behind: number | null; error: string | null }>; poll_timestamp: number }) => listener(payload);
      ipcRenderer.on("remote-workspace:status-update", handler);
      return () => { ipcRenderer.removeListener("remote-workspace:status-update", handler); };
    },
    // Remote workspace source persistence
    addSource: (params: { workspaceRoot: string; profileId: string; profileLabel: string; rootPath: string; maxDepth?: number; excludePatterns?: string[] }) =>
      ipcRenderer.invoke("ssh:remote-source-add", params),
    removeSource: (sourceId: string) =>
      ipcRenderer.invoke("ssh:remote-source-remove", sourceId),
    listSources: (workspaceRoot: string) =>
      ipcRenderer.invoke("ssh:remote-source-list", workspaceRoot),
    listAllSources: () =>
      ipcRenderer.invoke("ssh:remote-source-list-all"),
  },

  mounts: (repoId: string, command: import("./mount-ipc").MountCommand) =>
    ipcRenderer.invoke("mount:manage", repoId, command),

  // ─── LSP ────────────────────────────────────────────────────────────────
  lsp: {
    start: (language: string, rootPath: string) =>
      ipcRenderer.invoke("lsp:start", language, rootPath),
    send: (language: string, message: string) =>
      ipcRenderer.invoke("lsp:send", language, message),
    stop: (language: string) =>
      ipcRenderer.invoke("lsp:stop", language),
    discover: () =>
      ipcRenderer.invoke("lsp:discover"),
    status: () =>
      ipcRenderer.invoke("lsp:status"),
    onMessage: (listener: (payload: { language: string; message: string }) => void) => {
      const handler = (_e: unknown, payload: { language: string; message: string }) => listener(payload);
      ipcRenderer.on("lsp:message", handler);
      return () => { ipcRenderer.removeListener("lsp:message", handler); };
    },
    onStatusChange: (listener: (payload: { language: string; state: string; command?: string; error?: string }) => void) => {
      const handler = (_e: unknown, payload: { language: string; state: string; command?: string; error?: string }) => listener(payload);
      ipcRenderer.on("lsp:status", handler);
      return () => { ipcRenderer.removeListener("lsp:status", handler); };
    },
    install: (language: string) =>
      ipcRenderer.invoke("lsp:install", language),
    installSupported: (language: string) =>
      ipcRenderer.invoke("lsp:install-supported", language) as Promise<boolean>,
    onInstallProgress: (listener: (payload: { language: string; phase: string; percent?: number; downloaded?: number; total?: number; message?: string; installedPath?: string }) => void) => {
      const handler = (_e: unknown, payload: { language: string; phase: string; percent?: number; downloaded?: number; total?: number; message?: string; installedPath?: string }) => listener(payload);
      ipcRenderer.on("lsp:install-progress", handler);
      return () => { ipcRenderer.removeListener("lsp:install-progress", handler); };
    },
  },

};
Object.defineProperty(window, "crab", { value: Object.freeze(api) });
