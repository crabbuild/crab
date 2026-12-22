/**
 * Terminal preset manager for agent CLI startup commands.
 *
 * Manages built-in presets (Claude Code, OpenAI Codex, Aider, Gemini CLI,
 * Amazon Q Developer CLI, Kiro CLI, OpenCode, Pi, Antigravity) and user-defined custom commands.
 * Each preset can have sub-options representing popular flags/modes.
 * Persists configuration to localStorage.
 */

import type { DetectedAgent } from "../../services/terminal-agent-command";

// A version label must launch that exact model. Short aliases follow the
// Claude Code provider configuration and can resolve to another version.
export const claudeModels = [
  { id: "claude-opus-5-5", label: "Opus 5.5", alias: "opus" },
  { id: "claude-fable-5-2", label: "Fable 5.2", alias: "fable" },
  { id: "claude-sonnet-5-5", label: "Sonnet 5.5", alias: "sonnet" },
  { id: "claude-haiku-5-5", label: "Haiku 5.5", alias: "haiku" },
];

export interface SubOption {
  id: string;
  label: string;
  /** The full command to run (replaces the parent command). */
  command: string;
  /** Short description shown as tooltip or secondary text. */
  description?: string;
  /**
   * When true, the command ends with a placeholder that requires user input.
   * The UI prompts for a value before executing.
   * Trailing space in `command` is the convention for "needs input".
   */
  needsInput?: boolean;
  /** Placeholder text for the input field (e.g., "model name"). */
  inputPlaceholder?: string;
  /**
   * Known choices for the input value. When provided, the UI shows
   * a nested sub-menu of these choices instead of a free-text input.
   */
  choices?: { id: string; label: string; value: string; description?: string }[];
}

export interface StartupCommand {
  id: string;
  name: string;
  command: string;
  category: "builtin" | "custom";
  /** Optional working directory override. */
  cwd?: string;
  /** Optional extra environment variables. */
  env?: Record<string, string>;
  /** Display order within category. */
  order: number;
  /** Whether this preset is visible in the dropdown. */
  visible: boolean;
  /** Popular sub-options (flags/modes) for this agent. */
  subOptions?: SubOption[];
  /** Identifier for host-resolved CLI launches. Custom shell commands omit it. */
  agentType?: string;
  preferDaemon?: boolean;
  isolated?: { kind: string; context: import("./terminal-context").Selection };
}

export async function preparePreset(command: StartupCommand, value?: string): Promise<StartupCommand> {
  if (!command.agentType) return command;
  const args = command.command.trim().split(/\s+/).slice(1);
  if (value !== undefined) {
    if (!args.length && command.agentType === "opencode") args.push("--prompt");
    if (!args.length && command.agentType === "antigravity") args.push("-i");
    args.push(value);
  }
  const prepared = await window.crab.termAgentCommand(command.agentType, args);
  return { ...command, command: prepared.command, env: { ...command.env, ...prepared.env } };
}

/** Combine saved preset options with the current host's installed or configured agents. */
export function availableAgentPresets(commands: readonly StartupCommand[], agents: readonly DetectedAgent[]): StartupCommand[] {
  const builtins = commands.filter(command => command.category === "builtin");
  return agents.filter(agent => agent.available || agent.configured).flatMap((agent, index) => {
    const preset = builtins.find(command => command.command.split(/\s+/, 1)[0] === agent.binary);
    if (preset && !preset.visible) return [];
    return [{
      ...(preset ?? {
        id: `agent-${agent.type}`, name: agent.name, command: agent.binary,
        category: "builtin" as const, order: builtins.length + index, visible: true,
      }),
      agentType: agent.type,
    }];
  }).sort((a, b) => a.order - b.order);
}

export interface PresetManager {
  getAll(): StartupCommand[];
  getGrouped(): { builtin: StartupCommand[]; custom: StartupCommand[] };
  addCustom(cmd: Omit<StartupCommand, "id" | "category" | "order">): StartupCommand;
  updateCustom(id: string, updates: Partial<StartupCommand>): void;
  removeCustom(id: string): void;
  reorder(ids: string[]): void;
  setVisibility(id: string, visible: boolean): void;
  validate(cmd: Pick<StartupCommand, "name" | "command">): { valid: boolean; errors: string[] };
}

// --- Storage ---

export const LS_PRESETS_KEY = "crab.termPresets";

interface PresetsStorage {
  builtinVisibility: Record<string, boolean>;
  builtinOrder: string[];
  customCommands: StartupCommand[];
}

// --- Built-in Presets ---

