import type { GhosttyTerminal } from "@aurigax-ai/ghostty-web";

/** Replay visible cells and history, preserving the cursor for the next PTY write. */
export function terminalSnapshot(terminal: { wasmTerm?: GhosttyTerminal; rows: number }, limit = Infinity): string {
  const engine = terminal.wasmTerm;
  if (!engine) return "";
  const history = engine.isAlternateScreen() ? 0 : engine.getScrollbackLength();
  const text = engine.formatRows(Math.max(0, history - limit), history + terminal.rows - 1);
  const { x, y } = engine.cursorPosition();
  return text + "\x1b[0m" + `\x1b[${y + 1};${x + 1}H`;
}
