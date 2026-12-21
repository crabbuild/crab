import { useSyncExternalStore } from "react";
import type { AgentComposerStore } from "@/lib/agent-composer";
import { Toaster } from "@/components/ui/sonner";
import { useEffectiveTheme } from "@/hooks/useEffectiveTheme";

const noSubscription = () => () => {};

export function ToastManager({ composer }: { composer?: AgentComposerStore | null }) {
  const theme = useEffectiveTheme();
  // A notification under the pointer can block Send or Expand indefinitely
  // because hovering pauses its dismissal timer.
  const occupied = useSyncExternalStore(composer?.subscribe ?? noSubscription, () => {
    const draft = composer?.snapshot();
    return draft?.open || draft?.tray;
  });
  return <Toaster theme={theme} position={occupied ? "bottom-left" : "bottom-right"} closeButton visibleToasts={5} />;
}
