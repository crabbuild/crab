import type { SessionUpdate, ToolCallUpdate } from "@agentclientprotocol/sdk";
import type { AcpChat } from "./acp-chat";

export type Execution = { command?: string; cwd?: string; output?: string; exit?: number };
export type Activity = { id: string; kind: "shell" | "subagent"; title: string; status: string; at: number };

function object(value: unknown) {
  return typeof value === "object" && value ? value as Record<string, unknown> : {};
}
function text(...fields: unknown[]) {
  return fields.find((v): v is string => typeof v === "string" && !!v);
}

// Normalize only named, displayable execution fields. Standard ACP content
// takes precedence over duplicate output supplied by a provider extension.
export function execution(update: ToolCallUpdate, previous?: Execution): Execution | undefined {
  const input = object(update.rawInput);
  const output = object(update.rawOutput);
  const metadata = object(output.metadata);
  const meta = update._meta;
  const command = text(input.command, input.CommandLine, input.commandLine, input.command_line)?.slice(0, 2048) ?? previous?.command;
  const cwd = text(input.cwd, input.Cwd, input.WorkingDirectory, input.workingDir, input.working_dir)?.slice(0, 512) ?? previous?.cwd;
  const exit = [output.exitCode, output.exit_code, metadata.exit, object(meta?.terminal_exit).exit_code]
    .find((value): value is number => Number.isSafeInteger(value)) ?? previous?.exit;
  const chunk = text(object(meta?.terminal_output).data);
  const stream = text(output.stdout, output.combinedOutput, output.combined_output, output.output, metadata.output);
  const body = stream ?? (chunk ? (previous?.output ?? "") + chunk : previous?.output);
  if (!command && !cwd && !body && exit == null) return;
  return { command, cwd, exit, output: body?.slice(-8192) };
}

export function trackActivity(chat: AcpChat, update: SessionUpdate) {
  const tasks = chat.tasks ?? [];
  let task: Activity;
  if (update.sessionUpdate === "subagent_update") {
    const id = update.sessionId;
    if (id.length > 512) return;
    const old = tasks.find(t => t.kind === "subagent" && t.id === id);
    task = { id, kind: "subagent", title: update.title?.slice(0, 128) || old?.title || "Subagent",
      status: update.state?.state.slice(0, 64) ?? old?.status ?? "unknown", at: Date.now() };
  } else if (update.sessionUpdate === "tool_call" || update.sessionUpdate === "tool_call_update") {
    // OpenCode may finish a launch call while its shell is still running.
    const metadata = object(object(update.rawOutput).metadata);
    const id = text(metadata.shellID);
    if (!id || id.length > 256) return;
    const old = tasks.find(t => t.kind === "shell" && t.id === id);
    const status = metadata.killed ? "killed" : Number.isSafeInteger(metadata.exit) ? metadata.exit === 0 ? "completed" : "failed"
      : text(metadata.status)?.slice(0, 64) ?? old?.status ?? "unknown";
    task = { id, kind: "shell", title: update.title?.slice(0, 128) || old?.title || "Background shell", status, at: Date.now() };
  } else return;
  chat.tasks = [...tasks.filter(t => t.kind !== task.kind || t.id !== task.id), task].slice(-32);
}
