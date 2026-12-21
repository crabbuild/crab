import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import { Bot, ChevronDown, Paperclip, Plus, X } from "lucide-react";
import { installedProviders, isProvider, providers, type Provider } from "../../services/terminal-providers";
import { bytes, contextDrag, fileSnapshot, maxContext, useAgent, type AgentComposerStore, type ContextSource } from "../lib/agent-composer";
import { useStore } from "../state";
import { AgentContextPicker } from "./AgentContextPicker";
import { Button } from "./ui/button";
import { Checkbox } from "./ui/checkbox";
import { Input } from "./ui/input";
import { Textarea } from "./ui/textarea";

export function ContextActions({ source, instruction, target, onCompose, label = "Ask Agent" }: {
  source: ContextSource; instruction?: string; target?: string; label?: string; onCompose?: () => void;
}) {
  const store = useAgent();
  if (!store) return null;
  return <div className="inline-flex items-center gap-0.5">
    <Button type="button" variant="ghost" size="xs" onClick={() => { void store.open(source, true, instruction, target); onCompose?.(); }}>
      <Bot />{label}
    </Button>
    <Button type="button" size="icon-xs" variant="ghost" title="Add to Agent Context" aria-label="Add to Agent Context"
      onClick={() => { void store.open(source, false); onCompose?.(); }}><Paperclip /></Button>
  </div>;
}

