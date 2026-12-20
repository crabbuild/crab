// The public surface maps named parameters to the same arguments that
// Desktop confirms and executes. No client can supply a command line.
const methods = new Map();
const string = { type: "string", minLength: 1 };
const boolean = { type: "boolean" };
const choice = (...values) => ({ type: "string", enum: values });
const integer = maximum => ({ type: "integer", minimum: 1, maximum });
const target = { target: string };
const option = (flag, value) => value === undefined ? [] : [flag, String(value)];
const flag = (name, enabled) => enabled ? [name] : [];

function method(name, required, optional, result, build, scope = "parent", confirmation = false) {
  const params = { type: "object", properties: { ...required, ...optional }, required: Object.keys(required), additionalProperties: false };
  methods.set(name, { name, params, scope, confirmation, result, build });
}

method("schema", {}, {}, "version, methods, maxBytes", null, "caller");
method("capabilities", {}, {}, "agents, providers, worktrees, durable, requiresConfirmation", () => ["capabilities", "--json"], "selected");
method("context", {}, { section: choice("repo", "selection", "changes", "storage", "workflows", "pr", "diff") },
  "checkout root or selected section", p => p.section ? ["context", "--" + p.section] : ["context"], "caller (selected for section)");
method("signal", { state: choice("working", "blocked", "idle", "clear") }, {}, "signal", p => ["signal", p.state], "caller");
method("roles", {}, {}, "role prompts", () => ["roles"], "caller");
method("provider.check", { agent: string }, { model: string }, "provider diagnostic", p =>
  ["provider", "check", p.agent, ...(p.model ? [p.model] : [])], "selected");
method("ask", { text: string }, {}, "question", p => ["ask", "parent", p.text], "helper");
method("reply", { ...target, questionId: string, text: string }, {}, "answer receipt", p =>
  ["reply", p.target, p.questionId, p.text]);
method("ack", { questionId: string }, {}, "acknowledgement", p => ["ack", p.questionId], "helper");
method("steer", { ...target, text: string }, {}, "provider receipt", p => ["steer", p.target, p.text], "selected", true);
method("retry", { ...target, task: string }, { model: string }, "run", p =>
  ["retry", p.target, p.task, ...(p.model ? [p.model] : [])], "selected", true);
method("delegate", { name: string, agent: string, task: string }, {}, "run", p =>
  ["delegate", p.name, p.agent, p.task], "isolated helper with selected parent", true);
method("review.handoff", { ...target, agent: string, scope: choice("committed", "working") }, { path: string }, "run", p => {
  if (p.scope === "working" && !p.path) throw new Error("Select a working file");
  return ["review-handoff", p.target, p.agent, p.scope, ...(p.path ? [p.path] : [])];
}, "selected", true);
method("run", { name: string, agent: string },
  { task: string, role: choice("reviewer", "checks", "storage"), model: string, branch: string, shared: boolean, durable: boolean, keepReport: boolean }, "run", p => {
    if (!p.task && !p.role) throw new Error("Supply a task or role");
    if (p.agent.startsWith("--")) throw new Error("Invalid agent");
    if (p.shared && (p.branch || p.durable)) throw new Error("Shared tasks cannot specify a branch or run durably");
    if (p.keepReport && !p.durable) throw new Error("Report retention requires a durable task");
    return ["run", "--bg", "--name", p.name, ...flag("--durable", p.durable), ...flag("--keep-report", p.keepReport),
      ...option("--worktree", p.branch), ...flag("--shared", p.shared), ...option("--model", p.model), ...option("--role", p.role), p.agent, ...(p.task ? [p.task] : [])];
  }, "selected", true);
for (const name of ["resume", "continue"]) {
  method(name, { ...target, task: string }, {}, "run", p => [name, p.target, p.task], "selected", true);
}
for (const [name, result, scope] of [["list", "run[]"], ["tree", "parent, children"], ["history", "retained run[]", "selected"],
  ["receive", "message[]", "caller"]]) method(name, {}, {}, result, () => [name], scope);
method("attention", {}, {}, "alert[]", () => ["attention", "--json"]);
for (const [name, result] of [["status", "run"], ["messages", "deliveries, queued, received, replied, draft"],
  ["stop", "stop request"], ["commits", "commit[]"]]) method(name, target, {}, result, p => [name, p.target]);
method("read", target, { lines: integer(500) }, "name, lines", p => ["read", p.target, ...option("--lines", p.lines)]);
method("send", { ...target, text: string }, {}, "queued", p => ["send", p.target, p.text], "caller");
method("follow-up", { ...target, text: string }, { keep: boolean }, "draft, saved", p => {
  if (p.text === "--clear") throw new Error("Use follow-up.clear to remove a draft");
  return ["follow-up", p.target, p.text, ...flag("--keep", p.keep)];
}, "selected", "keep");
method("follow-up.clear", target, {}, "draft", p => ["follow-up", p.target, "--clear"], "selected");
method("wait", target, { timeout: integer(600) }, "message, run, timeout or group result", p =>
  ["wait", p.target, ...option("--timeout", p.timeout)]);
