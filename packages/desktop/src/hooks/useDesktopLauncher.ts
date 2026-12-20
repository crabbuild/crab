import { useEffect, useState } from "react";
import { mainProcess, rpc } from "../ipc";
import { executeCommand, type CommandContext } from "../lib/command-registry";
import { localPathName } from "../lib/local-path-name";
import { publishToast } from "../lib/toasts";
import palettes from "../../theme-tokens.json";
import { useEffectiveTheme } from "./useEffectiveTheme";
import { availableAgentPresets, createPresetManager, preparePreset, type StartupCommand } from "../lib/terminal-presets";
import { useSettings, useUserSettings } from "../settings";
import { useActiveRepo, useStore } from "../state";

type Item = [id: string, label: string, detail: string];

export function launchAction(id: string) {
  window.dispatchEvent(new CustomEvent("crab:launcher", { detail: id }));
}

export function useDesktopLauncher(
  context: CommandContext,
  navigate: (view: string) => void,
  activity: () => void,
  launchTerminal: (repoId: string, preset: StartupCommand) => void,
) {
  const { state, setActive, addRepo } = useStore();
  const repo = useActiveRepo();
  const { settings } = useUserSettings();
  const theme = useSettings().settings.theme;
  const effective = useEffectiveTheme();
  const p = palettes[theme === "system" ? effective : theme];
  const colors = [p.background, p.foreground, p["muted-foreground"], p.accent]
    .map(token => token.split(" ").reduce((rgb, c) => rgb * 256 + Number(c), 0));
  const [presets, setPresets] = useState<StartupCommand[]>([]);
  const [quick, setQuick] = useState(false);
  const [worktree, setWorktree] = useState(false);
  const [sessions, setSessions] = useState<Record<string, Item[]>>({});
  useEffect(() => {
    const update = (event: Event) => {
      const { repoId, tabs } = (event as CustomEvent<{ repoId: string; tabs: Item[] }>).detail;
      setSessions(prev => ({ ...prev, [repoId]: tabs }));
    };
    window.addEventListener("crab:terminal-list", update);
    return () => window.removeEventListener("crab:terminal-list", update);
  }, []);

  // Only publish changes to the compact display model. Reuse existing
  // workspace observations without polling inactive repositories or remotes.
  const ready = repo && !repo.deferred;
  const jobs = Object.values(state.jobs).filter(job => job.status === "running");
  const workspaces = new Map(state.workspaces.flatMap(ws => ws.repos.map(entry => [entry.openRepoId, entry] as const)));
  const repos = [...state.repos].sort((a, b) => b.openedAt - a.openedAt);
  const terminals = repos.flatMap(r => sessions[r.repo_id] ?? []);
  const items: Item[] = repos.map(r => {
    const status = r === repo && ready ? context : workspaces.get(r.repo_id);
    const branch = status && ("currentBranch" in status ? status.currentBranch : status.branch);
    const hint = [r.is_remote && "Remote", branch, status?.ahead && "↑" + status.ahead,
      status?.behind && "↓" + status.behind, status?.dirtyCount && status.dirtyCount + " modified"].filter(Boolean).join("  ");
    return ["repo:" + r.repo_id, r.label, hint];
  });
  if (ready) {
    if (repo.path) items.push(["quick", "Quick Terminal", repo.label]);
    if (!repo.is_remote && repo.capabilities?.canWorktree) items.push(["worktree", "New worktree with agent", repo.label]);
    items.push(["view:changes", "Review changes and commit", repo.label],
      ["view:branches", "Search or switch branches", repo.label], ["view:timeline", "Search commit history", repo.label],
      ["files", "Find a file", repo.label], ["view:worktrees", "Compare worktrees", repo.label]);
    if (repo.capabilities?.canEdit) {
      items.push(["git.fetch", "Fetch", repo.label], ["git.pull", "Pull", repo.label]);
      if (context.currentBranch) items.push(["git.push", "Push", context.currentBranch]);
    }
    if (!repo.is_remote && repo.path) {
      for (const preset of presets) items.push(["preset:" + preset.id, "Launch " + preset.name, repo.label]);
    }
    if (context.fileTransfers?.hydrate) items.push(["crab.hydrate", "Hydrate all files", repo.label]);
  }
  items.push(...terminals, ["open", "Open repository…", ""], ["view:ssh", "SSH Connections", ""],
    ["activity", "Activity", jobs.map(job => job.op).slice(0, 3).join(", ")], ["view:settings", "Settings", ""]);
  const count = (n: number, noun: string) => n + " " + noun + (n === 1 ? "" : "s");
  const summary = [count(repos.length, "repo"), count(terminals.length, "terminal"), count(jobs.length, "job")].join(" · ");
  const catalog = JSON.stringify([summary, items, colors]);
  useEffect(() => { window.nsh?.postMessage("catalog:" + catalog); }, [catalog]);
  useEffect(() => {
    window.nsh?.postMessage("launcher-settings:" + JSON.stringify([settings.keepInTray, settings.globalShortcuts]));
  }, [settings.keepInTray, settings.globalShortcuts]);

  useEffect(() => {
    if (!ready && quick) {
      setQuick(false);
      window.nsh?.postMessage("restore");
    }
    async function run(id: string): Promise<void> {
      if (id === "mini-open") {
        if (ready && !repo.is_remote && repo.path) {
          const commands = createPresetManager().getAll();
          const detected = await window.crab.termAgentList();
          setPresets([...availableAgentPresets(commands, detected),
            ...commands.filter(c => c.category === "custom" && c.visible)]);
        }
        return;
      }
      if (id === "mini-close" || id.startsWith("search:")) return;
      if (id.startsWith("unavailable:")) {
        publishToast({ kind: "warning", title: (id.endsWith("mini") ? "Crab Mini" : "Quick Terminal") +
          " shortcut unavailable", body: "Use the tray menu or the title bar instead." });
        return;
      }
      if (quick) {
        setQuick(false);
        window.nsh?.postMessage(id === "quick" || id === "quick-exit" ? "dismiss" : "restore");
        if (id === "quick" || id === "quick-exit") return;
      }
      if (id === "quick") {
        if (!ready || !repo.path) { window.nsh?.postMessage("focus"); throw new Error("Open a working directory first."); }
        setQuick(true);
        window.nsh?.postMessage("compact");
      } else if (id.startsWith("preset:") && ready && !repo.is_remote && repo.path) {
        const preset = presets.find(p => p.id === id.slice(7));
        if (preset) launchTerminal(repo.repo_id, await preparePreset(preset));
      } else if (id === "open") {
        const path = await window.crab.pickRepoDirectory();
        if (!path) return;
        const found = repos.find(r => !r.is_remote && r.path === path);
        if (found) return run("repo:" + found.repo_id);
        const handle = await rpc.openLocal(path);
        addRepo({ ...handle, path, label: localPathName(path), openedAt: Date.now() });
      } else if (id.startsWith("repo:")) {
        const entry = repos.find(r => r.repo_id === id.slice(5));
        if (!entry) return;
        if (!entry.deferred) { setActive(entry.repo_id); return; }
        if (!entry.path) throw new Error("Missing repository path");
        const handle = await rpc.reopen(entry.path, entry);
        addRepo({ ...handle, label: entry.label, path: entry.path, openedAt: Date.now() });
      } else if (id.startsWith("tab:")) {
        window.dispatchEvent(new CustomEvent("crab:term-activate-tab", { detail: id.slice(4) }));
      } else if (id === "activity") activity();
      else if (id === "worktree" && ready && !repo.is_remote && repo.capabilities?.canWorktree) setWorktree(true);
      else if (id.startsWith("view:")) navigate(id.slice(5));
      else if (ready && ["git.push", "git.pull", "git.fetch", "crab.hydrate"].includes(id)) {
        const item = items.find(row => row[0] === id);
        if (!item) return;
        // The transfer service already confirms large selections with the byte count.
        if ((id === "git.push" && repo.is_remote) || id === "git.pull") {
          const target = repo.label + (id === "git.push" ? " (" + context.currentBranch + ")" : "");
          if (!await mainProcess.dialogConfirm(item[1] + " in " + target + "?")) return;
        }
        await executeCommand(id, context);
      }
    }
    const receive = (event: Event) => {
      void run((event as CustomEvent<string>).detail).catch(error => publishToast({
        kind: "error", title: "Crab Mini", body: error instanceof Error ? error.message : String(error),
      }));
    };
    window.addEventListener("crab:launcher", receive);
    return () => window.removeEventListener("crab:launcher", receive);
  });
  return { quick, worktree, closeWorktree: () => setWorktree(false) };
}
