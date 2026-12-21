// Public IDs are independent of executable names and stored Desktop settings keys.
export const providers = {
  codex: { type: "codex", binary: "codex", name: "Codex" },
  claude: { type: "claude-code", binary: "claude", name: "Claude Code" },
  antigravity: { type: "antigravity", binary: "agy", name: "Antigravity" },
  opencode: { type: "opencode", binary: "opencode", name: "OpenCode" },
  pi: { type: "pi", binary: "pi", name: "Pi" },
} as const;

export type Provider = keyof typeof providers;
export const modelName = /^[a-zA-Z0-9][\w./:-]{0,127}$/;
export const efforts: Record<Provider, string[]> = {
  codex: ["none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra", "persistent"],
  claude: ["low", "medium", "high", "xhigh", "max"],
  opencode: ["minimal", "low", "medium", "high", "xhigh", "max"],
  pi: ["off", "minimal", "low", "medium", "high", "xhigh"],
  antigravity: [],
};

export interface ModelChoice {
  model?: string;
  effort?: string;
}

export function modelArgs(agent: Provider, { model, effort }: ModelChoice) {
  if (model !== undefined && (typeof model !== "string" || !modelName.test(model))) throw new Error("Invalid model name");
  const args = model ? ["--model", model] : [];
  if (effort !== undefined) {
    if (!efforts[agent].includes(effort)) throw new Error("Unsupported effort for " + providers[agent].name);
    if (agent === "codex") args.push("-c", "model_reasoning_effort=" + effort);
    else args.push(agent === "pi" ? "--thinking" : agent === "opencode" ? "--variant" : "--effort", effort);
  }
  return args;
}

// Exact session selectors for interactive CLIs. Never use a provider's
// most-recent-session shortcut in a workspace with parallel tasks.
export const resumeFlag: Record<Provider, string> = {
  codex: "resume", claude: "--resume", pi: "--session", opencode: "--session", antigravity: "--conversation",
};
export const providerIds = Object.keys(providers) as Provider[];

export function isProvider(value: unknown): value is Provider {
  return typeof value === "string" && Object.hasOwn(providers, value);
}

export function providerFor(type?: string) {
  return providerIds.find(id => providers[id].type === type);
}

export function installedProviders(agents: readonly { available: boolean; binary: string }[]) {
  return providerIds.filter(id => agents.some(a => a.available && a.binary === providers[id].binary));
}

// A checkpoint is keyed by daemon session. Its owning run rechecks the
// provider before using this value as a resume argument.
export function validSession(value: unknown, provider?: Provider): value is string {
  if (typeof value !== "string") return false;
  if (value.startsWith("ses_")) return (!provider || provider === "opencode") && /^ses_[a-zA-Z0-9]{8,64}$/.test(value);
  return provider !== "opencode" && /^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/i.test(value);
}
