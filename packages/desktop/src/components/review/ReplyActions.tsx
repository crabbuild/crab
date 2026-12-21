import { useSyncExternalStore } from "react";
import { useAgent, type AgentComposerStore, type Snapshot } from "../../lib/agent-composer";
import type { ReviewThread } from "../../review/types";
import { ContextActions } from "../AgentComposer";
import { Button } from "../ui/button";

export function threadSnapshot(pr: number, thread: ReviewThread): Snapshot {
  return { label: "PR #" + pr + " · " + thread.path + ":" + thread.line, path: thread.path,
    start: thread.line, text: JSON.stringify({ resolved: thread.resolved, outdated: thread.outdated,
      comments: thread.comments.map(({ author, body, suggestion }) => ({ author, body, suggestion })) }, null, 2) };
}

interface Props {
  context: Snapshot;
  replyKey: string;
  insert: (text: string) => void;
}

export function ReplyActions(props: Props) {
  const store = useAgent();
  return store && <ReplyTools {...props} store={store} />;
}

function ReplyTools({ context, replyKey, insert, store }: Props & { store: AgentComposerStore }) {
  const reply = useSyncExternalStore(store.subscribe, () => store.snapshot().replies[replyKey]);
  return <div className="flex flex-wrap items-center gap-1 py-1">
    <ContextActions source={() => context} />
    <Button type="button" variant="ghost" size="xs" onClick={() => void store.open(
      () => ({ ...context, replyTo: replyKey }), true,
      "Draft a concise review reply. Return only the proposed reply. Do not edit files, post comments or resolve threads.", "")}>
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
