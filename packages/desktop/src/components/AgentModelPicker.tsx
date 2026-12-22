import { useEffect, useState } from "react";
import { Cpu, Gauge, RefreshCw } from "lucide-react";
import { claudeModels } from "../lib/terminal-presets";
import { AgentMenu } from "./AgentMenu";
import {
  DropdownMenuItem, DropdownMenuLabel, DropdownMenuPortal, DropdownMenuRadioGroup, DropdownMenuRadioItem,
  DropdownMenuSeparator, DropdownMenuSub, DropdownMenuSubContent, DropdownMenuSubTrigger,
} from "./ui/dropdown-menu";
import type { Provider } from "../../services/terminal-providers";
import type { AgentComposerStore, ProviderChoice } from "../lib/agent-composer";
import { Input } from "./ui/input";

function effortLabel(level: string) {
  return level === "xhigh" ? "Extra high" : level[0].toUpperCase() + level.slice(1);
}

export function AgentModelPicker({ store, agent, levels, sessionModels }: {
  store: AgentComposerStore; agent: Provider; levels: string[]; sessionModels?: { id: string; label: string }[];
}) {
  const { model, effort, custom, models, catalog } = store.snapshot().choices[agent] ?? {};
  const [loading, setLoading] = useState(false);
  const [failed, setFailed] = useState(false);
  const discover = !sessionModels && (agent === "opencode" || agent === "pi");

  // A catalog can arrive after a provider switch or a custom edit. Merge it
  // into the original provider's current selection without changing the draft.
  function update(patch: ProviderChoice) {
    const { choices } = store.snapshot();
    store.set({ choices: { ...choices, [agent]: { ...choices[agent], ...patch } } });
  }
  useEffect(() => {
    if (!sessionModels && agent === "codex" && !models) {
      void window.crab.termAgentModels(agent).then(rows => update({ models: rows })).catch(() => setFailed(true));
    }
  }, [agent, models, sessionModels, store]);

  function choose(value: string) {
    if (value === "@acp") {
      setLoading(true);
      setFailed(false);
      void window.crab.termAcpCatalog(agent, model || undefined).then(result => {
        if (result.models?.length || result.levels?.length) update({ catalog: result });
        else setFailed(true);
      }).catch(() => setFailed(true)).finally(() => setLoading(false));
      return;
    }
    if (value === "@load") {
      setLoading(true);
      setFailed(false);
      void window.crab.termAgentModels(agent).then(rows => {
        if (rows.length) update({ models: rows });
        else setFailed(true);
      }).catch(() => setFailed(true)).finally(() => setLoading(false));
      return;
    }
    if (value === (custom ? "@custom" : model ?? "")) return;
    const customModel = value === "@custom";
    update({ custom: customModel, model: customModel ? "" : value || undefined, effort: undefined });
  }
  const claude = !sessionModels && !catalog?.models && agent === "claude";
  const options: { id: string; label?: string }[] = catalog?.models ?? sessionModels ?? (claude ? claudeModels : models ?? []);
  const name = options.find(row => row.id === model)?.label ?? model;
  return <>
    <AgentMenu label="Model" value={custom ? "Custom" : name} icon={Cpu}>
      <DropdownMenuLabel>Model</DropdownMenuLabel>
      <DropdownMenuRadioGroup value={custom ? "@custom" : model ?? ""} onValueChange={choose}>
        <DropdownMenuRadioItem value="">CLI default</DropdownMenuRadioItem>
        {options.map(row => <DropdownMenuRadioItem key={row.id} value={row.id} title={row.id}>
          <span className="truncate">{row.label ?? row.id}</span>
        </DropdownMenuRadioItem>)}
        <DropdownMenuSeparator />
        {claude && <DropdownMenuSub>
          <DropdownMenuSubTrigger>Provider aliases</DropdownMenuSubTrigger>
          <DropdownMenuPortal>
            <DropdownMenuSubContent>
              <DropdownMenuLabel>Resolved by Claude Code</DropdownMenuLabel>
              {claudeModels.map(({ alias }) => <DropdownMenuRadioItem key={alias} value={alias}>{alias}</DropdownMenuRadioItem>)}
            </DropdownMenuSubContent>
          </DropdownMenuPortal>
        </DropdownMenuSub>}
        <DropdownMenuRadioItem value="@custom">Custom…</DropdownMenuRadioItem>
      </DropdownMenuRadioGroup>
      <DropdownMenuItem disabled={loading} title="Start a temporary adapter session outside this repository to check models and effort"
        onSelect={() => choose("@acp")}><RefreshCw />Refresh from adapter</DropdownMenuItem>
      {discover && <DropdownMenuItem disabled={loading} onSelect={() => choose("@load")}>
        <RefreshCw />{models ? "Refresh models" : "Load models"}
      </DropdownMenuItem>}
    </AgentMenu>
    <AgentMenu label="Effort" value={effort && effortLabel(effort)} icon={Gauge} disabled={!levels.length && !effort}>
      <DropdownMenuLabel>Effort</DropdownMenuLabel>
      <DropdownMenuRadioGroup value={effort ?? ""} onValueChange={value => update({ effort: value || undefined })}>
        <DropdownMenuRadioItem value="">CLI default</DropdownMenuRadioItem>
        {levels.map(level => <DropdownMenuRadioItem key={level} value={level}>{effortLabel(level)}</DropdownMenuRadioItem>)}
      </DropdownMenuRadioGroup>
    </AgentMenu>
    {custom && <Input aria-label="Custom model" className="order-last basis-full" placeholder={discover ? "provider/model" : "Model ID"} maxLength={128}
      value={model} onChange={e => update({ model: e.target.value, effort: undefined })} />}
    {loading && <p role="status" className="order-last basis-full text-muted-foreground">Loading models…</p>}
    {failed && <p role="status" className="order-last basis-full text-muted-foreground">Couldn’t load models. Choose Custom to enter a model ID.</p>}
  </>;
}
