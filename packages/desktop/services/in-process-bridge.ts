/**
 * In-Process PTY Bridge.
 *
 * Encapsulates all node-pty terminal management that previously lived
 * inline in main.ts. Exposes handleSpawn / handleWrite / handleResize /
 * handleKill / handleSessionData / handleSessionExit / dispose so that
 * TermRouter can call these methods directly without knowing about IPC.
 *
 * IPC registration is intentionally absent — the router owns that.
 */

import * as path from "node:path";
import { openMailbox } from "./terminal-mailbox";
import { AcpSessions } from "./acp-session";
import { AgentOutput } from "./terminal-agent-output";
import { helperLaunch } from "./terminal-agent-command";

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

/** Minimal BrowserWindow interface — only what the bridge needs. */
export interface BrowserWindowLike {
  isDestroyed(): boolean;
  webContents: {
    send(channel: string, ...args: unknown[]): void;
  };
}

/** Minimal App interface — only what the bridge needs. */
export interface AppLike {
  on(event: string, listener: (...args: unknown[]) => void): void;
}

/** IPty interface — mirrors the node-pty IPty shape without importing it. */
interface IPty {
  onData(listener: (data: string) => void): { dispose(): void };
  onExit(listener: (e: { exitCode: number; signal?: number }) => void): { dispose(): void };
  write(data: string): void;
  resize(cols: number, rows: number): void;
  kill(signal?: string): void;
}

export interface InProcessBridgeOptions {
  /** Returns the current main BrowserWindow (or null if destroyed). */
  getMainWindow: () => BrowserWindowLike | null;
  /**
   * Returns the default shell path for the current platform.
   * Injected so the bridge doesn't need to duplicate the detection logic.
   */
  getDefaultShell: () => string;
  /**
   * Builds the terminal environment, merging detected login-shell env with
   * any extra variables the caller provides.
   */
  buildTerminalEnv: (extraEnv?: Record<string, string>) => Record<string, string>;
  /**
   * Promise that resolves once login-shell environment detection completes.
   * The bridge awaits this (with a 2 s timeout) before spawning so the
   * terminal inherits the full user PATH.
   */
  shellEnvPromise: Promise<Record<string, string> | null>;
  /**
   * Per-session log writer. Owned by main.ts; the bridge calls it for every
   * chunk of PTY output so log files continue to work unchanged.
   */
  writeSessionLog: (sessionId: string, data: string) => void;
  /** The desktop app instance — used to hook before-quit. */
  app: AppLike;
}

export interface SpawnOptions {
  cwd: string;
  helper?: import("./terminal-agent-command").TerminalHelperCommand;
  ownerPath?: string;
  shell?: string;
  env?: Record<string, string>;
  startupCommand?: string;
}

export interface SpawnResult {
  id: string;
}

// ---------------------------------------------------------------------------
// Bridge
// ---------------------------------------------------------------------------

export class InProcessBridge {
  private readonly acpSessions = new AcpSessions();
  readonly terminalPaths = new Map<string, string>();
  private readonly terminals = new Map<string, IPty>();
  readonly agentOutputs = new Map<string, AgentOutput>();
  private mailboxes = new Map<string, () => void>();
  private helpers = new Set<string>();
  private termCounter = 0;
  private shuttingDown = false;

  private readonly getMainWindow: () => BrowserWindowLike | null;
  private readonly getDefaultShell: () => string;
  private readonly buildTerminalEnv: (extraEnv?: Record<string, string>) => Record<string, string>;
  private readonly shellEnvPromise: Promise<Record<string, string> | null>;
  private readonly writeSessionLog: (sessionId: string, data: string) => void;

  constructor(opts: InProcessBridgeOptions) {
    this.getMainWindow = opts.getMainWindow;
    this.getDefaultShell = opts.getDefaultShell;
    this.buildTerminalEnv = opts.buildTerminalEnv;
    this.shellEnvPromise = opts.shellEnvPromise;
    this.writeSessionLog = opts.writeSessionLog;

    opts.app.on("before-quit", () => this.dispose());
  }

  // -------------------------------------------------------------------------
  // Shell helpers
  // -------------------------------------------------------------------------

  /**
   * Returns shell arguments for spawning a login/interactive shell.
   * - macOS/Linux: `["--login"]` so .zprofile/.bash_profile are sourced.
   * - Windows: empty — PowerShell/cmd don't use login flags.
   */
  private getLoginShellArgs(shellPath: string): string[] {
    if (process.platform === "win32") return [];
    const base = path.basename(shellPath);
    if (["zsh", "bash", "sh", "fish", "ksh"].includes(base)) {
      return ["--login"];
    }
    return [];
  }

