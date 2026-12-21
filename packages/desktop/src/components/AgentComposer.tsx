import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { Bot, ChevronDown, Paperclip, Plus, X } from "lucide-react";
import { efforts, installedProviders, isProvider, modelName, providers, type Provider } from "../../services/terminal-providers";
import { currentSelection } from "../lib/terminal-context";
import { AgentTerminalPresets, type TerminalPresetContext } from "./PresetDropdown";
import { AgentModelPicker } from "./AgentModelPicker";
import { AgentAttachment } from "./AgentAttachment";
import { AgentReceipt, CompareTasks, SessionInfo } from "./AgentSessions";
import { sensitive, sources, templates } from "../lib/agent-context";
import { origin, bytes, contextDrag, fileSnapshot, maxContext, useAgent, type AgentComposerStore, type ContextSource } from "../lib/agent-composer";
import { useStore } from "../state";
import { AgentContextPicker } from "./AgentContextPicker";
import { Button } from "./ui/button";
import { Checkbox } from "./ui/checkbox";
import { Input } from "./ui/input";
import { Textarea } from "./ui/textarea";

export function ContextActions({ source, instruction, target, onCompose, task, prepare, label = "Ask Agent" }: {
  task?: TerminalPresetContext["task"]; prepare?: () => void;
  source: ContextSource; instruction?: string; target?: string; label?: string; onCompose?: () => void;
}) {
  const store = useAgent();
  if (!store) return null;
  return <div className="inline-flex items-center gap-0.5">
    <Button type="button" variant="ghost" size="xs" onClick={() => {
      prepare?.();
      const preset = task && { task, selection: currentSelection(store.repo.repo_id) };
      void store.open(source, true, { instruction, target, preset });
      onCompose?.();
    }}>
      <Bot />{label}
    </Button>
    <Button type="button" size="icon-xs" variant="ghost" title="Add to Agent Context" aria-label="Add to Agent Context"
      onClick={() => { void store.open(source, false); }}><Paperclip /></Button>
  </div>;
}

