import type { HydrationEntry } from "../ipc";

export interface OfflinePolicy {
  pins: string[];
  budget: number;
  evict: boolean;
}

export const defaults: OfflinePolicy = { pins: [], budget: 0, evict: false };

export function readPolicy(key: string): OfflinePolicy {
  try {
    const value = JSON.parse(localStorage.getItem(key) ?? "null");
    if (Array.isArray(value?.pins) && value.pins.every((p: unknown) => typeof p === "string" && p) &&
        Number.isSafeInteger(value.budget) && value.budget >= 0 && typeof value.evict === "boolean") return value;
  } catch { /* A malformed preference must never enable automatic writes. */ }
  return defaults;
}

export function planOffline(entries: Iterable<HydrationEntry>, policy: OfflinePolicy, dirty: Record<string, string>) {
  const pins = new Set(policy.pins);
  const hydrate: string[] = [];
  const candidates: HydrationEntry[] = [];
  let used = 0, needed = 0, skipped = 0;
  for (const entry of entries) {
    const { path, state, on_disk, logical } = entry;
    let pinned = pins.has(path);
    for (let i = path.indexOf("/"); !pinned && i >= 0; i = path.indexOf("/", i + 1)) {
      pinned = pins.has(path.slice(0, i + 1));
    }
    if (state === "hydrated") used += on_disk;
    if (Object.hasOwn(dirty, path) || state === "missing" || state === "partial") {
      if (pinned && state !== "hydrated") skipped++;
      continue;
    }
    if (pinned && state === "pointer") { hydrate.push(path); needed += logical; }
    if (!pinned && state === "hydrated" && policy.evict && policy.budget) candidates.push(entry);
  }
  let excess = policy.budget ? used + needed - policy.budget : 0;
  const dehydrate: string[] = [];
  if (excess > 0) {
    for (const item of candidates.sort((a, b) => b.on_disk - a.on_disk)) {
      dehydrate.push(item.path);
      excess -= item.on_disk;
      if (excess <= 0) break;
    }
  }
  // Don't remove files just to make room for a selection that still cannot fit.
  if (excess > 0 && used <= policy.budget) dehydrate.length = 0;
  return { used, needed, skipped, hydrate, dehydrate, over: excess > 0 };
}
