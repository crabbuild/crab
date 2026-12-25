import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { rpc, type DirEntry } from "../ipc";
import type { OpenRepo } from "../state";
import { getWatchPath, useFileWatcher } from "./useFileWatcher";

// Explorer, Search and Quick Open need the same snapshot. The selection
// includes the native owner so a reopened repository never shows stale paths.
export function useRepositoryListing(repo: OpenRepo, rev: string | null, enabled: boolean) {
  const selection = useMemo(() => ({
    repoId: repo.repo_id,
    sessionId: repo.native_session_id,
    rev,
  }), [repo.repo_id, repo.native_session_id, rev]);
  const [listing, setListing] = useState<{
    selection: typeof selection;
    entries: DirEntry[] | null;
    error: string | null;
  }>();
  const request = useRef<() => void>();
  const refresh = useCallback(() => request.current?.(), []);
  useFileWatcher(enabled ? getWatchPath(repo) : undefined, refresh, 400);

  useEffect(() => {
    if (!enabled || !selection.sessionId) return;
    let cancelled = false;
    let busy = false;
    let queued = false;
    async function read() {
      let pinned = selection.rev;
      if (pinned) {
        // Peel annotated tags. URL repositories may only accept the original ref.
        try { pinned = (await rpc.resolveRef(selection.repoId, pinned)).sha; }
        catch { /* Surface the listing error if the ref itself is unusable. */ }
      }
      if (cancelled) return;
      try {
        const { entries } = await rpc.list(selection.repoId, pinned ? { rev: pinned } : {});
        if (!cancelled) setListing({ selection, entries, error: null });
      } catch (error) {
        if (!cancelled) setListing(previous => ({
          selection,
          entries: previous?.selection === selection ? previous.entries : null,
          error: error instanceof Error ? error.message : String(error),
        }));
      }
    }
    // The watcher's initial change can race a slow scan. Publish the first
    // result, then reconcile any changes with a single follow-up read.
    async function scan() {
      if (busy) {
        queued = true;
        return;
      }
      busy = true;
      do {
        queued = false;
        await read();
      } while (queued && !cancelled);
      busy = false;
    }
    request.current = scan;
    void scan();
    return () => {
      cancelled = true;
      request.current = undefined;
    };
  }, [enabled, selection]);

  const current = listing?.selection === selection ? listing : undefined;
  return useMemo(() => ({
    entries: current?.entries ?? null,
    error: current?.error ?? null,
    loading: enabled && !!selection.sessionId && !current,
    // A replacement native session needs fresh paths, but the same
    // repository's dashboard must stay mounted while they load.
    initial: listing?.selection.repoId !== selection.repoId,
    refresh,
  }), [current, enabled, selection, listing, refresh]);
}
