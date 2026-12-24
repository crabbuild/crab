import { AcpSessions } from "../acp-session";
import { AgentOutput } from "../terminal-agent-output";
import { saveResult } from "../terminal-checkpoints";
/**
 * DaemonServer — local IPC server, auth, and request routing.
 *
 * Responsibilities:
 * - Unix socket or Windows named pipe
 * - Token-based auth (UUID written to file)
 * - Hello handshake with version + token verification
 * - Dual-socket support (control + stream per client)
 * - Request routing to TerminalHost
 * - StreamDataBatcher (8ms timer coalescing) with explicit flush before exit
 * - Outbound buffer cap (8 MB, destroy socket on exceed)
 * - Fire-and-forget notifications (notify_ prefix)
 * - Extended ping response with health metadata
 * - shutdown with killSessions flag
 * - Idle timer (24h self-terminate, reset on client connect or session create)
 * - Client disconnect as implicit detach for all sessions
 * - Multi-client fan-out: broadcast output to all stream sockets
 * - Backpressure: pause PTY read when socket writableLength exceeds threshold
 */

import * as net from "node:net";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import * as crypto from "node:crypto";
import { socketAddress } from "./socket-address";

import { TerminalHost } from "./terminal-host";
import type { SubprocessSpawner } from "./subprocess-handle";
import type { StreamClient } from "./types";
import type { AdoptedSession } from "./fd-handoff";
import {
PROTOCOL_VERSION,
snapshotReplayData,
NOTIFY_PREFIX,
encodeFrame,
FrameDecoder,
type DaemonRequest,
type DaemonResponse,
type DaemonEvent,
type HelloMessage,
type HelloResponse,
type PingResponse,type ColdRestorePayload
} from "./protocol";
import { StreamDataBatcher,type BatchEntry } from "./stream-data-batcher";
import { prepareUpgrade } from "./prepare-upgrade";
import { DaemonMetrics } from "./daemon-metrics";

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/** Outbound buffer cap: 8 MB. Destroy socket if exceeded. */
const OUTBOUND_BUFFER_CAP = 8 * 1024 * 1024;

/** Backpressure threshold: pause PTY when socket writableLength exceeds this. */
const BACKPRESSURE_THRESHOLD = 4 * 1024 * 1024;

/** Default idle timeout: 24 hours. */
const DEFAULT_IDLE_TIMEOUT_MS = 24 * 60 * 60 * 1000;

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

/**
 * Lifecycle hooks injected into DaemonServer by daemon-main.ts.
 * Keeps the server testable and the durability modules orthogonal.
 */
export interface DaemonServerHooks {
  /** Called before a new session is spawned. Throw to refuse the spawn. */
  beforeSpawn?: () => void;
  /** Called after a new session is created (isNew === true). */
  onSessionCreated?: (id: string, opts: import("./terminal-host.js").CreateOrAttachOptions) => void;
  /** Called after an existing session is reattached (isNew === false). */
  onSessionAttached?: (id: string) => void;
  /** Called when a client disconnects and implicitly detaches from a session. */
  onSessionDetached?: (id: string) => void;
  /** Called when a session is explicitly killed via the kill request. */
  onSessionKilled?: (id: string) => void;
  /** Called when a session exits. */
  onSessionExit?: (id: string, code: number) => void;
  /** Called on each data chunk sent to stream clients — byte length only, not the data. */
  onSessionData?: (id: string, byteLength: number) => void;
  /** Called when a checkpoint request is received for a session. */
  onCheckpointRequested?: (id: string) => void;
  /**
   * Called when a cold-restore-resume request arrives. Implementations
   * should call historyManager.openSession to overwrite the stale meta
   * with a fresh createdAt and cleared endedAt.
   */
  onColdRestoreResume?: (
    id: string,
    opts: import("./terminal-host.js").CreateOrAttachOptions,
  ) => void;
  /**
   * Called when a cold-restore-discard request arrives. Implementations
   * should call historyManager.removeSession to clean up the history dir.
   */
  onColdRestoreDiscard?: (id: string) => void;
  /**
   * Returns the sanitized env that was persisted for a cold-restore session.
   * Called during cold-restore-resume to merge with user-provided env.
   * Returns undefined if the session has no persisted env.
   */
  getPersistedEnv?: (id: string) => Record<string, string> | undefined;
}

export interface DaemonServerOptions {
  socketPath: string;
  tokenPath: string;
  pidPath: string;
  resultRoot?: string;
  idleTimeoutMs?: number;
  maxSessions?: number;
  spawnSubprocess: SubprocessSpawner;
  /** Lifecycle hooks for durability subsystems (history, audit, quotas, etc.). */
  hooks?: DaemonServerHooks;
  /** Delegates shutdown to the process owner, including its durability timers. */
  onShutdownRequested?: (reason: string, killSessions: boolean) => void;
}

interface ConnectedClient {
  clientId: string;
  controlSocket: net.Socket | null;
  streamSocket: net.Socket | null;
  controlDecoder: FrameDecoder | null;
  streamDecoder: FrameDecoder | null;
  /** Session IDs this client is attached to, with their attach tokens. */
  attachedSessions: Map<string, symbol>;
}

// ---------------------------------------------------------------------------
// DaemonServer
// ---------------------------------------------------------------------------

