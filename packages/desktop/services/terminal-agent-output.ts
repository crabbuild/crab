import { providers, validSession, type Provider } from "./terminal-providers";
import { DeliveryQueue, deliveryFailure, type DeliveryFailure } from "./terminal-delivery";
import { openMailbox } from "./terminal-mailbox";
import { stripVTControlCharacters } from "node:util";

import { checkoutSnapshot, type CheckoutSnapshot } from "./terminal-checkpoints";

export interface AgentResult {
  acp?: import("./acp-chat").AcpChat;
  snapshot?: CheckoutSnapshot;
  mail?: DeliveryQueue["status"];
  recovered?: boolean;
  session?: string;
  report?: string;
  finalAnswer?: string;
  messagingFailed?: boolean;
  messageFailure?: DeliveryFailure;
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
const messagingCommand = /^(?:(?:\S*\/)?(?:ba|z)?sh\s+-[a-z]*c\s+['"])?(?:\S*\/)?crab\s+agent\s+(receive|ack|send(?=\s+parent\b)|ask(?=\s+parent\b))(?:\s|['"]|$)/;

// Consume the CLI's machine-readable envelope, never infer a session ID
// from a command, model response, or the user's most recent conversation.
export class AgentOutput {
  readonly result: AgentResult = { output: "" };
  private partial = "";
  private oversized = false;
  private answer = "";
  private completed = false;
  private lastTool?: string;
  private messagingTools = new Map<string, DeliveryFailure>();

  failedMessage(reason: DeliveryFailure) {
    this.result.messagingFailed = true;
    this.result.messageFailure = reason;
  }

  private trackTool(id: string, command: string) {
    const reason = deliveryFailure(messagingCommand.exec(command)?.[1]);
    if (reason) this.messagingTools.set(id, reason);
  }

  private finishTool(id: string, failed: boolean) {
    const reason = this.messagingTools.get(id);
    this.messagingTools.delete(id);
    if (failed && reason) this.failedMessage(reason);
  }

  private failedCommand(command: string) {
    const reason = deliveryFailure(messagingCommand.exec(command)?.[1]);
    if (reason) this.failedMessage(reason);
  }

  private finalizing?: Promise<AgentResult>;
  constructor(private readonly agent: Provider, private readonly cwd?: string,
    private readonly save?: (result: AgentResult) => void) {}

  private queue?: DeliveryQueue;
  closeMailbox?: ReturnType<typeof openMailbox>;

  control?: (text: string, delivery: import("./acp-chat").AcpDelivery) => Promise<{ accepted: boolean }>;

  steer(text: string, delivery?: import("./acp-chat").AcpDelivery) {
    if (delivery) {
      if (!this.control) throw new Error("Agent is not accepting messages");
      return this.control(text, delivery);
    }
    if (this.agent !== "pi" || !this.closeMailbox) throw new Error("Pi steering unavailable");
    return this.closeMailbox.steer(text);
  }

  startMailbox(env: Record<string, string>) {
    // A daemon can outlive Desktop. This key authorizes only the private
    // mailbox, never the command channel belonging to a parent shell.
    env.CRAB_DESKTOP_TOKEN = crypto.randomUUID();
    this.closeMailbox = openMailbox(env, () => this.failedMessage("mailbox"), this.startQueue());
  }

  startQueue() {
    const queue = this.queue = new DeliveryQueue();
    this.result.mail = queue.status;
    return (args: string[]) => {
      if (args[0] === "receive") return queue.receive();
      if (args[0] === "ask") return queue.ask(args[2]);
      if (args[0] === "ack") return queue.ack(args[1]);
      const text = args[2];
      if (!text.trim() || text.length > 4096 || this.result.report) throw new Error("Send one final report up to 4096 characters");
      this.result.report = text;
      return { queued: true };
    };
  }

  message(text?: string, questionId?: string) {
    if (!this.queue) throw new Error("Agent mailbox unavailable");
    if (text !== undefined) {
      if (this.result.exitCode !== undefined) throw new Error("Agent exited");
      this.queue.send(text, questionId);
    }
    return this.queue.status;
  }

  read() { return this.finalizing ?? this.result; }

  feed(chunk: string) {
    // Tool events span many PTY reads. Scan each fragment only once and
    // discard an oversized event through its newline, never just its prefix.
    const limit = 1024 * 1024;
    const lines = chunk.split("\n");
    const tail = lines.pop() ?? "";
    if (lines.length) {
      lines[0] = this.partial + lines[0];
      this.partial = "";
    }
    let output = "";
    let display = "";
    for (const line of lines) {
      if (!this.oversized && line.length <= limit) {
        const entry = this.line(stripVTControlCharacters(line).replace(/\r/g, ""));
        const raw = typeof entry === "string" ? entry : entry.text;
        if (!raw) continue;
        const clean = stripVTControlCharacters(raw).replace(/[\p{Cc}]/gu, c => c === "\n" ? "\r\n" : " ");
        output += clean + "\r\n";
        // Keep the diagnostic tail for read and Peek. Only the PTY view
        // abbreviates tool output, and only Desktop supplies escape codes.
        if (typeof entry === "string") {
          this.lastTool = undefined;
          display += clean + "\r\n";
        } else if (entry.kind === "start") display += "\x1b[1m" + providers[this.agent].name + "\x1b[0m · Background task\r\n\r\n";
        else if (entry.kind === "command") {
          const mail = messagingCommand.exec(clean)?.[1];
          if (mail === "receive" && this.lastTool === mail) continue;
          this.lastTool = mail;
          const command = mail === "receive" ? "Check inbox" : mail === "send" ? "Report to parent" :
            mail === "ask" ? "Ask parent" : mail === "ack" ? "Acknowledge reply" : clean.replace(/\s+/g, " ").trim();
          display += "\x1b[2m› " + (command.length > 160 ? command.slice(0, 159) + "…" : command) + "\x1b[0m\r\n";
        } else {
          if (entry.kind === "receipt") continue;
          const lines = clean.trimEnd().split("\r\n");
          const tail = lines.slice(-3).join("\r\n").slice(-360);
          if (tail) display += "\x1b[2m" + (tail.length < clean.trimEnd().length ? "… " : "") + tail + "\x1b[0m\r\n";
        }
      }
      this.oversized = false;
    }
    if (!this.oversized) this.partial += tail;
    if (this.partial.length > limit) {
      this.partial = "";
      this.oversized = true;
    }
    if (output) this.result.output = (this.result.output + output).slice(-65536);
    return display;
  }

  finish(code: number) {
    this.closeMailbox?.();
    this.closeMailbox = undefined;
    const question = this.queue?.status.question;
    if (!this.result.messageFailure) {
      if (this.queue?.status.queued) this.failedMessage("interrupted");
      else if (question && !question.acknowledgedAt) this.failedMessage(question.answeredAt ? "unacknowledged" : "unanswered");
    }
    this.queue = undefined;
    const chat = this.result.acp;
    if (chat) {
      if (validSession(chat.session, this.agent)) this.result.session = chat.session;
      const last = [...chat.messages].reverse().find(row => row.sessionUpdate === "agent_message_chunk" && row.content.type === "text");
      this.answer = last?.sessionUpdate === "agent_message_chunk" && last.content.type === "text" ? last.content.text.trim().slice(0, 4096) : "";
      this.completed = code === 0;
    } else this.feed("\n");
    this.result.exitCode = code;
    if (this.cwd) this.finalizing = checkoutSnapshot(this.cwd).then(snapshot => {
      this.result.snapshot = snapshot;
      this.save?.(this.result);
      return this.result;
    });
    // Mailbox reports may contain progress. Only the provider completion
    // event supplies the answer used to draft a review reply.
    if (!code && this.completed && this.answer) {
      this.result.finalAnswer = this.answer;
      this.result.report ??= this.answer;
    }
  }

  private session(id: unknown) {
    if (!this.result.session && validSession(id, this.agent)) {
      this.result.session = id;
      this.save?.(this.result);
      return { kind: "start", text: "Session started" };
    }
    return "";
  }

  private pi(event: Record<string, unknown>) {
    if (event.type === "session") return this.session(event.id);
    if (event.type === "tool_execution_start") {
      const command = text(object(event.args).command);
      if (event.toolName === "bash") this.trackTool(text(event.toolCallId), command);
      return { kind: "command", text: command || text(event.toolName) };
    }
    if (event.type === "tool_execution_end") this.finishTool(text(event.toolCallId), !!event.isError);
    if (event.type === "agent_start") this.completed = false;
    if (event.type !== "agent_end" || !Array.isArray(event.messages)) return "";
    const last = object(event.messages.at(-1));
    this.completed = last.role === "assistant" && last.stopReason === "stop";
    if (!this.completed || !Array.isArray(last.content)) return text(last.errorMessage);
    const answer = last.content.map(object).filter(p => p.type === "text").map(p => text(p.text)).join("");
    this.answer = answer.trim().slice(0, 4096);
    return answer;
  }

  private openCode(event: Record<string, unknown>) {
    const part = object(event.part);
    if (event.type === "step_start") {
      this.completed = false;
      this.answer = "";
      return this.session(event.sessionID);
    }
    if (event.type === "tool_use") {
      const state = object(part.state);
      const command = text(object(state.input).command);
      if (part.tool === "bash" && state.status === "error") this.failedCommand(command);
      return { kind: "command", text: command || text(part.tool) };
    }
    if (event.type === "text") {
      const answer = text(part.text);
      this.answer = (this.answer + answer).slice(0, 4096);
      return answer;
    }
    if (event.type === "step_finish") {
      this.completed = part.reason === "stop";
      this.answer = this.answer.trim();
    }
    return "";
  }

  private antigravity(event: Record<string, unknown>) {
    if (event.event === "init") return this.session(event.conversation_id);
    if (event.event === "step_update") {
      const step = object(event.step_update);
      const tool = object(step.tool_info);
      const command = text(object(tool.parameters).CommandLine);
      if (tool.name === "run_command" && tool.error) this.failedCommand(command);
      return step.state === "DONE" ? { kind: "command", text: command || text(step.tool_name) } : "";
    }
    if (event.event !== "result") return "";
    const result = object(event.result);
    this.session(result.conversation_id);
    this.completed = result.status === "SUCCESS";
    if (!this.completed) return text(result.error) || text(result.status) || "Agent error";
    const answer = text(result.response);
    this.answer = answer.trim().slice(0, 4096);
    return answer;
  }

  private line(line: string) {
    if (!line.startsWith("{")) return line;
    let event: Record<string, unknown>;
    try { event = object(JSON.parse(line)); } catch { return line; }
    if (event.type === "turn.failed" || event.is_error || event.type === "error") {
      this.completed = false;
      const error = object(event.error);
      return text(event.message) || text(error.message) || text(object(error.data).message) || text(event.result) || "Agent error";
    }
    if (this.agent === "antigravity") return this.antigravity(event);
    if (this.agent === "pi") return this.pi(event);
    if (this.agent === "opencode") return this.openCode(event);
    const codex = this.agent === "codex";
    if (codex && event.type === "thread.started") return this.session(event.thread_id);
    if (!codex && event.type === "system" && event.subtype === "init") return this.session(event.session_id);
    const item = object(event.item);
    if (codex && event.type === "turn.completed") this.completed = true;
    const answer = codex
      ? event.type === "item.completed" && item.type === "agent_message" && text(item.text)
      : event.type === "result" && text(event.result);
    if (answer) {
      // Claude echoes the last assistant message in its final result.
      // Only the result confirms completion, even when already displayed.
      const echoed = !codex && this.answer === answer.trim();
      this.answer = answer.trim().slice(0, 4096);
      this.completed = !codex;
      return echoed ? "" : answer;
    }
    if (codex && item.type === "command_execution") {
      const command = text(item.command);
      if (event.type === "item.started") return { kind: "command", text: command };
      const failed = item.status === "failed" || typeof item.exit_code === "number" && item.exit_code !== 0;
      if (event.type === "item.completed" && failed) this.failedCommand(command);
      return { kind: !failed && messagingCommand.test(command) ? "receipt" : "output", text: text(item.aggregated_output).slice(-8192) };
    }
    const content = object(event.message).content;
    if (!codex && Array.isArray(content)) {
      for (const part of content.map(object)) {
        if (event.type === "assistant" && part.type === "tool_use" && part.name === "Bash" && text(part.id)) {
          this.trackTool(text(part.id), text(object(part.input).command));
        }
        if (event.type === "user" && part.type === "tool_result") this.finishTool(text(part.tool_use_id), part.is_error === true);
      }
      if (event.type !== "assistant") return "";
      const preview = content.map(part => text(object(part).name) || text(object(part).text)).filter(Boolean).join("\n");
      this.completed = false;
      this.answer = preview.trim();
      return preview;
    }
    return "";
  }
}
