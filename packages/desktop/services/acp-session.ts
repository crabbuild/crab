import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { spawn } from "node:child_process";
import { Readable, Writable } from "node:stream";
import { isDeepStrictEqual, stripVTControlCharacters } from "node:util";
import type { ClientConnection, NewSessionResponse, SessionConfigOption, SessionNotification } from "@agentclientprotocol/sdk";
import { trackActivity } from "./acp-activity";
import { applyUpdate, type AcpChat } from "./acp-chat";
import { AcpRequests } from "./acp-requests";
import { openMailbox } from "./terminal-mailbox";
import type { SubprocessHandle } from "./daemon/types";
import type { AgentOutput } from "./terminal-agent-output";
import type { ModelChoice, Provider } from "./terminal-providers";

export interface AcpTask extends ModelChoice {
  prompt: string;
  session?: string;
  conversationId?: string;
  agent?: Provider;
}

type Launch = { file: string; args: string[]; cwd: string; env: Record<string, string>; agent?: Provider };
type LocalMailbox = ReturnType<AgentOutput["startQueue"]>;

// Each backend owns its connections. Never deduplicate by a provider-supplied
// session ID: two worktrees or accounts can return the same opaque string.
export class AcpSessions {
  private readonly workers = new Set<Adapter>();
  constructor(private readonly idleMs = 120_000) {}

  spawn(file: string, args: string[], cwd: string, env: Record<string, string>, task: AcpTask, output: AgentOutput, local?: LocalMailbox): SubprocessHandle {
    const stable = { ...env };
    for (const key of ["TOKEN", "PORT", "TERMINAL_ID", "MAILBOX", "ENDPOINT"]) delete stable["CRAB_DESKTOP_" + key];
    const launch = { file, args, cwd, env: stable, agent: task.agent };
    let worker = task.conversationId ? [...this.workers].find(w => w.key === task.conversationId) : undefined;
    if (worker?.busy) throw new Error("This conversation is already running");
    if (worker && !worker.matches(launch, task)) {
      worker.close();
      worker = undefined;
    }
    if (!worker) {
      worker = new Adapter(task.conversationId, launch, env, !!local, w => this.workers.delete(w));
      this.workers.add(worker);
    }
    return worker.start(task, output, env, local, () => {
      const idle = [...this.workers].filter(w => !w.busy);
      if (idle.length > 4) idle.sort((a, b) => a.lastUsed - b.lastUsed)[0].close();
      return this.idleMs;
    });
  }

  close() {
    for (const worker of this.workers) worker.close();
  }
}

// Catalog discovery is explicit. Never pass a repository, task, permission
// grant or Desktop command credentials into the temporary adapter session.
export async function discoverAcp(file: string, args: string[], env: Record<string, string>, model?: string) {
  const cwd = await mkdtemp(path.join(tmpdir(), "crab-catalog-"));
  const clean = Object.fromEntries(Object.entries(env).filter(([key]) => !key.startsWith("CRAB_DESKTOP_")));
  let adapter: Adapter | undefined;
  let timer: NodeJS.Timeout | undefined;
  try {
    adapter = new Adapter(undefined, { file, args, cwd, env: clean }, clean, false, () => {});
    const timeout = new Promise<never>((_, reject) => {
      timer = setTimeout(() => reject(new Error("Adapter catalog timed out")), 30_000);
    });
    return await Promise.race([adapter.catalog(model), timeout]);
  } finally {
    clearTimeout(timer);
    adapter?.close();
    await rm(cwd, { recursive: true, force: true });
  }
}

class Adapter {
  private readonly child: ReturnType<typeof spawn>;
  private connection?: ClientConnection;
  private mailbox?: ReturnType<typeof openMailbox>;
  private idle?: NodeJS.Timeout;
  private dead = false;
  private sessionId?: string;
  private promptId?: string | number | null;
  private readonly metadata: AcpChat = { messages: [] };
  private options?: SessionConfigOption[] | null;
  private choice: ModelChoice = {};
  private turn?: Turn;
  private readonly opening = new Map<string, AcpChat>();
  lastUsed = 0;
  get busy() { return !!this.turn; }

