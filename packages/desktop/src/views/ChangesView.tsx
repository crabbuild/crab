import { ContextActions } from "../components/AgentComposer";
import { diffSnapshot } from "../lib/agent-diff";
import type { SelectedLineRange } from "@pierre/diffs";
import { rememberSelection } from "../lib/terminal-context";
import { ResizableHandle } from "@/components/ui/resizable";
import { Button } from "@/components/ui/button";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { repositoryTreeTheme } from "@/lib/repository-tree-theme";
import type { GitStatus, GitStatusEntry } from "@pierre/trees";
import {
  FileTree as PierreFileTree,
  useFileTree,
  useFileTreeSelection,
} from "@pierre/trees/react";
import { useVirtualizer } from "@tanstack/react-virtual";
import clsx from "clsx";
import {
  AlertTriangle,
  ArrowDown,
  ArrowUp,
  FileDiff,
  FileText,
  FolderTree,
  GitPullRequestArrow,
  Layers,
  List,
  Loader2,
  Minus,
  Plus,
  RefreshCw,
  Undo2,
} from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Panel, PanelGroup } from "react-resizable-panels";
import { useSessionScroll } from "../hooks/useSessionScroll";

import { BatchActionBar } from "../components/BatchActionBar";
import { ConfirmDiscardDialog } from "../components/ConfirmDiscardDialog";
import { ContextMenu, MenuItemDef } from "../components/ContextMenu";
import { InlinePatchDiff } from "../components/InlinePatchDiff";
import { StagingZones } from "../components/StagingZones";
import { TriStateValue } from "../components/TriStateCheckbox";
import { ToolbarAction, ViewToolbar } from "../components/ViewToolbar";
import { useEffectiveTheme } from "../hooks/useEffectiveTheme";
import { useFileTransfers } from "../hooks/useFileTransfers";
import { getWatchPath, useFileWatcher } from "../hooks/useFileWatcher";
import { HunkAnchor, isStaleHunkError, rpc } from "../ipc";
import { CommandContext, executeCommand } from "../lib/command-registry";
import { countDiscardedLines, shouldConfirmDiscard } from "../lib/discard-threshold";
import { stagingSnapshot } from "../lib/file-state";
import { hunkToAnchor, lineToDiscardAnchor } from "../lib/parse-patch";
import { useSettings } from "../settings";
import { OpenRepo } from "../state";
import { CommitComposer } from "./CommitComposer";

interface Props {
  repo: OpenRepo;
  /** Kept for backwards compatibility with the existing
   *  `RepoDetail` consumer: when non-null, clicking a file also
   *  opens its working-tree-vs-HEAD diff in the editor-area tab
   *  strip (the old behaviour). New in task 1.2: selection *also*
   *  populates this view's own right pane with a staging-oriented
   *  worktree-vs-index patch. Callers who only want the split view
   *  can pass a no-op. */
  onOpenDiff?: (path: string) => void;
  /** Forwarded to the tree/list so the currently-open editor diff
   *  is highlighted if the caller is also driving the tab strip. */
  activeDiffPath?: string | null;
  /** Fired after a successful commit so the parent can refresh sibling views (e.g. Timeline). */
  onCommit?: (sha: string) => void;
}

interface StatusEntry {
  path: string;
  code: string;
}

// Porcelain code → human label. We show the user-friendly label
// and colour; code stays available as a tooltip.
const CODE_STYLE: Record<string, { label: string; cls: string }> = {
  M: { label: "modified", cls: "text-warning" },
  A: { label: "added", cls: "text-success" },
  D: { label: "deleted", cls: "text-destructive" },
  R: { label: "renamed", cls: "text-primary" },
  C: { label: "copied", cls: "text-primary" },
  "??": { label: "untracked", cls: "text-muted-foreground" },
};

function labelFor(code: string): { label: string; cls: string } {
  const trimmed = code.trim();
  return (
    CODE_STYLE[trimmed[0]] ?? CODE_STYLE[trimmed] ?? { label: trimmed, cls: "text-muted-foreground" }
  );
}

function codeBadge(code: string): string {
  const t = code.trim();
  if (t === "??") return "U";
  if (!t) return "·";
  // Show whichever letter the user is most likely to care about.
  // Status codes are "XY" (index / worktree). The worktree side is
  // more actionable for a developer scanning changes, so prefer Y
  // when present; fall back to X.
  return (t[1] && t[1] !== " " ? t[1] : t[0]) ?? "·";
}

/** Non-interactive tri-state glyph for the tree-view decoration.
 *  Matches the list-view checkbox visuals at a text level:
 *  `☐` empty, `▣` partial, `✓` full. Kept ASCII-safe fallback
 *  would muddle the meaning — these codepoints all render cleanly
 *  in the monospaced font the tree uses. */
function triStateGlyph(state: TriStateValue): string {
  switch (state) {
    case "full":
      return "✓";
    case "partial":
      return "▣";
    default:
      return "☐";
  }
}

function toTreesStatus(code: string): GitStatus {
  const t = code.trim();
  if (t === "??") return "untracked";
  switch (t[0]) {
    case "A":
      return "added";
    case "M":
      return "modified";
    case "D":
      return "deleted";
    case "R":
      return "renamed";
    case "!":
      return "ignored";
    default:
      return "modified";
  }
}

const LS_CHANGES_MODE = "crab.changes.mode";
const LS_CHANGES_SPLIT = "crab.changes.splitPct";
const emptySnapshot = stagingSnapshot([]);
type Mode = "list" | "tree" | "zones";

function loadMode(): Mode {
  const stored = localStorage.getItem(LS_CHANGES_MODE);
  if (stored === "list" || stored === "tree" || stored === "zones") return stored;
  return "zones"; // Default to zones for the best UX
}

function loadSplit(): number {
  const raw = Number(localStorage.getItem(LS_CHANGES_SPLIT));
  return raw > 10 && raw < 80 ? raw : 32;
}

