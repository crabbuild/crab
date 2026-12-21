import { useEffect, useState } from "react";
import { rpc } from "../ipc";
import { fileSnapshot, type AgentComposerStore, type ContextSource, type Snapshot } from "../lib/agent-composer";
import type { OpenRepo } from "../state";
import { Button } from "./ui/button";
import { Input } from "./ui/input";

export async function changeSnapshot(repo: OpenRepo, path: string, staged: boolean): Promise<Snapshot> {
  const options = { path, native_session_id: repo.native_session_id ?? undefined };
  const { patch } = staged ? await rpc.gitDiffCachedPatch(repo.repo_id, options)
    : await rpc.gitDiffIndexPatch(repo.repo_id, { ...options, include_untracked: true });
  if (!patch) throw new Error("No text patch available for " + path);
  return { repository: repo.label, label: (staged ? "Staged · " : "Unstaged · ") + path, path, text: patch };
}

type Choice = { label: string; source: ContextSource };
export function AgentContextPicker({ store, repos, close }: {
  store: AgentComposerStore; repos: OpenRepo[]; close: () => void;
}) {
  const [repoId, setRepoId] = useState(store.repo.repo_id);
  const repo = repos.find(r => r.repo_id === repoId);
  const [tab, setTab] = useState("Files");
  const [query, setQuery] = useState("");
  const [choices, setChoices] = useState<Choice[]>();
  const [error, setError] = useState("");
  const [listing, setListing] = useState<{ id: string; paths: string[] }>();
  const [collection, setCollection] = useState("");
  const { collections, items } = store.snapshot();
  const firstPath = items.find(item => item.repository === repo?.label && item.path)?.path;
  useEffect(() => {
    if (!repo || tab !== "Files") return;
    let active = true;
    setError("");
    void rpc.list(repo.repo_id).then(({ entries }) => {
      if (active) setListing({ id: repo.repo_id, paths: entries.filter(entry => entry.kind === "file").map(entry => entry.path) });
    }).catch(error => { if (active) setError(String(error)); });
    return () => { active = false; };
  }, [repo, tab]);
  useEffect(() => {
    let active = true;
    setChoices(undefined);
    if (!repo) return;
    async function load(repo: OpenRepo): Promise<Choice[]> {
      const matches = (path: string) => path.toLowerCase().includes(query.toLowerCase());
      if (tab === "Files") {
        const paths = listing?.id === repo.repo_id ? listing.paths : [];
        const dir = firstPath?.slice(0, firstPath.lastIndexOf("/") + 1);
        const stem = firstPath?.split("/").pop()?.split(".")[0];
        const relevant = !query && firstPath ? paths.filter(path => path !== firstPath &&
          ((stem && path.split("/").pop()?.startsWith(stem + ".")) || (dir && path.startsWith(dir)))).slice(0, 4) : [];
        return [...relevant, ...paths.filter(path => matches(path) && !relevant.includes(path))].slice(0, 60)
          .map(path => ({ label: (relevant.includes(path) ? "Suggested · " : "") + path, source: () => fileSnapshot(repo, path) }));
      }
      if (tab === "Changes") {
        const { entries } = await rpc.gitStatus(repo.repo_id);
        return entries.filter(item => matches(item.path)).flatMap(({ code, path }) =>
          [true, false].filter(staged => staged ? /[^ ?]/.test(code[0] ?? "") : code[1]?.trim() || code.startsWith("?"))
            .map(staged => ({ label: (staged ? "Staged · " : "Unstaged · ") + path, source: () => changeSnapshot(repo, path, staged) })));
      }
      if (tab === "Symbols") {
        const local = repo.repo_id === store.repo.repo_id ? store.symbols?.() ?? [] : [];
        const result: Choice[] = local.filter(item => matches(item.label)).map(item => ({ label: item.label, source: () => item }));
        const root = repo.path!.replaceAll("\\", "/").replace(/\/$/, "") + "/";
        const { searchWorkspaceSymbols } = await import("../lib/lsp-workspace-symbols");
        for (const symbol of await searchWorkspaceSymbols(query)) {
          if (!symbol.uri.startsWith("file:")) continue;
          const absolute = decodeURIComponent(new URL(symbol.uri).pathname).replace(/^\/(?=[a-z]:)/i, "");
          if (!absolute.startsWith(root)) continue;
          const path = absolute.slice(root.length);
          const { startLineNumber: start, endLineNumber: end } = symbol.range;
          const label = symbol.name + " · " + path + ":" + start;
          result.push({ label, source: async () => {
            const file = await fileSnapshot(repo, path);
            return { ...file, label, start, end, text: file.text.split("\n").slice(start - 1, end).join("\n") };
          } });
        }
        return result;
      }
      return [];
    }
    const timer = setTimeout(() => {
      void load(repo).then(result => { if (active) setChoices(result); })
        .catch(error => { if (active) setError(String(error)); });
    }, tab === "Symbols" ? 160 : 0);
    return () => { active = false; clearTimeout(timer); };
  }, [query, tab, repo, store, listing, firstPath]);
  function attach(source: ContextSource) {
    void store.open(source);
    close();
  }
  return <div className="grid min-w-0 gap-2 border-y py-2">
    <div className="flex flex-wrap gap-1">
      {["Files", "Symbols", "Changes", "Collections"].map(name =>
        <Button key={name} type="button" size="xs" variant={tab === name ? "secondary" : "ghost"}
          aria-pressed={tab === name} onClick={() => { setTab(name); setError(""); setQuery(""); }}>{name}</Button>)}
    </div>
    {tab === "Collections" ? <>
      <div className="flex gap-1">
        <Input placeholder="Collection name" aria-label="Collection name" value={collection} onChange={e => setCollection(e.target.value)} />
        <Button type="button" size="xs" disabled={!items.length || !collection.trim() || Object.hasOwn(collections, collection.trim())}
          onClick={() => { store.set({ collections: { ...collections, [collection.trim()]: items } }); setCollection(""); }}>Save context</Button>
      </div>
      <span className="text-muted-foreground">Saved in memory until this repository closes.</span>
      {Object.entries(collections).map(([name, items]) => <div key={name} className="flex justify-between">
        <Button type="button" size="xs" variant="ghost" onClick={() => attach(() => items)}>{name} · {items.length}</Button>
        <Button type="button" size="xs" variant="ghost" onClick={() => {
          const next = { ...collections }; delete next[name]; store.set({ collections: next });
        }}>Delete</Button>
      </div>)}
    </> : <>
      {repos.length > 1 && <select className="min-w-0 bg-card" aria-label="Source repository" value={repoId}
        onChange={e => { setRepoId(e.target.value); setError(""); }}>
        {repos.map(r => <option key={r.repo_id} value={r.repo_id}>{r.label} · {r.path}</option>)}
      </select>}
      <Input autoFocus aria-label="Find context" placeholder={"Find " + tab.toLowerCase()} value={query}
        onKeyDown={event => { if (event.key === "Enter") { event.preventDefault(); if (choices?.[0]) attach(choices[0].source); } }}
        onChange={e => setQuery(e.target.value)} />
      <div className="max-h-40 overflow-auto">
        {error || (!repo ? "Repository closed" : !choices ? "Searching…" : !choices.length ? "No matches" :
          choices.slice(0, 60).map(({ label, source }, i) => <Button type="button" key={i} className="w-full justify-start"
            size="xs" variant="ghost" onClick={() => attach(source)}><span className="truncate">{label}</span></Button>))}
      </div>
    </>}
  </div>;
}
