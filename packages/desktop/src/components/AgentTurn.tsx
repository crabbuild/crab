import { Bot, Loader2 } from "lucide-react";
import { useSyncExternalStore, type ReactNode } from "react";
import { providers, type ModelChoice, type Provider } from "../../services/terminal-providers";
import type { AgentComposerStore } from "../lib/agent-composer";
import { Button } from "./ui/button";

export function AgentTurn({ agent, prompt, model, effort, actions, children }: ModelChoice & {
  agent: Provider; prompt: string; actions?: ReactNode; children: ReactNode;
}) {
  return <article className="min-w-0 space-y-1.5">
    <p aria-label="You" className="mb-3 ml-auto w-fit max-w-[88%] select-text whitespace-pre-wrap rounded-xl rounded-br-sm bg-muted px-3 py-2">{prompt}</p>
    <div className="flex min-h-7 items-center gap-2 text-xs">
      <Bot aria-hidden size={16} /><strong className="font-medium">{providers[agent].name}</strong>
      <span className="truncate text-muted-foreground">{[model, effort].filter(Boolean).join(" · ")}</span>
      {actions && <div className="ml-auto shrink-0">{actions}</div>}
    </div>
    {children}
  </article>;
}

// Mount outside the lazy terminal boundary so cold starts show the submitted
// task immediately. Only the real session may display a Working state.
export function AgentLaunchProgress({ store }: { store: AgentComposerStore }) {
  const { pending, phase } = useSyncExternalStore(store.subscribe, store.snapshot);
  if (!pending?.launch || pending.instructions.length !== 1) return null;
  const { agent, model, effort, instructions } = pending;
  const status = phase === "checking" ? "Checking revision…"
    : phase === "review" ? "Waiting for confirmation…"
    : phase === "worktree" ? "Creating isolated worktree…"
    : phase === "starting" ? "Starting " + providers[agent].name + "…"
    : phase === "cancelling" ? "Cancelling launch…"
    : "Opening terminal…";
  return <section aria-label="Agent conversation"
    className="absolute inset-0 z-[1] overflow-auto bg-background text-[13px]">
    <div className="mx-auto max-w-3xl p-4 leading-5 [overflow-wrap:anywhere]">
      <AgentTurn agent={agent} model={model} effort={effort} prompt={instructions[0]}>
        <div className="flex items-center gap-2 text-xs text-muted-foreground">
          <span role="status" className="flex items-center gap-2"><Loader2 size={13} className="motion-safe:animate-spin" />{status}</span>
          {phase !== "starting" && phase !== "review" && phase !== "cancelling" &&
            <Button variant="ghost" size="xs" onClick={() => store.cancelLaunch()}>Cancel launch</Button>}
        </div>
      </AgentTurn>
    </div>
  </section>;
}
