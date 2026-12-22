import { useEffect, useMemo, useRef, useState, useSyncExternalStore, type ReactNode } from "react";
import { ArrowUp, ArrowUpRight, Bot, ChevronDown, ChevronsDownUp, GitBranch, LayoutTemplate, ListEnd, Loader2, Paperclip, Plus, SlidersHorizontal, SquarePlus, X } from "lucide-react";
import { preloadTerminal } from "./TerminalKeepAlive";
import { AgentMenu } from "./AgentMenu";
import { DropdownMenuItem, DropdownMenuLabel, DropdownMenuRadioGroup, DropdownMenuRadioItem } from "./ui/dropdown-menu";
import { efforts, providerIds, isProvider, modelName, providers, type Provider } from "../../services/terminal-providers";
import { currentSelection } from "../lib/terminal-context";
import { AgentTerminalPresets, type TerminalPresetContext } from "./PresetDropdown";
import { AgentModelPicker } from "./AgentModelPicker";
import { AgentAttachment } from "./AgentAttachment";
import { AgentReceipt, CompareTasks, SessionInfo } from "./AgentSessions";
import { applyTemplate, sensitive, sources, templates } from "../lib/agent-context";
import { origin, bytes, contextDrag, fileSnapshot, maxContext, useAgent, type AgentComposerStore, type ContextSource, type Destination, type Submission } from "../lib/agent-composer";
import { useStore } from "../state";
import { AgentContextPicker } from "./AgentContextPicker";
import { Popover, PopoverTrigger, PopoverContent } from "./ui/popover";
import { Button } from "./ui/button";
import { Checkbox } from "./ui/checkbox";
import { Input } from "./ui/input";
import { Textarea } from "./ui/textarea";

const deliveries = {
  queue: "Queue after turn",
  steer: "Steer now",
  interrupt: "Interrupt and send",
  inbox: "Send to inbox",
};

export function ContextActions({ source, instruction, target, onCompose, task, prepare, label = "Ask Agent" }: {
  task?: TerminalPresetContext["task"]; prepare?: () => void;
  source: ContextSource; instruction?: string; target?: string; label?: string; onCompose?: () => void;
}) {
  const store = useAgent();
  if (!store) return null;
  return <div className="inline-flex items-center">
    <Button type="button" variant="ghost" size="xs" onClick={() => {
      prepare?.();
      const preset = task && { task, selection: currentSelection(store.repo.repo_id) };
      const reply = target && !onCompose ? store.visibleReply(target) : undefined;
      void (reply ?? store).open(source, true, { instruction, target, preset });
      onCompose?.();
    }}>
      <Bot />{label}
    </Button>
    <span className="mx-0.5 h-3 w-px bg-border" />
    <Button type="button" size="icon-xs" variant="ghost" title="Add to Agent Context" aria-label="Add to Agent Context"
      onClick={() => {
        const reply = target && !onCompose ? store.visibleReply(target) : undefined;
        void (reply ?? store).open(source, false);
      }}><Paperclip /></Button>
  </div>;
}

