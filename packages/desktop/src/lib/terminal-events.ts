export type WorkflowEvent = { type: "workflow"; path: string; runId: string; stage?: string; status: string };

export function workflowEvent(repoId: string, event: Omit<WorkflowEvent, "type">) {
  window.dispatchEvent(new CustomEvent("crab:workflow-progress", { detail: { repoId, event: { type: "workflow", ...event } } }));
}

type RunEvent = WorkflowEvent | { deliveries?: string[]; branch?: string; reported?: boolean; type: "assistance" | "received" | "closed" | "activity" | "report" | "exit"; name: string; runId: string; activity?: string; text?: string; exitCode?: number; messagingFailed?: boolean };

// Long polls replay a bounded, parent-local stream. Observing a report
// must not drain the inbox or race another subscriber for delivery.
export class TerminalEvents {
  private cursor = crypto.randomUUID();
  private entries: Array<{ previous: string; event: RunEvent }> = [];
  private pending = new Set<() => void>();
  private closed = false;

  send(event: RunEvent) {
    this.entries.push({ previous: this.cursor, event });
    if (this.entries.length > 64) this.entries.shift();
    this.cursor = crypto.randomUUID();
    for (const wake of this.pending) wake();
  }

  close() {
    this.closed = true;
    for (const wake of this.pending) wake();
  }

  async changed(signal: AbortSignal, ms: number) {
    signal.throwIfAborted();
    await new Promise<void>(resolve => {
      const wake = () => {
        this.pending.delete(wake);
        signal.removeEventListener("abort", wake);
        clearTimeout(timer);
        resolve();
      };
      const timer = setTimeout(wake, ms);
      this.pending.add(wake);
      signal.addEventListener("abort", wake, { once: true });
    });
    signal.throwIfAborted();
    if (this.closed) throw new Error("Parent terminal closed");
  }

  async read(args: string[], signal: AbortSignal) {
    const once = args[0] === "--once";
    const options = once ? args.slice(1) : args;
    if (options.length && (options.length !== 2 || options[0] !== "--after")) throw new Error("Expected events [--once] [--after <cursor>]");
    const after = options[1];
    signal.throwIfAborted();
    if (!once && after === this.cursor) {
      await this.changed(signal, 25_000);
    }
    signal.throwIfAborted();
    if (this.closed) throw new Error("Parent terminal closed");
    const start = !after ? 0 : after === this.cursor ? this.entries.length : this.entries.findIndex(row => row.previous === after);
    return { cursor: this.cursor, reset: start < 0, events: this.entries.slice(Math.max(0, start)).map(row => row.event) };
  }
}