export class DaemonServer {
  private readonly acpSessions = new AcpSessions();
  private readonly terminalKeys = new Map<string, string>();
  private readonly agents = new Map<string, AgentOutput>();
  private server: net.Server | null = null;
  private host: TerminalHost;
  private clients: Map<string, ConnectedClient> = new Map();
  private token: string = "";
  private batcher: StreamDataBatcher;
  private idleTimer: ReturnType<typeof setTimeout> | null = null;
  private idleTimeoutMs: number;
  private startedAt: number = Date.now();
  private disposed = false;
  private shutdownPromise?: Promise<void>;
  private shutdownPending = false;
  private metrics: DaemonMetrics;
  private hooks: DaemonServerHooks;

  private socketPath: string;
  private tokenPath: string;
  private pidPath: string;
  private resultRoot?: string;
  private onShutdownRequested?: DaemonServerOptions["onShutdownRequested"];

  /** Tracks which sessions have backpressure active (PTY paused). */
  private backpressuredSessions: Set<string> = new Set();

  // Fields populated by daemon-main.ts for getDaemonInfo()
  private _auditLogPath: string | null = null;
  private _quotasPath: string | null = null;
  private _historyBasePath: string | null = null;
  private _pathMismatch: boolean = false;
  private _previousEntryPath: string | null = null;
  private _memoryPressure: "ok" | "warn" | "critical" = "ok";
  private _highThroughputSessionCount: number = 0;

  /**
   * Pending cold-restore sessions: sessionId → the ColdRestorePayload that
   * was broadcast to clients. Populated by broadcastToAllClients when a
   * cold-restore-available event is sent; consumed by cold-restore-resume
   * and cold-restore-discard handlers.
   */
  private pendingColdRestores: Map<string, ColdRestorePayload> = new Map();

  constructor(opts: DaemonServerOptions) {
    this.socketPath = opts.socketPath;
    this.tokenPath = opts.tokenPath;
    this.pidPath = opts.pidPath;
    this.resultRoot = opts.resultRoot;
    this.idleTimeoutMs = opts.idleTimeoutMs ?? DEFAULT_IDLE_TIMEOUT_MS;
    this.onShutdownRequested = opts.onShutdownRequested;
    this.hooks = opts.hooks ?? {};

    this.host = new TerminalHost({
      spawnSubprocess: opts.spawnSubprocess,
      maxSessions: opts.maxSessions,
      onSessionExit: (sessionId, exitCode) => this.handleSessionExit(sessionId, exitCode),
    });

    this.batcher = new StreamDataBatcher({
      onFlush: (clientId, entries) => this.handleBatchFlush(clientId, entries),
    });

    this.metrics = new DaemonMetrics({
      getActiveSessionCount: () => this.host.sessionCount,
    });

    this.resetIdleTimer();
  }

  // -------------------------------------------------------------------------
  // Public API
  // -------------------------------------------------------------------------

  /**
   * Start the server: generate token, bind socket, write PID file.
   */
  async start(): Promise<void> {
    const address = socketAddress(this.socketPath);
    if (process.platform !== "win32" && address !== this.socketPath) {
      // A short endpoint lives outside the home directory. Require a private,
      // owned directory so another user cannot replace its socket pathname.
      const directory = path.dirname(address);
      fs.mkdirSync(directory, { recursive: true, mode: 0o700 });
      const stat = fs.lstatSync(directory);
      if (!stat.isDirectory() || stat.uid !== process.getuid!() || (stat.mode & 0o777) !== 0o700) {
        throw new Error(`Daemon socket directory is not private and owned: ${directory}`);
      }
    }
    // Generate auth token
    this.token = crypto.randomUUID();

    // Write token file with 0600 permissions
    fs.writeFileSync(this.tokenPath, this.token, { mode: 0o600 });

    // Write PID file
    const pidData = JSON.stringify({
      pid: process.pid,
      startedAtMs: this.startedAt,
      entryPath: process.argv[1] ?? "",
    });
    fs.writeFileSync(this.pidPath, pidData, { mode: 0o600 });

    // Tokens and PID metadata retain their home-scoped control-file identity.
    this.server = net.createServer((socket) => this.handleConnection(socket));

    await new Promise<void>((resolve, reject) => {
      this.server!.on("error", reject);
      this.server!.listen(address, () => {
        // Set socket file permissions to 0600
        try {
          fs.chmodSync(address, 0o600);
        } catch {
          // May fail on some systems, non-fatal
        }
        resolve();
      });
    });
  }

  /**
   * Graceful shutdown: close server, disconnect clients, dispose host.
   */
  shutdown(opts: { killSessions: boolean } = { killSessions: false }): Promise<void> {
    this.shutdownPromise ??= this.closeResources(opts.killSessions);
    return this.shutdownPromise;
  }

  private async closeResources(killSessions: boolean): Promise<void> {
    this.disposed = true;

    this.clearIdleTimer();
    this.batcher.flushAll();
    for (const agent of this.agents.values()) agent.closeMailbox?.();
    this.acpSessions.close();
    this.batcher.dispose();
    this.metrics.dispose();

    // Close all client connections
    for (const client of this.clients.values()) {
      client.controlSocket?.destroy();
      client.streamSocket?.destroy();
    }
    this.clients.clear();

    // Idle retirement still owns cleanup from recently stopped terminals.
    // Preserve live sessions when shutdown is part of a descriptor handoff.
    if (killSessions || this.host.sessionCount === 0) {
      await this.host.dispose();
    }

    // Close server
    if (this.server) {
      await new Promise<void>((resolve) => {
        this.server!.close(() => resolve());
      });
      this.server = null;
    }

    // Clean up files
    this.cleanupFiles();
  }

