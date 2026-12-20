// OSC 7501 records belong to a PTY, independent of the active screen.
// Treat program-provided details as untrusted, short-lived display text.
const priority = ["blocked", "error", "working", "done", "idle"] as const;
export type ProgramState = typeof priority[number];

export const programLabels = {
  blocked: "Needs input", error: "Failed", working: "Working", done: "Done",
  idle: "Idle", quiet: "Quiet", unreported: "No report", messagingFailed: "Messaging failed",
};

function displayText(value: string, limit: number): string | undefined {
  if (value.length > 4 * Math.ceil(limit / 3)) return undefined;
  try {
    const raw = atob(value);
    if (raw.length > limit) return undefined;
    const bytes = Uint8Array.from(raw, c => c.charCodeAt(0));
    const text = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
    if (/[\p{Cc}\p{Bidi_Control}\p{Zl}\p{Zp}]/u.test(text)) return undefined;
    return Array.from(text.trim()).slice(0, 96).join("");
  } catch {
    return undefined;
  }
}

export function programStatus(changed: (state?: ProgramState, detail?: string) => void, reply: (data: string) => void) {
  const records = new Map<string, { state: ProgramState; detail?: string }>();
  let detail: string | undefined;
  let current: ProgramState | undefined;

  function update() {
    const states = [...records.values()].reverse();
    const next = priority.find(state => states.some(item => item.state === state));
    const text = states.find(item => item.state === next)?.detail;
    if (current === next && text === detail) return;
    current = next;
    detail = text;
    changed(next, text);
  }

  function report(osc: string) {
    if (!osc.startsWith("7501;") || osc.length > 4092) return;
    if (osc === "7501;?") {
      reply("\x1b]7501;?:states=idle,working,done,blocked,error\x1b\\");
      return;
    }
    let id = "", msg = "", title = "";
    let state: string | undefined;
    for (const pair of osc.slice(5).split(":")) {
      const match = /^\s*([a-z]+)\s*=\s*([A-Za-z0-9_.,+/=-]*)\s*$/.exec(pair);
      if (!match) continue;
      const [, key, value] = match;
      if (key.length > 16 || (key === "app" && value.length > 32)) return;
      if (key === "msg" || key === "title") {
        const text = displayText(value, key === "msg" ? 2048 : 192);
        if (text === undefined) return;
        if (key === "msg") msg = text;
        else title = text;
      }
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
      records.set(id, { state: known, detail: msg || title || undefined });
    }
    update();
  }

  function prompt() {
    for (const [id, { state }] of records) {
      if (state !== "done" && state !== "error") records.delete(id);
    }
    update();
  }
  return { report, prompt };
}