const BUILTIN_PRESETS: StartupCommand[] = [
  {
    id: "builtin-claude",
    name: "Claude Code",
    command: "claude",
    category: "builtin",
    order: 0,
    visible: true,
    subOptions: [
      { id: "claude-resume", label: "Resume session", command: "claude --resume", description: "Choose a previous conversation" },
      { id: "claude-print", label: "Non-interactive", command: "claude -p", description: "Print mode — single response, no REPL" },
      { id: "claude-dangerously-skip", label: "Full auto (skip permissions)", command: "claude --dangerously-skip-permissions", description: "Skip all permission prompts" },
      { id: "claude-verbose", label: "Verbose", command: "claude --verbose", description: "Show detailed debug output" },
      {
        id: "claude-model", label: "Choose model", command: "claude --model ", description: "Specify model",
        needsInput: true, inputPlaceholder: "model name",
        choices: [
          ...claudeModels.map(({ id, label }) => ({ id, label, value: id })),
          ...claudeModels.map(({ alias }) => ({ id: alias, label: alias + " (alias)", value: alias })),
        ],
      },
    ],
  },
  {
    id: "builtin-codex",
    name: "OpenAI Codex",
    command: "codex",
    category: "builtin",
    order: 1,
    visible: true,
    subOptions: [
      { id: "codex-resume", label: "Resume session", command: "codex resume", description: "Choose a previous conversation" },
      { id: "codex-full-auto", label: "Full auto", command: "codex --full-auto", description: "Autonomous mode — no confirmations" },
      { id: "codex-exec", label: "Non-interactive (exec)", command: "codex exec", description: "Run once and exit" },
      { id: "codex-search", label: "With web search", command: "codex --search", description: "Enable live web search" },
      {
        id: "codex-image", label: "With image", command: "codex -i ", description: "Attach an image",
        needsInput: true, inputPlaceholder: "path/to/image",
      },
      {
        id: "codex-model", label: "Choose model", command: "codex -m ", description: "Specify model",
        needsInput: true, inputPlaceholder: "model name",
        choices: [
          { id: "codex-gpt53-codex", label: "GPT-5.3-Codex", value: "gpt-5.3-codex", description: "Latest — best agentic coding" },
          { id: "codex-gpt53-spark", label: "GPT-5.3-Codex-Spark", value: "gpt-5.3-codex-spark", description: "Real-time edits, fast iteration" },
          { id: "codex-gpt52-codex", label: "GPT-5.2-Codex", value: "gpt-5.2-codex", description: "Strong long-horizon coding" },
          { id: "codex-gpt51-max", label: "GPT-5.1-Codex-Max", value: "gpt-5.1-codex-max", description: "Token-efficient reasoning" },
          { id: "codex-gpt55", label: "GPT-5.5", value: "gpt-5.5", description: "General-purpose tasks" },
        ],
      },
    ],
  },
  {
    id: "builtin-aider",
    name: "Aider",
    command: "aider",
    category: "builtin",
    order: 2,
    visible: true,
    subOptions: [
      { id: "aider-architect", label: "Architect mode", command: "aider --architect", description: "Use architect + editor model pair" },
      { id: "aider-watch", label: "Watch mode", command: "aider --watch", description: "Watch files and auto-apply changes" },
      { id: "aider-no-auto-commits", label: "No auto-commits", command: "aider --no-auto-commits", description: "Disable automatic git commits" },
      {
        id: "aider-sonnet", label: "Choose model", command: "aider --model ", description: "Specify model",
        needsInput: true, inputPlaceholder: "model name",
        choices: [
          { id: "aider-claude-opus", label: "Claude Opus 4.7", value: "claude/claude-opus-4-7", description: "Anthropic reasoning model" },
          { id: "aider-claude-sonnet", label: "Claude Sonnet 4.6", value: "claude/claude-sonnet-4-6", description: "Anthropic workhorse" },
          { id: "aider-gpt53-codex", label: "GPT-5.3-Codex", value: "openai/gpt-5.3-codex", description: "OpenAI latest coding model" },
          { id: "aider-deepseek", label: "DeepSeek R1", value: "deepseek/deepseek-r1", description: "DeepSeek reasoning model" },
          { id: "aider-gemini", label: "Gemini 3 Pro", value: "gemini/gemini-3-pro-preview", description: "Google Gemini preview" },
        ],
      },
    ],
  },
  {
    id: "builtin-gemini",
    name: "Gemini CLI",
    command: "gemini",
    category: "builtin",
    order: 3,
    visible: true,
    subOptions: [
      { id: "gemini-yolo", label: "YOLO mode (auto-approve)", command: "gemini -y", description: "Auto-approve all tool calls" },
      { id: "gemini-sandbox", label: "Sandbox mode", command: "gemini --sandbox", description: "Run in sandboxed environment" },
      { id: "gemini-resume", label: "Resume session", command: "gemini --resume", description: "Resume previous conversation" },
      {
        id: "gemini-non-interactive", label: "Non-interactive", command: "gemini -p ", description: "Single prompt response",
        needsInput: true, inputPlaceholder: "your prompt",
      },
      {
        id: "gemini-model", label: "Choose model", command: "gemini --model ", description: "Specify model",
        needsInput: true, inputPlaceholder: "model name",
        choices: [
          { id: "gemini-3-pro", label: "Gemini 3 Pro", value: "gemini-3-pro-preview", description: "Complex reasoning" },
          { id: "gemini-3-flash", label: "Gemini 3 Flash", value: "gemini-3-flash-preview", description: "Fast, frontier-class performance" },
          { id: "gemini-2.5-pro", label: "Gemini 2.5 Pro", value: "gemini-2.5-pro", description: "Previous gen — 1M context" },
          { id: "gemini-2.5-flash", label: "Gemini 2.5 Flash", value: "gemini-2.5-flash", description: "Previous gen — fast & efficient" },
        ],
      },
    ],
  },
  {
    id: "builtin-q",
    name: "Amazon Q Developer CLI",
    command: "q chat",
    category: "builtin",
    order: 4,
    visible: true,
    subOptions: [
      { id: "q-trust-all", label: "Trust all tools", command: "q chat --trust-all-tools", description: "Allow all tools without confirmation" },
      { id: "q-resume", label: "Resume session", command: "q chat --resume", description: "Resume previous conversation" },
      {
        id: "q-agent", label: "Custom agent", command: "q chat --agent ", description: "Use a specific agent",
        needsInput: true, inputPlaceholder: "agent name",
      },
      { id: "q-no-interactive", label: "Non-interactive", command: "q chat --no-interactive", description: "Print response and exit" },
    ],
  },
  {
    id: "builtin-kiro",
    name: "Kiro CLI",
    command: "kiro-cli",
    category: "builtin",
    order: 5,
    visible: true,
    subOptions: [
      { id: "kiro-trust-all", label: "Trust all tools", command: "kiro-cli chat --trust-all-tools", description: "Allow all tools without confirmation" },
      { id: "kiro-resume", label: "Resume session", command: "kiro-cli chat --resume", description: "Resume previous conversation" },
      { id: "kiro-resume-picker", label: "Session picker", command: "kiro-cli chat --resume-picker", description: "Choose which session to resume" },
      {
        id: "kiro-agent", label: "Custom agent", command: "kiro-cli chat --agent ", description: "Use a specific agent",
        needsInput: true, inputPlaceholder: "agent name",
      },
      {
        id: "kiro-translate", label: "Translate (NL → shell)", command: "kiro-cli translate ", description: "Convert natural language to shell command",
        needsInput: true, inputPlaceholder: "describe what you want",
      },
    ],
  },
  {
    id: "builtin-opencode",
    name: "OpenCode",
    command: "opencode",
    category: "builtin",
    order: 6,
    visible: true,
    subOptions: [
      { id: "opencode-run", label: "Run once", command: "opencode run ", needsInput: true, inputPlaceholder: "your prompt" },
      { id: "opencode-model", label: "Choose model", command: "opencode --model ", needsInput: true, inputPlaceholder: "provider/model" },
    ],
  },
  {
    id: "builtin-pi", name: "Pi", command: "pi", category: "builtin", order: 7, visible: true,
    subOptions: [
      { id: "pi-resume", label: "Resume session", command: "pi --resume" },
      { id: "pi-model", label: "Choose model", command: "pi --model ", needsInput: true, inputPlaceholder: "provider/model" },
    ],
  },
  {
    id: "builtin-antigravity", name: "Antigravity", command: "agy", category: "builtin", order: 8, visible: true,
    subOptions: [
      { id: "agy-conversation", label: "Resume session", command: "agy --conversation ", needsInput: true, inputPlaceholder: "conversation ID" },
      { id: "agy-model", label: "Choose model", command: "agy --model ", needsInput: true, inputPlaceholder: "model name" },
    ],
  },
];