  constructor(readonly key: string | undefined, private launch: Launch, env: Record<string, string>, daemon: boolean,
    private remove: (worker: Adapter) => void) {
    const childEnv = { ...launch.env };
    if (daemon || env.CRAB_DESKTOP_TOKEN) {
      childEnv.CRAB_DESKTOP_TERMINAL_ID = crypto.randomUUID();
      childEnv.CRAB_DESKTOP_TOKEN = crypto.randomUUID();
      this.mailbox = openMailbox(childEnv, () => this.turn?.output.failedMessage("mailbox"), daemon ? args => {
        if (!this.turn?.local) throw new Error("No active turn");
        return this.turn.local(args);
      } : undefined, () => this.turn?.env);
    }
    try {
      this.child = spawn(launch.file, launch.args, { cwd: launch.cwd, env: childEnv, windowsHide: true, stdio: ["pipe", "pipe", "ignore"] });
    } catch (error) {
      this.mailbox?.();
      throw error;
    }
    const lost = () => this.close(new Error("Agent disconnected. Review the worktree before retrying."));
    this.child.once("error", lost);
    this.child.stdin?.on("error", lost);
    this.child.stdout?.on("error", lost);
    this.child.once("exit", lost);
    this.child.once("close", lost);
  }

  matches(launch: Launch, task: AcpTask) {
    return !this.dead && !this.connection?.signal.aborted && !!task.session && this.sessionId === task.session &&
      isDeepStrictEqual(this.launch, launch) && !(this.choice.model && !task.model || this.choice.effort && !task.effort);
  }

  close(error = new Error("Agent session closed")) {
    if (this.dead) return;
    this.dead = true;
    this.remove(this);
    clearTimeout(this.idle);
    this.mailbox?.();
    this.connection?.close();
    this.child.stdin?.end();
    this.child.kill();
    if (this.child.exitCode === null && !this.child.signalCode) setTimeout(() => {
      if (this.child.exitCode === null && !this.child.signalCode) this.child.kill("SIGKILL");
    }, 1500).unref();
    this.turn?.fail(error);
  }

  start(task: AcpTask, output: AgentOutput, env: Record<string, string>, local: LocalMailbox | undefined, release: () => number) {
    clearTimeout(this.idle);
    const turn = new Turn(output, env, local);
    this.turn = turn;
    turn.chat.session = task.session;
    turn.chat.warm = !!this.connection;
    const child = this.child;
    child.stdout?.resume();
    let timer: NodeJS.Timeout;
    const finish = (error?: unknown) => {
      if (this.turn !== turn) return;
      clearTimeout(timer);
      this.turn = undefined;
      this.promptId = undefined;
      if (error || turn.stopped || !this.key || !turn.chat.session) this.close();
      else {
        this.lastUsed = Date.now();
        this.idle = setTimeout(() => this.close(), release());
        this.idle.unref();
      }
      turn.finish(error);
    };
    turn.fail = finish;
    timer = setTimeout(() => finish(new Error("ACP session setup timed out. Check the adapter version and sign-in.")), 30_000);
    void this.run(turn, task, () => clearTimeout(timer)).then(() => finish(), finish);
    const stop = () => {
      if (this.turn !== turn || turn.stopped) return;
      turn.stopped = true;
      turn.requests.cancel();
      if (!this.connection || !this.sessionId) return finish();
      void this.connection.agent.notify("session/cancel", { sessionId: this.sessionId }).catch(() => finish());
      // A stalled adapter cannot hold Stop indefinitely.
      setTimeout(() => finish(), 750).unref();
    };
    const handle: SubprocessHandle = {
      pid: child.pid ?? -1, fd: -1,
      onData(cb) { turn.data = cb; }, onExit(cb) { turn.exit = cb; },
      write(data) {
        if (data === "\x03") stop();
        else if (!turn.stopped && turn.requests.answer(data)) turn.publish("Request answered\r\n");
      },
      resize() {}, pause: () => { if (this.turn === turn) child.stdout?.pause(); },
      resume: () => { if (this.turn === turn) child.stdout?.resume(); },
      kill: stop, signal: stop, forceKill: () => { if (this.turn === turn) { stop(); finish(); } }, dispose: stop,
    };
    return handle;
  }

  private update({ sessionId, update }: SessionNotification) {
    if (this.dead || this.turn?.stopped) return;
    const metadata = ["available_commands_update", "config_option_update", "current_mode_update", "session_info_update", "usage_update"].includes(update.sessionUpdate);
    if (!this.sessionId) {
      // Ignore replayed history and prompt echoes during session/load.
      if (!metadata || sessionId.length > 1024) return;
      if (!this.opening.has(sessionId) && this.opening.size < 4) this.opening.set(sessionId, { messages: [] });
      const pending = this.opening.get(sessionId);
      if (pending) applyUpdate(pending, update);
      return;
    }
    if (this.sessionId !== sessionId) return;
    if (metadata) {
      if (update.sessionUpdate === "config_option_update") this.options = update.configOptions;
      applyUpdate(this.metadata, update);
    }
    trackActivity(this.metadata, update);
    const turn = this.turn;
    if (turn) turn.publish(applyUpdate(turn.chat, update) || "\r");
  }