export function ChangesView({ repo, onOpenDiff, activeDiffPath, onCommit }: Props) {
  const [snapshot, setSnapshot] = useState<ReturnType<typeof stagingSnapshot> | null>(null);
  const entries = snapshot?.entries;
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [mode, setMode] = useState<Mode>(loadMode);
  const { settings } = useSettings();

  // Right-pane state.
  const [selectedPath, setSelectedPath] = useState<string | null>(null);
  useEffect(() => {
    rememberSelection(repo.repo_id, { change: selectedPath });
  }, [repo.repo_id, selectedPath]);
  const [patch, setPatch] = useState<string | null>(null);
  const [patchLoading, setPatchLoading] = useState(false);
  const [patchError, setPatchError] = useState<string | null>(null);
  const [toast, setToast] = useState<{
    kind: "info" | "error";
    text: string;
  } | null>(null);

  // "Open File" mode: when set, the right pane shows the full file
  // content instead of the diff view.
  const [openFilePath, setOpenFilePath] = useState<string | null>(null);
  const [openFileContent, setOpenFileContent] = useState<string | null>(null);
  const [openFileLoading, setOpenFileLoading] = useState(false);
  const [openFileError, setOpenFileError] = useState<string | null>(null);

  const [preferStaged, setPreferStaged] = useState(false);
  const [togglingPaths, setTogglingPaths] = useState<Set<string>>(() => new Set());

  // Multi-select state for batch operations.
  // Cmd/Ctrl+click toggles individual files; Shift+click selects a range.
  const [multiSelected, setMultiSelected] = useState<Set<string>>(() => new Set());
  const [batchBusy, setBatchBusy] = useState(false);
  const lastClickedRef = useRef<string | null>(null);

  // Large-discard gate. When a discard op — per-hunk, per-line, or
  // whole pointer file — touches more than the user's configured
  // threshold (Settings → Diff → "Confirm before large discard"),
  // we stash the pending anchors + summary here and render the
  // modal instead of firing the RPC immediately. Cancel clears;
  // Confirm fires + clears.
  const [pendingDiscard, setPendingDiscard] = useState<{
    anchors: HunkAnchor[];
    files: string[];
    lineCount: number;
    successToast: string;
  } | null>(null);

  useEffect(() => {
    localStorage.setItem(LS_CHANGES_MODE, mode);
  }, [mode]);

  // Track whether we've completed the initial load. Subsequent
  // refreshes update entries in-place without flashing a spinner.
  const hasLoadedRef = useRef(false);
  const statusRequest = useRef(0);


  const refreshStatus = useCallback(() => {
    const request = ++statusRequest.current;
    if (!hasLoadedRef.current) setLoading(true);
    setError(null);
    rpc
      .gitStatus(repo.repo_id)
      .then((r) => {
        if (request !== statusRequest.current) return;
        const next = stagingSnapshot(r.entries);
        setSnapshot(next);
        setMultiSelected(previous => new Set([...previous].filter(path => next.status.has(path))));
        setSelectedPath(path => path && next.status.has(path) ? path : null);
        setOpenFilePath(path => path && next.status.has(path) ? path : null);
        hasLoadedRef.current = true;
      })
      .catch((e: Error) => { if (request === statusRequest.current) setError(e instanceof Error ? e.message : String(e)); })
      .finally(() => { if (request === statusRequest.current) setLoading(false); });
  }, [repo.repo_id, repo.native_session_id]);

  useEffect(() => {
    refreshStatus();
    return () => { statusRequest.current++; };
  }, [refreshStatus]);

  // File watcher: auto-refresh status when files change on disk.
  // The watcher lifecycle is managed by RepoDetail via
  // useFileWatcherRoot; this hook only subscribes to events.
  useFileWatcher(getWatchPath(repo), refreshStatus);

  const { states: fileStates, stagedPaths, wholeFiles, partialNotebook } = snapshot ?? emptySnapshot;
  const selectedState = selectedPath ? fileStates[selectedPath] : undefined;
  const stagedOnly = selectedState === "full" || (selectedState === "partial" && preferStaged);
  const statusByPath = snapshot?.status;

  const hasStaged = stagedPaths.length > 0;

  // Context menu state for right-click on file items.
  const [contextMenu, setContextMenu] = useState<{
    position: { x: number; y: number };
    targetPath: string;
  } | null>(null);

  // Build a CommandContext from the view's available state.
  const dirtyCount = entries?.length ?? 0;
  const hasWorkingChanges = entries?.some(entry => fileStates[entry.path] !== "full") ?? false;
  const fileTransfers = useFileTransfers(repo);
  const commandContext = useMemo<CommandContext>(
    () => ({
      repoId: repo.repo_id,
      fileTransfers,
      currentBranch: "",
      upstream: null,
      ahead: 0,
      behind: 0,
      dirtyCount,
      hasStagedChanges: hasStaged,
      activeOperation: null,
      forgeProvider: repo.forge_provider ?? null,
    }),
    [repo.repo_id, repo.forge_provider, dirtyCount, hasStaged, fileTransfers],
  );

  // Toolbar actions with dynamic disabled states.
  const toolbarActions = useMemo<ToolbarAction[]>(
    () => [
      { id: "git.stage.all", icon: Plus, label: "Stage All", disabled: !hasWorkingChanges },
      { id: "git.unstage.all", icon: Minus, label: "Unstage All", disabled: !hasStaged },
      { id: "git.discard.all", icon: Undo2, label: "Discard All", disabled: !hasWorkingChanges || !fileTransfers.restore },
      { id: "git.push", icon: ArrowUp, label: "Push" },
      { id: "git.pull", icon: ArrowDown, label: "Pull" },
      { id: "git.fetch", icon: RefreshCw, label: "Fetch" },
    ],
    [hasWorkingChanges, hasStaged, fileTransfers.restore],
  );

  // Handle toolbar action clicks — route through CommandRegistry.
  // Refresh status after any staging-related command so the
  // UI reflects the new git state immediately.
  const handleToolbarAction = useCallback(
    async (actionId: string) => {
      const result = await executeCommand(actionId, commandContext);
      if (result.success) {
        refreshStatus();
      }
    },
    [commandContext, refreshStatus],
  );

  // Context menu items for file right-click.
  const contextState = contextMenu && fileStates[contextMenu.targetPath];
  const fileContextMenuItems = useMemo<MenuItemDef[]>(
    () => [
      { id: "git.stage.file", label: "Stage", icon: Plus, disabled: contextState === "full" },
      { id: "git.unstage.file", label: "Unstage", icon: Minus, disabled: contextState === "empty" },
      { id: "git.discard.file", label: "Discard Changes", icon: Undo2, danger: true, disabled: contextState === "full" || !fileTransfers.restore },
      { id: "open.diff", label: "Open Diff", icon: FileDiff, separator: true },
      { id: "open.file", label: "Open File", icon: FileText },
    ],
    [contextState, fileTransfers.restore],
  );

  const handleFileContextMenu = useCallback(
    (e: React.MouseEvent, path: string) => {
      e.preventDefault();
      setContextMenu({ position: { x: e.clientX, y: e.clientY }, targetPath: path });
    },
    [],
  );

  // Per-file discard handler for the inline action buttons.
  // The registry reports only the confirmed operation and its real outcome.
  const handleDiscardFileByPath = useCallback(
    async (path: string) => {
      const result = await executeCommand("git.discard.file", commandContext, path);
      if (result.success) {
        refreshStatus();
      }
    },
    [commandContext, refreshStatus],
  );

  const handleOpenFile = useCallback((path: string) => { setOpenFilePath(path); }, []);

  // Full-file and patch selections survive native replacement; only their
  // reads are revoked. An old reply must never publish into a new selection.
  useEffect(() => {
    const controller = new AbortController();
    setOpenFileContent(null);
    setOpenFileError(null);
    setOpenFileLoading(false);
    if (!openFilePath || !repo.native_session_id) return;
    setOpenFileLoading(true);
    void rpc.readText(repo.repo_id, openFilePath, { native_session_id: repo.native_session_id, signal: controller.signal }).then(result => {
      if (controller.signal.aborted) return;
      if (result.truncated || result.text === null) setOpenFileError(result.reason ?? "File content is unavailable.");
      else setOpenFileContent(result.text);
    }).catch((error: unknown) => {
      if (!controller.signal.aborted) setOpenFileError(error instanceof Error ? error.message : String(error));
    }).finally(() => { if (!controller.signal.aborted) setOpenFileLoading(false); });
    return () => controller.abort();
  }, [repo.repo_id, repo.native_session_id, openFilePath, entries]);

  useEffect(() => {
    const controller = new AbortController();
    setPatch(null);
    setPatchError(null);
    setPatchLoading(false);
    if (!selectedPath || !repo.native_session_id || openFilePath) return;
    setPatchLoading(true);
    const options = { path: selectedPath, native_session_id: repo.native_session_id, signal: controller.signal };
    const request = stagedOnly
      ? rpc.gitDiffCachedPatch(repo.repo_id, options)
      : rpc.gitDiffIndexPatch(repo.repo_id, { ...options, include_untracked: statusByPath?.get(selectedPath) === "??" });
    void request.then(result => { if (!controller.signal.aborted) setPatch(result.patch); })
      .catch((error: unknown) => { if (!controller.signal.aborted) setPatchError(error instanceof Error ? error.message : String(error)); })
      .finally(() => { if (!controller.signal.aborted) setPatchLoading(false); });
    return () => controller.abort();
  }, [repo.repo_id, repo.native_session_id, selectedPath, statusByPath, stagedOnly, openFilePath]);

  // Reset selection + patch when the repo changes so we don't show
  // stale content.
  useEffect(() => {
    setSelectedPath(null);
    setPatch(null);
    setSnapshot(null);
    setOpenFilePath(null);
    setMultiSelected(new Set());
    lastClickedRef.current = null;
  }, [repo.repo_id]);

  const selectFile = useCallback(
    (path: string, staged = false) => {
      setPreferStaged(staged);
      setSelectedPath(path);
      // Clear "open file" mode when switching to diff view
      setOpenFilePath(null);
      setOpenFileContent(null);
      // For new untracked files, automatically show full file content
      // since there's no meaningful diff to display.
      const code = statusByPath?.get(path) ?? "";
      if (code === "??" && !staged) setOpenFilePath(path);
    },
    [statusByPath],
  );

  // Double-click opens the full diff in the editor-area tab strip
  // (VS Code SCM behaviour: single-click previews inline,
  // double-click opens the editor diff).
  const openFileDiff = useCallback(
    (path: string) => {
      onOpenDiff?.(path);
    },
    [onOpenDiff],
  );

  // Handle context menu item selection — route through CommandRegistry.
  // Await the result and refresh status so the file list
  // updates after stage/unstage/discard.
  const handleContextMenuSelect = useCallback(
    async (actionId: string) => {
      if (!contextMenu) return;
      const targetPath = contextMenu.targetPath;
      setContextMenu(null);

      // Navigation commands are signal-only in the registry; handle
      // the actual view transition here.
      if (actionId === "open.diff") {
        selectFile(targetPath);
        onOpenDiff?.(targetPath);
        return;
      }
      if (actionId === "open.file") {
        handleOpenFile(targetPath);
        return;
      }

      const result = await executeCommand(actionId, commandContext, targetPath);
      if (result.success) {
        refreshStatus();
      }
    },
    [commandContext, contextMenu, refreshStatus, selectFile, onOpenDiff, handleOpenFile],
  );

  // Wrap a staging RPC: on success refresh the status. On
  // StaleHunk error, auto-refetch and tell the user. Everything
  // else surfaces as a toast with the raw message.
  const runStagingOp = useCallback(
    async (op: () => Promise<unknown>, successToast?: string) => {
      try {
        await op();
        if (successToast) setToast({ kind: "info", text: successToast });
        refreshStatus();
      } catch (e) {
        if (isStaleHunkError(e)) {
          setToast({
            kind: "info",
            text: "File changed on disk — refreshing diff.",
          });
          refreshStatus();
          return;
        }
        setToast({
          kind: "error",
          text: e instanceof Error ? e.message : String(e),
        });
      }
    },
    [refreshStatus],
  );

  // Toast auto-dismiss (4 s) — simple enough that dragging in a
  // proper ToastManager (Pillar E.4) is out of scope here.
  useEffect(() => {
    if (!toast) return;
    const h = setTimeout(() => setToast(null), 4000);
    return () => clearTimeout(h);
  }, [toast]);

  /**
   * Route a discard request through the threshold gate.
   *
   * Small discards (≤ threshold or when the threshold is 0) go
   * straight to `git_discard_hunks` via `runStagingOp`. Large
   * discards stash the anchors in `pendingDiscard`, which renders
   * the `<ConfirmDiscardDialog />` modal; the user's Confirm
   * click then fires the same RPC.
   *
   * Centralising this here — rather than duplicating the check at
   * every call site — keeps hunk / line / whole-file discard
   * paths in sync when the threshold semantics change.
   */
  const requestDiscard = useCallback(
    (anchors: HunkAnchor[], successToast: string) => {
      if (anchors.length === 0) return;
      const lineCount = countDiscardedLines(anchors);
      if (!shouldConfirmDiscard(lineCount, settings.discardConfirmThreshold)) {
        void runStagingOp(
          () => rpc.gitDiscardHunks(repo.repo_id, anchors),
          successToast,
        );
        return;
      }
      // Distinct, stable-order file list for the modal's summary.
      const files: string[] = [];
      const seen = new Set<string>();
      for (const a of anchors) {
        if (!seen.has(a.path)) {
          seen.add(a.path);
          files.push(a.path);
        }
      }
      setPendingDiscard({ anchors, files, lineCount, successToast });
    },
    [repo.repo_id, runStagingOp, settings.discardConfirmThreshold],
  );

  const confirmPendingDiscard = useCallback(() => {
    const pending = pendingDiscard;
    if (!pending) return;
    setPendingDiscard(null);
    void runStagingOp(
      () => rpc.gitDiscardHunks(repo.repo_id, pending.anchors),
      pending.successToast,
    );
  }, [pendingDiscard, repo.repo_id, runStagingOp]);

  const cancelPendingDiscard = useCallback(() => {
    setPendingDiscard(null);
  }, []);

  // Hunk operations use repo.repo_id for all RPC calls, making them
  // transport-agnostic: the RpcRouter dispatches ssh:// prefixed IDs
  // to the remote agent automatically.
  const onStageHunk = useCallback(
    ({ hunk }: { hunk: Parameters<Parameters<typeof InlinePatchDiff>[0]["onStageHunk"]>[0]["hunk"] }) => {
      const a: HunkAnchor = hunkToAnchor(hunk);
      void runStagingOp(
        () => rpc.gitStageHunks(repo.repo_id, [a]),
        "Staged hunk",
      );
    },
    [repo.repo_id, runStagingOp],
  );

  const onUnstageHunk = useCallback(
    ({ hunk }: { hunk: Parameters<Parameters<typeof InlinePatchDiff>[0]["onStageHunk"]>[0]["hunk"] }) => {
      const a: HunkAnchor = hunkToAnchor(hunk);
      void runStagingOp(
        () => rpc.gitUnstageHunks(repo.repo_id, [a]),
        "Unstaged hunk",
      );
    },
    [repo.repo_id, runStagingOp],
  );

  const onDiscardHunk = useCallback(
    ({ hunk }: { hunk: Parameters<Parameters<typeof InlinePatchDiff>[0]["onStageHunk"]>[0]["hunk"] }) => {
      const a: HunkAnchor = hunkToAnchor(hunk);
      requestDiscard([a], "Discarded hunk");
    },
    [requestDiscard],
  );

  const onDiscardLine = useCallback(
    ({
      hunk,
      side,
      absoluteLine,
    }: {
      hunk: Parameters<Parameters<typeof InlinePatchDiff>[0]["onStageHunk"]>[0]["hunk"];
      side: "add" | "del";
      absoluteLine: number;
    }) => {
      const anchor = lineToDiscardAnchor(hunk, side, absoluteLine);
      if (!anchor) {
        setToast({ kind: "error", text: "Line not found in hunk body." });
        return;
      }
      requestDiscard([anchor], "Discarded line");
    },
    [requestDiscard],
  );

  // Whole-file actions use Git paths; pointer/binary contents are not text
  // hunks. Inline text selections keep their separate anchor validation.
  const onToggleFile = useCallback(
    async (path: string, intent: "stage" | "unstage") => {
      if (togglingPaths.has(path)) return;
      setTogglingPaths((prev) => {
        const next = new Set(prev);
        next.add(path);
        return next;
      });
      try {
        await runStagingOp(
          () => intent === "stage"
            ? rpc.gitAddPaths(repo.repo_id, [path])
            : rpc.gitResetPaths(repo.repo_id, [path]),
          intent === "stage" ? "Staged file" : "Unstaged file",
        );
      } finally {
        setTogglingPaths((prev) => {
          const next = new Set(prev);
          next.delete(path);
          return next;
        });
      }
    },
    [togglingPaths, runStagingOp, repo.repo_id],
  );

  // --- Multi-select + Batch operations ---

  /** Handle file selection with modifier key support for multi-select. */
  const handleFileSelect = useCallback(
    (path: string, e: React.MouseEvent, zone: "working" | "staged") => {
      if (e.metaKey || e.ctrlKey) {
        // Toggle individual file in multi-selection
        setMultiSelected((prev) => {
          const next = new Set(prev);
          if (next.has(path)) next.delete(path);
          else next.add(path);
          return next;
        });
      } else if (e.shiftKey && lastClickedRef.current && entries) {
        // Range select from last clicked to current
        const paths = entries.filter(en => fileStates[en.path] !== (zone === "staged" ? "empty" : "full")).map(en => en.path);
        const lastIdx = paths.indexOf(lastClickedRef.current);
        const curIdx = paths.indexOf(path);
        if (lastIdx !== -1 && curIdx !== -1) {
          const [start, end] = lastIdx < curIdx ? [lastIdx, curIdx] : [curIdx, lastIdx];
          const range = new Set(paths.slice(start, end + 1));
          setMultiSelected(range);
        }
      } else {
        setMultiSelected(new Set());
        selectFile(path, zone === "staged");
      }
      lastClickedRef.current = path;
    },
    [entries, fileStates, selectFile],
  );

  const clearMultiSelect = useCallback(() => {
    setMultiSelected(new Set());
  }, []);

  /** Batch stage all multi-selected files. */
  const batchStage = useCallback(async () => {
    if (multiSelected.size === 0) return;
    setBatchBusy(true);
    try {
      await rpc.gitAddPaths(repo.repo_id, [...multiSelected]);
      refreshStatus();
      setMultiSelected(new Set());
    } catch (e) {
      setToast({ kind: "error", text: e instanceof Error ? e.message : String(e) });
    } finally {
      setBatchBusy(false);
    }
  }, [multiSelected, repo.repo_id, refreshStatus]);

  /** Batch unstage all multi-selected files. */
  const batchUnstage = useCallback(async () => {
    if (multiSelected.size === 0) return;
    setBatchBusy(true);
    try {
      await rpc.gitResetPaths(repo.repo_id, [...multiSelected]);
      refreshStatus();
      setMultiSelected(new Set());
    } catch (e) {
      setToast({ kind: "error", text: e instanceof Error ? e.message : String(e) });
    } finally {
      setBatchBusy(false);
    }
  }, [multiSelected, repo.repo_id, refreshStatus]);

  /** Batch discard all multi-selected files. */
  const batchDiscard = useCallback(async () => {
    if (multiSelected.size === 0 || !fileTransfers.restore) return;
    setBatchBusy(true);
    try {
      if ((await fileTransfers.restore([...multiSelected])) === null) return;
      refreshStatus();
      setMultiSelected(new Set());
    } catch (e) {
      setToast({ kind: "error", text: e instanceof Error ? e.message : String(e) });
    } finally {
      setBatchBusy(false);
    }
  }, [multiSelected, fileTransfers, refreshStatus]);

  // Keyboard shortcuts for batch operations
  useEffect(() => {
    if (multiSelected.size < 2 || batchBusy || mode !== "zones") return;
    const handler = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.isComposing || e.repeat || e.altKey || e.ctrlKey || e.metaKey ||
          (e.target instanceof HTMLElement && (e.target.isContentEditable ||
            e.target.closest('input, textarea, select, [role="textbox"], [role="dialog"], [role="alertdialog"]')))) return;
      if (e.key === "Escape") {
        clearMultiSelect();
        e.preventDefault();
      } else if (e.key === "s" && !e.metaKey && !e.ctrlKey) {
        void batchStage();
        e.preventDefault();
      } else if (e.key === "u" && !e.metaKey && !e.ctrlKey) {
        void batchUnstage();
        e.preventDefault();
      } else if (e.key === "Delete" || e.key === "Backspace") {
        void batchDiscard();
        e.preventDefault();
      }
    };
    window.addEventListener("keydown", handler);
    return () => window.removeEventListener("keydown", handler);
  }, [multiSelected.size, batchBusy, mode, clearMultiSelect, batchStage, batchUnstage, batchDiscard]);

  // Summary counts at the top — mirrors the VS Code SCM view.
  const summary = useMemo(() => {
    const s = { modified: 0, added: 0, deleted: 0, untracked: 0, renamed: 0, other: 0 };
    for (const e of entries ?? []) {
      const code = e.code.trim();
      if (code === "??") s.untracked++;
      else if (code[0] === "M" || code[1] === "M") s.modified++;
      else if (code[0] === "A") s.added++;
      else if (code[0] === "D" || code[1] === "D") s.deleted++;
      else if (code[0] === "R") s.renamed++;
      else s.other++;
    }
    return s;
  }, [entries]);

  const fileListScrollRef = useRef<HTMLDivElement | null>(null);
  const sessionScrollRef = useSessionScroll("changes");

  // Callback ref that merges the local fileListScrollRef (used by FlatList virtualizer)
  // with the sessionScrollRef (used for scroll position persistence).
  const mergedFileListRef = useCallback(
    (node: HTMLDivElement | null) => {
      fileListScrollRef.current = node;
      // Assign to the session scroll ref (MutableRefObject)
      (sessionScrollRef as React.MutableRefObject<HTMLDivElement | null>).current = node;
    },
    [sessionScrollRef],
  );

  const onSplitResize = useCallback((size: number) => {
    if (size >= 12 && size <= 80) {
      localStorage.setItem(LS_CHANGES_SPLIT, String(size));
    }
  }, []);

  const onCommitSuccess = useCallback(
    (sha: string) => {
      refreshStatus();
      onCommit?.(sha);
    },
    [refreshStatus, onCommit],
  );

  return (
    <div className="flex h-full min-h-0 flex-col">
      <ViewToolbar
        title="Changes"
        icon={GitPullRequestArrow}
        actions={toolbarActions}
        onAction={handleToolbarAction}
        trailing={
          <div className="flex items-center gap-2">
            {hasStaged && <ContextActions task="staged" label="Ask about staged changes" source={async () => {
              const { patch } = await rpc.gitDiffCachedPatch(repo.repo_id, { native_session_id: repo.native_session_id ?? undefined });
              if (!patch) throw new Error("No staged patch available");
              return { label: "Staged changes", text: patch };
            }} />}
            <ToggleGroup
              type="single"
              value={mode}
              onValueChange={(value) => {
                if (value) { clearMultiSelect(); setMode(value as typeof mode); }
              }}
              aria-label="View mode"
              className="gap-0 overflow-hidden rounded border border-border"
            >
              <ToggleGroupItem
                value={"zones"}
                className="h-6 min-w-0 gap-1 rounded-none px-2 text-[11px]"
                aria-label={"Zones" + " view"}
              >
                {<Layers size={11} />}Zones
              </ToggleGroupItem>
              <ToggleGroupItem
                value={"list"}
                className="h-6 min-w-0 gap-1 rounded-none px-2 text-[11px]"
                aria-label={"List" + " view"}
              >
                {<List size={11} />}List
              </ToggleGroupItem>
              <ToggleGroupItem
                value={"tree"}
                className="h-6 min-w-0 gap-1 rounded-none px-2 text-[11px]"
                aria-label={"Tree" + " view"}
              >
                {<FolderTree size={11} />}Tree
              </ToggleGroupItem>
            </ToggleGroup>
            <Button
              variant="ghost"
              size="compact"
              type="button"
              className="text-muted-foreground hover:text-foreground"
              onClick={refreshStatus}
              aria-label="Refresh"
              title="Refresh"
            >
              <RefreshCw size={11} />
            </Button>
          </div>
        }
      >
        <div className="flex flex-wrap items-center gap-3 text-[11px] text-muted-foreground">
          {entries ? (
            <span>
              <strong className="text-foreground">{entries.length}</strong>{" "}
              change
              {entries.length === 1 ? "" : "s"}
            </span>
          ) : (
            <span>…</span>
          )}
          {entries && entries.length > 0 && (
            <span className="flex items-center gap-2">
              {summary.modified > 0 && (
                <span className="text-warning">
                  {summary.modified} modified
                </span>
              )}
              {summary.added > 0 && (
                <span className="text-success">{summary.added} added</span>
              )}
              {summary.untracked > 0 && (
                <span className="text-muted-foreground">
                  {summary.untracked} untracked
                </span>
              )}
              {summary.deleted > 0 && (
                <span className="text-destructive">
                  {summary.deleted} deleted
                </span>
              )}
              {summary.renamed > 0 && (
                <span className="text-primary">{summary.renamed} renamed</span>
              )}
            </span>
          )}
        </div>
      </ViewToolbar>

      <div className="min-h-0 flex-1">
        <PanelGroup direction="horizontal" className="h-full">
          <Panel
            defaultSize={loadSplit()}
            minSize={16}
            maxSize={80}
            onResize={onSplitResize}
            className="flex min-h-0 flex-col"
          >
            {/* Batch action bar — appears when 2+ files are multi-selected */}
            <BatchActionBar
              count={multiSelected.size}
              onStage={batchStage}
              onUnstage={batchUnstage}
              onDiscard={fileTransfers.restore ? batchDiscard : undefined}
              onClear={clearMultiSelect}
              busy={batchBusy}
            />
            <div ref={mergedFileListRef} className="min-h-0 flex-1 overflow-auto">
              {loading && (
                <div className="flex items-center gap-2 p-3 text-xs text-muted-foreground">
                  <Loader2 size={12} className="animate-spin" /> Running git
                  status…
                </div>
              )}
              {snapshot?.hasConflicts && (
                <div role="alert" className="p-3 text-xs text-warning">Resolve merge conflicts before committing.</div>
              )}
              {error && (
                <div role="alert" className="m-3 break-words rounded border border-destructive/40 bg-destructive/10 p-3 text-xs text-destructive">
                  {error}
                </div>
              )}
              {!loading && !error && entries && entries.length === 0 && (
                <div className="p-4 text-center text-xs text-muted-foreground">
                  Working tree is clean
                </div>
              )}
              {!loading && entries && entries.length > 0 && mode === "zones" && (
                <StagingZones
                  entries={entries}
                  fileStates={fileStates}
                  selectedPath={selectedPath}
                  stagedOnly={stagedOnly}
                  multiSelected={multiSelected}
                  togglingPaths={togglingPaths}
                  onSelect={handleFileSelect}
                  onDoubleClick={openFileDiff}
                  onToggleFile={onToggleFile}
                  onDiscardFile={fileTransfers.restore ? handleDiscardFileByPath : undefined}
                  onOpenFile={handleOpenFile}
                  onContextMenu={handleFileContextMenu}
                />
              )}
              {!loading && entries && entries.length > 0 && mode === "list" && (
                <FlatList
                  entries={entries}
                  selectedPath={selectedPath}
                  activeDiffPath={activeDiffPath ?? null}
                  fileStates={fileStates}
                  togglingPaths={togglingPaths}
                  onSelect={selectFile}
                  onDoubleClick={openFileDiff}
                  onToggleFile={onToggleFile}
                  onDiscardFileByPath={fileTransfers.restore ? handleDiscardFileByPath : undefined}
                  onOpenFile={handleOpenFile}
                  onContextMenu={handleFileContextMenu}
                  scrollRef={fileListScrollRef}
                />
              )}
              {!loading && entries && entries.length > 0 && mode === "tree" && (
                <ChangesTree
                  entries={entries}
                  selectedPath={selectedPath}
                  fileStates={fileStates}
                  onSelect={selectFile}
                  onDoubleClick={openFileDiff}
                  onContextMenu={handleFileContextMenu}
                />
              )}
            </div>
            <CommitComposer
              repo={repo}
              stagedCount={stagedPaths.length}
              wholeFiles={wholeFiles}
              partialNotebook={partialNotebook}
              blocked={!!error || !!snapshot?.hasConflicts || batchBusy || togglingPaths.size > 0}
              onTracked={refreshStatus}
              onCommitSuccess={onCommitSuccess}
            />
          </Panel>
          <ResizableHandle aria-label="Resize changes preview" />
          <Panel minSize={20} className="min-h-0 min-w-0">
            {openFilePath ? (
              <FileContentPane
                path={openFilePath}
                content={openFileContent}
                loading={openFileLoading}
                error={openFileError}
                waiting={!repo.native_session_id}
                onClose={() => { setOpenFilePath(null); setOpenFileContent(null); }}
              />
            ) : (
              <PatchPane
                repoId={repo.repo_id}
                selectedPath={selectedPath}
                patch={patch}
                loading={patchLoading}
                error={patchError}
                onSelectSide={selectedPath && selectedState === "partial" ? staged => selectFile(selectedPath, staged) : undefined}
                stagedOnly={stagedOnly}
                onStageHunk={onStageHunk}
                onUnstageHunk={onUnstageHunk}
                onDiscardHunk={onDiscardHunk}
                onDiscardLine={stagedOnly ? undefined : onDiscardLine}
                onStageFile={path => onToggleFile(path, "stage")}
                onUnstageFile={path => onToggleFile(path, "unstage")}
                onDiscardFile={fileTransfers.restore && selectedPath && !stagedOnly ? handleDiscardFileByPath : undefined}
                toast={toast}
                onDismissToast={() => setToast(null)}
              />
            )}
          </Panel>
        </PanelGroup>
      </div>
      {pendingDiscard && (
        <ConfirmDiscardDialog
          files={pendingDiscard.files}
          lineCount={pendingDiscard.lineCount}
          threshold={settings.discardConfirmThreshold}
          onConfirm={confirmPendingDiscard}
          onCancel={cancelPendingDiscard}
        />
      )}
      {contextMenu && (
        <ContextMenu
          items={fileContextMenuItems}
          position={contextMenu.position}
          onSelect={handleContextMenuSelect}
          onClose={() => setContextMenu(null)}
        />
      )}
    </div>
  );
}