// --- Helpers ---

function generateId(): string {
  return `custom-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
}

function loadStorage(): PresetsStorage {
  try {
    const raw = localStorage.getItem(LS_PRESETS_KEY);
    if (raw) {
      const parsed = JSON.parse(raw);
      return {
        builtinVisibility: parsed.builtinVisibility ?? {},
        builtinOrder: parsed.builtinOrder ?? BUILTIN_PRESETS.map((p) => p.id),
        customCommands: Array.isArray(parsed.customCommands) ? parsed.customCommands : [],
      };
    }
  } catch {
    // Fall through to defaults
  }
  return {
    builtinVisibility: {},
    builtinOrder: BUILTIN_PRESETS.map((p) => p.id),
    customCommands: [],
  };
}

function saveStorage(storage: PresetsStorage): void {
  localStorage.setItem(LS_PRESETS_KEY, JSON.stringify(storage));
}

// --- PresetManager Implementation ---

export function createPresetManager(): PresetManager {
  let storage = loadStorage();

  function getBuiltins(): StartupCommand[] {
    const orderMap = new Map(storage.builtinOrder.map((id, idx) => [id, idx]));
    return BUILTIN_PRESETS.map((preset) => ({
      ...preset,
      order: orderMap.get(preset.id) ?? preset.order,
      visible: storage.builtinVisibility[preset.id] ?? preset.visible,
    })).sort((a, b) => a.order - b.order);
  }

  function getCustoms(): StartupCommand[] {
    return [...storage.customCommands].sort((a, b) => a.order - b.order);
  }

  return {
    getAll(): StartupCommand[] {
      return [...getBuiltins(), ...getCustoms()];
    },

    getGrouped(): { builtin: StartupCommand[]; custom: StartupCommand[] } {
      return {
        builtin: getBuiltins().filter((p) => p.visible),
        custom: getCustoms().filter((p) => p.visible),
      };
    },

    addCustom(cmd: Omit<StartupCommand, "id" | "category" | "order">): StartupCommand {
      const maxOrder = storage.customCommands.reduce(
        (max, c) => Math.max(max, c.order),
        -1,
      );
      const newCmd: StartupCommand = {
        ...cmd,
        id: generateId(),
        category: "custom",
        order: maxOrder + 1,
      };
      storage.customCommands.push(newCmd);
      saveStorage(storage);
      return newCmd;
    },

    updateCustom(id: string, updates: Partial<StartupCommand>): void {
      const idx = storage.customCommands.findIndex((c) => c.id === id);
      if (idx === -1) return;
      storage.customCommands[idx] = {
        ...storage.customCommands[idx],
        ...updates,
        id, // prevent id override
        category: "custom", // prevent category override
      };
      saveStorage(storage);
    },

    removeCustom(id: string): void {
      storage.customCommands = storage.customCommands.filter((c) => c.id !== id);
      saveStorage(storage);
    },

    reorder(ids: string[]): void {
      // Separate builtin and custom IDs
      const builtinIds = ids.filter((id) => id.startsWith("builtin-"));
      const customIds = ids.filter((id) => !id.startsWith("builtin-"));

      if (builtinIds.length > 0) {
        storage.builtinOrder = builtinIds;
      }

      if (customIds.length > 0) {
        // Reorder custom commands based on the provided ID order
        const cmdMap = new Map(storage.customCommands.map((c) => [c.id, c]));
        const reordered: StartupCommand[] = [];
        for (let i = 0; i < customIds.length; i++) {
          const cmd = cmdMap.get(customIds[i]);
          if (cmd) {
            reordered.push({ ...cmd, order: i });
          }
        }
        // Keep any commands not in the reorder list at the end
        for (const cmd of storage.customCommands) {
          if (!customIds.includes(cmd.id)) {
            reordered.push({ ...cmd, order: reordered.length });
          }
        }
        storage.customCommands = reordered;
      }

      saveStorage(storage);
    },

    setVisibility(id: string, visible: boolean): void {
      if (id.startsWith("builtin-")) {
        storage.builtinVisibility[id] = visible;
      } else {
        const idx = storage.customCommands.findIndex((c) => c.id === id);
        if (idx !== -1) {
          storage.customCommands[idx].visible = visible;
        }
      }
      saveStorage(storage);
    },

    validate(cmd: Pick<StartupCommand, "name" | "command">): { valid: boolean; errors: string[] } {
      const errors: string[] = [];
      if (!cmd.name || cmd.name.trim().length === 0) {
        errors.push("Name is required");
      }
      if (!cmd.command || cmd.command.trim().length === 0) {
        errors.push("Command is required");
      }
      return { valid: errors.length === 0, errors };
    },
  };
}

/** Default export for convenience. */
export const BUILTIN_PRESET_LIST = BUILTIN_PRESETS;
