import { readFileSync } from "node:fs";
import { Ghostty, HeadlessTerminal } from "@aurigax-ai/ghostty-web";
import { terminalSnapshot } from "../terminal-snapshot";
import type { TerminalSnapshot, TerminalModes } from "./types";

export interface HeadlessEmulatorOptions {
  cols: number;
  rows: number;
  scrollback?: number;
}

const DEFAULT_SCROLLBACK = 5000;

// One WASM instance per daemon, allocated only if it owns a terminal.
let ghostty: Ghostty | undefined;
function engine(): Ghostty {
  if (!ghostty) {
    const bytes = readFileSync(require.resolve("@aurigax-ai/ghostty-web/ghostty-vt.wasm"));
    ghostty = new Ghostty(new WebAssembly.Instance(new WebAssembly.Module(bytes)));
  }
  return ghostty;
}

function parseFileUriPath(uri: string): string | null {
  try {
    const url = new URL(uri);
    if (url.protocol !== "file:") {
      return null;
    }

    const decodedPath = decodeURIComponent(url.pathname);
    if (process.platform !== "win32") {
      return decodedPath;
    }

    // Windows OSC-7 cwd updates can describe both drive-letter paths
    // (`file:///C:/repo`) and UNC shares (`file://server/share/repo`).
    if (url.hostname) {
      return `\\\\${url.hostname}${decodedPath.replace(/\//g, "\\")}`;
    }
    if (/^\/[A-Za-z]:/.test(decodedPath)) {
      return decodedPath.slice(1);
    }
    return decodedPath.replace(/\//g, "\\");
  } catch {
    return null;
  }
}

export class HeadlessEmulator {
  private readonly terminal: HeadlessTerminal;
  private readonly limit: number;
  private cwd: string | null = null;
  private mouseOff = false;
  private history = "";
  private historyLines = 0;

  constructor(opts: HeadlessEmulatorOptions) {
    this.limit = opts.scrollback ?? DEFAULT_SCROLLBACK;
    const terminal = this.terminal = new HeadlessTerminal({ ...opts, scrollback: this.limit, ghostty: engine() });
    terminal.parser.registerOscHandler(7, uri => {
      const cwd = parseFileUriPath(uri);
      if (cwd) this.cwd = cwd;
      return true;
    });
    // Mouse protocols are mutually exclusive for session replay. Ghostty
    // retains older bits after DECRST, which would reactivate a stale mode.
    for (const final of ["l", "h"]) {
      terminal.parser.registerCsiHandler({ prefix: "?", final }, params => {
        if (params.some(p => p === 9 || p === 1000 || p === 1002 || p === 1003)) this.mouseOff = final === "l";
      });
    }
    // Ghostty only exposes the active screen. Checkpoint the normal history
    // just before a TUI switches buffers, including a split CSI sequence.
    terminal.parser.registerCsiHandler({ prefix: "?", final: "h" }, params => {
      const vt = terminal.wasmTerm;
      if (!vt || vt.isAlternateScreen() || !params.some(p => p === 47 || p === 1047 || p === 1049)) return;
      const end = vt.getScrollbackLength();
      this.historyLines = Math.min(this.limit, end);
      this.history = this.historyLines ? vt.formatRows(end - this.historyLines, end - 1) : "";
    });
  }

  async write(data: string): Promise<void> {
    // Preserve saved lines on shell clears and normalize the single-byte
    // CSI used by some SSH sessions before converting strings to UTF-8.
    this.terminal.write(data.replace(/\x9b/g, "\x1b[").replace(/\x1b\[3J/g, ""));
  }

  resize(cols: number, rows: number): void { this.terminal.resize(cols, rows); }
  getCwd(): string | null { return this.cwd; }
  clearScrollback(): void {
    this.historyLines = 0;
    this.history = "";
    this.terminal.write("\x1b[3J");
  }
  dispose(): void { this.terminal.dispose(); }

  getSnapshot(): TerminalSnapshot {
    const vt = this.terminal.wasmTerm;
    if (!vt) throw new Error("Terminal is closed");
    const mouseTrackingMode = this.mouseOff ? "none" : vt.mouseTrackingMode();
    const modes: TerminalModes = {
      mouseTrackingMode,
      mouseTracking: mouseTrackingMode !== "none",
      sgrMouseMode: vt.getMode(1006),
      applicationCursor: vt.getMode(1),
      alternateScreen: vt.isAlternateScreen(),
      bracketedPaste: vt.hasBracketedPaste(),
    };
    return {
      snapshotAnsi: terminalSnapshot(this.terminal, this.limit),
      scrollbackAnsi: modes.alternateScreen ? this.history : "",
      rehydrateSequences: this.buildRehydrateSequences(modes),
      cwd: this.cwd, modes, cols: this.terminal.cols, rows: this.terminal.rows,
      scrollbackLines: modes.alternateScreen ? this.historyLines : Math.min(this.limit, vt.getScrollbackLength()),
    };
  }

  private buildRehydrateSequences(modes: TerminalModes): string {
    const seqs: string[] = [];
    if (modes.alternateScreen) {
      seqs.push("\x1b[?1049h");
    }
    if (modes.bracketedPaste) {
      seqs.push("\x1b[?2004h");
    }
    if (modes.applicationCursor) {
      seqs.push("\x1b[?1h");
    }
    switch (modes.mouseTracking ? (modes.mouseTrackingMode ?? "vt200") : "none") {
      case "x10":
        seqs.push("\x1b[?9h");
        break;
      case "vt200":
        seqs.push("\x1b[?1000h");
        break;
      case "drag":
        seqs.push("\x1b[?1002h");
        break;
      case "any":
        seqs.push("\x1b[?1003h");
        break;
    }
    if (modes.sgrMouseMode) {
      seqs.push("\x1b[?1006h");
    }
    return seqs.join("");
  }
}