const FILE_ROW_HEIGHT = 28;

function FlatList({
  entries,
  selectedPath,
  activeDiffPath,
  fileStates,
  togglingPaths,
  onSelect,
  onDoubleClick,
  onToggleFile,
  onDiscardFileByPath,
  onOpenFile,
  onContextMenu,
  scrollRef,
}: {
  entries: StatusEntry[];
  selectedPath: string | null;
  activeDiffPath: string | null;
  fileStates: Record<string, TriStateValue>;
  togglingPaths: Set<string>;
  onSelect: (path: string) => void;
  onDoubleClick: (path: string) => void;
  onToggleFile: (path: string, intent: "stage" | "unstage") => void;
  onDiscardFileByPath?: (path: string) => void;
  onOpenFile?: (path: string) => void;
  onContextMenu: (e: React.MouseEvent, path: string) => void;
  scrollRef: React.RefObject<HTMLDivElement | null>;
}) {
  const virtualizer = useVirtualizer({
    count: entries.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => FILE_ROW_HEIGHT,
    overscan: 8,
  });

  return (
    <ul role="listbox" aria-label="Changed files" className="relative" style={{ height: virtualizer.getTotalSize() }}>
      {virtualizer.getVirtualItems().map((virtualItem) => {
        const e = entries[virtualItem.index];
        const meta = labelFor(e.code);
        const isSelected = selectedPath === e.path;
        const isActiveDiff = activeDiffPath === e.path;
        const state = fileStates[e.path] ?? "empty";
        const toggling = togglingPaths.has(e.path);
        return (
          <li
            key={e.path}
            role="option"
            aria-selected={isSelected}
            style={{
              position: "absolute",
              top: 0,
              left: 0,
              width: "100%",
              height: FILE_ROW_HEIGHT,
              transform: `translateY(${virtualItem.start}px)`,
            }}
          >
            <div
              onClick={() => onSelect(e.path)}
              onDoubleClick={() => onDoubleClick(e.path)}
              onContextMenu={(ev) => onContextMenu(ev, e.path)}
              className={clsx(
                "group/row flex h-full w-full items-center gap-2 px-3 text-left text-[12.5px] transition cursor-pointer",
                isSelected
                  ? "bg-primary/20 text-foreground"
                  : isActiveDiff
                    ? "bg-accent text-foreground"
                    : "text-foreground hover:bg-accent",
              )}
              title={`${e.code} ${e.path}`}
            >
              {/* Read-only staging state indicator */}
              <span
                className={clsx(
                  "inline-flex h-[14px] w-[14px] shrink-0 items-center justify-center rounded-[2px] border",
                  state === "empty"
                    ? "border-border bg-transparent"
                    : "border-primary bg-primary",
                )}
                aria-label={
                  state === "full"
                    ? "Fully staged"
                    : state === "partial"
                      ? "Partially staged"
                      : "Not staged"
                }
              >
                {state === "full" && (
                  <svg width="10" height="10" viewBox="0 0 10 10" fill="none" aria-hidden="true" className="text-foreground">
                    <path d="M1.5 5.2 L4 7.7 L8.5 2.8" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round" />
                  </svg>
                )}
                {state === "partial" && (
                  <svg width="10" height="10" viewBox="0 0 10 10" fill="none" aria-hidden="true" className="text-foreground">
                    <path d="M2 5 L8 5" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" />
                  </svg>
                )}
              </span>
              <span className={clsx("w-4 shrink-0 text-center font-mono text-[11px]", meta.cls)}>
                {codeBadge(e.code)}
              </span>
              <span className="min-w-0 flex-1 truncate font-mono">
                {e.path.split("/").pop()}
              </span>
              <span className="shrink-0 text-[10px] text-muted-foreground group-hover/row:hidden">
                {e.path.includes("/") && e.path.slice(0, e.path.lastIndexOf("/"))}
              </span>
              {/* Per-file action buttons — visible on hover */}
              <span className="hidden shrink-0 items-center gap-0.5 group-hover/row:flex">
                {state !== "full" && (
                  <Button
                    variant="ghost"
                    size="compact"
                    type="button"
                    title={`Stage ${e.path}`}
                    aria-label={`Stage ${e.path}`}
                    disabled={toggling}
                    onClick={(ev) => { ev.stopPropagation(); onToggleFile(e.path, "stage"); }}
                    className="flex h-5 w-5 items-center justify-center rounded text-muted-foreground hover:bg-primary/20 hover:text-success disabled:opacity-50 disabled:cursor-not-allowed transition"
                  >
                    <Plus size={13} />
                  </Button>
                )}
                {state !== "empty" && (
                  <Button
                    variant="ghost"
                    size="compact"
                    type="button"
                    title={`Unstage ${e.path}`}
                    aria-label={`Unstage ${e.path}`}
                    disabled={toggling}
                    onClick={(ev) => { ev.stopPropagation(); onToggleFile(e.path, "unstage"); }}
                    className="flex h-5 w-5 items-center justify-center rounded text-muted-foreground hover:bg-primary/20 hover:text-warning disabled:opacity-50 disabled:cursor-not-allowed transition"
                  >
                    <Minus size={13} />
                  </Button>
                )}
                <Button
                  variant="ghost"
                  size="compact"
                  type="button"
                  title={`Discard changes in ${e.path}`}
                  aria-label={`Discard changes in ${e.path}`}
                  disabled={toggling || !onDiscardFileByPath}
                  onClick={(ev) => { ev.stopPropagation(); onDiscardFileByPath?.(e.path); }}
                  className="flex h-5 w-5 items-center justify-center rounded text-muted-foreground hover:bg-destructive/20 hover:text-destructive disabled:opacity-50 disabled:cursor-not-allowed transition"
                >
                  <Undo2 size={13} />
                </Button>
                {onOpenFile && (
                  <Button
                    variant="ghost"
                    size="compact"
                    type="button"
                    title={`Open file ${e.path}`}
                    aria-label={`Open file ${e.path}`}
                    onClick={(ev) => { ev.stopPropagation(); onOpenFile(e.path); }}
                    className="flex h-5 w-5 items-center justify-center rounded text-muted-foreground hover:bg-primary/20 hover:text-primary transition"
                  >
                    <FileText size={13} />
                  </Button>
                )}
              </span>
            </div>
          </li>
        );
      })}
    </ul>
  );
}