  /**
   * Get the auth token (for testing).
   */
  get authToken(): string {
    return this.token;
  }

  /**
   * Number of connected clients.
   */
  get clientCount(): number {
    return this.clients.size;
  }

  /**
   * Number of active sessions.
   */
  get sessionCount(): number {
    return this.host.sessionCount;
  }

  /**
   * Access to the TerminalHost (for testing).
   */
  get terminalHost(): TerminalHost {
    return this.host;
  }

  /**
   * Adopt a list of sessions from a handoff snapshot.
   */
  adoptSessions(list: AdoptedSession[]): void {
    for (const adopted of list) {
      this.host.adoptSession(adopted);
    }
  }

  /**
   * Access to the DaemonMetrics instance.
   */
  get daemonMetrics(): DaemonMetrics {
    return this.metrics;
  }

  /**
   * Returns diagnostic info populated by daemon-main.ts.
   */
  getDaemonInfo(): {
    auditLogPath: string | null;
    quotasPath: string | null;
    historyBasePath: string | null;
    pathMismatch: boolean;
    previousEntryPath: string | null;
    memoryPressure: "ok" | "warn" | "critical";
    highThroughputSessionCount: number;
  } {
    return {
      auditLogPath: this._auditLogPath,
      quotasPath: this._quotasPath,
      historyBasePath: this._historyBasePath,
      pathMismatch: this._pathMismatch,
      previousEntryPath: this._previousEntryPath,
      memoryPressure: this._memoryPressure,
      highThroughputSessionCount: this._highThroughputSessionCount,
    };
  }

  /** Set the audit log path (called by daemon-main.ts). */
  setAuditLogPath(p: string | null): void { this._auditLogPath = p; }
  /** Set the quotas config path (called by daemon-main.ts). */
  setQuotasPath(p: string | null): void { this._quotasPath = p; }
  /** Set the history base path (called by daemon-main.ts). */
  setHistoryBasePath(p: string | null): void { this._historyBasePath = p; }
  /** Set whether a path mismatch was detected (called by daemon-main.ts). */
  setPathMismatch(v: boolean): void { this._pathMismatch = v; }
  /** Set the previous entry path from path-mismatch detection (called by daemon-main.ts). */
  setPreviousEntryPath(p: string | null): void { this._previousEntryPath = p; }
  /** Set the current memory pressure level (called by MemoryManager callback). */
  setMemoryPressure(v: "ok" | "warn" | "critical"): void { this._memoryPressure = v; }
  /** Set the count of sessions in high-throughput mode (called by MemoryManager callback). */
  setHighThroughputSessionCount(n: number): void { this._highThroughputSessionCount = n; }

  /**
   * Broadcast a stream event to all currently connected clients.
   * Used for daemon-initiated events like cold-restore-available.
   *
   * When broadcasting a cold-restore-available event, the payload is also
   * stored in pendingColdRestores so the resume/discard handlers can look
   * it up without re-reading disk.
   */
  broadcastToAllClients(event: DaemonEvent): void {
    // Track pending cold-restore payloads so resume/discard can find them.
    if (event.event === "cold-restore-available") {
      this.pendingColdRestores.set(event.sessionId, event.payload);
    }

    for (const client of this.clients.values()) {
      if (client.streamSocket && !client.streamSocket.destroyed) {
        this.sendStreamEvent(client, event);
      }
    }
  }

  // -------------------------------------------------------------------------
  // Connection handling
  // -------------------------------------------------------------------------

  private handleConnection(socket: net.Socket): void {
    if (this.disposed) {
      socket.destroy();
      return;
    }

    // Each new connection must send a hello message first.
    // We use a temporary decoder to parse the hello.
    const decoder = new FrameDecoder();
    let helloReceived = false;

    const onData = (chunk: Buffer) => {
      if (helloReceived) return;

      try {
        decoder.push(chunk);
      } catch {
        socket.destroy();
        return;
      }

      const frames = decoder.frames();
      if (frames.length === 0) return;

      helloReceived = true;
      socket.removeListener("data", onData);

      const hello = frames[0]!.json as HelloMessage;
      this.handleHello(socket, decoder, hello, frames.slice(1));
    };

    socket.on("data", onData);
    socket.on("error", () => {
      socket.destroy();
    });
  }

