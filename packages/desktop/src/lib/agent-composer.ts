import { createContext, useContext, useEffect, useState } from "react";
import type { TerminalPresetContext } from "../components/PresetDropdown";
import type { AgentModel } from "../../services/terminal-agent-command";
import type { ModelChoice, Provider } from "../../services/terminal-providers";
import { fileBufferKey } from "../hooks/useFileBuffer";
import { rpc } from "../ipc";
import type { OpenRepo } from "../state";
import { fileBuffers } from "./file-buffer-store";
import type { TerminalHelpers } from "./terminal-helpers";

// Local identity and refresh details must never appear in exported JSON.
export const origin = Symbol("snapshot source");
export interface Snapshot {
  [origin]?: { id: string; root: string; file?: boolean; columns?: [number, number]; staged?: boolean };
  label: string;
  text: string;
  repository?: string;
  path?: string;
  revision?: string;
  reviewHead?: string;
  start?: number;
  end?: number;
}

export type ContextSource = () => Snapshot | Snapshot[] | Promise<Snapshot | Snapshot[]>;
export type Destination = ReturnType<TerminalHelpers["runs"]>[number];
export type LaunchPhase = "checking" | "review" | "worktree" | "starting" | "cancelling";

export interface Submission extends ModelChoice {
  launch?: {
    controller: AbortController;
    revision: Promise<{ sha: string } | { error: unknown }>;
  };
  reply?: AgentComposerStore;
  agent: Provider;
  name: string;
  instructions: string[];
  reviewHead?: string;
  target?: Destination;
  delivery?: import("../../services/acp-chat").AcpDelivery["mode"];
  steer: boolean;
  durable: boolean;
  contents?: string;
  replyTo?: string;
}

export const maxContext = 512 * 1024;
export const bytes = (text: string) => new TextEncoder().encode(text).length;
export const contextDrag = "application/x-crab-context";

export function snapshotOrigin(repo: OpenRepo) {
  return { id: repo.repo_id, root: repo.path! };
}

export function reusable(items: Snapshot[]) {
  return items.map(item => {
    const { reviewHead, ...data } = item;
    return reviewHead ? { ...data, revision: reviewHead } : data;
  });
}

export function combineSnapshots(items: Snapshot[], added: Snapshot[]) {
  const result = [...items];
  for (const item of added) {
    if (item.reviewHead && result.some(existing => existing.reviewHead && existing.reviewHead !== item.reviewHead)) {
      throw new Error("Address one PR revision at a time");
    }
    if (item.text.includes("\0")) throw new Error("Binary content cannot be shared");
    const value = JSON.stringify(item);
    if (!result.some(existing => existing[origin]?.id === item[origin]?.id &&
        existing[origin]?.root === item[origin]?.root && JSON.stringify(existing) === value)) result.push(item);
  }
  if (result.length > 32 || bytes(JSON.stringify(result)) > maxContext) {
    throw new Error("Attach up to 32 items and 512 KiB. Select a smaller range.");
  }
  return result;
}

export async function fileSnapshot(repo: OpenRepo, path: string): Promise<Snapshot> {
  if (repo.is_remote || !repo.path || repo.deferred || path.split(/[\\/]/).some(part => !part || part === ".." || part === ".")) {
    throw new Error("Select a file in an open local repository");
  }
  const buffer = fileBuffers.snapshot(fileBufferKey(repo, path));
  const snapshot = { [origin]: { ...snapshotOrigin(repo), file: true }, repository: repo.label, path, label: path };
  if (buffer?.dirty && buffer.content !== null) {
    return { ...snapshot, label: path + " · unsaved", text: buffer.content };
  }
  const result = await rpc.readText(repo.repo_id, path, {
    native_session_id: repo.native_session_id ?? undefined, max_bytes: maxContext,
  });
  if (result.truncated || result.text === null) throw new Error(result.reason || "Select a smaller text file");
  return { ...snapshot, text: result.text };
}

export interface Receipt {
  runId: string;
  startedAt: number;
  delivery?: string;
  contextId?: string;
  steer?: boolean;
  name: string;
  agent: Provider;
}

export interface ProviderChoice extends ModelChoice {
  custom?: boolean;
  catalog?: Awaited<ReturnType<typeof window.crab.termAcpCatalog>>;
  models?: AgentModel[];
}

