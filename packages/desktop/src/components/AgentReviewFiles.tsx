import { Check, ChevronDown, ChevronUp, CircleAlert, Columns2, Folder, Rows2, Search } from "lucide-react";
import { useMemo, useRef, useState } from "react";
import type { runChanges } from "../lib/terminal-runs";
import { cn } from "../lib/utils";
import { FileIcon } from "./FileIcon";
import { Button } from "./ui/button";
import { Input } from "./ui/input";

type Review = Awaited<ReturnType<typeof runChanges>>;
type Selection = { path: string; committed: boolean };
export type ReviewFile = Selection & {
  code: string; added?: number; deleted?: number; revision?: string;
  pointer?: string; warning?: string; recent?: boolean; prior?: boolean;
};

function captureFiles(result: Review): ReviewFile[] {
  const stats = new Map(result.lineStats?.map(row => [row.path, row]));
  const { working, committed, warnings, pointers } = result.changes;
  return [
    ...working.map(({ path, code }) => ({ path, code, committed: false })),
    ...committed.map(({ path, status }) => ({ path, code: status, committed: true, ...stats.get(path) })),
  ].map(row => ({
    ...row,
    pointer: pointers.find(p => p.path === row.path && !!p.rev === row.committed)?.kind,
    warning: warnings.find(w => w.path === row.path && w.committed === row.committed)?.message,
  }));
}

export function AgentReviewFiles({ source, selection, select, split, onSplit, viewed, setViewed }: {
  viewed: Set<string>; setViewed: (files: Set<string>) => void;
  source: Review | ReviewFile[]; selection?: Selection; select: (file: Selection) => void;
  split: boolean; onSplit: () => void;
}) {
  const key = (file: ReviewFile) => JSON.stringify([file.committed, file.path, file.revision]);
  const [query, setQuery] = useState("");
  const list = useRef<HTMLDivElement>(null);
  const files = useMemo(() => {
    const rows = Array.isArray(source) ? source : captureFiles(source);
    return rows.map(row => {
      const slash = row.path.lastIndexOf("/");
      return { ...row, name: row.path.slice(slash + 1), folder: row.path.slice(0, slash + 1) };
    }).sort((a, b) => Number(a.committed) - Number(b.committed) ||
      a.folder.localeCompare(b.folder) || a.name.localeCompare(b.name));
  }, [source]);
  const selected = files.find(file => file.path === selection?.path && file.committed === selection.committed);
  const filter = query.trim().toLowerCase();
  const visible = files.filter(file => file.path.toLowerCase().includes(filter));
  const index = visible.findIndex(file => file === selected);
  function move(next: number) {
    const file = visible[next];
    if (!file) return;
    select(file);
    const button = list.current?.querySelectorAll<HTMLButtonElement>("button")[next];
    const group = button?.closest("details");
    if (group) group.open = true;
    button?.scrollIntoView({ block: "nearest" });
  }
  function row(file: typeof files[number]) {
    const { path, name, pointer, warning } = file;
    const code = file.code.trim();
    return <Button key={path} size="xs" variant="ghost" onClick={() => select(file)}
      aria-label={path} aria-pressed={selected === file}
      title={warning ? path + " · " + warning : path}
      className="w-full justify-start gap-1.5 px-2 font-normal aria-pressed:bg-accent">
      {viewed.has(key(file)) ? <Check className="text-success" aria-label="Viewed" /> :
        <FileIcon path={path} kind={pointer ? "pointer" : "file"} />}
      <span className="min-w-0 flex-1 truncate text-left">{name}</span>
      {file.prior && <span className="text-[10px] text-muted-foreground">Pre-existing</span>}
      {file.recent && <span className="size-1.5 shrink-0 rounded-full bg-info" title="Recent change" />}
      {warning && <CircleAlert className="text-warning" aria-label={warning} />}
      {pointer && <span className="text-muted-foreground">{pointer === "lfs" ? "LFS" : "Xet"}</span>}
      {file.added !== undefined && <span className="font-mono text-[11px] tabular-nums">
        <span className="text-success">+{file.added}</span>{" "}<span className="text-destructive">−{file.deleted}</span>
      </span>}
      <span className={cn("min-w-3 text-right font-mono text-[11px]", code === "??" || code === "A" ? "text-success" :
        code === "D" ? "text-destructive" : "text-muted-foreground")}>{code === "??" ? "New" : code}</span>
    </Button>;
  }
  return <div className="flex min-h-36 flex-1 flex-col text-xs">
    {selected && <div className="flex flex-wrap items-center gap-0.5 border-b border-border px-2 py-1">
      <span className="mr-auto px-1 tabular-nums text-muted-foreground">
        {index < 0 ? visible.length + " matches" : (index + 1) + " of " + visible.length}
      </span>
      <Button size="icon-xs" variant="ghost" title={viewed.has(key(selected)) ? "Mark unseen" : "Mark viewed"}
        aria-pressed={viewed.has(key(selected))} className="aria-pressed:bg-accent aria-pressed:text-success"
        onClick={() => {
          const next = new Set(viewed);
          if (!next.delete(key(selected))) next.add(key(selected));
          setViewed(next);
        }}><Check /></Button>
      <Button size="icon-xs" variant="ghost" title="Previous file" disabled={index <= 0} onClick={() => move(index - 1)}><ChevronUp /></Button>
      <Button size="icon-xs" variant="ghost" title="Next file" disabled={index + 1 >= visible.length} onClick={() => move(index + 1)}><ChevronDown /></Button>
      <Button size="icon-xs" variant="ghost" title={split ? "Show unified diff" : "Show split diff"} onClick={onSplit}>
        {split ? <Rows2 /> : <Columns2 />}
      </Button>
    </div>}
    <div className="relative p-2">
      <Search size={13} className="pointer-events-none absolute left-4 top-4 text-muted-foreground" />
      <Input className="h-7 w-full bg-background pl-7 text-xs" type="search" aria-label="Filter changed files" placeholder="Filter files…"
        value={query} onChange={event => setQuery(event.target.value)}
        onKeyDown={event => { if (event.key === "Enter") move(0); }} />
    </div>
    <div ref={list} className="min-h-0 flex-1 overflow-y-auto px-1.5 pb-2">
      {!visible.length && <p className="p-2 text-muted-foreground">No matching files</p>}
      {[false, true].map(committed => {
        const rows = visible.filter(file => file.committed === committed);
        if (!rows.length) return null;
        const folders = new Map<string, typeof rows>();
        for (const file of rows) {
          if (!folders.has(file.folder)) folders.set(file.folder, []);
          folders.get(file.folder)?.push(file);
        }
        return <section key={String(committed)} aria-label={committed ? "Committed files" : "Working files"}>
          <h3 className="flex justify-between px-2 py-1.5 font-medium">
            {committed ? "Committed" : "Working tree"}<span className="text-muted-foreground" title="Viewed / total">
              {rows.filter(file => viewed.has(key(file))).length}/{rows.length}
            </span>
          </h3>
          {[...folders].map(([folder, children]) => folder ? <details open key={folder} className="group">
            <summary className="flex h-7 cursor-pointer items-center gap-1.5 rounded px-1 hover:bg-accent">
              <ChevronDown size={13} className="shrink-0 -rotate-90 group-open:rotate-0" />
              <Folder size={13} className="shrink-0 text-muted-foreground" />
              <span className="truncate" title={folder}>{folder.slice(0, -1)}</span>
            </summary>
            <div className="ml-2.5 border-l border-border pl-1">{children.map(row)}</div>
          </details> : children.map(row))}
        </section>;
      })}
    </div>
  </div>;
}