/**
 * Tree view of pending changes. Uses `@pierre/trees` with:
 *   - `gitStatus` prop so the library renders the native A/M/D
 *     decoration on each row
 *   - `renderRowDecoration` to append an explicit single-letter
 *     status badge plus a tri-state staging glyph at the right
 *     edge. Status stays legible independent of colour
 *     (accessibility); the glyph mirrors the list-view checkbox.
 *   - `initialExpansion: "open"` so every affected directory is
 *     pre-expanded. In a changes view the user always wants to see
 *     the files, not hunt through collapsed folders.
 *
 * Note: `@pierre/trees` accepts only `{text, title}` / `{icon,
 * title}` decorations — no custom JSX. The tri-state glyph is
 * therefore informational in tree mode; interactive toggling lives
 * in the list view. This is a deliberate compromise, documented so
 * future refactors don't re-try an overlay approach against a
 * shadow DOM.
 *
 * Selection is one-way from the tree to the patch pane: clicking
 * a file populates the right pane.
 */
function ChangesTree({
  entries,
  selectedPath,
  fileStates,
  onSelect,
  onDoubleClick,
  onContextMenu,
}: {
  entries: StatusEntry[];
  selectedPath: string | null;
  fileStates: Record<string, TriStateValue>;
  onSelect: (path: string) => void;
  onDoubleClick: (path: string) => void;
  onContextMenu: (e: React.MouseEvent, path: string) => void;
}) {
  const paths = useMemo(() => entries.map((e) => e.path).sort(), [entries]);
  const byPath = useMemo(() => {
    const m = new Map<string, StatusEntry>();
    for (const e of entries) m.set(e.path, e);
    return m;
  }, [entries]);

  const { model } = useFileTree({
    paths,
    initialExpansion: "open",
    dragAndDrop: false,
    renaming: false,
    icons: { set: "complete", colored: true },
    renderRowDecoration: ({ item }) => {
      if (item.kind === "directory") return null;
      const status = byPath.get(item.path);
      if (!status) return null;
      const meta = labelFor(status.code);
      const glyph = triStateGlyph(fileStates[item.path] ?? "empty");
      return {
        text: `${glyph} ${codeBadge(status.code)}`,
        title: `${status.code} ${meta.label} — ${fileStates[item.path] ?? "empty"}`,
      };
    },
  });

  // Keep paths + status fresh when the underlying list changes.
  useEffect(() => {
    model.resetPaths(paths);
  }, [model, paths]);

  useEffect(() => {
    const status: GitStatusEntry[] = entries.map((e) => ({
      path: e.path,
      status: toTreesStatus(e.code),
    }));
    model.setGitStatus(status);
  }, [model, entries]);

  // Selection → populate patch pane.
  const selection = useFileTreeSelection(model);
  const lastOpened = useRef<string | null>(null);
  useEffect(() => {
    const first = selection[0];
    if (!first || first === lastOpened.current) return;
    if (!byPath.has(first)) return;
    lastOpened.current = first;
    onSelect(first);
  }, [selection, byPath, onSelect]);

  // Highlight the active file by focusing it in the tree.
  useEffect(() => {
    if (!selectedPath) return;
    try {
      model.focusPath(selectedPath);
    } catch {
      // Path not present in the model (just toggled mode); harmless.
    }
  }, [model, selectedPath]);

  const effective = useEffectiveTheme();
  const themeStyles = useMemo(() => repositoryTreeTheme(effective), [effective]);

  // Double-click on the tree opens the full editor diff for the
  // currently selected file (VS Code SCM behaviour).
  const handleDoubleClick = useCallback(() => {
    const first = selection[0];
    if (first && byPath.has(first)) {
      onDoubleClick(first);
    }
  }, [selection, byPath, onDoubleClick]);

  // Right-click on the tree opens the context menu for the
  // currently selected file.
  const handleTreeContextMenu = useCallback(
    (e: React.MouseEvent) => {
      const first = selection[0];
      if (first && byPath.has(first)) {
        onContextMenu(e, first);
      }
    },
    [selection, byPath, onContextMenu],
  );

  return (
    <div onContextMenu={handleTreeContextMenu} className="block h-full">
      <PierreFileTree
        model={model}
        className="block h-full"
        style={themeStyles}
        onDoubleClick={handleDoubleClick}
      />
    </div>
  );
}

