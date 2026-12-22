import { execution, trackActivity, type Activity, type Execution } from "./acp-activity";
import { modelName } from "./terminal-providers";
import type { ElicitationContentValue, ContentBlock, PermissionOption, SessionConfigOption, SessionUpdate, ToolCall, ToolCallContent, ToolCallUpdate, Usage } from "@agentclientprotocol/sdk";

type Row = Extract<SessionUpdate, { sessionUpdate:
  "agent_message_chunk" | "tool_call" | "plan" | "plan_update" | "notice" | "compaction_update" | "subagent_update" | "session_message"
}>;
export type AcpMessage = Row & { at: number; execution?: Execution; inputCount?: number };
export type DisplayTool = ToolCall & { execution?: Execution };
export type AcpDelivery = { mode: "steer" | "interrupt" | "queue"; display: string };
export interface AcpChat {
  messages: AcpMessage[];
  error?: string;
  permission?: DisplayTool & { id: string; options: PermissionOption[]; warning?: string };
  form?: { id: string; message: string; fields: {
    key: string; type: "string" | "integer" | "number" | "array" | "boolean";
    label: string; description?: string; required: boolean; min?: number; max?: number;
    initial?: ElicitationContentValue; choices?: { value: string; label: string }[];
  }[] };
  tasks?: Activity[];
  warm?: boolean;
  steering?: boolean;
  inputs?: { text: string; at: number; state: "queued" | "sent" | "failed" }[];
  session?: string;
  title?: string;
  mode?: string;
  commands?: { name: string; description: string }[];
  settings?: { name: string; value: string; category?: string }[];
  models?: { id: string; label: string }[];
  levels?: string[];
  context?: { used: number; size: number; cost?: string };
  usage?: Omit<Usage, "_meta">;
}

// Keep only display fields. Never forward metadata, external media URLs,
// raw tool payloads, or arbitrary binary resources to the WebView.
function block(item: ContentBlock): ContentBlock {
  switch (item.type) {
    case "text": return { type: "text", text: item.text.slice(-32768) };
    case "image":
    case "audio": {
      const supported = item.type === "image" ? /^image\/(png|jpeg|webp|gif)$/ : /^audio\/(mpeg|wav|ogg|mp4)$/;
      if (supported.test(item.mimeType) && item.data.length <= 65536 && /^[a-zA-Z0-9+/]+=*$/.test(item.data)) {
        return { type: item.type, mimeType: item.mimeType, data: item.data };
      }
      return { type: "text", text: "[" + item.type + " preview unavailable]" };
    }
    case "resource_link": return { type: item.type, name: item.name.slice(0, 256), uri: item.uri.slice(0, 1024) };
    case "resource": {
      const uri = item.resource.uri.slice(0, 1024);
      return "text" in item.resource ? { type: item.type, resource: { uri, text: item.resource.text.slice(0, 16384) } }
        : { type: "resource_link", name: "Binary resource", uri };
    }
  }
}

function append(blocks: ContentBlock[] | null | undefined, chunk: ContentBlock) {
  const items = blocks ?? [];
  const last = items.at(-1);
  if (last?.type === "text" && chunk.type === "text") last.text = (last.text + chunk.text).slice(-32768);
  else items.push(block(chunk));
  return items.slice(-8);
}

function settings(chat: AcpChat, options: SessionConfigOption[]) {
  // A config update replaces the entire catalog, including grouped choices.
  // Expose only IDs the composer can safely round-trip to the next turn.
  const choices = (category: string) => {
    const select = options.find(o => o.category === category || o.id === category);
    if (select?.type !== "select") return;
    const rows = new Map<string, string>();
    for (const item of select.options) {
      for (const choice of "options" in item ? item.options : [item]) {
        if (modelName.test(choice.value)) rows.set(choice.value, choice.name.slice(0, 96));
        if (rows.size >= 128) break;
      }
      if (rows.size >= 128) break;
    }
    return Array.from(rows, ([id, label]) => ({ id, label }));
  };
  chat.models = choices("model");
  chat.levels = choices("thought_level")?.map(row => row.id);
  const mode = options.find(o => o.category === "mode");
  if (mode?.type === "select") chat.mode = mode.currentValue.slice(0, 128);
  chat.settings = options.slice(0, 24).map(option => ({
    name: option.name.slice(0, 96), category: option.category?.slice(0, 64), value: String(option.currentValue).slice(0, 256),
  }));
}

function entries(items: Extract<Row, { sessionUpdate: "plan" }>["entries"]) {
  return items.slice(0, 32).map(({ content, priority, status }) => ({ content: content.slice(0, 512), priority, status }));
}

