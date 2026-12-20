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
method("run", { name: string, agent: string, task: string },
  { model: string, branch: string, shared: boolean, durable: boolean, keepReport: boolean }, "run", p => {
    if (p.shared && (p.branch || p.durable)) throw new Error("Shared tasks cannot specify a branch or run durably");
    if (p.keepReport && !p.durable) throw new Error("Report retention requires a durable task");
    return ["run", "--bg", "--name", p.name, ...flag("--durable", p.durable), ...flag("--keep-report", p.keepReport),
      ...option("--worktree", p.branch), ...flag("--shared", p.shared), ...option("--model", p.model), p.agent, p.task];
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
method("events", {}, { after: string, once: boolean }, "cursor, reset, events", p =>
  ["events", ...flag("--once", p.once), ...option("--after", p.after)]);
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

export const maxBytes = 8192;
export const schema = { version: 1, maxBytes, methods: Array.from(methods.values(), ({ name, params, result, scope, confirmation }) =>
  ({ name, params, result, scope, confirmation })) };

export function terminalArgs(request) {
  if (!request || typeof request !== "object" || Object.keys(request).some(key => key !== "method" && key !== "params")) {
    throw new Error("Expected method and optional params");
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
