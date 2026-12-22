import type { Snapshot } from "./agent-composer";
import type { GitPreview } from "../../services/git-workspace";

type DialogResult = string | boolean | null;
export interface ApplicationDialog {
  id: number;
  kind: "prompt" | "confirm";
  message: string;
  initialValue: string;
  checkbox?: { label: string; changed: (checked: boolean) => void };
  preview?: GitPreview;
  launch?: {
    name: string; provider: string; task: string; destination: string; cwd: string; permissions: string;
    branch?: string; revision?: string; requester?: string; patch?: string; attachments?: Snapshot[];
  };
  integration?: Awaited<ReturnType<typeof window.crab.termIntegration>>;
  resolve: (result: DialogResult) => void;
}

const queue: ApplicationDialog[] = [];
let nextId = 0;
const listeners = new Set<() => void>();
const notify = () => listeners.forEach((listener) => listener());

export const applicationDialogs = {
  current: () => queue[0] ?? null,
  subscribe: (listener: () => void) => {
    listeners.add(listener);
    return () => {
      listeners.delete(listener);
    };
  },
  complete: (request: ApplicationDialog, result: DialogResult) => {
    // Radix can report close after an action resolves. That stale close must
    // never cancel the next queued prompt or confirmation.
    if (queue[0] !== request) return;
    queue.shift()?.resolve(result);
    notify();
  },
  cancel: () => {
    queue
      .splice(0)
      .forEach((request) =>
        request.resolve(request.kind === "confirm" ? false : null),
      );
    notify();
  },
};

export function requestPrompt(
  message: string,
  initialValue = "",
  checkbox?: ApplicationDialog["checkbox"],
): Promise<string | null> {
  return new Promise((resolve) => {
    queue.push({
      id: ++nextId,
      kind: "prompt",
      message,
      initialValue,
      checkbox,
      resolve: (result) => resolve(typeof result === "string" ? result : null),
    });
    notify();
  });
}

export function requestConfirmation(message: string | NonNullable<ApplicationDialog["launch"]>, option?: GitPreview | AbortSignal, checkbox?: ApplicationDialog["checkbox"], integration?: ApplicationDialog["integration"]): Promise<boolean> {
  const signal = option instanceof AbortSignal ? option : undefined;
  const preview = option instanceof AbortSignal ? undefined : option;
  return new Promise((resolve) => {
    if (signal?.aborted) return resolve(false);
    const cancel = () => {
      const index = queue.indexOf(request);
      if (index < 0) return;
      queue.splice(index, 1);
      resolve(false);
      notify();
    };
    const request: ApplicationDialog = {
      id: ++nextId,
      kind: "confirm",
      checkbox,
      preview,
      integration,
      message: typeof message === "string" ? message : "Launch agent",
      launch: typeof message === "string" ? undefined : message,
      initialValue: "",
      resolve: result => {
        signal?.removeEventListener("abort", cancel);
        resolve(result === true);
      },
    };
    signal?.addEventListener("abort", cancel, { once: true });
    queue.push(request);
    notify();
  });
}