export function AgentComposer({ store, activate }: { store: AgentComposerStore; activate: () => void }) {
  const draft = useSyncExternalStore(store.subscribe, store.snapshot);
  const { open, focus, loading, items, instructions, target, pending, targets } = draft;
  const { state } = useStore();
  const repos = state.repos.filter(r => r.path && !r.is_remote && !r.deferred);
  const [available, setAvailable] = useState<Provider[]>();
  const [agent, setAgent] = useState<Provider>();
  const [durable, setDurable] = useState(false);
  const [steer, setSteer] = useState(false);
  const [picker, setPicker] = useState(false);
  const [preview, setPreview] = useState<number>();
  const [dragging, setDragging] = useState(false);
  const [receipt, setReceipt] = useState("");
  const input = useRef<HTMLTextAreaElement>(null);
  const selected = targets.find(run => run.runId === target);
  const running = selected?.state === "running";
  useEffect(() => {
    const show = () => void store.open();
    const ask = () => void store.open(store.editor);
    const add = () => void store.open(store.editor, false);
    const key = (event: KeyboardEvent) => {
      if (event.defaultPrevented || document.querySelector('[aria-modal="true"]')) return;
      if (event.key === "Escape" && open && !pending && (event.target === document.body ||
          event.target instanceof Element && event.target.closest("[data-agent-composer]"))) {
        event.stopPropagation();
        if (picker) setPicker(false);
        else store.set({ open: false });
      }
      if (event.code !== "KeyL" || !(event.metaKey || event.ctrlKey) || event.shiftKey ||
          event.target instanceof Element && event.target.closest("[data-terminal-host], [data-agent-composer]")) return;
      event.preventDefault();
      event.stopPropagation();
      if (event.altKey) add(); else ask();
    };
    window.addEventListener("keydown", key, true);
    window.addEventListener("crab:open-composer", show);
    window.addEventListener("crab:ask-agent", ask);
    window.addEventListener("crab:add-context", add);
    return () => {
      window.removeEventListener("keydown", key, true);
      window.removeEventListener("crab:open-composer", show);
      window.removeEventListener("crab:ask-agent", ask);
      window.removeEventListener("crab:add-context", add);
    };
  }, [store, open, picker, pending]);
  useEffect(() => {
    if (!open) return;
    let active = true;
    setPreview(undefined);
    setPicker(false);
    setSteer(false);
    setAvailable(undefined);
    setAgent(undefined);
    void window.crab.termAgentList().then(list => {
      if (!active) return;
      const installed = installedProviders(list);
      setAvailable(installed);
      const saved = localStorage.getItem("crab.agent.provider");
      setAgent(isProvider(saved) && installed.includes(saved) ? saved : installed[0]);
    }).catch(err => { if (active) store.set({ error: String(err) }); });
    return () => { active = false; };
  }, [store, open]);
  useEffect(() => {
    if (open && focus) input.current?.focus();
  }, [open, focus]);
  useEffect(() => {
    setReceipt("");
    if (!open || !selected || !("tabId" in selected) || !store.receipt) return;
    let active = true;
    const read = store.receipt;
    const refresh = async () => {
      const result = await read(selected).catch(() => undefined);
      if (!active) return;
      const last = result?.deliveries.at(-1);
      setReceipt(last ? "Last message · " + last.state : "");
    };
    void refresh();
    const timer = setInterval(refresh, 2000);
    return () => { active = false; clearInterval(timer); };
  }, [store, open, selected?.runId, selected?.state]);

  if (!open) return null;
  const reviewHead = items.find(item => item.reviewHead)?.reviewHead;
  const replyTo = items.find(item => item.replyTo)?.replyTo;
  const contents = items.length ? JSON.stringify(items, (key, value) => key === "replyTo" ? undefined : value) : undefined;
  const size = contents ? bytes(contents) : 0;
  const tasks = instructions.map(text => text.trim().replace(/\s+/g, " "));
  const valid = !(replyTo && (tasks.length > 1 || target)) && tasks.every(text => text && text.length <= 600 && !/[\p{Cc}\p{Bidi_Control}]/u.test(text));
  const title = items.length ? "Ask Agent" : "New Agent";
  const parallel = tasks.length > 1;
  const submit = () => {
    const provider = selected?.agent ?? agent;
    if (!provider || !valid || loading || pending || (target && !selected) || (parallel && target)) return;
    store.set({ error: undefined, status: undefined, pending: { agent: provider, durable, contents, instructions: tasks,
      replyTo, reviewHead,
      name: draft.name || provider + "-" + crypto.randomUUID().slice(0, 6), target: selected, steer: steer && selected?.agent === "pi" } });
    activate();
  };
  return <aside data-agent-composer role="dialog" aria-label={title} aria-modal="false"
    className={"absolute bottom-8 right-3 z-30 max-h-[calc(100%-3rem)] w-[min(28rem,calc(100%-1.5rem))] overflow-auto rounded-lg border bg-card text-xs shadow-xl " + (dragging ? "ring-2 ring-ring" : "")}
    onDragOver={e => { e.preventDefault(); e.dataTransfer.dropEffect = "copy"; setDragging(true); }}
    onDragLeave={e => { if (!e.currentTarget.contains(e.relatedTarget as Node)) setDragging(false); }}
    onDrop={e => {
      e.preventDefault();
      e.stopPropagation();
      setDragging(false);
      const files = Array.from(e.dataTransfer.files);
      const data = e.dataTransfer.getData(contextDrag);
      const text = e.dataTransfer.getData("text/plain");
      void store.open(async () => {
        if (files.length) {
          if (files.length > 32 || files.reduce((sum, file) => sum + file.size, 0) > maxContext) throw new Error("Select up to 512 KiB of text");
          return Promise.all(files.map(async file => ({ repository: "Dropped file", label: file.name,
            text: new TextDecoder("utf-8", { fatal: true }).decode(await file.arrayBuffer()) })));
        }
        if (data) {
          const { id, path } = JSON.parse(data);
          const source = repos.find(r => r.repo_id === id);
          if (!source || typeof path !== "string") throw new Error("Invalid file");
          return fileSnapshot(source, path);
        }
        return text ? [{ label: "Dropped text", text }] : [];
      });
    }}>
    <header className="flex items-center gap-2 border-b px-3 py-1">
      <Bot size={15} /><strong>{title}</strong><span className="truncate text-muted-foreground">{store.repo.label}</span>
      <Button className="ml-auto" variant="ghost" size="icon-xs" aria-label="Hide agent composer"
        onClick={() => store.set({ open: false })}><ChevronDown /></Button>
    </header>
    <form className="grid min-w-0 gap-2 p-3" onSubmit={e => { e.preventDefault(); submit(); }}
      onKeyDown={e => {
        if ((e.ctrlKey || e.metaKey) && e.key === "Enter") {
          e.preventDefault(); e.stopPropagation(); e.currentTarget.requestSubmit();
        }
      }}>
      <fieldset disabled={!!pending} className="grid min-w-0 gap-2">
        <div className="flex flex-wrap items-center gap-1">
          {items.map((item, i) => <span key={i} className="inline-flex max-w-full items-center rounded-md border bg-muted">
            <Button type="button" variant="ghost" size="xs" className="min-w-0" aria-expanded={preview === i}
              title={item.label} onClick={() => setPreview(preview === i ? undefined : i)}>
              <span className="truncate">{item.repository !== store.repo.label && item.repository + " / "}{item.label}</span>
            </Button>
            <Button type="button" variant="ghost" size="icon-xs" aria-label={"Remove " + item.label}
              onClick={() => { setPreview(undefined); store.set({ items: items.filter((_, j) => j !== i) }); }}><X /></Button>
          </span>)}
          <Button type="button" size="xs" variant="ghost" aria-expanded={picker} onClick={() => setPicker(!picker)}><Paperclip />Context</Button>
          {!!size && <span className="ml-auto text-muted-foreground">{size.toLocaleString()} B · ~{Math.ceil(contents!.length / 4).toLocaleString()} tokens</span>}
        </div>
        {preview !== undefined && items[preview] && <pre className="max-h-36 overflow-auto whitespace-pre-wrap break-words rounded bg-muted p-2">{items[preview].text}</pre>}
        {picker && <AgentContextPicker store={store} repos={repos} close={() => setPicker(false)} />}
        {instructions.map((instruction, i) => <div key={i} className="grid gap-1">
          <Textarea ref={i ? undefined : input} required aria-label={i ? "Parallel task " + (i + 1) : "Agent task"}
            placeholder="Ask a question or describe a task. Type @ for context." rows={3} value={instruction}
            onKeyDown={e => { if (e.key === "@" && !e.nativeEvent.isComposing && !/\S$/.test(instruction.slice(0, e.currentTarget.selectionStart))) {
              e.preventDefault(); setPicker(true);
            } }}
            onChange={e => store.set({ instructions: instructions.map((t,j) => j === i ? e.target.value : t) })} />
          <div className="flex items-center justify-between text-muted-foreground">
            {i ? <Button variant="ghost" type="button" size="xs" onClick={() => store.set({ instructions: instructions.filter((_,j) => j !== i) })}>Remove task</Button>
              : !target && !replyTo && instructions.length < 8 ? <Button variant="ghost" type="button" size="xs"
                  onClick={() => store.set({ instructions: [...instructions, ""] })}><Plus />Parallel task</Button> : <span />}
            <span className={tasks[i].length > 600 ? "text-destructive" : ""}>{tasks[i].length}/600</span>
          </div>
        </div>)}
        <select className="h-8 w-full min-w-0 rounded-md border bg-background px-2" aria-label="Agent session"
          disabled={parallel || !!replyTo} value={target} onChange={e => { setSteer(false); store.set({ target: e.target.value, status: undefined }); }}>
          <option value="">New session · isolated at {reviewHead ? "PR " + reviewHead.slice(0, 10) : "HEAD"}</option>
          {target && !selected && <option value={target}>Session unavailable</option>}
          {targets.map(run => <option key={run.runId} value={run.runId}>{providers[run.agent].name} · {run.name} · {run.state === "running" ? "Running" : run.session ? "Resume" : "Continue in worktree"}</option>)}
        </select>
        {!target && <>
          <div role="group" aria-label="Agent provider" className="flex flex-wrap gap-1">
            {!available ? "Checking installed agents…" : !available.length ? "Install an agent CLI or configure it in Settings." :
              available.map(id => <Button key={id} type="button" size="xs" variant={id === agent ? "default" : "outline"}
                aria-pressed={id === agent} onClick={() => { setAgent(id); localStorage.setItem("crab.agent.provider", id); }}>{providers[id].name}</Button>)}
          </div>
          <details className="space-y-2">
            <summary className="cursor-pointer text-muted-foreground">Run options{draft.name && " · " + draft.name}{durable && " · Keep running"}</summary>
            <Input aria-label="Run name" placeholder="Run name (optional)" maxLength={parallel ? 29 : 32}
            pattern="(?!parent$)[A-Za-z0-9][A-Za-z0-9_\-]*" value={draft.name} onChange={e => store.set({ name: e.target.value })} />
            <label className="flex items-center gap-2"><Checkbox checked={durable} onCheckedChange={v => setDurable(v === true)} />Keep running after Desktop closes</label>
          </details>
        </>}
        {running && selected.agent === "pi" && <label className="flex items-center gap-2"><Checkbox checked={steer}
          onCheckedChange={v => setSteer(v === true)} />Steer Pi immediately</label>}
        {running && !steer && !receipt && <p>Delivery requires the agent to check its inbox.</p>}
        {receipt && <p role="status">{receipt}</p>}
        {size > 0 && <p className="text-muted-foreground">Review these snapshots before sharing. Desktop clears local copies after 24 hours.</p>}
      </fieldset>
      {replyTo && parallel && <p role="alert">Remove parallel tasks to draft a review reply.</p>}
      {draft.error && <p role="alert" className="break-words text-destructive">{draft.error}</p>}
      <footer className="flex items-center justify-between gap-1">
        <span role="status">{loading ? "Reading context…" : pending ? "Preparing…" : receipt && !steer ? "" : draft.status}</span>
        <Button size="xs" type="submit" disabled={!!pending || !!loading || !valid || (target ? !selected : !agent)}>
          {running ? "Review message" : target ? "Review follow-up" : parallel ? "Review launches" : "Review launch"}
        </Button>
      </footer>
    </form>
  </aside>;
}