  private async connect(task: AcpTask) {
    const { client, methods, ndJsonStream, PROTOCOL_VERSION } = await import("@agentclientprotocol/sdk");
    if (this.dead) throw new Error("Agent session stopped");
    const transport = ndJsonStream(Writable.toWeb(this.child.stdin!), Readable.toWeb(this.child.stdout!) as ReadableStream<Uint8Array>);
    // Elicitations can name the enclosing JSON-RPC request instead of the
    // session. Accept that scope only for our currently outstanding prompt.
    const writer = transport.writable.getWriter();
    transport.writable = new WritableStream({
      write: message => {
        if ("method" in message && message.method === "session/prompt" && "id" in message) this.promptId = message.id;
        return writer.write(message);
      },
      close: () => writer.close(), abort: reason => writer.abort(reason),
    });
    const session = methods.agent.session;
    const connection = this.connection = client({ name: "crab-desktop" })
      .onNotification(methods.client.session.update, ({ params }) => this.update(params))
      .onRequest(methods.client.session.requestPermission, ({ params, signal }) =>
        this.turn && !this.turn.stopped && this.sessionId === params.sessionId
          ? this.turn.requests.permission(params, signal) : { outcome: { outcome: "cancelled" } })
      .onRequest(methods.client.elicitation.create, ({ params, signal }) =>
        this.turn && !this.turn.stopped && this.sessionId && this.promptId != null &&
          ("sessionId" in params ? params.sessionId === this.sessionId : params.requestId === this.promptId)
          ? this.turn.requests.form(params, signal) : { action: "cancel" })
      .connect(transport);
    void connection.closed.then(() => this.close(new Error("Agent disconnected. Review the worktree before retrying.")));
    const ctx = connection.agent;
    const init = await ctx.request(methods.agent.initialize, { protocolVersion: PROTOCOL_VERSION, clientCapabilities: {
      session: { notices: {}, compaction: {}, configOptions: { boolean: {} } }, plan: {}, subagents: {}, elicitation: { form: {} },
    } });
    if (init.protocolVersion !== PROTOCOL_VERSION) throw new Error("Incompatible ACP version");
    const caps = init.agentCapabilities;
    const start = { cwd: this.launch.cwd, mcpServers: [] };
    const sessionId = task.session;
    if (sessionId && !caps?.sessionCapabilities?.resume && !caps?.loadSession) throw new Error("This adapter cannot resume the session");
    const opened = !sessionId ? await ctx.request<NewSessionResponse>(session.new, start)
      : caps?.sessionCapabilities?.resume ? await ctx.request(session.resume, { ...start, sessionId })
      : await ctx.request(session.load, { ...start, sessionId });
    const id = sessionId ?? (opened && "sessionId" in opened && opened.sessionId);
    if (!id || typeof id !== "string" || id.length > 1024 || /\p{Cc}/u.test(id)) throw new Error("Missing ACP session ID");
    this.sessionId = id;
    if (caps?.loadSession || caps?.sessionCapabilities?.resume) {
      this.metadata.session = id;
      if (this.turn) this.turn.chat.session = id;
    }
    Object.assign(this.metadata, this.opening.get(id));
    this.opening.clear();
    this.metadata.mode ??= opened?.modes?.currentModeId.slice(0, 128);
    this.options = opened?.configOptions;
    if (this.options && !this.metadata.settings) applyUpdate(this.metadata, { sessionUpdate: "config_option_update", configOptions: this.options });
    const steering = init._meta?.steering;
    this.metadata.steering = !!steering && typeof steering === "object" && "supported" in steering && steering.supported === true;
  }

  async catalog(model?: string) {
    await this.connect({ prompt: "" });
    if (model) await this.configure({ model });
    const { models, levels, settings } = this.metadata;
    return { models, levels, model: settings?.find(row => row.category === "model")?.value };
  }

  private async run(turn: Turn, task: AcpTask, ready: () => void) {
    const warm = !!this.connection;
    if (!warm) await this.connect(task);
    if (turn.stopped || this.dead) return;
    await this.configure(task);
    this.choice = { model: task.model, effort: task.effort };
    Object.assign(turn.chat, this.metadata, { messages: turn.chat.messages, warm });
    if (turn.stopped || this.dead) return;
    ready();
    turn.publish("\r");
    await turn.prompt(this.connection!.agent, this.sessionId!, task.prompt);
  }