interface PatchPaneProps {
  repoId: string;
  selectedPath: string | null;
  patch: string | null;
  loading: boolean;
  error: string | null;
  onSelectSide?: (staged: boolean) => void;
  stagedOnly: boolean;
  onStageHunk: Parameters<typeof InlinePatchDiff>[0]["onStageHunk"];
  onUnstageHunk: Parameters<typeof InlinePatchDiff>[0]["onUnstageHunk"];
  onDiscardHunk: Parameters<typeof InlinePatchDiff>[0]["onDiscardHunk"];
  onDiscardLine: Parameters<typeof InlinePatchDiff>[0]["onDiscardLine"];
  onStageFile: Parameters<typeof InlinePatchDiff>[0]["onStageFile"];
  onUnstageFile: Parameters<typeof InlinePatchDiff>[0]["onUnstageFile"];
  onDiscardFile: Parameters<typeof InlinePatchDiff>[0]["onDiscardFile"];
  toast: { kind: "info" | "error"; text: string } | null;
  onDismissToast: () => void;
}

/**
 * Full file content pane — replaces the diff view when the user clicks
 * "Open File" on a file row. Shows the raw file content with line numbers.
 */
function FileContentPane({
  path,
  content,
  loading,
  error,
  waiting,
  onClose,
}: {
  path: string;
  content: string | null;
  loading: boolean;
  error: string | null;
  waiting: boolean;
  onClose: () => void;
}) {
  const lines = useMemo(() => content?.split("\n") ?? [], [content]);

  return (
    <div className="relative flex h-full min-h-0 flex-col bg-background">
      <div className="flex shrink-0 items-center gap-2 border-b border-border bg-card px-3 py-1.5 text-[11px] text-muted-foreground">
        <FileText size={12} className="text-primary" />
        <span className="font-mono text-foreground truncate">{path}</span>
        <span className="ml-auto text-[10px] text-muted-foreground">
          {content != null && `${lines.length} lines`}
        </span>
        <Button
          variant="ghost"
          size="compact"
          type="button"
          onClick={onClose}
          className="ml-2 rounded px-1.5 py-0.5 text-[10px] text-muted-foreground hover:bg-accent hover:text-foreground transition"
          title="Close file view and return to diff"
          aria-label="Close file view and return to diff"
        >
          ✕
        </Button>
      </div>
      <div className="min-h-0 flex-1 overflow-auto">
        {waiting && (
          <p role="status" className="p-4 text-xs text-muted-foreground">
            Waiting for repository recovery…
          </p>
        )}
        {!waiting && loading && (
          <div className="flex h-full items-center justify-center gap-2 text-sm text-muted-foreground">
            <Loader2 size={14} className="animate-spin" /> Loading file…
          </div>
        )}
        {!waiting && !loading && error && (
          <p role="alert" className="m-4 text-xs text-destructive">
            {error}
          </p>
        )}
        {!waiting && !loading && !error && content == null && (
          <div className="flex h-full items-center justify-center text-sm text-muted-foreground">
            Unable to read file content (binary or missing).
          </div>
        )}
        {!waiting && !loading && !error && content != null && (
          <pre className="p-0 m-0 text-[12px] leading-[1.6] font-mono">
            <table className="w-full border-collapse">
              <tbody>
                {lines.map((line, i) => (
                  <tr key={i} className="hover:bg-accent/50">
                    <td className="select-none px-3 py-0 text-right text-[11px] text-muted-foreground/60 w-[1%] whitespace-nowrap align-top">
                      {i + 1}
                    </td>
                    <td className="px-3 py-0 whitespace-pre-wrap break-all text-foreground">
                      {line || "\u00A0"}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </pre>
        )}
      </div>
    </div>
  );
}

function PatchPane({
  repoId,
  selectedPath,
  patch,
  loading,
  error,
  onSelectSide,
  stagedOnly,
  onStageHunk,
  onUnstageHunk,
  onDiscardHunk,
  onDiscardLine,
  onStageFile,
  onUnstageFile,
  onDiscardFile,
  toast,
  onDismissToast,
}: PatchPaneProps) {
  const range = useRef<SelectedLineRange | null>(null);
  const selectLines = useCallback((lines: SelectedLineRange | null) => { range.current = lines; }, []);
  useEffect(() => { range.current = null; }, [selectedPath, stagedOnly, patch]);
  return (
    <div className="relative flex h-full min-h-0 flex-col bg-background">
      <div className="flex shrink-0 items-center gap-2 border-b border-border bg-card px-3 py-1.5 text-[11px] text-muted-foreground">
        <span className="min-w-0 flex-1 truncate font-mono text-foreground" title={selectedPath ?? undefined}>
          {selectedPath ?? "No file selected"}
        </span>
        {selectedPath && patch && !loading && !error && <ContextActions task="diff"
          source={() => diffSnapshot(selectedPath, patch, stagedOnly ? "Staged" : "Unstaged", range.current)}
          prepare={() => rememberSelection(repoId, {
          diff: { path: selectedPath, comparison: stagedOnly ? "staged" : "unstaged",
            start: range.current?.start, end: range.current?.end, side: range.current?.side, endSide: range.current?.endSide },
        })} />}
        {onSelectSide ? (
          <ToggleGroup type="single" aria-label="Diff side" value={stagedOnly ? "staged" : "working"}
            onValueChange={value => { if (value) onSelectSide(value === "staged"); }}>
            <ToggleGroupItem value="working" className="h-7 px-2 text-xs">Unstaged</ToggleGroupItem>
            <ToggleGroupItem value="staged" className="h-7 px-2 text-xs">Staged</ToggleGroupItem>
          </ToggleGroup>
        ) : selectedPath && <span>{stagedOnly ? "Index vs HEAD" : "Working tree vs Index"}</span>}
      </div>
      <div className="min-h-0 flex-1 overflow-auto">
        {!selectedPath && (
          <div className="flex h-full flex-col items-center justify-center gap-2 text-sm text-muted-foreground">
            <FileText size={18} />
            <div>Select a file to review its changes.</div>
          </div>
        )}
        {selectedPath && loading && (
          <div className="flex h-full items-center justify-center gap-2 text-sm text-muted-foreground">
            <Loader2 size={14} className="animate-spin" /> Loading diff…
          </div>
        )}
        {selectedPath && error && (
          <div className="m-4 rounded border border-destructive/40 bg-destructive/10 p-3 text-xs text-destructive">
            {error}
          </div>
        )}
        {selectedPath && !loading && !error && patch != null && patch.trim().length === 0 && (
            <div className="flex h-full items-center justify-center text-sm text-muted-foreground">
              No changes for this file.
            </div>
          )}
        {selectedPath && !loading && !error && patch != null && patch.trim().length > 0 && (
          <InlinePatchDiff
            onLineSelected={selectLines}
            patch={patch}
            staged={stagedOnly}
            onStageHunk={onStageHunk}
            onUnstageHunk={onUnstageHunk}
            onDiscardHunk={onDiscardHunk}
            onDiscardLine={stagedOnly ? undefined : onDiscardLine}
            onStageFile={onStageFile}
            onUnstageFile={onUnstageFile}
            onDiscardFile={onDiscardFile}
            emptyState="No hunks — this file may be binary."
          />
        )}
      </div>
      {toast && (
        <Button
          variant="ghost"
          size="compact"
          type="button"
          onClick={onDismissToast}
          className={clsx(
            "absolute bottom-3 left-1/2 -translate-x-1/2 rounded border px-3 py-1.5 text-xs shadow-lg transition",
            toast.kind === "error"
              ? "border-destructive/40 bg-destructive/10 text-destructive"
              : "border-border bg-card text-foreground",
          )}
        >
          <span className="mr-2 inline-flex items-center gap-1">
            {toast.kind === "error" && <AlertTriangle size={11} />}
            {toast.text}
          </span>
          <span className="text-muted-foreground">dismiss</span>
        </Button>
      )}
    </div>
  );
}

// Mirrors the helper in `components/FileTree.tsx`. We duplicate a
// minimal version here to avoid a cross-component import cycle;
// eventually this should graduate into a `lib/treeTheme.ts`.
// Consumers of this view need the underlying status entries to
// decorate the tree with git signals. Expose a parallel hook so we
// only pay for one `git_status_porcelain` round-trip per repo.
export function useGitStatusMap(repoId: string, enabled = true) {
  const [map, setMap] = useState<Record<string, string>>({});
  const [tick, setTick] = useState(0);
  // Keep a ref to the current map so the equality check below doesn't
  // need to be a dependency of the effect.
  const mapRef = useRef(map);
  mapRef.current = map;

  useEffect(() => {
    if (!enabled) return;
    let cancelled = false;
    rpc
      .gitStatus(repoId)
      .then((r) => {
        if (cancelled) return;
        const next: Record<string, string> = {};
        for (const e of r.entries) next[e.path] = e.code;
        // Skip the state update when the content hasn't changed.
        // This prevents the RepoDetail → ExplorerView → FileTree
        // re-render chain from firing on every fs/changed event
        // when the working tree is actually clean.
        const prev = mapRef.current;
        const prevKeys = Object.keys(prev);
        const nextKeys = Object.keys(next);
        if (
          prevKeys.length === nextKeys.length &&
          prevKeys.every((k) => prev[k] === next[k])
        ) {
          return;
        }
        setMap(next);
      })
      .catch(() => setMap({}));
    return () => {
      cancelled = true;
    };
  }, [repoId, enabled, tick]);
  const refresh = useCallback(() => setTick((t) => t + 1), []);
  return { map, refresh };
}