  private handleHello(
    socket: net.Socket,
    decoder: FrameDecoder,
    hello: HelloMessage,
    remainingFrames: Array<{ json: unknown; payload: Buffer | null }>,
  ): void {
    // Validate hello message shape
    if (!hello || hello.type !== "hello") {
      this.sendHelloResponse(socket, false, "Expected hello message");
      socket.destroy();
      return;
    }

    // Validate protocol version
    if (hello.version !== PROTOCOL_VERSION) {
      this.sendHelloResponse(
        socket,
        false,
        `Version mismatch: expected ${PROTOCOL_VERSION}, got ${hello.version}`,
      );
      socket.destroy();
      return;
    }

    // Validate token
    if (hello.token !== this.token) {
      this.sendHelloResponse(socket, false, "Invalid token");
      socket.destroy();
      return;
    }

    // Validate role
    if (hello.role !== "control" && hello.role !== "stream") {
      this.sendHelloResponse(socket, false, `Invalid role: ${hello.role}`);
      socket.destroy();
      return;
    }

    // Send success response
    this.sendHelloResponse(socket, true);

    // Register client
    const clientId = hello.clientId;
    let client = this.clients.get(clientId);
    if (!client) {
      client = {
        clientId,
        controlSocket: null,
        streamSocket: null,
        controlDecoder: null,
        streamDecoder: null,
        attachedSessions: new Map(),
      };
      this.clients.set(clientId, client);
      this.metrics.recordClientConnected();
    }

    if (hello.role === "control") {
      // Replace existing control socket if any
      if (client.controlSocket) {
        client.controlSocket.destroy();
      }
      client.controlSocket = socket;
      client.controlDecoder = decoder;
      this.wireControlSocket(client, remainingFrames);
    } else {
      // Replace existing stream socket if any
      if (client.streamSocket) {
        client.streamSocket.destroy();
      }
      client.streamSocket = socket;
      client.streamDecoder = decoder;
      this.wireStreamSocket(client);
    }

    // Reset idle timer on client connect
    this.resetIdleTimer();
  }

  // -------------------------------------------------------------------------
  // Control socket wiring
  // -------------------------------------------------------------------------

  private wireControlSocket(
    client: ConnectedClient,
    initialFrames: Array<{ json: unknown; payload: Buffer | null }>,
  ): void {
    const socket = client.controlSocket!;
    const decoder = client.controlDecoder!;

    // Process any frames that arrived in the same chunk as hello
    for (const frame of initialFrames) {
      this.handleControlFrame(client, frame.json as DaemonRequest, frame.payload);
    }

    socket.on("data", (chunk: Buffer) => {
      try {
        decoder.push(chunk);
      } catch {
        socket.destroy();
        return;
      }

      const frames = decoder.frames();
      for (const frame of frames) {
        this.handleControlFrame(client, frame.json as DaemonRequest, frame.payload);
      }
    });

    socket.on("close", () => {
      this.handleClientDisconnect(client, "control");
    });

    socket.on("error", () => {
      // Error already handled by close event
    });
  }

  private wireStreamSocket(client: ConnectedClient): void {
    const socket = client.streamSocket!;

    // Stream socket is primarily daemon → client, but handle close
    socket.on("close", () => {
      this.handleClientDisconnect(client, "stream");
    });

    socket.on("error", () => {
      // Error already handled by close event
    });

    // Handle drain event for backpressure relief
    socket.on("drain", () => {
      this.handleSocketDrain(client);
    });
  }

  // -------------------------------------------------------------------------
  // Request routing
  // -------------------------------------------------------------------------

  private handleControlFrame(
    client: ConnectedClient,
    request: DaemonRequest,
    payload: Buffer | null,
  ): void {
    if (!request || !request.type) return;

    const isNotification = request.id?.startsWith(NOTIFY_PREFIX) ?? false;
    // Seal intake for cold restores and upgrades too, not just normal spawns.
    if (this.shutdownPending) {
      if (!isNotification && request.id) this.sendResponse(client, { id: request.id, ok: false, error: "Terminal service is restarting; retry opening the terminal." });
      return;
    }

    // Handle async requests separately
    if (request.type === "prepare-upgrade") {
      if (!isNotification && request.id) {
        void this.handlePrepareUpgrade(client, request.id, request.payload);
      }
      return;
    }

    if (request.type === "cold-restore-resume") {
      if (!isNotification && request.id) {
        void this.handleColdRestoreResume(client, request.id, request.payload);
      }
      return;
    }

    try {
      const result = this.routeRequest(client, request, payload);

      // Fire-and-forget: no response for notifications
      if (!isNotification && request.id) {
        if (result instanceof Promise) {
          void result.then(value => this.sendResponse(client, { id: request.id, ok: true, payload: value }),
            () => this.sendResponse(client, { id: request.id, ok: false, error: "Cannot collect terminal result" }));
        } else this.sendResponse(client, { id: request.id, ok: true, payload: result });
      }
    } catch (err: unknown) {
      if (!isNotification && request.id) {
        const message = err instanceof Error ? err.message : String(err);
        this.sendResponse(client, { id: request.id, ok: false, error: message });
      }
    }
  }

