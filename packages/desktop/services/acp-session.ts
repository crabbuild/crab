import { spawn } from "node:child_process";
import { Readable, Writable } from "node:stream";
import { stripVTControlCharacters } from "node:util";
import type { NewSessionResponse, SetSessionConfigOptionResponse, RequestPermissionResponse } from "@agentclientprotocol/sdk";
import { applyUpdate, toolSnapshot, type AcpChat } from "./acp-chat";
import type { SubprocessHandle } from "./daemon/types";
import type { AgentResult } from "./terminal-agent-output";
import type { ModelChoice } from "./terminal-providers";

export interface AcpTask extends ModelChoice {
  prompt: string;
  session?: string;
}

// Use private pipes for JSON-RPC. The terminal receives display text only.
// Terminal input cannot reach the adapter or grant an unrelated permission.
export function spawnAcp(file: string, args: string[], cwd: string, env: Record<string, string>, task: AcpTask, result: AgentResult): SubprocessHandle {
  const child = spawn(file, args, { cwd, env, windowsHide: true, stdio: ["pipe", "pipe", "ignore"] });
  const chat: AcpChat = { messages: [] };
  result.acp = chat;
  let onData: (data: string) => void;
  let onExit: (code: number) => void;
  let cancel: (() => Promise<void>) | undefined;
  let stopped = false;
  const permissions: { request: NonNullable<AcpChat["permission"]>; resolve: (response: RequestPermissionResponse) => void }[] = [];
  const publish = (text: string) => {
    const clean = stripVTControlCharacters(text).replace(/\p{Cc}/gu, c => "\r\n\t".includes(c) ? c : " ");
    if (!clean) return;
    result.output = (result.output + clean).slice(-65536);
    onData(clean);
  };
  function answer(optionId?: string) {
    permissions.shift()?.resolve({ outcome: optionId !== undefined ? { outcome: "selected", optionId } : { outcome: "cancelled" } });
    chat.permission = permissions[0]?.request;
  }
  function cancelPermissions() {
    while (permissions.length) answer();
  }
  function terminate() {
    child.kill();
    if (child.exitCode === null && !child.signalCode) setTimeout(() => child.kill("SIGKILL"), 1500).unref();
  }
  function stop() {
    if (stopped) return;
    stopped = true;
    cancelPermissions();
    if (cancel) void cancel().catch(() => {});
    // Allow the cancel notification to flush, even for a stalled adapter.
    setTimeout(terminate, 250).unref();
  }
  async function run() {
    const { client, methods, ndJsonStream, PROTOCOL_VERSION } = await import("@agentclientprotocol/sdk");
    if (stopped) return;
    const transport = ndJsonStream(Writable.toWeb(child.stdin), Readable.toWeb(child.stdout) as ReadableStream<Uint8Array>);
    const session = methods.agent.session;
    let active: string | undefined;
    // Some adapters announce commands or usage before session/new returns.
    // Keep only bounded display state until the negotiated ID is known.
    const opening = new Map<string, AcpChat>();
    let ready = false;
    const timeout = setTimeout(() => {
      chat.error = "ACP session setup timed out. Check the adapter version and sign-in.";
      terminate();
    }, 30_000);
    try {
      await client({ name: "crab-desktop" })
        .onNotification(methods.client.session.update, ({ params }) => {
          if (stopped) return;
          const { sessionId, update } = params;
          if (!ready) {
            if (sessionId.length > 1024 || !["available_commands_update", "config_option_update", "current_mode_update", "session_info_update", "usage_update"].includes(update.sessionUpdate)) return;
            if (!opening.has(sessionId) && opening.size < 4) opening.set(sessionId, { messages: [] });
            const pending = opening.get(sessionId);
            if (pending) applyUpdate(pending, update);
          } else if (active === sessionId) publish(applyUpdate(chat, update));
        })
        .onRequest(methods.client.session.requestPermission, ({ params }) => {
          if (stopped || !active || active !== params.sessionId || permissions.length >= 8) return { outcome: { outcome: "cancelled" } };
          const { toolCall } = params;
          if (toolCall.toolCallId.length > 512 || (toolCall.title?.length ?? 0) > 4096 || params.options.length > 16 ||
            new Set(params.options.map(o => o.optionId)).size !== params.options.length ||
            params.options.some(o => o.name.length > 256 || !o.optionId || o.optionId.length > 256)) return { outcome: { outcome: "cancelled" } };
          const options = params.options.map(({ optionId, name, kind }) => ({ optionId, name, kind }));
          const previous = chat.messages.find(row => row.sessionUpdate === "tool_call" && row.toolCallId === toolCall.toolCallId);
          const tool = toolSnapshot(toolCall, previous?.sessionUpdate === "tool_call" ? previous : undefined);
          const request = { id: crypto.randomUUID(), ...tool, options };
          return new Promise<RequestPermissionResponse>(resolve => {
            permissions.push({ request, resolve });
            chat.permission = permissions[0].request;
            publish("\r\nPermission required: " + tool.title + "\r\n");
          });
        })
        .connectWith(transport, async ctx => {
          const init = await ctx.request(methods.agent.initialize, { protocolVersion: PROTOCOL_VERSION, clientCapabilities: {
            session: { notices: {}, compaction: {}, configOptions: { boolean: {} } }, plan: {}, subagents: {},
          } });
          if (init.protocolVersion !== PROTOCOL_VERSION) throw new Error("Incompatible ACP version");
          const caps = init.agentCapabilities;
          const start = { cwd, mcpServers: [] };
          const sessionId = task.session;
          if (sessionId && !caps?.sessionCapabilities?.resume && !caps?.loadSession) throw new Error("This adapter cannot resume the session");
          const opened = !sessionId ? await ctx.request<NewSessionResponse>(session.new, start)
            : caps?.sessionCapabilities?.resume ? await ctx.request(session.resume, { ...start, sessionId })
            : await ctx.request(session.load, { ...start, sessionId });
          const id = sessionId ?? (opened && "sessionId" in opened && opened.sessionId);
          if (!id || typeof id !== "string" || id.length > 1024 || /\p{Cc}/u.test(id)) throw new Error("Missing ACP session ID");
          if (caps?.loadSession || caps?.sessionCapabilities?.resume) chat.session = id;
          Object.assign(chat, opening.get(id));
          opening.clear();
          ready = true;
          active = id;
          chat.mode ??= opened?.modes?.currentModeId.slice(0, 128);
          let options = opened?.configOptions;
          if (options && !chat.settings) applyUpdate(chat, { sessionUpdate: "config_option_update", configOptions: options });
          for (const [category, value] of [["model", task.model], ["thought_level", task.effort]] as const) {
            if (!value) continue;
            const option = options?.find(o => o.category === category || o.id === category);
            if (!option) throw new Error("This adapter does not advertise " + category + ". Choose the agent default.");
            if (option.currentValue !== value) {
              options = (await ctx.request<SetSessionConfigOptionResponse>(session.setConfigOption, { sessionId: id, configId: option.id, value })).configOptions;
              applyUpdate(chat, { sessionUpdate: "config_option_update", configOptions: options });
            }
          }
          clearTimeout(timeout);
          if (stopped) return;
          cancel = () => ctx.notify(session.cancel, { sessionId: id });
          const done = await ctx.request(session.prompt, { sessionId: id, prompt: [{ type: "text", text: task.prompt }] });
          active = undefined;
          if (done.usage) {
            const { inputTokens, outputTokens, totalTokens } = done.usage;
            chat.usage = { inputTokens, outputTokens, totalTokens };
          }
          if (done.stopReason !== "end_turn") throw new Error("Agent stopped: " + done.stopReason);
          if (!chat.messages.length) throw new Error("The adapter ended the turn without output. Check the selected model and adapter version.");
        });
    } finally {
      clearTimeout(timeout);
    }
  }
  function finish(code: number, error?: unknown) {
    if (!stopped && code) {
      chat.error ??= error instanceof Error ? error.message.slice(0, 1024) : "ACP connection closed";
      publish("\r\n" + chat.error + "\r\n");
    }
    cancelPermissions();
    child.stdin.end();
    terminate();
    onExit(stopped ? 130 : code);
  }
  const failed = new Promise<never>((_, reject) => {
    child.once("error", reject);
    child.stdin.on("error", reject);
    child.once("close", () => reject(new Error("ACP adapter exited before completing the turn.")));
  });
  void Promise.race([run(), failed]).then(() => finish(0), error => finish(1, error));
  return {
    pid: child.pid ?? -1, fd: -1,
    onData(cb) { onData = cb; }, onExit(cb) { onExit = cb; },
    write(data) {
      const pending = chat.permission;
      if (!pending || !data.startsWith(pending.id + ":")) return;
      const option = pending.options.find(o => pending.id + ":" + o.optionId === data);
      if (!option && data !== pending.id + ":") return;
      answer(option?.optionId);
      publish("Permission answered\r\n");
    },
    resize() {}, pause() { child.stdout.pause(); }, resume() { child.stdout.resume(); },
    kill: stop, signal: stop, forceKill() { stop(); child.kill("SIGKILL"); }, dispose() { cancelPermissions(); },
  };
}
