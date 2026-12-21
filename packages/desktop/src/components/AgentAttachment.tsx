import { useEffect, useState } from "react";
import { RefreshCw, X } from "lucide-react";
import { fileBufferKey } from "../hooks/useFileBuffer";
import { useFileWatcher, useFileWatcherRoot } from "../hooks/useFileWatcher";
import { fileBuffers } from "../lib/file-buffer-store";
import { combineSnapshots, fileSnapshot, origin, type AgentComposerStore, type Snapshot } from "../lib/agent-composer";
import { selectedText, sensitive } from "../lib/agent-context";
import type { OpenRepo } from "../state";
import { changeSnapshot } from "./AgentContextPicker";
import { Button } from "./ui/button";

async function currentSnapshot(repo: OpenRepo, item: Snapshot) {
  const source = item[origin]!;
  const path = item.path!;
  if (source.staged !== undefined) return changeSnapshot(repo, path, source.staged);
  const file = await fileSnapshot(repo, path);
  if (!item.start || !item.end) return file;
  return { ...item, text: selectedText(file.text, item.start, item.end, source.columns) };
}

export function AgentAttachment({ item, label, store, repo, expanded, preview }: {
  item: Snapshot; label: string; store: AgentComposerStore; repo?: OpenRepo;
  expanded: boolean; preview: (open: boolean) => void;
}) {
  const source = item[origin];
  const watch = item.path && (source?.file || source?.staged !== undefined) ? repo : undefined;
  const [version, update] = useState(0);
  const [status, setStatus] = useState("");
  const warn = sensitive(item);
  useFileWatcherRoot(watch && watch.repo_id !== store.repo.repo_id ? watch.path : undefined);
  useFileWatcher(watch?.path, () => update(v => v + 1), 600);
  useEffect(() => {
    if (!watch || !item.path) return;
    let timer: ReturnType<typeof setTimeout>;
    const reload = () => { clearTimeout(timer); timer = setTimeout(() => update(v => v + 1), 300); };
    const release = fileBuffers.subscribe(fileBufferKey(watch, item.path), reload);
    window.addEventListener("focus", reload);
    return () => { clearTimeout(timer); release(); window.removeEventListener("focus", reload); };
  }, [watch, item.path]);
  useEffect(() => {
    setStatus("");
    if (!watch) return;
    let live = true;
    void currentSnapshot(watch, item).then(next => {
      if (live) setStatus(item.text === next.text ? "" : "Changed");
    }).catch(() => { if (live) setStatus("Unavailable"); });
    return () => { live = false; };
  }, [watch, item, version]);

  function replace(next?: Snapshot) {
    const { items, pending, reply } = store.snapshot();
    if (pending || !items.includes(item)) return;
    const updated = next ? combineSnapshots([], items.map(existing => existing === item ? next : existing))
      : items.filter(existing => existing !== item);
    store.set({ items: updated, error: undefined, ...(reply?.item === item && { reply: undefined, instructions: [""] }) });
    setStatus("");
    preview(!!next && updated.includes(next));
  }
  return <span className={"inline-flex max-w-full items-center rounded-md border bg-muted " + (warn || status ? "border-warning text-warning" : "")}>
    <Button type="button" variant="ghost" size="xs" className="min-w-0" aria-expanded={expanded}
      title={[source?.root, item.label].filter(Boolean).join(" / ")} onClick={() => preview(!expanded)}>
      <span className="truncate">{label}</span>{warn && "Sensitive"}{status && " · " + status}
    </Button>
    {watch && status && <Button type="button" variant="ghost" size="icon-xs" title="Refresh snapshot"
      aria-label={"Refresh " + item.label} onClick={() => void currentSnapshot(watch, item).then(replace)
        .catch(error => store.set({ error: String(error) }))}><RefreshCw /></Button>}
    <Button type="button" variant="ghost" size="icon-xs" aria-label={"Remove " + item.label}
      onClick={() => replace()}><X /></Button>
  </span>;
}