  private routeRequest(
    client: ConnectedClient,
    request: DaemonRequest,
    payload: Buffer | null,
  ): unknown {
    switch (request.type) {
      case "agentSteer":
      case "agentMessage": {
        const stream = this.agents.get(request.payload.sessionId);
        if (!stream) throw new Error("Agent unavailable");
        if (request.type === "agentSteer") return stream.steer(request.payload.text, request.payload.delivery);
        return stream.message(request.payload.text, request.payload.questionId);
      }
      case "agentResult": {
        const { sessionId, attach } = request.payload;
        const stream = this.agents.get(sessionId);
        if (!stream) return null;
        if (attach && stream.result.exitCode === undefined) {
          // Never issue a spawn on recovery. A task may have finished while
          // the renderer was reopening the repository.
          if (!this.host.hasAttachableSession(sessionId)) throw new Error("Agent is exiting");
          this.host.createOrAttach({ sessionId, cols: 120, rows: 30, streamClient: this.createStreamClient(client, sessionId) });
          client.attachedSessions.set(sessionId, Symbol(sessionId));
        }
        return stream.read();
      }
      case "launchAcp":
      case "launchAgent":
      case "createOrAttach": {
        const p = request.payload;
        const streamClient = this.createStreamClient(client, p.sessionId);
        const root = this.resultRoot;
        if (request.type === "launchAcp" && (!request.payload.acp || !p.cwd)) throw new Error("Missing ACP task or checkout");
        const stream = request.type !== "createOrAttach" ? new AgentOutput(request.payload.agent, p.cwd,
          root ? result => saveResult(root, p.sessionId, result, !!request.payload.keepReport) : undefined) : undefined;
        if (stream && this.agents.has(p.sessionId)) throw new Error("Duplicate agent session");

        // beforeSpawn may throw to refuse a new spawn (e.g. quota exceeded).
        // Reattach must bypass new-session quotas so existing long-running
        // sessions remain reachable even when the daemon is at capacity.
        if (!this.host.hasAttachableSession(p.sessionId)) {
          this.hooks.beforeSpawn?.();
        }

        const env = { ...p.env };
        if (stream) {
          // The bundled CLI requires a terminal ID even for file-only messaging.
          env.CRAB_DESKTOP_TERMINAL_ID = p.sessionId;
          if (!("acp" in p && p.acp)) stream.startMailbox(env);
        }
        let result;
        try {
          const acp = "acp" in p && p.acp;
          const cwd = p.cwd;
          const agent = stream && "args" in p && (acp && cwd
            ? { spawn: () => this.acpSessions.spawn(p.command, p.args, cwd, env, acp, stream, stream.startQueue()) }
            : { args: p.args, transform: (data: string) => stream.feed(data) });
          result = this.host.createOrAttach({
            sessionId: p.sessionId,
            cols: p.cols,
            rows: p.rows,
            cwd: p.cwd,
            env: stream ? env : p.env,
            command: p.command,
            agent: agent || undefined,
            shell: p.shell,
            startupCommand: p.startupCommand,
            shellReadySupported: p.shellReadySupported,
            streamClient,
          });
        } catch (error) {
          stream?.closeMailbox?.();
          throw error;
        }

        // Track attachment
        const token = Symbol(`attach:${client.clientId}:${p.sessionId}`);
        client.attachedSessions.set(p.sessionId, token);

        if (result.isNew) {
          // Reset idle timer on session create
          this.resetIdleTimer();
          this.metrics.recordSessionSpawned();
          // Agent metadata is kept by the terminal layout. Never checkpoint
          // prompts, CLI environment or reports in ordinary shell history.
          if (p.env?.CRAB_DESKTOP_ENDPOINT && p.env.CRAB_DESKTOP_TOKEN) this.terminalKeys.set(p.sessionId, p.env.CRAB_DESKTOP_TOKEN);
          if (stream) this.agents.set(p.sessionId, stream);
          else this.hooks.onSessionCreated?.(p.sessionId, {
            sessionId: p.sessionId,
            cols: p.cols,
            rows: p.rows,
            cwd: p.cwd,
            env: p.env,
            command: p.command,
            shellReadySupported: p.shellReadySupported,
            streamClient,
          });
        } else {
          this.hooks.onSessionAttached?.(p.sessionId);
          const key = this.terminalKeys.get(p.sessionId);
          if (p.challenge && key) return { ...result, terminalProof: crypto.createHmac("sha256", key).update(p.challenge).digest("base64") };
        }

        return result;
      }

      case "write": {
        const sessionId = request.payload.sessionId;
        // Data comes in the binary payload tail, or in the JSON payload
        // for fire-and-forget notifications from the IPC bridge.
        if (payload) {
          this.host.write(sessionId, payload.toString("utf-8"));
        } else if ((request.payload as Record<string, unknown>).data) {
          this.host.write(sessionId, (request.payload as Record<string, unknown>).data as string);
        }
        return null;
      }

      case "resize": {
        const { sessionId, cols, rows } = request.payload;
        this.host.resize(sessionId, cols, rows);
        return null;
      }

      case "detach": {
        const { sessionId } = request.payload;
        const token = client.attachedSessions.get(sessionId);
        if (!token) return { detached: false };
        this.host.detachClient(sessionId, token);
        client.attachedSessions.delete(sessionId);
        this.backpressuredSessions.delete(sessionId);
        this.hooks.onSessionDetached?.(sessionId);
        return { detached: true };
      }

      case "kill": {
        const { sessionId } = request.payload;
        this.hooks.onSessionKilled?.(sessionId);
        this.host.kill(sessionId);
        return null;
      }

      case "signal": {
        const { sessionId, signal } = request.payload;
        this.host.signal(sessionId, signal);
        return null;
      }

      case "getCwd": {
        const { sessionId } = request.payload;
        return { cwd: this.host.getCwd(sessionId) };
      }

      case "getSnapshot": {
        const { sessionId } = request.payload;
        return this.host.getSnapshot(sessionId);
      }

      case "clearScrollback": {
        const { sessionId } = request.payload;
        this.host.clearScrollback(sessionId);
        return null;
      }

      case "listSessions": {
        const sessions = this.host.listSessions();
        return sessions;
      }

      case "ping": {
        return this.buildPingResponse();
      }

      case "getMetrics": {
        return this.metrics.getMetrics();
      }

      case "getDaemonInfo": {
        return this.getDaemonInfo();
      }

      case "checkpoint": {
        const { sessionId } = request.payload;
        if (!this.agents.has(sessionId)) this.hooks.onCheckpointRequested?.(sessionId);
        return null;
      }

      case "cold-restore-discard": {
        const { sessionId } = request.payload;
        // Remove from pending map so a subsequent resume is a no-op
        this.pendingColdRestores.delete(sessionId);
        // Delegate history cleanup to the hook (calls historyManager.removeSession)
        this.hooks.onColdRestoreDiscard?.(sessionId);
        return null;
      }

      case "shutdown": {
        const { killSessions } = request.payload;
        // Check and reserve retirement in the same request turn. A separate
        // client may create a terminal after the caller's idle health check.
        if (!killSessions && this.host.sessionCount > 0) return { acknowledged: false };
        this.shutdownPending = true;
        // Send the acknowledgement before the process owner closes clients.
        setImmediate(() => this.requestShutdown("request", killSessions));
        return { acknowledged: true };
      }

      default:
        throw new Error(`Unknown request type: ${(request as { type: string }).type}`);
    }
  }