method("events", {}, { after: string, once: boolean, snapshot: boolean }, "cursor, reset, events", p =>
  ["events", ...flag("--snapshot", p.snapshot), ...flag("--once", p.once), ...option("--after", p.after)]);
for (const name of ["focus", "peek", "worktree.open"]) {
  method(name, target, {}, "opened", p => [...name.split("."), p.target], "selected");
}
method("review", target, { summary: boolean }, "opened or readiness, checks, review, changes", p =>
  ["review", p.target, ...flag("--summary", p.summary)], "selected");
method("changes", target, { range: choice("all", "latest", "storage") }, "checkout changes or storage summary", p =>
  ["changes", p.target, ...flag("--" + p.range, p.range)]);
method("diff", target, { path: string, range: choice("staged", "unstaged", "committed", "all", "latest") }, "paths or file diff", p => {
  if (p.path?.startsWith("--")) throw new Error("Ambiguous diff path");
  return ["diff", p.target, ...(p.path ? [p.path] : []), ...flag("--" + p.range, p.range)];
});
for (const name of ["merge", "discard", "cherry-pick"]) {
  method(name, name === "cherry-pick" ? { ...target, sha: string } : target, {}, "integration result", p =>
    [name, p.target, ...(p.sha ? [p.sha] : [])], "selected", true);
}
method("conflicts", {}, { path: string }, "files or conflict sides", p => ["conflicts", ...option("--file", p.path)], "selected");
for (const name of ["inspect", "compare", "changes", "estimate"]) {
  method("storage." + name, ["inspect", "compare"].includes(name) ? { path: string } : {}, name === "estimate" ? { path: string } : {},
    "storage " + name, p => ["storage", name, ...(p.path ? [p.path] : [])], "selected");
}
for (const view of ["changes", "branches", "history", "worktrees", "conflicts", "large-files", "workflow", "file", "commit", "pr"]) {
  const required = view === "file" ? { path: string } : view === "commit" ? { sha: string } : view === "pr" ? { number: integer(9999999999) } : {};
  const optional = view === "workflow" ? { path: string, stage: string } : view === "large-files" ? { path: string } : {};
  method("show." + view, required, optional, "requested", p => {
    if (p.stage && !p.path) throw new Error("Choose a workflow path for this stage");
    const value = p.path ?? p.sha ?? p.number;
    return ["show", view, ...flag("--path", view === "large-files" && p.path), ...(value ? [String(value)] : []), ...option("--stage", p.stage)];
  }, "selected");
}
for (const name of ["list", "runs", "validate", "graph", "status", "explain"]) {
  method("workflow." + name, ["list", "runs"].includes(name) ? {} : { path: string }, {}, "workflow " + name, p =>
    ["workflow", name, ...(p.path ? [p.path] : [])], "selected");
}
method("workflow.run", { path: string }, { stage: string, target: string }, "workflow result", p =>
  ["workflow", "run", p.path, ...option("--stage", p.stage), ...option("--agent", p.target)], "selected", true);
method("workflow.logs", { runId: string }, { stage: string }, "run_id, lines, error", p =>
  ["workflow", "logs", p.runId, ...option("--stage", p.stage)], "selected", true);
method("checks", target, { failed: boolean }, "checks, status", p => ["checks", p.target, ...flag("--failed", p.failed)], "selected");

// Results are open to additive fields. Require the stable identifiers and
// discriminants so clients can validate a reply before acting on it.
const object = (properties, optional = {}) => ({ type: "object", properties: { ...properties, ...optional }, required: Object.keys(properties) });
const list = items => ({ type: "array", items });
const number = { type: "number" };
const question = object({ id: string, text: string, askedAt: number }, { answeredAt: number, receivedAt: number, acknowledgedAt: number });
const messageFailure = choice("ask", "receive", "ack", "send", "mailbox", "full", "interrupted", "unanswered", "unacknowledged");
const report = object({ reviewerId: string, agent: string, startedAt: number, base: string, head: string, scope: string,
  status: choice("Outdated", "Pending", "Reported", "Incomplete") }, { file: string });
const run = object({ runId: string, name: string, agent: string, cwd: string, state: choice("running", "exited", "interrupted") },
  { branch: string, base: string, tip: string, exitCode: number, reported: boolean, activity: string, messagingFailed: boolean, messageFailure, question, delegatedBy: string, role: string });
