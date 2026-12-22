import type {
  CreateElicitationRequest, CreateElicitationResponse, ElicitationSchema, ElicitationContentValue,
  RequestPermissionRequest, RequestPermissionResponse,
} from "@agentclientprotocol/sdk";
import { toolSnapshot, type AcpChat } from "./acp-chat";

type Pending = {
  permission?: AcpChat["permission"];
  form?: AcpChat["form"];
  answer: (value: string) => boolean;
  cancel: () => void;
};

type Field = NonNullable<AcpChat["form"]>["fields"][number];

function fieldsFor(schema: ElicitationSchema) {
  const fields: Field[] = [];
  for (const [key, item] of Object.entries(schema.properties ?? {})) {
    if (fields.length >= 16 || !key || key.length > 128 || ["__proto__", "constructor", "prototype"].includes(key)) return;
    const { type, title, description } = item;
    if (type !== "string" && type !== "number" && type !== "integer" && type !== "boolean" && type !== "array") return;
    const field: Field = { key, type, label: typeof title === "string" ? title.slice(0, 256) : key,
      description: typeof description === "string" ? description.slice(0, 512) : undefined, required: !!schema.required?.includes(key) };
    // Never compile agent-supplied patterns or silently ignore constraints.
    if (item.type === "string" && (item.pattern || item.format)) return;
    const source = item.type === "array" ? item.items : item;
    if (!source || typeof source !== "object") return;
    const options = "anyOf" in source ? source.anyOf : "oneOf" in source ? source.oneOf : "enum" in source ? source.enum : undefined;
    if (options != null) {
      if (!Array.isArray(options) || !options.length || options.length > 64) return;
      field.choices = [];
      for (const entry of options) {
        const value = typeof entry === "string" ? entry : entry?.const;
        if (typeof value !== "string" || !value || value.length > 256) return;
        field.choices.push({ value, label: typeof entry.title === "string" ? entry.title.slice(0, 256) : value });
      }
    } else if (type === "array") return;
    if (item.type === "integer" || item.type === "number" || item.type === "string" || item.type === "array") {
      const min = item.type === "string" ? item.minLength : item.type === "array" ? item.minItems : "minimum" in item ? item.minimum : undefined;
      const max = item.type === "string" ? item.maxLength : item.type === "array" ? item.maxItems : "maximum" in item ? item.maximum : undefined;
      if (typeof min === "number") field.min = min;
      if (typeof max === "number") field.max = max;
    }
    if (item.default != null && valid(field, item.default)) field.initial = item.default;
    fields.push(field);
  }
  if (schema.required?.some(key => !fields.some(f => f.key === key))) return;
  return fields;
}

function valid(field: Field, value: unknown): value is ElicitationContentValue {
  const range = (n: number) => (field.min == null || n >= field.min) && (field.max == null || n <= field.max);
  const allowed = (v: unknown) => field.choices?.some(c => c.value === v);
  switch (field.type) {
    case "boolean": return typeof value === "boolean";
    case "string": return typeof value === "string" && value.length <= 4096 && range([...value].length) && (!field.choices || !!allowed(value));
    case "array": return Array.isArray(value) && range(value.length) && new Set(value).size === value.length && value.every(allowed);
    default: return typeof value === "number" && Number.isFinite(value) && (field.type !== "integer" || Number.isSafeInteger(value)) && range(value);
  }
}

export class AcpRequests {
  private readonly pending: Pending[] = [];
  constructor(private chat: AcpChat, private publish: (text: string) => void) {}

  private sync() {
    this.chat.permission = this.pending[0]?.permission;
    this.chat.form = this.pending[0]?.form;
  }

  private enqueue<T>(request: Pick<Pending, "permission" | "form">, signal: AbortSignal, cancelled: T, parse: (value: string) => T | undefined) {
    if (signal.aborted || this.pending.length >= 8) return Promise.resolve(cancelled);
    return new Promise<T>(resolve => {
      const settle = (result: T) => {
        signal.removeEventListener("abort", entry.cancel);
        this.pending.splice(this.pending.indexOf(entry), 1);
        this.sync();
        resolve(result);
      };
      const entry: Pending = { ...request, cancel: () => { settle(cancelled); this.publish("\r"); }, answer: value => {
        const result = value ? parse(value) : cancelled;
        if (!result) return false;
        settle(result);
        return true;
      } };
      this.pending.push(entry);
      signal.addEventListener("abort", entry.cancel);
      this.sync();
      this.publish(request.permission ? "\r\nPermission required: " + request.permission.title + "\r\n" : "\r\nInput requested\r\n");
    });
  }

  cancel() { while (this.pending.length) this.pending[0].cancel(); }

  answer(data: string) {
    const head = this.pending[0];
    const id = head?.permission?.id ?? head?.form?.id;
    return !!id && data.length <= 32768 && data.startsWith(id + ":") && head.answer(data.slice(id.length + 1));
  }

  permission(params: RequestPermissionRequest, signal: AbortSignal): RequestPermissionResponse | Promise<RequestPermissionResponse> {
    const { toolCall } = params;
    if (toolCall.toolCallId.length > 512 || (toolCall.title?.length ?? 0) > 4096 || params.options.length > 16 ||
      new Set(params.options.map(o => o.optionId)).size !== params.options.length ||
      params.options.some(o => o.name.length > 256 || !o.optionId || o.optionId.length > 256)) return { outcome: { outcome: "cancelled" } };
    const options = params.options.map(({ optionId, name, kind }) => ({ optionId, name, kind }));
    const previous = this.chat.messages.find(row => row.sessionUpdate === "tool_call" && row.toolCallId === toolCall.toolCallId);
    const tool = toolSnapshot(toolCall, previous?.sessionUpdate === "tool_call" ? previous : undefined);
    // Antigravity attaches risk information to persistent permission choices.
    const risk = params.options.map(option => option._meta?.["agy.security.warning"]).find(value => value && typeof value === "object");
    const warning = risk && typeof risk === "object" ? ["message", "title"].map(k => (risk as Record<string, unknown>)[k])
      .find((value): value is string => typeof value === "string" && !!value.trim())?.slice(0, 1024) : undefined;
    const permission = { id: crypto.randomUUID(), ...tool, options, warning };
    return this.enqueue<RequestPermissionResponse>({ permission }, signal, { outcome: { outcome: "cancelled" } }, optionId =>
      options.some(o => o.optionId === optionId) ? { outcome: { outcome: "selected", optionId } } : undefined);
  }

  form(params: CreateElicitationRequest, signal: AbortSignal): CreateElicitationResponse | Promise<CreateElicitationResponse> {
    if (params.mode !== "form" || !params.requestedSchema || params.message.length > 2048) return { action: "cancel" };
    const fields = fieldsFor(params.requestedSchema as ElicitationSchema);
    if (!fields) return { action: "decline" };
    const form = { id: crypto.randomUUID(), message: params.message, fields };
    return this.enqueue<CreateElicitationResponse>({ form }, signal, { action: "cancel" }, value => {
      if (value === "decline") return { action: "decline" };
      let content: Record<string, unknown>;
      try { content = JSON.parse(value); } catch { return; }
      if (!content || typeof content !== "object" || Array.isArray(content) ||
        Object.keys(content).some(k => !fields.some(f => f.key === k))) return;
      for (const field of fields) {
        if (!Object.hasOwn(content, field.key) ? field.required : !valid(field, content[field.key])) return;
      }
      return { action: "accept", content };
    });
  }
}