  // -------------------------------------------------------------------------
  // Async request handlers
  // -------------------------------------------------------------------------

  /**
   * Handle the prepare-upgrade request asynchronously.
   * Serializes sessions, spawns successor, waits for ack/nak/timeout.
   */
  private async handlePrepareUpgrade(
    client: ConnectedClient,
    requestId: string,
    payload: { successorPath: string },
  ): Promise<void> {
    try {
      // Application upgrades reuse this daemon: handed-off PTYs cannot resize.
      // Retired resources must also close before a successor starts its bounded
      // socket-bind retries.
      if (this.host.sessionCount > 0 || this.host.hasPendingDisposals) {
        this.sendResponse(client, { id: requestId, ok: false, error: "Daemon replacement is deferred while terminals are running. Application updates preserve these sessions; end the terminals before replacing their daemon." });
        return;
      }
      this.shutdownPending = true;
      // Gather live session info for serialization
      const sessions = this.host.getLiveSessionInfo();
      const ptyFds = this.host.getPtyFds();
      const snapshotDir = path.dirname(this.socketPath);

      const result = await prepareUpgrade({
        successorPath: payload.successorPath,
        socketPath: this.socketPath,
        sessions,
        ptyFds,
        snapshotDir,
        onSuccess: () => {
          setImmediate(() => this.requestShutdown("upgrade", false));
        },
      });

      if (!result.success) this.shutdownPending = false;

      this.sendResponse(client, {
        id: requestId,
        ok: result.success,
        payload: result,
        ...(result.success ? {} : { error: result.error }),
      } as DaemonResponse);
    } catch (err: unknown) {
      this.shutdownPending = false;
      const message = err instanceof Error ? err.message : String(err);
      this.sendResponse(client, { id: requestId, ok: false, error: message });
    }
  }

  /**
   * Handle a cold-restore-resume request.
   *
   * Steps:
   * 1. Look up the pending cold-restore payload for the session.
   * 2. Validate that the persisted cwd exists; fall back to os.homedir() if not.
   * 3. Merge the sanitized persisted env with the user-provided env.
   * 4. Spawn a fresh subprocess via createOrAttach.
   * 5. Write snapshot.snapshotAnsi + snapshot.rehydrateSequences to all
   *    attached stream clients via crab:term-data before any input flows.
   * 6. Call hooks.onColdRestoreResume so historyManager.openSession is
   *    invoked (overwrites stale meta with fresh createdAt + cleared endedAt).
   * 7. On any failure, broadcast cold-restore-failed and return an error response.
   */
  private async handleColdRestoreResume(
    client: ConnectedClient,
    requestId: string,
    payload: import("./protocol.js").ColdRestoreResumePayload,
  ): Promise<void> {
    const { sessionId, env: userEnv } = payload;

    try {
      // Look up the pending cold-restore payload
      const pending = this.pendingColdRestores.get(sessionId);
      if (!pending) {
        throw new Error(`No pending cold-restore for session: ${sessionId}`);
      }

      // Validate cwd — fall back to homedir if missing
      let resolvedCwd: string;
      let cwdMissing = false;
      const persistedCwd = pending.cwd;
      if (persistedCwd && fs.existsSync(persistedCwd)) {
        resolvedCwd = persistedCwd;
      } else {
        resolvedCwd = os.homedir();
        cwdMissing = true;
      }

      // Merge envs: persisted sanitized env is the base; user-provided values
      // override (allowing the user to supply stripped secrets).
      const persistedEnv = this.hooks.getPersistedEnv?.(sessionId);
      const mergedEnv: Record<string, string> = {
        ...persistedEnv,
        ...userEnv,
      };

      // Build a stream client for the resuming session
      const streamClient = this.createStreamClient(client, sessionId);

      // Spawn a fresh subprocess via createOrAttach
      const result = this.host.createOrAttach({
        sessionId,
        cols: pending.cols,
        rows: pending.rows,
        cwd: resolvedCwd,
        env: Object.keys(mergedEnv).length > 0 ? mergedEnv : undefined,
        streamClient,
      });

      // Track attachment for the requesting client
      const token = Symbol(`attach:${client.clientId}:${sessionId}`);
      client.attachedSessions.set(sessionId, token);

      if (result.isNew) {
        this.resetIdleTimer();
        this.metrics.recordSessionSpawned();
        // Notify hooks — this calls historyManager.openSession, overwriting
        // the stale meta with a fresh createdAt and cleared endedAt.
        this.hooks.onColdRestoreResume?.(sessionId, {
          sessionId,
          cols: pending.cols,
          rows: pending.rows,
          cwd: resolvedCwd,
          env: Object.keys(mergedEnv).length > 0 ? mergedEnv : undefined,
          streamClient,
        });
      }

      // Replay snapshot content to all attached stream clients before any
      // input flows. Replay uses the same ordering as warm attachment so
      // entering the alternate buffer cannot erase the restored display.
      // Send a data event so xterm receives the restored screen state.
      const snapshot = pending.snapshot;
      const replayData = snapshotReplayData(snapshot);
      if (replayData.length > 0) {
        const replayBuf = Buffer.from(replayData, "utf-8");
        for (const c of this.clients.values()) {
          if (c.attachedSessions.has(sessionId) && c.streamSocket) {
            this.writeToSocket(c.streamSocket, {
              type: "event",
              event: "data",
              sessionId,
            } satisfies DaemonEvent, replayBuf);
          }
        }
      }

      // Remove from pending map — resume is complete
      this.pendingColdRestores.delete(sessionId);

      this.sendResponse(client, {
        id: requestId,
        ok: true,
        payload: {
          cwdMissing: cwdMissing || undefined,
          resolvedCwd,
          pid: result.pid,
        } satisfies import("./protocol.js").ColdRestoreResumeResult,
      });
    } catch (err: unknown) {
      const reason = err instanceof Error ? err.message : String(err);

      // Broadcast cold-restore-failed to all clients
      this.broadcastToAllClients({
        type: "event",
        event: "cold-restore-failed",
        sessionId,
        payload: { reason },
      });

      this.sendResponse(client, { id: requestId, ok: false, error: reason });
    }
  }

