import { useEffect, useState } from "react";
import type { Provider } from "../../services/terminal-providers";
import type { AgentComposerStore, ProviderChoice } from "../lib/agent-composer";
import { Input } from "./ui/input";

const aliases = ["sonnet", "opus", "haiku"].map(id => ({ id }));
const field = "h-8 w-full min-w-0 truncate rounded-md border bg-background px-2 text-foreground";
const labels: Record<string, string> = { xhigh: "Extra high" };

export function AgentModelPicker({ store, agent, levels }: {
  store: AgentComposerStore; agent: Provider; levels: string[];
}) {
  const { model, effort, custom, models } = store.snapshot().choices[agent] ?? {};
  const [loading, setLoading] = useState(false);
  const [failed, setFailed] = useState(false);
  const discover = agent === "opencode" || agent === "pi";

  // A catalog can arrive after a provider switch or a custom edit. Merge it
  // into the original provider's current selection without changing the draft.
  function update(patch: ProviderChoice) {
    const { choices } = store.snapshot();
    store.set({ choices: { ...choices, [agent]: { ...choices[agent], ...patch } } });
  }
  useEffect(() => {
    if (agent === "codex" && !models) {
      void window.crab.termAgentModels(agent).then(rows => update({ models: rows })).catch(() => setFailed(true));
    }
  }, [agent, models, store]);

  function choose(value: string) {
    if (value === "@load") {
      setLoading(true);
      setFailed(false);
      void window.crab.termAgentModels(agent).then(rows => {
        if (rows.length) update({ models: rows });
        else setFailed(true);
      }).catch(() => setFailed(true)).finally(() => setLoading(false));
      return;
    }
    const custom = value === "@custom";
    update({ custom, model: custom ? "" : value || undefined, effort: undefined });
  }
  const options = agent === "claude" ? aliases : models ?? [];
  return <>
    <div className="grid grid-cols-[minmax(0,3fr)_minmax(0,2fr)] gap-2">
      <label className="grid min-w-0 gap-1 text-muted-foreground">Model
        <select className={field} aria-label="Model" value={custom ? "@custom" : model ?? ""} onChange={e => choose(e.target.value)}>
          <option value="">CLI default</option>
          {model && !custom && !options.some(row => row.id === model) && <option value={model}>{model}</option>}
          {options.map(row => <option key={row.id} value={row.id}>{row.id}</option>)}
          {discover && <option value="@load" disabled={loading}>{loading ? "Loading…" : models ? "Refresh models…" : "Load models…"}</option>}
          <option value="@custom">Custom…</option>
        </select>
      </label>
      <label className="grid min-w-0 gap-1 text-muted-foreground">Effort
        <select className={field} aria-label="Effort" value={effort ?? ""} disabled={!levels.length && !effort}
          onChange={e => update({ effort: e.target.value || undefined })}>
          <option value="">{levels.length ? "CLI default" : "Unavailable"}</option>
          {effort && !levels.includes(effort) && <option value={effort} disabled>{effort} (unavailable)</option>}
          {levels.map(level => <option key={level} value={level}>{labels[level] ?? level[0].toUpperCase() + level.slice(1)}</option>)}
        </select>
      </label>
    </div>
    {custom && <Input aria-label="Custom model" placeholder={discover ? "provider/model" : "Model ID"} maxLength={128}
      value={model} onChange={e => update({ model: e.target.value, effort: undefined })} />}
    {loading && <p role="status" className="text-muted-foreground">Loading models…</p>}
    {failed && <p role="status" className="text-muted-foreground">Couldn’t load models. Choose Custom to enter a model ID.</p>}
  </>;
}