  // -------------------------------------------------------------------------
  // Public API
  // -------------------------------------------------------------------------

  /**
   * Spawn a new in-process PTY session.
   *
   * Rejects with `{ code: "app-shutting-down" }` once `app.before-quit`
   * has fired so callers get a typed error rather than a half-initialised
   * terminal.
   */
  async handleSpawn(opts: SpawnOptions, rendererId?: string): Promise<SpawnResult> {
    const owner = this.helpers;
    const id = rendererId ?? `term-l-${++this.termCounter}`;
    const requestedShell = opts.shell ?? this.getDefaultShell();
    const requestedCwd = opts.cwd || process.env.HOME || "/";

    // Ensure shell env detection has completed before spawning.
    // Uses a short race so we don't block indefinitely if detection hangs.
    await Promise.race([
      this.shellEnvPromise,
      new Promise<void>((resolve) => setTimeout(resolve, 2000)),
    ]);

    const helper = opts.helper;
    const cli = helper && await helperLaunch(helper, false);
    if (helper && owner !== this.helpers) throw new Error("Parent window closed");
    if (this.shuttingDown) {
      throw Object.assign(new Error("Application is shutting down"), {
        code: "app-shutting-down",
      });
    }

    const termEnv = this.buildTerminalEnv({
      CRAB_TERMINAL: "1",
      CRAB_ROOT: requestedCwd,
      ...cli?.env,
      ...(opts.env ?? {}),
    });

    // eslint-disable-next-line @typescript-eslint/no-require-imports
    const pty = require("node-pty") as {
      spawn(
        file: string,
        args: string[],
        options: {
          name: string;
          cols: number;
          rows: number;
          cwd: string;
          env: Record<string, string>;
        },
      ): IPty;
    };

    // One-shot CLI processes own their PTY. Their exit status is the job result,
    // and the prompt never passes through a shell or its startup scripts.
    const shellArgs = cli?.args ?? this.getLoginShellArgs(requestedShell);
    const stream = helper && new AgentOutput(helper.agent, requestedCwd);
    delete termEnv.CRAB_DESKTOP_MAILBOX;
    if (stream && !cli?.acp && termEnv.CRAB_DESKTOP_TOKEN) {
      stream.closeMailbox = openMailbox(termEnv, () => stream.failedMessage("mailbox"));
      this.mailboxes.set(id, stream.closeMailbox);
    }
    let term: IPty;
    try {
      if (cli?.acp && stream) {
        const acp = this.acpSessions.spawn(cli.file, shellArgs, requestedCwd, termEnv, cli.acp, stream);
        term = {
          ...acp,
          onData(callback) { acp.onData(callback); return { dispose: acp.dispose }; },
          onExit(callback) { acp.onExit(exitCode => callback({ exitCode })); return { dispose: acp.dispose }; },
        };
      } else term = pty.spawn(cli?.file ?? requestedShell, shellArgs, {
        name: "xterm-256color",
        cols: 120,
        rows: 30,
        cwd: requestedCwd,
        env: termEnv,
      });
    } catch (error) {
      this.closeMailbox(id);
      throw error;
    }

    this.terminals.set(id, term);
    this.terminalPaths.set(id, requestedCwd);
    if (stream) {
      owner.add(id);
      this.agentOutputs.set(id, stream);
    }

    // For startup commands, suppress shell init output until the command
    // is injected. For normal terminals, relay immediately.
    let relayEnabled = !opts.startupCommand;
    let skipNextLine = false;

    // Relay PTY output to the renderer.
    term.onData((data: string) => {
      if (!relayEnabled) return;
      if (stream && !cli?.acp) {
        data = stream.feed(data);
        if (!data) return;
      }
      if (skipNextLine) {
        skipNextLine = false;
        const newlineIdx = data.indexOf("\n");
        if (newlineIdx >= 0 && newlineIdx < data.length - 1) {
          const remainder = data.slice(newlineIdx + 1);
          const win = this.getMainWindow();
          if (win && !win.isDestroyed()) {
            win.webContents.send("crab:term-data", { id, data: remainder, ownerPath: opts.ownerPath });
          }
          this.writeSessionLog(id, remainder);
        }
        return;
      }
      const win = this.getMainWindow();
      if (win && !win.isDestroyed()) {
        win.webContents.send("crab:term-data", { id, data, ownerPath: opts.ownerPath });
      }
      if (!stream) this.writeSessionLog(id, data);
    });

    term.onExit(({ exitCode, signal }) => {
      this.closeMailbox(id);
      owner.delete(id);
      if (helper && signal) exitCode = 128 + signal;
      if (stream) {
        stream.finish(exitCode);
        // Give the renderer time to collect the result without retaining transcripts.
        setTimeout(() => this.agentOutputs.delete(id), 60_000).unref();
      }
      this.terminalPaths.delete(id);
      this.terminals.delete(id);
      const win = this.getMainWindow();
      if (win && !win.isDestroyed()) {
        win.webContents.send("crab:term-exit", { id, exitCode });
      }
    });

    // If a startup command is specified, wait for the shell to be ready
    // before injecting the command.
    if (opts.startupCommand) {
      const cmd = opts.startupCommand;
      let ready = false;
      let dataCount = 0;
      const readyListener = term.onData((_data: string) => {
        dataCount++;
        if (dataCount >= 1 && !ready) {
          ready = true;
          readyListener.dispose();
          setTimeout(() => {
            skipNextLine = true;
            relayEnabled = true;
            term.write(cmd + "\r");
          }, 30);
        }
      });
      setTimeout(() => {
        if (!ready) {
          ready = true;
          readyListener.dispose();
          skipNextLine = true;
          relayEnabled = true;
          term.write(cmd + "\r");
        }
      }, 2000);
    }

    return { id };
  }