  // -------------------------------------------------------------------------
  // Stream client factory (multi-client fan-out)
  // -------------------------------------------------------------------------

  private createStreamClient(client: ConnectedClient, sessionId: string): StreamClient {
    return {
      id: client.clientId,
      sendData: (_sid: string, data: Buffer) => {
        // markDirty registers IDs for periodic shell checkpoints. Agent PTYs
        // have no history entry and may already be gone at the next tick.
        if (!this.agents.has(sessionId)) this.hooks.onSessionData?.(sessionId, data.length);

        // Fan-out: broadcast to ALL clients attached to this session
        for (const c of this.clients.values()) {
          if (c.attachedSessions.has(sessionId) && c.streamSocket) {
            this.batcher.enqueue(c.clientId, sessionId, data);
          }
        }
      },
      sendExit: (_sid: string, code: number) => {
        // Flush batcher before sending exit to ensure final output arrives first
        for (const c of this.clients.values()) {
          if (c.attachedSessions.has(sessionId)) {
            this.batcher.flush(c.clientId);
          }
        }
        // Broadcast exit to all attached clients
        for (const c of this.clients.values()) {
          if (c.attachedSessions.has(sessionId) && c.streamSocket) {
            this.sendStreamEvent(c, {
              type: "event",
              event: "exit",
              sessionId,
              payload: { code },
            });
          }
        }
      },
    };
  }

  // -------------------------------------------------------------------------
  // Batch flush handler
  // -------------------------------------------------------------------------

  private handleBatchFlush(clientId: string, entries: BatchEntry[]): void {
    const client = this.clients.get(clientId);
    if (!client || !client.streamSocket) return;

    for (const entry of entries) {
      const event: DaemonEvent = {
        type: "event",
        event: "data",
        sessionId: entry.sessionId,
      };
      this.writeToSocket(client.streamSocket, event, entry.data);
      this.metrics.recordBytesRelayed(entry.data.length);

      // Check backpressure after write
      this.checkBackpressure(client, entry.sessionId);
    }
  }

  // -------------------------------------------------------------------------
  // Backpressure
  // -------------------------------------------------------------------------

  private checkBackpressure(client: ConnectedClient, sessionId: string): void {
    if (!client.streamSocket) return;

    if (client.streamSocket.writableLength > BACKPRESSURE_THRESHOLD) {
      if (!this.backpressuredSessions.has(sessionId)) {
        this.backpressuredSessions.add(sessionId);
        // Pause the PTY read stream for this session
        try {
          // Access the session through the host to pause its subprocess
          this.pauseSession(sessionId);
        } catch {
          // Session may have exited
        }
      }
    }
  }

  private handleSocketDrain(client: ConnectedClient): void {
    // Resume all sessions that were paused due to this client's backpressure
    for (const sessionId of this.backpressuredSessions) {
      if (client.attachedSessions.has(sessionId)) {
        this.backpressuredSessions.delete(sessionId);
        try {
          this.resumeSession(sessionId);
        } catch {
          // Session may have exited
        }
      }
    }
  }

  private pauseSession(sessionId: string): void {
    this.host.pauseSession(sessionId);
  }

