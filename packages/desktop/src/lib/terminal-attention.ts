import { useSyncExternalStore } from "react";
import { programLabels } from "./terminal-program-status";

type State = keyof typeof programLabels;
const order = ["blocked", "error", "messagingFailed", "unreported", "interrupted", "unread", "working", "quiet", "idle"] as const;
type Reason = typeof order[number];

export function priority(reason: Reason) {
  return order.indexOf(reason);
}

export function attentionReason(state?: State, unread = false) {
  if (state === "blocked" || state === "error" || state === "messagingFailed" || state === "unreported") return state;
  return unread ? "unread" as const : undefined;
}

type Attention = { reason: Reason; repoId: string; label: string; tab: string; urgent: boolean };
let items: Attention[] = [];
const listeners = new Set<() => void>();

export function setAttention(repoId: string, states?: Map<string, State>, unread: string[] = [],
  describe?: (tab: string, unread: boolean) => string | undefined, interrupted: { tab: string; name: string }[] = []) {
  const next: Attention[] = [];
  for (const tab of new Set([...(states?.keys() ?? []), ...unread])) {
    const state = states?.get(tab);
    const alert = attentionReason(state, unread.includes(tab));
    const reason = alert ?? state;
    if (!reason || reason === "done") continue;
    const detail = describe?.(tab, reason === "unread");
    const label = reason === "unread" ? "Unread report" : programLabels[reason];
    next.push({ repoId, tab, reason, urgent: !!alert, label: detail ? label + " · " + detail : label });
  }
  for (const { tab, name } of interrupted) {
    next.push({ repoId, tab, reason: "interrupted", urgent: true, label: "Interrupted · " + name });
  }
  items = [...items.filter(row => row.repoId !== repoId), ...next].sort((a, b) => priority(a.reason) - priority(b.reason));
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
