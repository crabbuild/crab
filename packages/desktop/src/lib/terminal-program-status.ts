// OSC 7501 records belong to a PTY, independent of the active screen.
// Show only fixed labels in Desktop chrome, never text supplied by a program.
const priority = ["blocked", "error", "working", "done", "idle"] as const;
export type ProgramState = typeof priority[number];

export const programLabels = {
  blocked: "Needs input", error: "Failed", working: "Working", done: "Done",
  idle: "Idle", quiet: "Quiet", unreported: "No report",
};

function validText(value: string, limit: number): boolean {
  if (value.length > 4 * Math.ceil(limit / 3)) return false;
  try {
    const raw = atob(value);
    if (raw.length > limit) return false;
    const bytes = Uint8Array.from(raw, c => c.charCodeAt(0));
    return !/\p{Cc}/u.test(new TextDecoder("utf-8", { fatal: true }).decode(bytes));
  } catch {
    return false;
  }
}

export function programStatus(changed: (state?: ProgramState) => void, reply: (data: string) => void) {
  const records = new Map<string, ProgramState>();
  let current: ProgramState | undefined;

  function update() {
    const states = new Set(records.values());
    const next = priority.find(state => states.has(state));
    if (current === next) return;
    current = next;
    changed(next);
  }

  function report(osc: string) {
    if (!osc.startsWith("7501;") || osc.length > 4092) return;
    if (osc === "7501;?") {
      reply("\x1b]7501;?:states=idle,working,done,blocked,error\x1b\\");
      return;
    }
    let id = "";
    let state: string | undefined;
    for (const pair of osc.slice(5).split(":")) {
      const match = /^\s*([a-z]+)\s*=\s*([A-Za-z0-9_.,+/=-]*)\s*$/.exec(pair);
      if (!match) continue;
      const [, key, value] = match;
      if (key.length > 16 || (key === "app" && value.length > 32)) return;
      if (key === "msg" && !validText(value, 2048)) return;
      if (key === "title" && !validText(value, 192)) return;
      if (key === "state") state = value;
      if (key === "id") {
        if (value.length > 128 || !/^[\w.+-]{1,32}(?:\/[\w.+-]{1,32}){0,7}$/.test(value)) return;
        id = value;
      }
    }
    if (state === "clear") {
      for (const key of records.keys()) {
        if (!id || key === id || key.startsWith(id + "/")) records.delete(key);
      }
    } else {
      const known = priority.find(candidate => candidate === state);
      if (!known) return;
      records.delete(id);
      if (records.size >= 256) records.delete(records.keys().next().value!);
      records.set(id, known);
    }
    update();
  }

  function prompt() {
    for (const [id, state] of records) {
      if (state !== "done" && state !== "error") records.delete(id);
    }
    update();
  }
  return { report, prompt };
}
