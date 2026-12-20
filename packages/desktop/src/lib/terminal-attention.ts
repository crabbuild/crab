import { useSyncExternalStore } from "react";
import { programLabels } from "./terminal-program-status";

type State = keyof typeof programLabels;
type Attention = { label: string; tab: string; urgent: boolean };
const byRepo = new Map<string, Attention>();
const listeners = new Set<() => void>();

export function setAttention(id: string, states?: Map<string, State>, unread?: string, describe?: (tab: string, unread: boolean) => string | undefined) {
  const tabs = [...states ?? []];
  let next: Attention | undefined;
  for (const state of ["blocked", "error", "unread", "working", "quiet", "idle"] as const) {
    const tab = state === "unread" ? unread : tabs.find(([, value]) => value === state)?.[0];
    if (!tab) continue;
    const detail = describe?.(tab, state === "unread");
    next = { tab, label: (state === "unread" ? "Unread report" : programLabels[state]) + (detail ? " · " + detail : ""),
      urgent: state === "blocked" || state === "error" || state === "unread" };
    break;
  }
  const previous = byRepo.get(id);
  if (previous?.tab === next?.tab && previous?.label === next?.label) return;
  if (next) byRepo.set(id, next);
  else byRepo.delete(id);
  for (const notify of listeners) notify();
}

function subscribe(notify: () => void) {
  listeners.add(notify);
  return () => { listeners.delete(notify); };
}

export function useTerminalAttention(id?: string) {
  return useSyncExternalStore(subscribe, () => id ? byRepo.get(id) : undefined);
}
