import { request } from "@/lib/api";
import type { Issue, IssueTransfer } from "./model";

// A drawer owns only the last few successful reads. The transport still
// coordinates simultaneous consumers and cancels abandoned requests.
export function createPreviewCache() {
  const entries = new Map<string, { issue: Issue; expires: number }>();
  let generation = 0;
  const load: typeof request<Issue | IssueTransfer> = async (
    url,
    signal,
    repositoryId,
    identity,
    session,
    current,
  ) => {
    const key = JSON.stringify([url, repositoryId, identity, session?.key]);
    const active = () => !signal.aborted && session?.current() && current?.();
    const entry = entries.get(key);
    if (entry && entry.expires > performance.now() && active()) {
      return { data: entry.issue, timing: { url, roundtrip: 0, server: null } };
    }
    entries.delete(key);
    const started = generation;
    const result = await request<Issue | IssueTransfer>(
      url,
      signal,
      repositoryId,
      identity,
      session,
      current,
    );
    if (started === generation && active() && !("transfer" in result.data)) {
      entries.set(key, {
        issue: result.data,
        expires: performance.now() + 10_000,
      });
      const oldest = entries.keys().next().value;
      if (entries.size > 3 && oldest !== undefined) entries.delete(oldest);
    }
    return result;
  };
  return {
    load,
    clear() {
      generation++;
      entries.clear();
    },
  };
}
