import { createContext, useContext, useEffect, useState } from "react";
import type { Provider } from "../../services/terminal-providers";
import { fileBufferKey } from "../hooks/useFileBuffer";
import { rpc } from "../ipc";
import type { OpenRepo } from "../state";
import { fileBuffers } from "./file-buffer-store";
import type { TerminalHelpers } from "./terminal-helpers";

export interface Snapshot {
  label: string;
  text: string;
  repository?: string;
  path?: string;
  revision?: string;
  reviewHead?: string;
  replyTo?: string;
  start?: number;
  end?: number;
}

export type ContextSource = () => Snapshot | Snapshot[] | Promise<Snapshot | Snapshot[]>;
export type Destination = ReturnType<TerminalHelpers["runs"]>[number];
export interface Submission {
  agent: Provider;
  name: string;
  instructions: string[];
  reviewHead?: string;
  target?: Destination;
  steer: boolean;
  durable: boolean;
  contents?: string;
  replyTo?: string;
}

export const maxContext = 512 * 1024;
export const bytes = (text: string) => new TextEncoder().encode(text).length;
export const contextDrag = "application/x-crab-context";

export function combineSnapshots(items: Snapshot[], added: Snapshot[]) {
  const result = [...items];
  for (const item of added) {
    if (item.reviewHead && result.some(existing => existing.reviewHead && existing.reviewHead !== item.reviewHead)) {
      throw new Error("Address one PR revision at a time");
    }
    if (item.replyTo && result.some(existing => existing.replyTo && existing.replyTo !== item.replyTo)) {
      throw new Error("Draft one review reply at a time");
    }
    if (item.text.includes("\0")) throw new Error("Binary content cannot be shared");
    if (!result.some(existing => JSON.stringify(existing) === JSON.stringify(item))) result.push(item);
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
  const snapshot = { repository: repo.label, path, label: path };
  if (buffer && buffer.content !== null) {
    return { ...snapshot, label: buffer.dirty ? path + " · unsaved" : path, text: buffer.content };
  }
  const result = await rpc.readText(repo.repo_id, path, {
    native_session_id: repo.native_session_id ?? undefined, max_bytes: maxContext,
  });
  if (result.truncated || result.text === null) throw new Error(result.reason || "Select a smaller text file");
  return { ...snapshot, text: result.text };
}

interface Draft {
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
  targets: Destination[];
  collections: Record<string, Snapshot[]>;
  replies: Record<string, string>;
}

export class AgentComposerStore {
  private listeners = new Set<() => void>();
  private draft: Draft = { open: false, focus: 0, items: [], instructions: [""], name: "", target: "",
    loading: 0, targets: [], collections: {}, replies: {} };
  constructor(readonly repo: OpenRepo) {}
  private requestedReplies = new Map<string, string>();
  trackReply(runId: string, key: string) { this.requestedReplies.set(runId, key); }
  acceptReply(runId: string, text: string) {
    const key = this.requestedReplies.get(runId);
    if (!key) return;
    this.requestedReplies.delete(runId);
    this.set({ replies: { ...this.draft.replies, [key]: text } });
  }
  editor?: ContextSource;
  symbols?: () => Snapshot[];
  receipt?: (target: Destination) => ReturnType<TerminalHelpers["delivery"]>;
  snapshot = () => this.draft;
  pending = () => this.draft.pending;
  subscribe = (listen: () => void) => {
    this.listeners.add(listen);
    return () => { this.listeners.delete(listen); };
  };
  set(patch: Partial<Draft>) {
    this.draft = { ...this.draft, ...patch };
    this.listeners.forEach(notify => notify());
  }
  async open(source?: ContextSource, focus = true, instruction?: string, target?: string) {
    if (this.draft.pending) return;
    this.set({ open: true, error: undefined, status: undefined, focus: this.draft.focus + Number(focus),
      ...(target !== undefined && { target }) });
    if (!source) return;
    this.set({ loading: this.draft.loading + 1 });
    try {
      const value = await source();
      const added = (Array.isArray(value) ? value : [value]).map(item => ({ repository: this.repo.label, ...item }));
      if (!added.length) throw new Error("No context available for this selection");
      const items = combineSnapshots(this.draft.items, added);
      const [first, ...rest] = this.draft.instructions;
      this.set({ items, instructions: [instruction ? [first, instruction].filter(Boolean).join("\n") : first, ...rest] });
    } catch (error) {
      this.set({ error: String(error) });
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