interface Draft {
  tray: boolean;
  preset?: TerminalPresetContext & { instruction?: string };
  reply?: { key: string; item: Snapshot };
  provider?: Provider;
  choices: Partial<Record<Provider, ProviderChoice>>;
  durable?: boolean;
  steer?: boolean;
  receipts: Receipt[];
  batch: Receipt[];
  reset: number;
  open: boolean;
  focus: number;
  items: Snapshot[];
  instructions: string[];
  name: string;
  target: string;
  status?: string;
  error?: string;
  loading: number;
  pending?: Submission;
  phase?: LaunchPhase;
  targets: Destination[];
  collections: Record<string, Snapshot[]>;
  replies: Record<string, string>;
}

export class AgentComposerStore {
  private listeners = new Set<() => void>();
  private draft: Draft = { choices: {}, tray: false, reset: 0, receipts: [], batch: [], open: false, focus: 0, items: [], instructions: [""], name: "", target: "",
    loading: 0, targets: [], collections: {}, replies: {} };
  private chats = new Map<string, AgentComposerStore>();
  private mounted = false;
  mountReply() {
    this.mounted = true;
    return () => { this.mounted = false; };
  }
  visibleReply(target: string) {
    return [...this.chats.values()].find(chat => chat.mounted && chat.draft.target === target);
  }
  constructor(readonly repo: OpenRepo, readonly parent?: AgentComposerStore) {}

  // Keep unsent replies across tab switches, separate from the floating
  // composer. A resumed task gets a new tab and its own model selection.
  forChat({ tabId, runId, agent, model, effort }: Extract<Destination, { tabId: string }>) {
    let chat = this.chats.get(tabId);
    if (!chat) {
      chat = new AgentComposerStore(this.repo, this);
      chat.set({ open: true, target: runId, provider: agent,
        choices: { [agent]: { model, effort, models: this.draft.choices[agent]?.models } } });
      this.chats.set(tabId, chat);
    }
    return chat;
  }

  // Repo handles change on reopen. Only this local checkout and provider
  // share a preference, never a project-controlled settings document.
  private reviewKey(agent: Provider) {
    return "crab.agent.direct." + agent + ":" + this.repo.path;
  }
  directLaunch(agent: Provider) {
    try {
      return !!this.repo.path && localStorage.getItem(this.reviewKey(agent)) === "true";
    } catch {
      return false;
    }
  }
  setDirectLaunch(agent: Provider, direct: boolean) {
    try {
      if (direct) localStorage.setItem(this.reviewKey(agent), "true");
      else localStorage.removeItem(this.reviewKey(agent));
      this.set({ error: undefined });
      // The floating composer and open chats share one checkout preference.
      const workspace = this.parent ?? this;
      if (this.parent) workspace.set({});
      for (const chat of workspace.chats.values()) {
        if (chat !== this && chat.draft.provider === agent) chat.set({});
      }
    } catch {
      this.set({ error: "Could not save the launch confirmation preference." });
    }
  }

  private requestedReplies = new Map<string, string>();
  trackReply(runId: string, key: string) { this.requestedReplies.set(runId, key); }
  finishReply(runId: string, text?: string) {
    const key = this.requestedReplies.get(runId);
    if (!key) return;
    this.requestedReplies.delete(runId);
    if (text) this.set({ replies: { ...this.draft.replies, [key]: text } });
    else this.set({ open: true, error: "The run ended without a completed reply. Review the session before retrying." });
  }
  newTask() {
    if (this.draft.pending || this.draft.loading) return;
    this.set({ open: true, tray: false, focus: this.draft.focus + 1, reset: this.draft.reset + 1,
      items: [], instructions: [""], name: "", target: "", error: undefined, status: undefined,
      reply: undefined, preset: undefined, steer: false, durable: false });
  }
  recentEdits: string[] = [];
  editor?: ContextSource;
  symbols?: () => Promise<Snapshot[]>;
  receipt?: (target: Destination) => ReturnType<TerminalHelpers["delivery"]>;
  snapshot = () => this.draft;
  pending = () => this.draft.pending;
  submit(submission: Submission) {
    if (this.pending() || this.parent?.pending()) return;
    // Resolve the exact starting commit while the dock restores its shells.
    // Capture failures immediately, even if the terminal hasn't mounted yet.
    if (!submission.target) {
      submission.launch = {
        controller: new AbortController(),
        revision: rpc.resolveRef(this.repo.repo_id, submission.reviewHead ?? "HEAD").catch((error: unknown) => ({ error })),
      };
    }
    this.set({ error: undefined, status: undefined, phase: undefined, pending: submission });
    this.parent?.set({ pending: submission });
  }