  private async configure(task: ModelChoice) {
    const ctx = this.connection!.agent;
    const sessionId = this.sessionId!;
    for (const [category, value] of [["model", task.model], ["thought_level", task.effort]] as const) {
      if (!value) continue;
      const option = this.options?.find(o => o.category === category || o.id === category);
      if (!option) throw new Error("This adapter does not advertise " + category + ". Choose the agent default.");
      if (option.currentValue !== value) {
        this.options = (await ctx.request("session/set_config_option", { sessionId, configId: option.id, value })).configOptions;
        applyUpdate(this.metadata, { sessionUpdate: "config_option_update", configOptions: this.options });
      }
    }
  }
}

class Turn {
  readonly chat: AcpChat = { messages: [] };
  readonly requests = new AcpRequests(this.chat, text => this.publish(text));
  stopped = false;
  data?: (text: string) => void;
  exit?: (code: number) => void;
  fail!: (reason: Error) => void;
  private done = false;

  constructor(readonly output: AgentOutput, readonly env: Record<string, string>, readonly local?: LocalMailbox) {
    output.result.acp = this.chat;
  }

  publish(text: string) {
    const clean = stripVTControlCharacters(text).replace(/\p{Cc}/gu, c => "\r\n\t".includes(c) ? c : " ");
    if (this.done || !clean) return;
    const result = this.output.result;
    result.output = (result.output + clean).slice(-65536);
    this.data?.(clean);
  }

  finish(error?: unknown) {
    this.output.control = undefined;
    this.requests.cancel();
    for (const input of this.chat.inputs ?? []) if (input.state === "queued") input.state = "failed";
    if (!this.stopped && error) {
      this.chat.error = error instanceof Error ? error.message.slice(0, 1024) : "ACP connection closed";
      this.publish("\r\n" + this.chat.error + "\r\n");
    }
    this.done = true;
    this.exit?.(this.stopped ? 130 : error ? 1 : 0);
  }

  async prompt(ctx: ClientConnection["agent"], sessionId: string, text: string) {
    type Input = NonNullable<AcpChat["inputs"]>[number];
    const waiting: { text: string; input: Input }[] = [];
    let interrupt = false;
    const inputs: Input[] = this.chat.inputs = [];
    this.output.control = async (message, { mode, display }) => {
      if (this.stopped || this.done || typeof message !== "string" || typeof display !== "string" || !message.trim() || message.length > 65536 || !display.trim() ||
          display.length > 4096 || inputs.length >= 16 || !["queue", "interrupt", "steer"].includes(mode)) throw new Error("Cannot deliver this message");
      const input: Input = { text: display, state: "queued", at: Date.now() };
      if (mode === "steer") {
        if (!this.chat.steering) throw new Error("Steering unavailable");
        const result = await ctx.request<{ outcome: string }>("_session/steering", {
          sessionId, prompt: [{ type: "text", text: message }], _meta: { steering: { idleBehavior: "promptRequired" } },
        });
        if (this.done || this.stopped || result.outcome !== "injected") throw new Error("Steering was not accepted");
        input.state = "sent";
      } else {
        if (mode === "interrupt" && (interrupt || waiting.length)) throw new Error("A follow-up is already queued");
        waiting.push({ text: message, input });
        if (mode === "interrupt") {
          interrupt = true;
          this.requests.cancel();
          void ctx.notify("session/cancel", { sessionId }).catch(error => this.fail(error));
        }
      }
      inputs.push(input);
      this.publish("\r");
      return { accepted: true };
    };
    while (!this.stopped && !this.done) {
      const done = await ctx.request("session/prompt", { sessionId, prompt: [{ type: "text", text }] });
      this.requests.cancel();
      if (this.stopped || this.done) return;
      if (done.usage) {
        const usage = this.chat.usage ??= { inputTokens: 0, outputTokens: 0, totalTokens: 0 };
        for (const key of ["inputTokens", "outputTokens", "totalTokens", "cachedReadTokens", "cachedWriteTokens", "thoughtTokens"] as const) {
          const n = done.usage[key];
          if (n != null && Number.isSafeInteger(n) && n >= 0) usage[key] = (usage[key] ?? 0) + n;
        }
      }
      if (done.stopReason !== "end_turn" && !(interrupt && done.stopReason === "cancelled")) throw new Error("Agent stopped: " + done.stopReason);
      const next = waiting.shift();
      if (!next) {
        if (!this.chat.messages.length) throw new Error("The adapter ended the turn without output. Check the selected model and adapter version.");
        return;
      }
      interrupt = false;
      text = next.text;
      next.input.state = "sent";
      next.input.at = Date.now();
      this.publish("\r\n");
    }
  }
}
