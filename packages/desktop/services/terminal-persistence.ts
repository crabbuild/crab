import * as fs from "node:fs";
import * as path from "node:path";
import { createHash } from "node:crypto";
import type { IpcMainLike } from "./term-router";

export type CheckEvidence = {
  cwd: string; path: string; id: string; stages: string[]; head?: string;
  snapshot?: string; failedStage?: string;
  status: "running" | "failed" | "passed" | "stale";
};

function validEvidence(value: unknown): value is CheckEvidence {
  if (!value || typeof value !== "object") return false;
  const entry = value as CheckEvidence;
  const text = (s: unknown) => typeof s === "string" && s.length > 0 && s.length <= 4096;
  return text(entry.cwd) && text(entry.path) && text(entry.id) && Array.isArray(entry.stages) &&
    entry.stages.length <= 256 && entry.stages.every(text) &&
    (entry.failedStage === undefined || text(entry.failedStage)) &&
    (entry.status === "failed" || entry.status === "stale" || entry.status === "passed" &&
      !!entry.stages.length && typeof entry.snapshot === "string" && /^[a-f0-9]{64}$/.test(entry.snapshot)) &&
    (entry.head === undefined || typeof entry.head === "string" && /^(?:[a-f0-9]{40}|[a-f0-9]{64})$/.test(entry.head)) &&
    JSON.stringify(entry).length <= 16384;
}

export function registerTerminalPersistence(ipcMain: IpcMainLike, stateDir: string) {
  // The renderer origin changes at restart. Store only bounded check metadata
  // alongside terminal history, never commands, workflow definitions or logs.
  const checks = path.join(stateDir, "checks.json");
  ipcMain.handle("crab:term-checks", (_, cwd, value) => {
    let rows: CheckEvidence[] = [];
    if (fs.existsSync(checks)) {
      try {
        const saved = JSON.parse(fs.readFileSync(checks, "utf8"));
        if (Array.isArray(saved)) rows = saved.slice(0, 32).filter(validEvidence);
      } catch { console.warn("Unreadable workflow evidence"); }
    }
    if (value != null) {
      if (!validEvidence(value) || value.cwd !== cwd) throw new Error("Invalid workflow evidence");
      const { path, id, stages, head, status, snapshot, failedStage } = value;
      rows = [{ cwd, path, id, stages, head, status, snapshot, failedStage }, ...rows.filter(row => row.id !== id)].slice(0, 32);
      fs.mkdirSync(stateDir, { recursive: true });
      fs.writeFileSync(checks + ".tmp", JSON.stringify(rows), { mode: 0o600 });
      fs.renameSync(checks + ".tmp", checks);
    }
    return rows.filter(row => row.cwd === cwd);
  });

  function statePaths(persistenceKey: string) {
    const key = createHash("sha256").update(persistenceKey).digest("hex");
    const directory = path.join(stateDir, "layouts", key);
    return { runsPath: path.join(directory, "runs.json"), statePath: path.join(directory, "state.json"), scrollbackDir: path.join(directory, "scrollback") };
  }

  function scrollbackPath(directory: string, id: string) {
    if (!id || /[/\\]/.test(id)) throw new Error("Invalid terminal session ID");
    return path.join(directory, `${id}.bin`);
  }

  ipcMain.handle("crab:term-save-state", (_event, value) => {
    const req = value as { persistenceKey: string; layout: unknown; scrollbackData: Record<string, string> };
    try {
      const { runsPath, statePath, scrollbackDir } = statePaths(req.persistenceKey);
      fs.mkdirSync(scrollbackDir, { recursive: true });
      // A partial write must not destroy the last usable layout during an
      // upgrade or crash. Both files live on the same filesystem for rename.
      const { agentRuns, ...layout } = req.layout as Record<string, unknown>;
      if (Array.isArray(agentRuns)) {
        fs.writeFileSync(runsPath + ".tmp", JSON.stringify(agentRuns), { mode: 0o600 });
        fs.renameSync(runsPath + ".tmp", runsPath);
      }
      fs.writeFileSync(`${statePath}.tmp`, JSON.stringify({ version: 1, savedAt: new Date().toISOString(), layout }), { mode: 0o600 });
      fs.renameSync(`${statePath}.tmp`, statePath);
      for (const [id, content] of Object.entries(req.scrollbackData)) {
        fs.writeFileSync(scrollbackPath(scrollbackDir, id), content, { mode: 0o600 });
      }
      return { success: true };
    } catch (error) {
      return { success: false, error: (error as NodeJS.ErrnoException).code ?? "unknown" };
    }
  });

  ipcMain.handle("crab:term-restore-state", (_event, value, runsOnly) => {
    const { runsPath, statePath, scrollbackDir } = statePaths(value as string);
    // A lost split layout must not lose ownership of isolated tasks.
    let records = {};
    try {
      if (fs.existsSync(runsPath)) records = { agentRuns: JSON.parse(fs.readFileSync(runsPath, "utf8")) };
    } catch { console.warn("Unreadable agent run records"); }
    if (runsOnly) return records;
    try {
      const { layout } = JSON.parse(fs.readFileSync(statePath, "utf8"));
      const scrollbackData: Record<string, string> = {};
      for (const tab of [...(layout?.tabs ?? []), ...(layout?.quickTerminal ? [layout.quickTerminal] : [])]) {
        if (typeof tab?.id !== "string") continue;
        // Scrollback is an optional checkpoint. A failed read must not
        // erase pane membership or prevent the live session from attaching.
        try {
          const file = scrollbackPath(scrollbackDir, tab.id);
          if (fs.existsSync(file)) scrollbackData[tab.id] = fs.readFileSync(file, "utf8");
        } catch { /* Keep the layout and any other readable checkpoints. */ }
      }
      return { ...records, layout: layout ?? null, scrollbackData };
    } catch {
      return { ...records, layout: null, scrollbackData: {} };
    }
  });
  return statePaths;
}
