import { useSyncExternalStore } from "react";
import { rpc } from "../../ipc";
import { useAgent, type AgentComposerStore, type ContextSource, type Snapshot } from "../../lib/agent-composer";
import type { ReviewThread } from "../../review/types";
import { ContextActions } from "../AgentComposer";
import { Button } from "../ui/button";

export async function threadSnapshot(repoId: string, pr: number, thread: ReviewThread): Promise<Snapshot> {
  let status: { resolved: boolean; outdated: boolean | null } | undefined;
  if (thread.statusNode === undefined) status = thread;
  else if (thread.statusNode) {
    const review = await rpc.forgeUnresolvedThreads(repoId, pr);
    status = review.statuses[thread.statusNode];
  }
  return { label: "PR #" + pr + " · " + thread.path + ":" + thread.line, path: thread.path,
    start: thread.line, text: JSON.stringify({ resolved: status?.resolved ?? null, outdated: status?.outdated ?? null,
      comments: thread.comments.map(({ author, body, suggestion }) => ({ author, body, suggestion })) }, null, 2) };
}

interface Props {
  context: Snapshot | ContextSource;
  replyKey: string;
  insert: (text: string) => void;
}

export function ReplyActions(props: Props) {
  const store = useAgent();
  return store && <ReplyTools {...props} store={store} />;
}

function ReplyTools({ context, replyKey, insert, store }: Props & { store: AgentComposerStore }) {
  const source = typeof context === "function" ? context : () => context;
  const reply = useSyncExternalStore(store.subscribe, () => store.snapshot().replies[replyKey]);
  return <div className="flex flex-wrap items-center gap-1 py-1">
    <ContextActions source={source} />
    <Button type="button" variant="ghost" size="xs" onClick={() => void store.open(
      source, true, { target: "", replyKey,
        instruction: "Draft a concise review reply. Return only the proposed reply. Do not edit files, post comments or resolve threads." })}>
      Draft reply
    </Button>
    {reply && <Button type="button" variant="outline" size="xs" onClick={() => {
      insert(reply);
      const replies = { ...store.snapshot().replies };
      delete replies[replyKey];
      store.set({ replies });
    }}>Insert agent draft</Button>}
  </div>;
}