const message = object({ from: string, text: string }, { questionId: string, runId: string });
const checks = object({ status: string, checks: list(object({ path: string, status: string })) });
const opened = object({ opened: string });
const results = {
  schema: object({ version: number, methods: list(object({ name: string })), maxBytes: number }),
  capabilities: object({ agents: list(string), providers: list(object({ id: string, available: boolean })), durable: boolean, worktrees: boolean }),
  context: { type: ["object", "string", "null"] }, signal: object({ signal: string }),
  roles: { type: "object", additionalProperties: string },
  "provider.check": object({ agent: string, available: boolean, auth: string, compatibility: string, model: string, guidance: string }),
  ask: question, reply: object({ queued: boolean, questionId: string }), ack: object({ questionId: string, acknowledgedAt: number }),
  steer: object({ accepted: boolean }), send: object({ queued: boolean }), receive: list(message),
  messages: object({ queued: number, received: number, replied: number, deliveries: list(object({ id: string, queuedAt: number },
    { questionId: string, receivedAt: number, acknowledgedAt: number, state: choice("queued", "received", "acknowledged", "interrupted") })) }, { question, messagingFailed: boolean, messageFailure }),
  "follow-up": object({ draft: boolean, saved: boolean }), "follow-up.clear": object({ draft: boolean }),
  list: list(run), history: list(run), tree: object({ parent: string, children: list(run) }),
  attention: list(object({ runId: string, reason: string })), read: object({ name: string, lines: list({ type: "string" }) }),
  wait: { anyOf: [message, run, object({ timeout: boolean }), object({ reason: string, jobs: list({ type: "object" }) })] },
  events: object({ cursor: string, reset: boolean, events: list(object({ type: string, runId: string })) },
    { snapshot: object({ children: list(run), reports: list(message) }) }),
  stop: object({ stopping: string }), focus: opened, peek: opened, "worktree.open": opened,
  review: { anyOf: [opened, object({ runId: string, readiness: string, checks, files: number, storage: { type: "object" }, openFindings: number },
    { review: { ...report, properties: { ...report.properties, reports: list(report) }, required: [...report.required, "reports"] } })] },
  changes: { anyOf: [object({ runId: string, working: list(object({ path: string })), committed: list(object({ path: string })) }),
    object({ git: number, lfs: number, crab: number, unknown: number, truncated: boolean })] },
  diff: { anyOf: [object({ paths: list(object({ path: string })) }), object({ path: string }, { patch: { type: "string" }, truncated: boolean, kind: string })] },
  conflicts: { anyOf: [object({ files: list({}) }), object({ path: string, sides: { type: "object" } })] },
  "storage.compare": object({ hydration: { type: ["string", "null"] }, logicalDelta: { type: ["number", "null"] } }),
  "workflow.validate": object({ valid: boolean, errors: list(string) }),
  "workflow.graph": object({ nodes: list(object({ name: string })), edges: list({ type: "object" }) }),
  "workflow.status": object({ stages: list(object({ name: string, status: string })), overall: string }),
  "workflow.explain": object({ path: string, stages: list(object({ name: string })), validation: { type: "object" } }),
  "workflow.run": object({ run_id: string, status: string, path: string }),
  commits: list(object({ sha: string })), checks, "workflow.list": object({ files: list(string) }),
  "workflow.runs": list(object({ run_id: string })), "workflow.logs": object({ run_id: string, lines: list({ type: "string" }) }),
  "storage.inspect": object({ path: string }), "storage.estimate": object({ files: number, logicalBytes: number }),
  "storage.changes": object({ files: list({ type: "object" }) }), discard: object({ removed: string }),
};
function resultSchema(name, result) {
  if (result === "run") return run;
  if (name.startsWith("show.")) return object({ requested: string });
  if (name === "merge" || name === "cherry-pick") return object({ action: string, head: string });
  if (!results[name]) throw new Error("Missing result schema for " + name);
  return results[name];
}
methods.get("run").params.anyOf = [{ required: ["task"] }, { required: ["role"] }];
export const maxBytes = 8192;
export const schema = { version: 1, maxBytes, errorSchema: object({ code: string, message: string, retryable: boolean }),
  requestId: { pattern: "^[A-Za-z0-9_-]{1,64}$", recent: 256 }, methods: Array.from(methods.values(), ({ name, params, result, scope, confirmation }) =>
  ({ name, params, result, resultSchema: resultSchema(name, result), scope, confirmation })) };

export function terminalArgs(request) {
  if (!request || typeof request !== "object" || Object.keys(request).some(key => key !== "method" && key !== "params" && key !== "requestId")) {
    throw new Error("Expected method and optional params");
  }
  if (request.requestId !== undefined && (typeof request.requestId !== "string" || !new RegExp(schema.requestId.pattern).test(request.requestId))) {
    throw new Error("Invalid requestId");
  }
  const spec = methods.get(request.method);
  if (!spec) throw new Error("Unknown method. Request schema for available methods.");
  const { params = {} } = request;
  if (!params || typeof params !== "object" || Array.isArray(params)) throw new Error("Expected named parameters");
  for (const key of spec.params.required) {
    if (!Object.hasOwn(params, key)) throw new Error("Missing parameter " + key);
  }
  for (const [key, value] of Object.entries(params)) {
    if (!Object.hasOwn(spec.params.properties, key)) throw new Error("Unknown parameter");
    const rule = spec.params.properties[key];
    if (rule.type === "integer" ? !Number.isInteger(value) || value < rule.minimum || value > rule.maximum :
        typeof value !== rule.type || value === "" || (rule.enum && !rule.enum.includes(value))) {
      throw new Error("Invalid parameter " + key);
    }
  }
  return spec.build?.(params);
}