function toolOutput(parts: ToolCallContent[]) {
  const result: ToolCallContent[] = [];
  let remaining = 16384 - 9; // Array brackets and at most seven separators.
  const text = (value: string): ToolCallContent => ({ type: "content", content: { type: "text", text: value } });
  const bytes = (value: ToolCallContent) => Buffer.byteLength(JSON.stringify(value));
  // Preserve the last diagnostic even if the adapter returns many blocks.
  const visible = parts.length <= 8 ? parts :
    [...parts.slice(0, 6), text("… " + (parts.length - 7) + " results omitted …"), parts[parts.length - 1]];
  for (const item of visible) {
    const limit = remaining - (visible.length - result.length - 1) * 256;
    let part: ToolCallContent;
    switch (item.type) {
      case "diff": {
        const { path, oldText, newText } = item;
        // Never compare clipped files or serialize a potentially huge diff.
        const omitted = text("Large diff omitted. Review in Changes.");
        part = path.length + (oldText?.length ?? 0) + newText.length > limit ? omitted : { type: "diff", path, oldText, newText };
        if (bytes(part) > limit) part = omitted;
        break;
      }
      case "terminal": part = { type: "terminal", terminalId: item.terminalId.slice(0, 256) }; break;
      case "content": {
        part = { type: "content", content: block(item.content) };
        if (item.content.type !== "text") break;
        const value = item.content.text;
        // JSON escaping varies by character. Bound both ends before measuring.
        for (let keep = Math.floor((limit - 128) / 2); keep > 0 && bytes(part) > limit; keep = Math.floor(keep / 2)) {
          part = text(value.slice(0, keep) + "\n… output shortened …\n" + value.slice(-keep));
        }
        break;
      }
    }
    if (bytes(part) > limit) part = text("Large result omitted.");
    remaining -= bytes(part);
    result.push(part);
  }
  return result;
}

// Permission requests and session updates can each contain only a tool ID.
// Reuse the last display fields without mutating the timeline for an approval.
export function toolSnapshot(update: ToolCallUpdate, old?: DisplayTool): DisplayTool {
  const name = (update.name ?? old?.name)?.slice(0, 256);
  const kind = update.kind ?? old?.kind;
  const title = update.title?.trim() || old?.title || name || kind || "Tool";
  return {
    execution: kind === "execute" ? execution(update, old?.execution) : undefined,
    toolCallId: update.toolCallId, name, kind, status: update.status ?? old?.status,
    title: title.length > 4096 ? title.slice(0, 4095) + "…" : title,
    locations: update.locations?.slice(0, 16).map(({ path, line }) => ({ path: path.slice(0, 1024), line })) ?? old?.locations,
    content: update.content ? toolOutput(update.content) : old?.content,
  };
}

