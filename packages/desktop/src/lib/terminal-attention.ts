import { useSyncExternalStore } from "react";
import { programLabels } from "./terminal-program-status";

type State = keyof typeof programLabels;
type Attention = { repoId: string; label: string; tab: string; urgent: boolean };
let items: Attention[] = [];
const listeners = new Set<() => void>();

export function setAttention(repoId: string, states?: Map<string, State>, unread: string[] = [],
  describe?: (tab: string, unread: boolean) => string | undefined, interrupted: { tab: string; name: string }[] = []) {
  const next = new Map<string, Attention>();
  function add(tab: string, label: string, urgent: boolean, detail?: string) {
    if (!next.has(tab)) next.set(tab, { repoId, label: label + (detail ? " · " + detail : ""), tab, urgent });
  }
  for (const state of ["blocked", "error", "messagingFailed", "unreported", "unread", "interrupted", "working", "quiet", "idle"] as const) {
    if (state === "unread") {
      for (const tab of unread) add(tab, "Unread report", true, describe?.(tab, true));
    } else if (state === "interrupted") {
      for (const run of interrupted) add(run.tab, "Interrupted", true, run.name);
    } else {
      for (const [tab, value] of states ?? []) if (value === state) {
        add(tab, programLabels[state], state === "blocked" || state === "error" || state === "messagingFailed" || state === "unreported", describe?.(tab, false));
      }
    }
  }
  items = [...items.filter(row => row.repoId !== repoId), ...next.values()];
  for (const notify of listeners) notify();
}

function subscribe(notify: () => void) {
  listeners.add(notify);
  return () => { listeners.delete(notify); };
}

export function useTerminalAttention(id?: string) {
  return useSyncExternalStore(subscribe, () => items.find(item => item.repoId === id));
}

export function useAllAttention() {
  return useSyncExternalStore(subscribe, () => items);
}