export function AgentComposer({ store, activate }: { store: AgentComposerStore; activate: () => void }) {
  const draft = useSyncExternalStore(store.subscribe, store.snapshot);
  const { open, focus, loading, items, instructions, target, pending, targets } = draft;
  const { state } = useStore();
  const repos = state.repos.filter(r => r.path && !r.is_remote && !r.deferred);
  const [available, setAvailable] = useState<Provider[]>();
  const { durable = false, steer = false, provider: agent } = draft;
  const choice = !target && agent ? draft.choices[agent] : undefined;
  const { model, effort } = choice ?? {};
  const catalog = choice?.models;
  const defaults = agent ? efforts[agent] : [];
  const levels = !model && agent === "codex" && catalog?.some(row => row.levels?.length)
    ? defaults.filter(level => catalog.some(row => row.levels?.includes(level)))
    : catalog?.find(row => row.id === model)?.levels ?? defaults;
  const invalidModel = model !== undefined && !modelName.test(model);
  const invalidEffort = effort !== undefined && !levels.includes(effort);
  const [approved, approve] = useState<string>();
  const [literal, setLiteral] = useState<{ index: number; start: number; end: number }>();
  const [picker, setPicker] = useState(false);
  const [preview, setPreview] = useState<number>();
  const [dragging, setDragging] = useState(false);
  const receipt = draft.receipts.find(r => !target || r.runId === target);
  const shared = useMemo(() => sources(items, store.repo.path!, store.repo.label), [items, store]);
  const contents = useMemo(() => shared.length ? JSON.stringify(shared) : undefined, [shared]);
  const warning = useMemo(() => items.some(sensitive) || instructions.some(text => sensitive({ label: "", text })), [items, instructions]);
  const confirmation = warning ? JSON.stringify([target, agent, model, effort, contents, instructions]) : undefined;
  const minimize = () => store.set({ open: false, tray: true });
  const closePicker = () => {
    setPicker(false);
    setLiteral(undefined);
    input.current?.focus();
  };
  const input = useRef<HTMLTextAreaElement>(null);
  const insertLiteral = () => {
    if (!literal) return;
    store.set({ instructions: instructions.map((text, i) => i === literal.index ?
      text.slice(0, literal.start) + "@" + text.slice(literal.end) : text) });
    closePicker();
    const area = input.current?.form?.querySelectorAll("textarea")[literal.index];
    area?.focus();
    requestAnimationFrame(() => area?.setSelectionRange(literal.start + 1, literal.start + 1));
  };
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
        if (picker) closePicker();
        else minimize();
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
    setLiteral(undefined);
    approve(undefined);
    setAvailable(undefined);
    void window.crab.termAgentList().then(list => {
      if (!active) return;
      const installed = installedProviders(list);
      setAvailable(installed);
      const saved = store.snapshot().provider ?? localStorage.getItem("crab.agent.provider");
      store.set({ provider: isProvider(saved) && installed.includes(saved) ? saved : installed[0] });
    }).catch(err => { if (active) store.set({ error: String(err) }); });
    return () => { active = false; };
  }, [store, open, draft.reset]);
  useEffect(() => {
    if (open && focus) input.current?.focus();
  }, [open, focus]);
  if (!open && !draft.tray) return null;
  const reviewHead = items.find(item => item.reviewHead)?.reviewHead;
  const replyTo = draft.reply?.key;
  const size = contents ? bytes(contents) : 0;
  const tasks = instructions.map(text => text.trim().replace(/\s+/g, " "));
  const valid = !invalidModel && !invalidEffort && (!warning || confirmation === approved) && size <= maxContext &&
    !(target && (tasks.length > 1 || replyTo || reviewHead)) && !(replyTo && tasks.length > 1) && tasks.every(text => text && text.length <= 600 && !/[\p{Cc}\p{Bidi_Control}]/u.test(text));
  const title = items.length ? "Ask Agent" : "New Agent";
  const parallel = tasks.length > 1;
  const submit = () => {
    const provider = selected?.agent ?? agent;
    if (!provider || (!target && !available?.includes(provider)) || !valid || loading || pending || (target && !selected) || (parallel && target)) return;
    store.set({ error: undefined, status: undefined, pending: { agent: provider, model, effort, durable, contents, instructions: tasks,
      replyTo, reviewHead,
      name: draft.name || provider + "-" + crypto.randomUUID().slice(0, 6), target: selected, steer: steer && selected?.agent === "pi" } });
    activate();
  };
  return <aside data-agent-composer={open || undefined} data-agent-tray={!open || undefined}
    role={open ? "dialog" : "region"} aria-label={open ? title : "Agent context tray"} aria-modal={open ? false : undefined}
    className={"absolute bottom-8 right-3 z-30 max-h-[calc(100%-3rem)] max-w-[calc(100%-1.5rem)] overflow-auto rounded-lg border bg-card text-xs shadow-xl " +
      (open ? "w-[28rem] " : "flex items-center gap-1 p-1 ") + (dragging ? "ring-2 ring-ring" : "")}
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
      }, open);
    }}>
    {!open ? <>
      <Button variant="ghost" size="xs" aria-label="Expand agent composer" onClick={() => void store.open()}>
        <Bot /><span className="max-w-40 truncate">{selected?.name ?? receipt?.name ?? "Agent"}</span>
        <Paperclip />{loading ? "…" : items.length}
      </Button>
      <CompareTasks batch={draft.batch} targets={targets} repoId={store.repo.repo_id} />
      <Button variant="ghost" size="icon-xs" aria-label="Dismiss context tray" onClick={() => store.set({ tray: false })}><X /></Button>
    </> : <>
    <header className="flex items-center gap-2 border-b px-3 py-1">
      <Bot size={15} /><strong>{title}</strong><span className="truncate text-muted-foreground">{store.repo.label}</span>
      <Button type="button" className="ml-auto" variant="ghost" size="xs" disabled={!!loading || !!pending}
        onClick={() => store.newTask()}><Plus />New task</Button>
      <Button variant="ghost" size="icon-xs" aria-label="Hide agent composer"
        onClick={minimize}><ChevronDown /></Button>
    </header>
    <form className="grid min-w-0 gap-2 p-3" onSubmit={e => { e.preventDefault(); submit(); }}
      onKeyDown={e => {
        if ((e.ctrlKey || e.metaKey) && e.key === "Enter") {
          e.preventDefault(); e.stopPropagation(); e.currentTarget.requestSubmit();
        }
      }}>
      <fieldset disabled={!!pending} className="grid min-w-0 gap-2">
        <div className="flex flex-wrap items-center gap-1">
          {items.map((item, i) => {
            const root = item[origin]?.root;
            const name = shared[i].repository;
            const label = (name && name !== store.repo.label ? name + " / " : "") + item.label;
            return <AgentAttachment item={item} store={store} label={label} key={i} expanded={preview === i}
              repo={repos.find(repo => repo.path === root && repo.repo_id === item[origin]?.id)}
              preview={show => setPreview(show ? i : undefined)} />;
          })}
          <Button type="button" size="xs" variant="ghost" aria-expanded={picker} onClick={() => setPicker(!picker)}><Paperclip />Context</Button>
          {!!size && <span className="ml-auto text-muted-foreground">{size.toLocaleString()} B · ~{Math.ceil(contents!.length / 4).toLocaleString()} tokens</span>}
        </div>
        {preview !== undefined && items[preview] && <>
          <span className="break-all font-mono text-muted-foreground">{items[preview][origin]?.root}</span>
          <pre className="max-h-36 overflow-auto whitespace-pre-wrap break-words rounded bg-muted p-2">{items[preview].text}</pre></>}
        {picker && literal && <Button type="button" size="xs" variant="ghost" onClick={insertLiteral}>Insert literal @</Button>}
        {picker && <AgentContextPicker store={store} repos={repos} close={closePicker} literal={literal ? insertLiteral : undefined} />}
        {instructions.map((instruction, i) => <div key={i} className="grid gap-1">
          <Textarea ref={i ? undefined : input} required aria-label={i ? "Parallel task " + (i + 1) : "Agent task"}
            placeholder="Ask a question or describe a task. Type @ for context." rows={3} value={instruction}
            onKeyDown={e => { if (e.key === "@" && !e.nativeEvent.isComposing && !/\S$/.test(instruction.slice(0, e.currentTarget.selectionStart))) {
              e.preventDefault();
              setLiteral({ index: i, start: e.currentTarget.selectionStart, end: e.currentTarget.selectionEnd });
              setPicker(true);
            } }}
            onChange={e => store.set({ instructions: instructions.map((t,j) => j === i ? e.target.value : t) })} />
          <div className="flex items-center justify-between text-muted-foreground">
            {i ? <Button variant="ghost" type="button" size="xs" onClick={() => store.set({ instructions: instructions.filter((_,j) => j !== i) })}>Remove task</Button>
              : !target && !replyTo && instructions.length < 8 ? <Button variant="ghost" type="button" size="xs"
                  onClick={() => store.set({ instructions: [...instructions, ""] })}><Plus />Parallel task</Button> : <span />}
            <select aria-label={"Task template " + (i + 1)} value="" className="max-w-40 bg-card" onChange={e => {
              const text = templates[e.target.value as keyof typeof templates];
              if (text) store.set({ instructions: instructions.map((task, j) => i === j ? [text, task].filter(Boolean).join(" ") : task) });
            }}>
              <option value="">Templates</option>
              {Object.keys(templates).map(name => <option key={name}>{name}</option>)}
            </select>
            <span className={tasks[i].length > 600 ? "text-destructive" : ""}>{tasks[i].length}/600</span>
          </div>
        </div>)}
        <select className="h-8 w-full min-w-0 rounded-md border bg-background px-2" aria-label="Agent session"
          disabled={parallel || !!replyTo || !!reviewHead} value={target} onChange={e => { store.set({ steer: false, target: e.target.value, status: undefined }); }}>
          <option value="">New session · isolated at {reviewHead ? "PR " + reviewHead.slice(0, 10) : "HEAD"}</option>
          {target && !selected && <option value={target}>Session unavailable</option>}
          {targets.map(run => <option key={run.runId} value={run.runId}>{providers[run.agent].name} · {run.name} · {run.state === "running" ? "Running" : run.session ? "Resume" : "Continue in worktree"}</option>)}
        </select>
        {!target && <>
          <div role="group" aria-label="Agent provider" className="flex flex-wrap gap-1">
            {!available ? "Checking installed agents…" : !available.length ? "Install an agent CLI or configure it in Settings." :
              available.map(id => <Button key={id} type="button" size="xs" variant={id === agent ? "default" : "outline"}
                aria-pressed={id === agent} onClick={() => { store.set({ provider: id }); localStorage.setItem("crab.agent.provider", id); }}>{providers[id].name}</Button>)}
          </div>
          {agent && available?.includes(agent) && <AgentModelPicker key={agent} store={store} agent={agent} levels={levels} />}
          {invalidModel && <p role="alert" className="text-destructive">Enter a model ID starting with a letter or number. Use letters, numbers, dots, underscores, slashes, colons or hyphens.</p>}
          {invalidEffort && <p role="alert" className="text-destructive">Choose an effort supported by this model.</p>}
          <details className="space-y-2">
            <summary className="cursor-pointer text-muted-foreground">Run options{draft.name && " · " + draft.name}{durable && " · Keep running"}</summary>
            <Input aria-label="Run name" placeholder="Run name (optional)" maxLength={parallel ? 29 : 32}
            pattern="(?!parent$)[A-Za-z0-9][A-Za-z0-9_\-]*" value={draft.name} onChange={e => store.set({ name: e.target.value })} />
            <label className="flex items-center gap-2"><Checkbox checked={durable} onCheckedChange={v => store.set({ durable: v === true })} />Keep running after Desktop closes</label>
            {draft.preset && !parallel && !warning && <>
              <p className="text-muted-foreground">Presets use the selected Git context and their own model, effort and instructions.</p>
              <AgentTerminalPresets {...draft.preset} />
            </>}
          </details>
        </>}
        {running && selected.agent === "pi" && <label className="flex items-center gap-2"><Checkbox checked={steer}
          onCheckedChange={v => store.set({ steer: v === true })} />Steer Pi immediately</label>}
        {selected && <SessionInfo key={selected.runId} run={selected} repoId={store.repo.repo_id} />}
        {running && !steer && <p>Delivery requires the agent to check its inbox.</p>}
        {receipt && <AgentReceipt key={receipt.delivery ?? receipt.contextId ?? receipt.startedAt} receipt={receipt} store={store}
          run={targets.find(row => row.runId === receipt.runId)} />}
        <CompareTasks batch={draft.batch} targets={targets} repoId={store.repo.repo_id} />
        {warning && <label className="flex items-center gap-2 rounded border border-warning p-2 text-warning">
          <Checkbox checked={confirmation === approved} onCheckedChange={value => approve(value === true ? confirmation : undefined)} />
          I reviewed the potentially sensitive content and want to share it.
        </label>}
        {size > maxContext && <p role="alert" className="text-destructive">Context exceeds 512 KiB including repository labels. Remove an attachment.</p>}
        {size > 0 && <p className="text-muted-foreground">Review these snapshots before sharing. Desktop clears local copies after 24 hours.</p>}
      </fieldset>
      {replyTo && parallel && <p role="alert">Remove parallel tasks to draft a review reply.</p>}
      {draft.error && <p role="alert" className="break-words text-destructive">{draft.error}</p>}
      <footer className="flex items-center justify-between gap-1">
        <span role="status">{loading ? "Reading context…" : pending ? "Preparing…" : receipt ? "" : draft.status}</span>
        <Button size="xs" type="submit" disabled={!!pending || !!loading || !valid || (target ? !selected : !agent || !available?.includes(agent))}>
          {running ? "Review message" : target ? "Review follow-up" : parallel ? "Review launches" : "Review launch"}
        </Button>
      </footer>
    </form>
    </>}
  </aside>;
}