  private resumeSession(sessionId: string): void {
    this.host.resumeSession(sessionId);
  }

  // -------------------------------------------------------------------------
  // Session exit handling
  // -------------------------------------------------------------------------

  private handleSessionExit(sessionId: string, exitCode: number): void {
    // The exit event is already sent via the StreamClient.sendExit callback
    // which is wired in createStreamClient. Clean up attachment tracking.
    for (const client of this.clients.values()) {
      client.attachedSessions.delete(sessionId);
    }

    // Remove from backpressure tracking
    this.backpressuredSessions.delete(sessionId);

    this.terminalKeys.delete(sessionId);
    const stream = this.agents.get(sessionId);
    if (stream) {
      stream.finish(exitCode);
      this.agents.delete(sessionId);
      this.agents.set(sessionId, stream);
      const finished = [...this.agents].filter(([, item]) => item.result.exitCode !== undefined);
      if (finished.length > 32) this.agents.delete(finished[0][0]);
    } else this.hooks.onSessionExit?.(sessionId, exitCode);
  }

  // -------------------------------------------------------------------------
  // Client disconnect
  // -------------------------------------------------------------------------

  private handleClientDisconnect(client: ConnectedClient, role: "control" | "stream"): void {
    if (role === "control") {
      client.controlSocket = null;
      client.controlDecoder = null;
    } else {
      client.streamSocket = null;
      client.streamDecoder = null;
    }

    // If both sockets are gone, fully disconnect the client
    if (!client.controlSocket && !client.streamSocket) {
      // Implicit detach for all sessions this client was attached to
      // (sessions continue running, just no longer streaming to this client)
      for (const sessionId of client.attachedSessions.keys()) {
        this.hooks.onSessionDetached?.(sessionId);
      }
      client.attachedSessions.clear();
      this.batcher.clear(client.clientId);
      this.clients.delete(client.clientId);
      this.metrics.recordClientDisconnected();
    }
  }

  // -------------------------------------------------------------------------
  // Ping response
  // -------------------------------------------------------------------------

  private buildPingResponse(): PingResponse {
    return {
      idleShutdownSupported: true,
      uptime: Date.now() - this.startedAt,
      sessions: this.host.sessionCount,
      clients: this.clients.size,
      memoryUsage: process.memoryUsage().heapUsed,
      protocolVersion: PROTOCOL_VERSION,
      fdCount: this.metrics.getFdCount(),
    };
  }

  // -------------------------------------------------------------------------
  // Idle timer
  // -------------------------------------------------------------------------

  private requestShutdown(reason: string, killSessions: boolean): void {
    if (this.onShutdownRequested) {
      this.onShutdownRequested(reason, killSessions);
      return;
    }
    // Standalone servers own only the transport and terminals. The daemon
    // process injects its owner to close history, quotas and memory timers too.
    void this.shutdown({ killSessions });
  }

  private resetIdleTimer(): void {
    this.clearIdleTimer();

    if (this.idleTimeoutMs <= 0) return;

    this.idleTimer = setTimeout(() => {
      this.idleTimer = null;
      // Only self-terminate if no clients and no sessions
      if (this.clients.size === 0 && this.host.sessionCount === 0) {
        this.requestShutdown("idle-timeout", true);
      } else {
        // Still active — reset
        this.resetIdleTimer();
      }
    }, this.idleTimeoutMs);

    // Unref so it doesn't keep the process alive
    if (this.idleTimer.unref) {
      this.idleTimer.unref();
    }
  }

  private clearIdleTimer(): void {
    if (this.idleTimer) {
      clearTimeout(this.idleTimer);
      this.idleTimer = null;
    }
  }

  // -------------------------------------------------------------------------
  // Socket I/O helpers
  // -------------------------------------------------------------------------

  private sendHelloResponse(socket: net.Socket, ok: boolean, error?: string): void {
    const response: HelloResponse = { type: "hello", ok, error };
    const frame = encodeFrame(response);
    socket.write(frame);
  }

  private sendResponse(client: ConnectedClient, response: DaemonResponse): void {
    if (!client.controlSocket || client.controlSocket.destroyed) return;
    this.writeToSocket(client.controlSocket, response);
  }

  private sendStreamEvent(client: ConnectedClient, event: DaemonEvent): void {
    if (!client.streamSocket || client.streamSocket.destroyed) return;
    this.writeToSocket(client.streamSocket, event);
  }

  /**
   * Write a framed message to a socket with outbound buffer cap enforcement.
   */
  private writeToSocket(
    socket: net.Socket,
    json: unknown,
    payload?: Buffer | Uint8Array,
  ): void {
    if (socket.destroyed) return;

    // Outbound buffer cap: destroy socket if exceeded
    if (socket.writableLength > OUTBOUND_BUFFER_CAP) {
      socket.destroy();
      return;
    }

    const frame = encodeFrame(json, payload);
    socket.write(frame);
  }

  // -------------------------------------------------------------------------
  // File cleanup
  // -------------------------------------------------------------------------

  private cleanupFiles(): void {
    try {
      fs.unlinkSync(socketAddress(this.socketPath));
    } catch {
      // May not exist
    }
    try {
      fs.unlinkSync(this.tokenPath);
    } catch {
      // May not exist
    }
    try {
      fs.unlinkSync(this.pidPath);
    } catch {
      // May not exist
    }
  }
}