function reduce(chat: AcpChat, update: SessionUpdate) {
  const { messages } = chat;
  const at = Date.now();
  switch (update.sessionUpdate) {
    // Crab owns the original prompt. An echo can contain the full hidden
    // attachment envelope. Private reasoning is never displayed or logged.
    case "user_message_chunk":
    case "agent_thought_chunk": return "";
    case "agent_message_chunk": {
      const last = messages.at(-1);
      const inputCount = chat.inputs?.filter(i => i.state === "sent").length;
      const messageId = update.messageId?.slice(0, 512);
      const content = block(update.content);
      if (last?.sessionUpdate === "agent_message_chunk" && last.inputCount === inputCount && last.messageId === messageId &&
          last.content.type === "text" && content.type === "text") {
        last.content.text = (last.content.text + content.text).slice(-32768);
      } else messages.push({ at, sessionUpdate: update.sessionUpdate, messageId, content, inputCount });
      return content.type === "text" ? content.text : "\r\n[" + content.type + "]\r\n";
    }
    case "tool_call":
    case "tool_call_update": {
      if (update.toolCallId.length > 512) return "";
      const index = messages.findIndex(row => row.sessionUpdate === "tool_call" && row.toolCallId === update.toolCallId);
      const previous = messages[index];
      const tool = toolSnapshot(update, previous?.sessionUpdate === "tool_call" ? previous : undefined);
      const row: AcpMessage = { at: previous?.at ?? at, sessionUpdate: "tool_call", ...tool };
      if (index < 0) messages.push(row);
      else messages[index] = row;
      return "\r\n› " + tool.title + (tool.status ? " · " + tool.status : "") + "\r\n";
    }
    case "plan": {
      const index = messages.findIndex(row => row.sessionUpdate === "plan");
      const row = { at, sessionUpdate: update.sessionUpdate, entries: entries(update.entries) } as const;
      if (index < 0) messages.push(row);
      else messages[index] = row;
      return "\r\nPlan updated\r\n";
    }
    case "plan_update":
    case "plan_removed": {
      const planId = "plan" in update ? update.plan.planId : update.planId;
      if (planId.length > 512) return "";
      const index = messages.findIndex(row => row.sessionUpdate === "plan_update" && row.plan.planId === planId);
      if (update.sessionUpdate === "plan_removed") {
        if (index >= 0) messages.splice(index, 1);
        return "\r\nPlan removed\r\n";
      }
      const plan = update.plan;
      const row: AcpMessage = { at: messages[index]?.at ?? at, sessionUpdate: "plan_update",
        plan: plan.type === "items" ? { type: "items", planId, entries: entries(plan.entries) }
          : plan.type === "file" ? { type: "file", planId, uri: plan.uri.slice(0, 1024) }
          : { type: "markdown", planId, content: plan.content.slice(0, 16384) } };
      if (index < 0) messages.push(row);
      else messages[index] = row;
      return "\r\nPlan updated\r\n";
    }
    case "notice": {
      const title = update.title.slice(0, 512);
      messages.push({ at, sessionUpdate: "notice", severity: update.severity.slice(0, 32), title, description: update.description?.slice(0, 2048) });
      return "\r\n" + title + "\r\n";
    }
    case "compaction_update":
    case "compaction_summary_chunk": {
      const { compactionId } = update;
      if (compactionId.length > 512) return "";
      let row = messages.find(m => m.sessionUpdate === "compaction_update" && m.compactionId === compactionId);
      if (row?.sessionUpdate !== "compaction_update") {
        row = { at, sessionUpdate: "compaction_update", compactionId, status: "in_progress" };
        messages.push(row);
      }
      if (update.sessionUpdate === "compaction_summary_chunk") row.summary = append(row.summary, update.content);
      else {
        row.status = update.status.slice(0, 64);
        if (update.summary !== undefined) row.summary = update.summary?.slice(0, 8).map(block);
        if (update.error !== undefined) row.error = update.error?.slice(0, 1024);
      }
      return update.sessionUpdate === "compaction_update" ? "\r\nContext compaction · " + row.status + "\r\n" : "";
    }
    case "subagent_update": {
      const { sessionId } = update;
      if (sessionId.length > 512) return "";
      let row = messages.find(m => m.sessionUpdate === "subagent_update" && m.sessionId === sessionId);
      if (row?.sessionUpdate !== "subagent_update") {
        row = { at, sessionUpdate: "subagent_update", sessionId };
        messages.push(row);
      }
      if (update.title !== undefined) row.title = update.title?.slice(0, 256);
      if (update.description !== undefined) row.description = update.description?.slice(0, 1024);
      if (update.state !== undefined) row.state = update.state && { state: update.state.state.slice(0, 64) };
      return "\r\nSubagent · " + (row.title ?? sessionId) + "\r\n";
    }
    case "session_message":
    case "session_message_chunk": {
      const { messageId } = update;
      if (messageId.length > 512) return "";
      let row = messages.find(m => m.sessionUpdate === "session_message" && m.messageId === messageId);
      if (row?.sessionUpdate !== "session_message") {
        row = { at, sessionUpdate: "session_message", messageId };
        messages.push(row);
      }
      row.senderSessionId = update.senderSessionId?.slice(0, 512) ?? row.senderSessionId;
      row.recipientSessionId = update.recipientSessionId?.slice(0, 512) ?? row.recipientSessionId;
      if (update.sessionUpdate === "session_message_chunk") row.content = append(row.content, update.content);
      else if (update.content !== undefined) row.content = update.content?.slice(0, 8).map(block);
      return "";
    }
    case "available_commands_update":
      chat.commands = update.availableCommands.slice(0, 64).map(c => ({ name: c.name.slice(0, 80), description: c.description.slice(0, 256) }));
      return "";
    case "session_info_update":
      if (update.title !== undefined) chat.title = update.title?.slice(0, 256);
      return "";
    case "current_mode_update": chat.mode = update.currentModeId.slice(0, 128); return "";
    case "config_option_update": settings(chat, update.configOptions); return "";
    case "usage_update":
      chat.context = { used: update.used, size: update.size, cost: update.cost ? update.cost.amount + " " + update.cost.currency.slice(0, 12) : undefined };
      return "";
    default: {
      // Fail typechecking on SDK additions, ignore unknown runtime extensions.
      const unhandled: never = update;
      void unhandled;
      return "";
    }
  }
}

export function applyUpdate(chat: AcpChat, update: SessionUpdate) {
  trackActivity(chat, update);
  const log = reduce(chat, update);
  if (!log && update.sessionUpdate !== "session_message" && update.sessionUpdate !== "session_message_chunk" &&
    update.sessionUpdate !== "compaction_summary_chunk" && update.sessionUpdate !== "agent_message_chunk") return log;
  const { messages } = chat;
  let remaining = 128 * 1024;
  for (let i = messages.length - 1; i >= 0; i--) {
    const row = messages[i];
    remaining -= row.sessionUpdate === "agent_message_chunk" && row.content.type === "text"
      ? Buffer.byteLength(row.content.text) : Buffer.byteLength(JSON.stringify(row));
    if (remaining < 0 || i < messages.length - 64) {
      messages.splice(0, i + 1);
      break;
    }
  }
  return log;
}
