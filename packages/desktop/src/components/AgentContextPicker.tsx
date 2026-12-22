import { FileDiff, Files, FolderOpen, Shapes } from "lucide-react";
import { suggested } from "../lib/agent-context";
import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import { rpc } from "../ipc";
import { origin, snapshotOrigin, reusable, fileSnapshot, type AgentComposerStore, type ContextSource, type Snapshot } from "../lib/agent-composer";
import type { OpenRepo } from "../state";
import { Button } from "./ui/button";
import { Input } from "./ui/input";

export async function changeSnapshot(repo: OpenRepo, path: string, staged: boolean): Promise<Snapshot> {
  const options = { path, native_session_id: repo.native_session_id ?? undefined };
  const { patch } = staged ? await rpc.gitDiffCachedPatch(repo.repo_id, options)
    : await rpc.gitDiffIndexPatch(repo.repo_id, { ...options, include_untracked: true });
  if (!patch) throw new Error("No text patch available for " + path);
  return { [origin]: { ...snapshotOrigin(repo), staged }, repository: repo.label, label: (staged ? "Staged · " : "Unstaged · ") + path, path, text: patch };
}

const categories = { Files, Symbols: Shapes, Changes: FileDiff, Collections: FolderOpen };

type Choice = { label: string; source: ContextSource };
export function AgentContextPicker({ store, repos, close, literal }: {
  store: AgentComposerStore; repos: OpenRepo[]; close: () => void; literal?: () => void;
}) {
  const [repoId, setRepoId] = useState(store.repo.repo_id);
  const repo = repos.find(r => r.repo_id === repoId);
  const [tab, setTab] = useState("Files");
  const [query, setQuery] = useState("");
  const [choices, setChoices] = useState<Choice[]>();
  const [error, setError] = useState("");
  const [listing, setListing] = useState<{ id: string; paths: string[] }>();
  const [collection, setCollection] = useState("");
  const workspace = store.parent ?? store;
  const { collections } = useSyncExternalStore(workspace.subscribe, workspace.snapshot);
  const { items, loading } = store.snapshot();
  const first = items.find(item => item[origin]?.id === repo?.repo_id && item.path);
  const [index, setIndex] = useState(0);
  const results = useRef<HTMLDivElement>(null);
  const [related, setRelated] = useState<{ callers: string[]; edited: string[] }>();
  useEffect(() => {
    setRelated(undefined);
    if (!repo || tab !== "Files" || query) return;
    let active = true;
    const symbol = first?.text.match(/(?:function|class|fn|def|func|const)\s+(\w{3,})\b/)?.[1];
    const timer = setTimeout(() => {
      void Promise.all([
        symbol ? rpc.gitGrep(repo.repo_id, symbol, { whole_word: true, max_results: 40 })
          .then(result => [...new Set(result.matches.filter(row => row.path !== first?.path &&
            row.content.includes(symbol + "(")).map(row => row.path))]).catch(() => []) : [],
        rpc.gitStatus(repo.repo_id).then(result => result.entries.map(row => row.path)).catch(() => []),
      ]).then(([callers, edited]) => { if (active) setRelated({ callers, edited }); });
    }, 200);
    return () => { active = false; clearTimeout(timer); };
  }, [first, repo, tab, query]);
  useEffect(() => {
    results.current?.children[index]?.scrollIntoView({ block: "nearest" });
  }, [index]);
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
    setIndex(0);
    if (!repo) return;
    async function load(repo: OpenRepo): Promise<Choice[]> {
      const matches = (path: string) => path.toLowerCase().includes(query.toLowerCase());
      if (tab === "Files") {
        const paths = listing?.id === repo.repo_id ? listing.paths : [];
        const recent = repo.repo_id === store.repo.repo_id ? workspace.recentEdits : [];
        const relevant = query ? [] : suggested(paths, first, related?.callers ?? [], [...recent, ...(related?.edited ?? [])]);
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
        const local = repo.repo_id === store.repo.repo_id ? await workspace.symbols?.() ?? [] : [];
        const result: Choice[] = local.filter(item => matches(item.label)).map(item => ({ label: item.label, source: () => item }));
        // Local matches can be attached while the language servers search the rest of the checkout.
        if (!active || !query.trim()) return result;
        if (result.length) setChoices([...result]);
        const root = repo.path!.replaceAll("\\", "/").replace(/\/$/, "") + "/";
        const { searchWorkspaceSymbols } = await import("../lib/lsp-workspace-symbols");
        for (const symbol of await searchWorkspaceSymbols(query, 60, repo.path!)) {
          if (!symbol.uri.startsWith("file:")) continue;
          const absolute = decodeURIComponent(new URL(symbol.uri).pathname).replace(/^\/(?=[a-z]:)/i, "");
          if (!absolute.startsWith(root)) continue;
          const path = absolute.slice(root.length);
          const { startLineNumber: start, endLineNumber: end } = symbol.range;
          const label = symbol.name + " · " + path + ":" + start;
          if (result.some(item => item.label === label)) continue;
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
  }, [query, tab, repo, store, workspace, listing, first, related]);
  function attach(source: ContextSource) {
    void store.open(source);
    close();
  }
  return <div className="grid min-w-0 gap-2 py-1">
    <div className="flex flex-wrap gap-0.5 text-muted-foreground">
      {Object.entries(categories).map(([name, Icon]) =>
        <Button key={name} type="button" size="xs" variant="ghost" className="px-1.5 aria-pressed:bg-accent aria-pressed:text-foreground"
          aria-pressed={tab === name} onClick={() => { setTab(name); setError(""); setQuery(""); }}><Icon aria-hidden />{name}</Button>)}
    </div>
    {tab === "Collections" ? <>
      <div className="flex gap-1">
        <Input placeholder="Collection name" aria-label="Collection name" value={collection} onChange={e => setCollection(e.target.value)}
          onKeyDown={event => {
            if (event.key === "Enter") { event.preventDefault(); event.currentTarget.parentElement?.querySelector("button")?.click(); }
          }} />
        <Button type="button" size="xs" disabled={!!loading || !items.length || !collection.trim() || Object.hasOwn(collections, collection.trim())}
          onClick={() => { workspace.set({ collections: { ...collections, [collection.trim()]: reusable(items) } }); setCollection(""); }}>Save context</Button>
      </div>
      <span className="text-muted-foreground">Saved in memory until this repository closes.</span>
      {Object.entries(collections).map(([name, items]) => <div key={name} className="flex justify-between">
        <Button type="button" size="xs" variant="ghost" onClick={() => attach(() => items)}>{name} · {items.length}</Button>
        <Button type="button" size="xs" variant="ghost" onClick={() => {
          const next = { ...collections }; delete next[name]; workspace.set({ collections: next });
        }}>Delete</Button>
      </div>)}
    </> : <>
      {repos.length > 1 && <select className="h-8 min-w-0 truncate rounded-md border border-input bg-background px-2" aria-label="Source repository" value={repoId}
        onChange={e => { setRepoId(e.target.value); setError(""); }}>
        {repos.map(r => <option key={r.repo_id} value={r.repo_id}>{r.label} · {r.path}</option>)}
      </select>}
      <Input autoFocus aria-label="Find context" placeholder={"Find " + tab.toLowerCase()} value={query}
        aria-activedescendant={choices?.[index] ? "context-option-" + index : undefined}
        onKeyDown={event => {
          if (event.nativeEvent.isComposing) return;
          if (literal && !query && event.key === "@") { event.preventDefault(); literal(); return; }
          if (event.key === "Enter") {
            event.preventDefault(); event.stopPropagation();
            if (choices?.[index]) attach(choices[index].source);
          }
          const count = Math.min(60, choices?.length ?? 0);
          if (count && ["ArrowDown", "ArrowUp"].includes(event.key)) {
            event.preventDefault();
            setIndex((index + (event.key === "ArrowDown" ? 1 : -1) + count) % count);
          }
        }}
        onChange={e => setQuery(e.target.value)} />
      <div ref={results} className="min-w-0 max-h-40 overflow-auto">
        {error || (!repo ? "Repository closed" : !choices ? "Searching…" : !choices.length ? "No matches" :
          choices.slice(0, 60).map(({ label, source }, i) => <Button type="button" key={i} id={"context-option-" + i} className="flex w-full justify-start"
            size="xs" variant={index === i ? "secondary" : "ghost"} onClick={() => attach(source)}><span className="truncate">{label}</span></Button>))}
      </div>
    </>}
  </div>;
}
