import { DeliveryQueue } from "./terminal-delivery";
import { openMailbox } from "./terminal-mailbox";
import { stripVTControlCharacters } from "node:util";

import { checkoutSnapshot, type CheckoutSnapshot } from "./terminal-checkpoints";

export interface AgentResult {
  snapshot?: CheckoutSnapshot;
  mail?: DeliveryQueue["status"];
  recovered?: boolean;
  session?: string;
  report?: string;
  messagingFailed?: boolean;
  exitCode?: number;
  output: string;
}

function object(value: unknown): Record<string, unknown> {
  return value && typeof value === "object" ? value as Record<string, unknown> : {};
}

function text(value: unknown) {
  return typeof value === "string" ? value : "";
}

// Tool failures can happen before a request reaches Desktop. Match only
// direct commands in structured tool events, never report or output text.
const messagingCommand = /^(?:(?:\S*\/)?(?:ba|z)?sh\s+-[a-z]*c\s+['"])?(?:\S*\/)?crab\s+terminal\s+(?:receive|send\s+parent)(?:\s|['"]|$)/;

export const sessionIdPattern = /^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/i;

// Consume the CLI's machine-readable envelope, never infer a session ID
// from a command, model response, or the user's most recent conversation.
export class AgentOutput {
  readonly result: AgentResult = { output: "" };
  private partial = "";
  private oversized = false;
  private answer = "";
  private completed = false;
  private messagingTools = new Set<string>();

  private finalizing?: Promise<AgentResult>;
  constructor(private readonly agent: "codex" | "claude", private readonly cwd?: string,
    private readonly save?: (result: AgentResult) => void) {}

  private queue?: DeliveryQueue;
  closeMailbox?: () => void;

  startMailbox(env: Record<string, string>) {
    // A daemon can outlive Desktop. This key authorizes only the private
    // mailbox, never the command channel belonging to a parent shell.
    env.CRAB_DESKTOP_TOKEN = crypto.randomUUID();
    const queue = this.queue = new DeliveryQueue();
    this.result.mail = queue.status;
    this.closeMailbox = openMailbox(env, () => { this.result.messagingFailed = true; }, args => {
      if (args[0] === "receive") return queue.receive();
      const text = args[2];
      if (!text.trim() || text.length > 4096 || this.result.report) throw new Error("Send one final report up to 4096 characters");
      this.result.report = text;
      return { queued: true };
    });
  }

  message(text?: string) {
    if (!this.queue) throw new Error("Agent mailbox unavailable");
    if (text !== undefined) {
      if (this.result.exitCode !== undefined) throw new Error("Agent exited");
      this.queue.send(text);
    }
    return this.queue.status;
  }

  read() { return this.finalizing ?? this.result; }

  feed(chunk: string) {
    const lines = (this.partial + chunk).split("\n");
    this.partial = lines.pop() ?? "";
    let output = "";
    for (const line of lines) {
      if (!this.oversized && line.length <= 1024 * 1024) {
        const text = this.line(stripVTControlCharacters(line).replace(/\r/g, ""));
        if (text) output += text.replace(/[\p{Cc}]/gu, c => c === "\n" ? "\r\n" : " ") + "\r\n";
      }
      this.oversized = false;
    }
    if (this.partial.length > 1024 * 1024) {
      this.partial = "";
      this.oversized = true;
    }
    this.result.output = (this.result.output + output).slice(-65536);
    return output;
  }

  finish(code: number) {
    this.closeMailbox?.();
    this.closeMailbox = undefined;
    if (this.queue?.status.queued) this.result.messagingFailed = true;
    this.queue = undefined;
    this.feed("\n");
    this.result.exitCode = code;
    if (this.cwd) this.finalizing = checkoutSnapshot(this.cwd).then(snapshot => {
      this.result.snapshot = snapshot;
      this.save?.(this.result);
      return this.result;
    });
    if (!this.result.report && !code && this.completed && this.answer) this.result.report = this.answer;
  }

  private line(line: string): string {
    if (!line.startsWith("{")) return line;
    let event: Record<string, unknown>;
    try { event = object(JSON.parse(line)); } catch { return line; }
    const codex = this.agent === "codex";
    const start = codex ? event.type === "thread.started" : event.type === "system" && event.subtype === "init";
    const session = codex ? event.thread_id : event.session_id;
    if (start && typeof session === "string" && sessionIdPattern.test(session)) {
      if (!this.result.session) { this.result.session = session; this.save?.(this.result); }
      return "Session started";
    }
    const item = object(event.item);
    if (event.type === "turn.failed" || event.is_error || event.type === "error") {
      this.completed = false;
      return text(event.message) || text(object(event.error).message) || text(event.result) || "Agent error";
    }
    if (codex && event.type === "turn.completed") this.completed = true;
    const answer = codex
      ? event.type === "item.completed" && item.type === "agent_message" && text(item.text)
      : event.type === "result" && text(event.result);
    if (answer) {
      this.answer = answer.trim().slice(0, 4096);
      this.completed = !codex;
      return answer;
    }
    if (codex && item.type === "command_execution") {
      if (event.type === "item.completed" && (item.status === "failed" || typeof item.exit_code === "number" && item.exit_code !== 0)
          && messagingCommand.test(text(item.command))) this.result.messagingFailed = true;
      return event.type === "item.started" ? text(item.command) : text(item.aggregated_output).slice(-8192);
    }
    const content = object(event.message).content;
    if (!codex && Array.isArray(content)) {
      for (const part of content.map(object)) {
        if (event.type === "assistant" && part.type === "tool_use" && part.name === "Bash" && text(part.id)
            && messagingCommand.test(text(object(part.input).command))) this.messagingTools.add(text(part.id));
        if (event.type === "user" && part.type === "tool_result" && this.messagingTools.delete(text(part.tool_use_id))
            && part.is_error === true) this.result.messagingFailed = true;
      }
      if (event.type !== "assistant") return "";
      return content.map(part => text(object(part).name) || text(object(part).text)).filter(Boolean).join("\n");
    }
    return "";
  }
}