  /** Write data to an active terminal session. */
  handleWrite(_evt: unknown, id: string, data: string): void {
    const term = this.terminals.get(id);
    if (term) term.write(data);
  }

  /** Resize an active terminal session. */
  handleResize(_evt: unknown, id: string, cols: number, rows: number): void {
    const term = this.terminals.get(id);
    if (term) term.resize(cols, rows);
  }

  /** Kill an active terminal session. */
  handleKill(_evt: unknown, id: string): void {
    const term = this.terminals.get(id);
    if (term) {
      term.kill();
      this.terminals.delete(id);
    }
  }

  /**
   * Forward session data to the renderer.
   *
   * Called by TermRouter when it receives data for an in-process session.
   * In the current architecture the bridge's onData handler sends directly,
   * so this method is provided for interface symmetry with DaemonBridge.
   */
  handleSessionData(id: string, data: string): void {
    const win = this.getMainWindow();
    if (win && !win.isDestroyed()) {
      win.webContents.send("crab:term-data", { id, data });
    }
    this.writeSessionLog(id, data);
  }

  /**
   * Forward session exit to the renderer.
   *
   * Provided for interface symmetry with DaemonBridge. The bridge's own
   * onExit handler already sends the event; this is available for external
   * callers that synthesise exit events (e.g. on daemon disconnect).
   */
  handleSessionExit(id: string, exitCode: number): void {
    this.terminals.delete(id);
    const win = this.getMainWindow();
    if (win && !win.isDestroyed()) {
      win.webContents.send("crab:term-exit", { id, exitCode });
    }
  }

  // Reload drops the renderer's parent relationships, including pending
  // spawns. Never leave the corresponding one-shot CLIs running unowned.
  disconnectHelpers(): void {
    this.acpSessions.close();
    const previous = this.helpers;
    this.helpers = new Set();
    for (const id of previous) this.handleKill(null, id);
  }

  private closeMailbox(id: string) {
    const close = this.mailboxes.get(id);
    this.mailboxes.delete(id);
    close?.();
    const stream = this.agentOutputs.get(id);
    if (stream) stream.closeMailbox = undefined;
  }

  /** Kill all active terminals and release resources. */
  dispose(): void {
    this.shuttingDown = true;
    this.acpSessions.close();
    for (const id of this.mailboxes.keys()) this.closeMailbox(id);
    for (const [id, term] of this.terminals) {
      try {
        term.kill();
      } catch {
        // Best-effort — don't block dispose on a stale PTY
      }
      this.terminals.delete(id);
    }
  }

  // -------------------------------------------------------------------------
  // Accessors (for TermRouter / diagnostics)
  // -------------------------------------------------------------------------

  /** Returns the set of active renderer-facing session IDs. */
  getSessionIds(): string[] {
    return [...this.terminals.keys()];
  }

  /** Returns the number of active sessions. */
  get sessionCount(): number {
    return this.terminals.size;
  }
}

// ---------------------------------------------------------------------------
// Factory
// ---------------------------------------------------------------------------

/**
 * Convenience factory that mirrors the shape used by the daemon subsystem
 * so `main.ts` can construct both bridges with a uniform call pattern.
 */
export function createInProcessBridge(opts: InProcessBridgeOptions): InProcessBridge {
  return new InProcessBridge(opts);
}