  cancelLaunch() {
    const { pending, phase, focus } = this.draft;
    if (!pending?.launch || phase === "starting") return;
    pending.launch.controller.abort();
    // Before handoff no launch effect owns the draft. Afterwards let it
    // unwind and report any worktree created while cancellation was pending.
    if (!phase) this.set({ pending: undefined, focus: focus + 1 });
    else this.set({ phase: "cancelling" });
  }
  subscribe = (listen: () => void) => {
    this.listeners.add(listen);
    return () => { this.listeners.delete(listen); };
  };
  set(patch: Partial<Draft>) {
    if (patch.targets) {
      for (const id of this.chats.keys()) {
        if (!patch.targets.some(run => "tabId" in run && run.tabId === id)) this.chats.delete(id);
      }
    }
    if (patch.items) {
      if (this.draft.reply && !patch.items.includes(this.draft.reply.item)) patch.reply = undefined;
      if (!("preset" in patch)) patch.preset = undefined;
    }
    this.draft = { ...this.draft, ...patch };
    this.listeners.forEach(notify => notify());
  }
  async open(source?: ContextSource, focus = true, options: {
    instruction?: string; target?: string; replyKey?: string; preset?: TerminalPresetContext;
  } = {}) {
    const { instruction, target, replyKey, preset } = options;
    if (this.draft.pending) return;
    this.set({ open: focus || this.draft.open, tray: !focus && !this.draft.open,
      error: undefined, status: undefined, focus: this.draft.focus + Number(focus) });
    const hasDraft = () => this.draft.items.length || this.draft.instructions.some(text => text.trim()) || this.draft.instructions.length > 1;
    if (!source) {
      if (target && target !== this.draft.target) {
        if (this.draft.loading || hasDraft()) this.set({ error: "Finish this draft or choose New task before switching sessions." });
        else this.set({ target, steer: false });
      }
      return;
    }
    this.set({ loading: this.draft.loading + 1 });
    try {
      const value = await source();
      const added = (Array.isArray(value) ? value : [value]).map(item =>
        ({ repository: this.repo.label, [origin]: snapshotOrigin(this.repo), ...item }));
      if (!added.length) throw new Error("No context available for this selection");
      const draft = this.draft;
      const items = combineSnapshots(draft.items, added);
      const destination = items.some(item => item.reviewHead) ? "" : target ?? draft.target;
      const busy = hasDraft();
      if (busy && (replyKey || (draft.reply && (instruction || target)) ||
          destination !== draft.target)) {
        throw new Error("This action needs a separate task. Finish this draft or choose New task, then try again.");
      }
      if (target && destination !== target) throw new Error("Start a new task before switching from a PR revision.");
      const [first, ...rest] = draft.instructions;
      // Commit targeting and task changes only after the entire attachment succeeds.
      this.set({ items, preset: !busy && items.length === 1 && preset ? { ...preset, instruction } : undefined,
        target: destination, ...(replyKey && { reply: { key: replyKey, item: items.at(-1)! } }),
        instructions: [instruction ? [first, instruction].filter(Boolean).join("\n") : first, ...rest] });
    } catch (error) {
      this.set({ open: true, error: String(error) });
    } finally {
      this.set({ loading: this.draft.loading - 1 });
    }
  }
}

// Only retain snapshots in memory while the originating repository is open.
export function useComposerStore(active: OpenRepo | null | undefined, repos: OpenRepo[]) {
  const [stores] = useState(() => new Map<string, AgentComposerStore>());
  useEffect(() => {
    for (const [id, store] of stores) {
      if (!repos.some(repo => repo.repo_id === id && repo.path === store.repo.path)) stores.delete(id);
    }
  }, [stores, repos]);
  if (!active?.path || active.is_remote || active.deferred) return null;
  let store = stores.get(active.repo_id);
  if (!store || store.repo.path !== active.path || store.repo.native_session_id !== active.native_session_id) {
    store = new AgentComposerStore(active);
    stores.set(active.repo_id, store);
  }
  return store;
}

export const AgentWorkspace = createContext<AgentComposerStore | null>(null);
export const useAgent = () => useContext(AgentWorkspace);