export function AgentComposer({ store, activate, inline, session, stop }: {
  store: AgentComposerStore; session?: import("../../services/acp-chat").AcpChat;
} & (
  { activate: () => void; inline?: undefined; stop?: never } | { inline: Destination; activate?: undefined; stop?: ReactNode }
)) {
  const draft = useSyncExternalStore(store.subscribe, store.snapshot);
  const { open, focus, loading, items, instructions, target, pending, targets } = draft;
  const { state } = useStore();
  const repos = state.repos.filter(r => r.path && !r.is_remote && !r.deferred);
  const [available, setAvailable] = useState<Provider[]>();
  const [nativeOnly, setNativeOnly] = useState<Provider[]>([]);
  const { durable = false, steer = false, provider: agent } = draft;
  const selected = inline ?? targets.find(run => run.runId === target);
  const running = selected?.state === "running";
  const [delivery, setDelivery] = useState<keyof typeof deliveries>("queue");
  const managed = inline && running && selected.managedChat;
  const mode = delivery === "steer" && !session?.steering ? "queue" : delivery;
  const choice = (!target || inline && !running) && agent ? draft.choices[agent] : undefined;
  const { model, effort } = choice ?? {};
  const catalog = choice?.models;
  const defaults = agent ? efforts[agent] : [];
  const discovered = choice?.catalog;
  const sessionModel = session?.settings?.find(row => row.category === "model")?.value;
  const levels = (discovered && (!model || model === discovered.model) ? discovered.levels : undefined) ??
    (!model || !sessionModel || model === sessionModel ? session?.levels : undefined) ?? (!model && agent === "codex" && catalog?.some(row => row.levels?.length)
    ? defaults.filter(level => catalog.some(row => row.levels?.includes(level)))
    : catalog?.find(row => row.id === model)?.levels ?? defaults);
  const invalidModel = model !== undefined && !modelName.test(model);
  const invalidEffort = effort !== undefined && !levels.includes(effort);
  const [approved, approve] = useState<{ contents?: string; request: string }>();
  const [literal, setLiteral] = useState<{ index: number; start: number; end: number }>();
  const [options, setOptions] = useState(false);
  const [picker, setPicker] = useState(false);
  const [preview, setPreview] = useState<number>();
  const [dragging, setDragging] = useState(false);
  const receipt = draft.receipts.find(r => !target || r.runId === target);
  const shared = useMemo(() => sources(items, store.repo.path!, store.repo.label), [items, store]);
  const contents = useMemo(() => shared.length ? JSON.stringify(shared) : undefined, [shared]);
  const size = useMemo(() => contents ? bytes(contents) : 0, [contents]);
  const warnings = useMemo(() => items.map(sensitive), [items]);
  const warning = warnings.includes(true) || instructions.some(text => sensitive({ label: "", text }));
  // Compare the serialized attachment snapshot separately so typing never
  // copies the whole payload, even when approval is required.
  const request = JSON.stringify([target, agent, model, effort, instructions]);
  const confirmed = approved?.request === request && approved.contents === contents;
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
  const provider = target ? selected?.agent : agent;
  const canSkip = !target || (selected?.state === "exited" && !!selected.branch && !selected.keepReport);
  const direct = open && canSkip && provider && store.directLaunch(provider);
  useEffect(() => {
    if (store.parent) return store.mountReply();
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
          event.target instanceof Element && event.target.closest("[data-terminal-host], [data-agent-composer], [data-agent-reply]")) return;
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
    setOptions(false);
    setPicker(false);
    setLiteral(undefined);
    approve(undefined);
    setAvailable(undefined);
    // A follow-up already has a provider and model. Only new tasks need
    // the installed-agent menu and its executable probes.
    if (target) return;
    void window.crab.termAgentList().then(list => {
      if (!active) return;
      const installed = providerIds.filter(id => list.some(a => a.type === providers[id].type && a.acp));
      setNativeOnly(providerIds.filter(id => list.some(a => a.type === providers[id].type && a.available && !a.acp)));
      setAvailable(installed);
      if (installed.length) preloadTerminal();
      const saved = store.snapshot().provider ?? localStorage.getItem("crab.agent.provider");
      store.set({ provider: isProvider(saved) && installed.includes(saved) ? saved : installed[0] });
    }).catch(err => { if (active) store.set({ error: String(err) }); });
    return () => { active = false; };
  }, [store, open, draft.reset, target]);
  useEffect(() => {
    if (open && focus) input.current?.focus();
  }, [open, focus]);
  if ((!open && !draft.tray) || pending?.launch && pending.instructions.length === 1) return null;
  const reviewHead = items.find(item => item.reviewHead)?.reviewHead;
  const replyTo = draft.reply?.key;
  const tasks = instructions.map(text => text.trim().replace(/\s+/g, " "));
  const valid = !invalidModel && !invalidEffort && (!warning || confirmed) && size <= maxContext &&
    !(target && (tasks.length > 1 || replyTo || reviewHead)) && !(replyTo && tasks.length > 1) && tasks.every(text => text && text.length <= 600 && !/[\p{Cc}\p{Bidi_Control}]/u.test(text));
  const title = target || items.length ? "Ask Agent" : "New Agent";
  const parallel = tasks.length > 1;
  const action = target ? running ? "Review message" : direct ? "Send follow-up" : "Review follow-up"
    : direct ? parallel ? "Launch tasks" : "Launch"
    : parallel ? "Review launches" : "Review launch";
  const destination = target ? selected?.name ?? "Unavailable" : reviewHead ? "PR " + reviewHead.slice(0, 10) : "Isolated · HEAD";
  const submit = () => {
    if (store.parent?.pending()) {
      store.set({ error: "Finish the pending request before sending another message." });
      return;
    }
    if (!provider || (!target && !available?.includes(provider)) || !valid || loading || pending || (target && !selected) || (parallel && target)) return;
    const submission: Submission = { reply: store.parent ? store : undefined, agent: provider, model, effort, durable, contents, instructions: tasks,
      replyTo, reviewHead, delivery: managed && mode !== "inbox" ? mode : undefined,
      name: draft.name || provider + "-" + crypto.randomUUID().slice(0, 6), target: selected, steer: steer && selected?.agent === "pi" && running && !selected.managedChat };
    store.submit(submission);
    activate?.();
  };
  const context = picker && <>
    {literal && <Button type="button" size="xs" variant="ghost" onClick={insertLiteral}>Insert literal @</Button>}
    <AgentContextPicker store={store} repos={repos} close={closePicker} literal={literal ? insertLiteral : undefined} />
  </>;
  const settings = canSkip && <Button type="button" size="icon-xs" variant="ghost" title="Run options" aria-expanded={options}
    className={options || durable || draft.name || direct ? "bg-accent text-foreground" : "text-muted-foreground"} onClick={() => setOptions(!options)}><SlidersHorizontal /></Button>;
  const disabled = !!pending || !!loading || !valid || (target ? !selected : !agent || !available?.includes(agent));
  const spinner = pending && <Loader2 aria-hidden className="motion-safe:animate-spin" />;
  return <aside data-agent-reply={!!inline || undefined} data-agent-composer={(!inline && open) || undefined} data-agent-tray={!open || undefined}
    role={inline ? "group" : open ? "dialog" : "region"} aria-label={inline ? "Chat reply" : open ? title : "Agent context tray"} aria-modal={open && !inline ? false : undefined}
    className={(inline ? "min-h-0 overflow-auto px-1 pb-3 pt-1 text-xs " : "absolute bottom-8 right-3 z-30 max-h-[calc(100%-3rem)] max-w-[calc(100%-1.5rem)] overflow-auto rounded-xl border border-input bg-card text-xs shadow-xl " +
      (open ? "w-[30rem] " : "flex items-center gap-1 p-1 ")) + (dragging ? "ring-2 ring-ring" : "")}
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
        {(loading || items.length > 0) && <><Paperclip />{loading ? "…" : items.length}</>}
      </Button>
      <CompareTasks batch={draft.batch} targets={targets} repoId={store.repo.repo_id} />
      <Button variant="ghost" size="icon-xs" aria-label="Dismiss context tray" onClick={() => store.set({ tray: false })}><X /></Button>
    </> : <>
    {!inline && <header className="flex items-center gap-1 px-2.5 py-2 text-muted-foreground">
      <strong className="ml-0.5 flex shrink-0 items-center gap-1.5 font-semibold text-foreground"><Bot size={15} aria-hidden />{title}</strong>
      <span className="ml-1 truncate" title={store.repo.label}>{store.repo.label}</span>
      <label className="relative ml-auto flex min-w-0 max-w-[45%] items-center gap-1 rounded-md px-1.5 py-1 focus-within:ring-1 focus-within:ring-ring hover:bg-accent"
        title={target ? "Agent session" : "New session in an isolated worktree"}>
        <GitBranch size={13} className="shrink-0" /><span className="truncate">{destination}</span>
        {!parallel && !replyTo && !reviewHead && <ChevronDown size={12} />}
        <select className="absolute inset-0 h-full w-full cursor-pointer opacity-0" aria-label="Agent session"
          disabled={!!pending || parallel || !!replyTo || !!reviewHead} value={target}
          onChange={e => { store.set({ steer: false, target: e.target.value, status: undefined }); }}>
          <option value="">New session · isolated at {reviewHead ? "PR " + reviewHead.slice(0, 10) : "HEAD"}</option>
          {target && !selected && <option value={target}>Session unavailable</option>}
          {targets.map(run => <option key={run.runId} value={run.runId}>{providers[run.agent].name} · {run.name} · {run.state === "running" ? "Running" : run.canResumeChat ? "Resume" : "Continue in worktree"}</option>)}
        </select>
      </label>
      <Button type="button" title="New task" variant="ghost" size="icon-xs" disabled={!!loading || !!pending}
        onClick={() => store.newTask()}><Plus /></Button>
      <Button variant="ghost" size="icon-xs" title="Hide agent composer" onClick={minimize}><ChevronDown /></Button>
    </header>}
    <form className={inline ? "" : "grid min-w-0 gap-2 px-3 pb-3"} onSubmit={e => { e.preventDefault(); submit(); }}
      onKeyDown={e => {
        const quickReply = (inline || direct) && target && e.target === input.current && !picker && !e.shiftKey && !e.altKey;
        if (inline && e.key === "Enter" && e.target instanceof HTMLInputElement) {
          e.preventDefault();
          return;
        }
        if (e.key === "Enter" && !e.nativeEvent.isComposing && (quickReply || e.ctrlKey || e.metaKey)) {
          e.preventDefault(); e.stopPropagation(); e.currentTarget.requestSubmit();
        }
      }}>
      <fieldset disabled={!!pending} className="grid min-w-0 gap-2">
        {!!items.length && <div className="flex max-h-28 flex-wrap items-center gap-1.5 overflow-y-auto p-0.5">
          {items.map((item, i) => {
            const root = item[origin]?.root;
            const name = shared[i].repository;
            const label = (name && name !== store.repo.label ? name + " / " : "") + item.label;
            return <AgentAttachment item={item} warn={warnings[i]} store={store} label={label} key={i} expanded={preview === i}
              repo={repos.find(repo => repo.path === root && repo.repo_id === item[origin]?.id)}
              preview={show => setPreview(show ? i : undefined)} />;
          })}
        </div>}
        {preview !== undefined && items[preview] && <>
          <span className="break-all font-mono text-muted-foreground">{items[preview][origin]?.root}</span>
          <pre className="max-h-36 overflow-auto whitespace-pre-wrap break-words rounded bg-muted p-2">{items[preview].text}</pre></>}
        {!inline && context}
        {instructions.map((instruction, i) => <div key={i} className={"grid min-w-0 rounded-xl border border-input motion-safe:transition-colors focus-within:border-ring/70 focus-within:shadow-sm " + (inline ? "bg-card" : "bg-background")}>
          <Textarea ref={i ? undefined : input} required aria-label={inline ? "Agent reply" : i ? "Parallel task " + (i + 1) : "Agent task"}
            className={"w-full border-0 bg-transparent px-3 text-[13px] leading-5 focus-visible:ring-0 " +
              (inline ? "max-h-32 min-h-10 resize-none py-2.5 [field-sizing:content]" : "max-h-[40vh] resize-y py-3")}
            placeholder={inline ? running ? "Message agent…" : inline.canResumeChat ? "Ask a follow-up… Type @ for context" : "Continue in worktree… Type @ for context" : target ? direct ? "Reply… Enter to send, Shift+Enter for a new line" : "Reply or type @ for context…" : "Describe the task or type @ for context…"} rows={inline ? 1 : target ? 2 : parallel ? 3 : 4} value={instruction}
            onKeyDown={e => { if (e.key === "@" && !e.nativeEvent.isComposing && !/\S$/.test(instruction.slice(0, e.currentTarget.selectionStart))) {
              e.preventDefault();
              setLiteral({ index: i, start: e.currentTarget.selectionStart, end: e.currentTarget.selectionEnd });
              setPicker(true);
            } }}
            onChange={e => store.set({ instructions: instructions.map((t,j) => j === i ? e.target.value : t) })} />
          <div className="flex flex-wrap items-center gap-0.5 px-1.5 pb-1.5 text-muted-foreground">
            {inline ? <Popover open={picker} onOpenChange={value => value ? setPicker(true) : closePicker()}>
              <PopoverTrigger asChild><Button type="button" size="icon-xs" variant="ghost" title="Attach context" aria-label="Attach context"><Paperclip /></Button></PopoverTrigger>
              <PopoverContent side="top" align="start" collisionPadding={8} className="max-h-[70vh] w-[min(26rem,90vw)] overflow-auto p-2 text-xs"
                onCloseAutoFocus={e => { e.preventDefault(); input.current?.focus(); }}>{context}</PopoverContent>
            </Popover> : !i && <Button type="button" size="icon-xs" variant="ghost" title="Context" aria-expanded={picker}
              onClick={() => setPicker(!picker)}><Paperclip /></Button>}
            <AgentMenu label={i ? "Task template " + (i + 1) : "Task template"} icon={LayoutTemplate} onCloseAutoFocus={e => {
              e.preventDefault();
              input.current?.form?.querySelectorAll("textarea")[i]?.focus();
            }}>
              <DropdownMenuLabel>Task templates</DropdownMenuLabel>
              {Object.entries(templates).map(([label, text]) => <DropdownMenuItem key={label} title={text}
                onSelect={() => store.set({ instructions: instructions.map((task, j) => i === j ? applyTemplate(task, text) : task) })}>
                {label}
              </DropdownMenuItem>)}
            </AgentMenu>
            {i ? <Button variant="ghost" type="button" title="Remove task" size="icon-xs"
              onClick={() => store.set({ instructions: instructions.filter((_,j) => j !== i) })}><X /></Button>
              : !target && !replyTo && instructions.length < 8 && <Button variant="ghost" type="button" title="Parallel task" size="icon-xs"
                  onClick={() => store.set({ instructions: [...instructions, ""] })}><SquarePlus /></Button>}
            {inline && !running && session?.commands?.some(command => command.name === "compact") &&
              <Button type="button" size="icon-xs" variant="ghost" title="Compact context" disabled={!!instructions[0] || !!items.length}
                onClick={() => { store.set({ instructions: ["/compact"] }); input.current?.focus(); }}><ChevronsDownUp /></Button>}
            {inline && <span className="mx-1 h-3.5 w-px bg-border" />}
            {inline && !running && <AgentModelPicker store={store} agent={inline.agent} levels={levels} sessionModels={session?.models} />}
            {managed && <label className="relative flex h-7 items-center gap-1 rounded-md px-1.5 hover:bg-accent hover:text-foreground focus-within:ring-1 focus-within:ring-ring">
              <ListEnd size={14} aria-hidden />
              <span aria-hidden className="delivery-label">{deliveries[mode]}</span>
              <span aria-hidden className="delivery-short capitalize">{mode}</span>
              <select aria-label="Message delivery" className="absolute inset-0 h-full w-full cursor-pointer opacity-0"
                value={mode} onChange={e => setDelivery(e.target.value as typeof delivery)}>
                {Object.entries(deliveries).map(([id, label]) => id === "steer" && !session?.steering ? null :
                  <option key={id} value={id}>{label}</option>)}
              </select>
              <ChevronDown size={12} aria-hidden />
            </label>}
            {inline && settings}
            <div className="ml-auto flex flex-wrap items-center gap-2.5 text-[11px] tabular-nums">
              {!inline && !i && !!size && <span title="Attachments">{size.toLocaleString()} B · ~{Math.ceil(contents!.length / 4).toLocaleString()} tokens</span>}
              {(!inline || tasks[i].length > 500) && <span className={tasks[i].length > 600 ? "text-destructive" : ""}>{tasks[i].length}/600</span>}
            </div>
            {inline && <div className="flex items-center gap-1">
              {stop}
              <Button type="submit" variant="default" size="icon-xs" className="rounded-full disabled:bg-muted disabled:text-muted-foreground disabled:opacity-100" title={action} aria-label={action}
                disabled={disabled} aria-busy={!!pending}>{spinner || <ArrowUp />}</Button>
            </div>}
          </div>
        </div>)}
        {options && canSkip && <div className="grid gap-2.5 rounded-lg bg-muted/60 p-3">
          {provider && <label className="flex cursor-pointer items-center gap-2">
            <Checkbox checked={!!direct} onCheckedChange={v => store.setDirectLaunch(provider, v === true)} />
            Skip confirmation for {providers[provider].name} tasks and follow-ups in this repository
          </label>}
          {!target && <>
            <Input aria-label="Run name" placeholder="Run name (optional)" maxLength={parallel ? 29 : 32}
              pattern="(?!parent$)[A-Za-z0-9][A-Za-z0-9_\-]*" value={draft.name} onChange={e => store.set({ name: e.target.value })} />
            <label className="flex items-center gap-2"><Checkbox checked={durable} onCheckedChange={v => store.set({ durable: v === true })} />Keep running after Desktop closes</label>
            {draft.preset && !parallel && !warning && <>
              <p className="text-muted-foreground">Presets use the selected Git context and their own model, effort and instructions.</p>
              <AgentTerminalPresets {...draft.preset} />
            </>}
          </>}
        </div>}
        {running && !selected.managedChat && selected.agent === "pi" && <label className="flex items-center gap-2"><Checkbox checked={steer}
          onCheckedChange={v => store.set({ steer: v === true })} />Steer Pi immediately</label>}
        {selected && !inline && <SessionInfo key={selected.runId} run={selected} repoId={store.repo.repo_id} />}
        {running && !steer && (!managed || mode === "inbox") && <p>Delivery requires the agent to check its inbox.</p>}
        {receipt && !draft.error && <AgentReceipt key={receipt.delivery ?? receipt.contextId ?? receipt.startedAt} receipt={receipt} store={store.parent ?? store}
          run={inline ?? targets.find(row => row.runId === receipt.runId)} />}
        <CompareTasks batch={draft.batch} targets={targets} repoId={store.repo.repo_id} />
        {warning && <label className="flex items-center gap-2 rounded border border-warning p-2 text-warning">
          <Checkbox checked={confirmed} onCheckedChange={value => approve(value === true ? { request, contents } : undefined)} />
          I reviewed the potentially sensitive content and want to share it.
        </label>}
        {size > maxContext && <p role="alert" className="text-destructive">Context exceeds 512 KiB including repository labels. Remove an attachment.</p>}
        {size > 0 && <p className="px-1 text-[11px] text-muted-foreground">{inline && size.toLocaleString() + " B · "}Review attachments before sharing. Local copies expire after 24 hours.</p>}
        {replyTo && parallel && <p role="alert">Remove parallel tasks to draft a review reply.</p>}
        {draft.error && <p role="alert" className="break-words text-destructive">{draft.error}</p>}
        {invalidModel && <p role="alert" className="text-destructive">Enter a model ID starting with a letter or number. Use letters, numbers, dots, underscores, slashes, colons or hyphens.</p>}
        {invalidEffort && <p role="alert" className="text-destructive">Choose an effort supported by this model.</p>}
        {(loading || ((!receipt || !target) && draft.status)) ? <span role="status">{loading ? "Reading context…" : draft.status}</span> : null}
        {!inline && <footer className="flex min-w-0 flex-wrap items-center gap-0.5 pt-0.5">
          {!target && <>
            {!available ? "Checking installed agents…" : !available.length ? "Install an ACP adapter (codex-acp or claude-agent-acp), or open a native terminal preset." : <>
              <AgentMenu label="Agent provider" chevron icon={Bot} value={agent && providers[agent].name}>
                <DropdownMenuLabel>Agent provider</DropdownMenuLabel>
                <DropdownMenuRadioGroup value={agent} onValueChange={id => {
                  if (!isProvider(id)) return;
                  store.set({ provider: id });
                  localStorage.setItem("crab.agent.provider", id);
                }}>
                  {available.map(id => <DropdownMenuRadioItem key={id} value={id}>{providers[id].name}</DropdownMenuRadioItem>)}
                </DropdownMenuRadioGroup>
                {nativeOnly.length > 0 && <DropdownMenuLabel>Terminal only · ACP adapter required</DropdownMenuLabel>}
                {nativeOnly.map(id => <DropdownMenuItem disabled key={id}>{providers[id].name}</DropdownMenuItem>)}
              </AgentMenu>
              <span className="mx-1 h-3.5 w-px bg-border" />
              {agent && <AgentModelPicker key={agent} store={store} agent={agent} levels={levels} />}
            </>}
          </>}
          {settings}
          <Button className="ml-auto rounded-lg" variant="default" size="sm" type="submit"
            title={action + (navigator.platform?.includes("Mac") ? " (⌘Enter)" : " (Ctrl+Enter)")} aria-busy={!!pending} disabled={disabled}>
            {pending && direct ? target ? "Sending…" : "Launching…" : action}
            {spinner || <ArrowUpRight />}
          </Button>
        </footer>}
      </fieldset>
    </form>
    </>}
  </aside>;
}
