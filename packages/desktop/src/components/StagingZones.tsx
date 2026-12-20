import { Button } from "@/components/ui/button";
/**
 * Two-zone staging layout for the Changes view.
 *
 * Splits files into "Staged for Commit" (top) and "Working Changes"
 * (bottom) sections. Supports drag-and-drop between zones to stage/unstage
 * files intuitively.
 *
 * Design principles:
 * - Staged on top (closer to the commit composer below)
 * - Plain language headers ("Working Changes" not "Worktree")
 * - Drag files between zones to stage/unstage
 * - Per-file action buttons on hover: Stage/Unstage, Discard, Open File
 * - Collapsible sections for focus
 */
import clsx from "clsx";
import {
  ArrowDown,
  ArrowUp,
  ChevronDown,
  ChevronRight,
  FileText,
  GripHorizontal,
  Minus,
  Plus,
  Undo2,
} from "lucide-react";
import { useCallback, useMemo, useState } from "react";
import { Panel, PanelGroup, PanelResizeHandle } from "react-resizable-panels";
import type { TriStateValue } from "./TriStateCheckbox";

interface StatusEntry {
  path: string;
  code: string;
}

interface StagingZonesProps {
  entries: StatusEntry[];
  fileStates: Record<string, TriStateValue>;
  selectedPath: string | null;
  stagedOnly: boolean;
  multiSelected: Set<string>;
  togglingPaths: Set<string>;
  onSelect: (path: string, e: React.MouseEvent, zone: "working" | "staged") => void;
  onDoubleClick: (path: string) => void;
  onToggleFile: (path: string, intent: "stage" | "unstage") => void;
  onDiscardFile?: (path: string) => void;
  onOpenFile?: (path: string) => void;
  onContextMenu: (e: React.MouseEvent, path: string) => void;
}

// Status code helpers
function codeBadge(code: string): string {
  const t = code.trim();
  if (t === "??") return "U";
  if (!t) return "·";
  return (t[1] && t[1] !== " " ? t[1] : t[0]) ?? "·";
}

function statusColor(code: string): string {
  const t = code.trim();
  if (t === "??") return "text-success";
  const c = t[0] !== " " ? t[0] : t[1];
  switch (c) {
    case "M": return "text-warning";
    case "A": return "text-success";
    case "D": return "text-destructive";
    case "R": return "text-primary";
    default: return "text-muted-foreground";
  }
}

function statusTooltip(code: string): string {
  const t = code.trim();
  if (t === "??") return "New untracked file. Stage it to include in your next commit.";
  switch (t[0] !== " " ? t[0] : t[1]) {
    case "M": return "Modified since last commit.";
    case "A": return "Newly added to the repository.";
    case "D": return "Deleted.";
    case "R": return "Renamed.";
    default: return "Has changes.";
  }
}

/** MIME type for drag-and-drop data transfer. */
const DND_MIME = "application/x-crab-staging";

export function StagingZones({
  entries,
  fileStates,
  selectedPath,
  stagedOnly,
  multiSelected,
  togglingPaths,
  onSelect,
  onDoubleClick,
  onToggleFile,
  onDiscardFile,
  onOpenFile,
  onContextMenu,
}: StagingZonesProps) {
  const [workingCollapsed, setWorkingCollapsed] = useState(false);
  const [stagedCollapsed, setStagedCollapsed] = useState(false);
  const [dragOverZone, setDragOverZone] = useState<"staged" | "working" | null>(null);

  // Split entries into two zones
  const { workingEntries, stagedEntries } = useMemo(() => {
    const working: StatusEntry[] = [];
    const staged: StatusEntry[] = [];
    for (const e of entries) {
      const state = fileStates[e.path] ?? "empty";
      if (state !== "empty") staged.push(e);
      if (state !== "full") working.push(e);
    }
    return { workingEntries: working, stagedEntries: staged };
  }, [entries, fileStates]);

  // --- Drag-and-drop handlers ---

  const handleDragOver = useCallback((e: React.DragEvent, zone: "staged" | "working") => {
    if (!e.dataTransfer.types.includes(DND_MIME)) return;
    e.preventDefault();
    e.dataTransfer.dropEffect = "move";
    setDragOverZone(zone);
  }, []);

  const handleDragLeave = useCallback((e: React.DragEvent) => {
    // Only clear if we're leaving the zone container itself
    const related = e.relatedTarget as HTMLElement | null;
    if (related && (e.currentTarget as HTMLElement).contains(related)) return;
    setDragOverZone(null);
  }, []);

  const handleDrop = useCallback((e: React.DragEvent, targetZone: "staged" | "working") => {
    e.preventDefault();
    setDragOverZone(null);
    const data = e.dataTransfer.getData(DND_MIME);
    if (!data) return;
    try {
      const { paths, sourceZone } = JSON.parse(data) as { paths: string[]; sourceZone: string };
      if (sourceZone === targetZone) return; // No-op: dropped in same zone
      const intent = targetZone === "staged" ? "stage" : "unstage";
      for (const path of paths) {
        onToggleFile(path, intent);
      }
    } catch {
      // Invalid data — ignore
    }
  }, [onToggleFile]);

  return (
    <PanelGroup direction="vertical" className="h-full">
      {/* Staged for Commit zone (top) */}
      <Panel defaultSize={50} minSize={10} className="flex min-h-0 flex-col">
        <ZoneSection
          title="Staged for Commit"
          subtitle={stagedEntries.length > 0 ? "Ready for your next commit" : "Drop files here to stage"}
          count={stagedEntries.length}
          collapsed={stagedCollapsed}
          onToggleCollapse={() => setStagedCollapsed((v) => !v)}
          accentColor="text-success"
          zone="staged"
          isDragOver={dragOverZone === "staged"}
          onDragOver={handleDragOver}
          onDragLeave={handleDragLeave}
          onDrop={handleDrop}
        >
          {stagedEntries.map((e) => (
            <FileRow
              key={`staged-${e.path}`}
              entry={e}
              state={fileStates[e.path] ?? "empty"}
              zone="staged"
              isSelected={stagedOnly && selectedPath === e.path}
              isMultiSelected={multiSelected.has(e.path)}
              toggling={togglingPaths.has(e.path)}
              onSelect={onSelect}
              onDoubleClick={onDoubleClick}
              onStage={() => onToggleFile(e.path, "stage")}
              onUnstage={() => onToggleFile(e.path, "unstage")}
              onDiscard={onDiscardFile ? () => onDiscardFile(e.path) : undefined}
              onOpenFile={onOpenFile ? () => onOpenFile(e.path) : undefined}
              onContextMenu={onContextMenu}
            />
          ))}
          {stagedEntries.length === 0 && (
            <div className="px-3 py-4 text-center text-[11px] text-muted-foreground italic">
              No files staged yet. Drag files here or click + to stage.
            </div>
          )}
        </ZoneSection>
      </Panel>

      {/* Resize handle between zones */}
      <PanelResizeHandle className="group flex h-5 items-center justify-center border-y border-border/50 bg-background/50">
        <div className="flex items-center gap-2">
          <ArrowDown size={10} className="text-warning" />
          <span className="text-[10px] text-muted-foreground">Unstage</span>
          <GripHorizontal size={10} className="text-muted-foreground/50 group-hover:text-muted-foreground transition" />
          <span className="text-[10px] text-muted-foreground">Stage</span>
          <ArrowUp size={10} className="text-success" />
        </div>
      </PanelResizeHandle>

      {/* Working Changes zone (bottom) */}
      <Panel defaultSize={50} minSize={10} className="flex min-h-0 flex-col">
        <ZoneSection
          title="Working Changes"
          subtitle="Unstaged edits in your working tree"
          count={workingEntries.length}
          collapsed={workingCollapsed}
          onToggleCollapse={() => setWorkingCollapsed((v) => !v)}
          accentColor="text-warning"
          zone="working"
          isDragOver={dragOverZone === "working"}
          onDragOver={handleDragOver}
          onDragLeave={handleDragLeave}
          onDrop={handleDrop}
        >
          {workingEntries.map((e) => (
            <FileRow
              key={`working-${e.path}`}
              entry={e}
              state={fileStates[e.path] ?? "empty"}
              zone="working"
              isSelected={!stagedOnly && selectedPath === e.path}
              isMultiSelected={multiSelected.has(e.path)}
              toggling={togglingPaths.has(e.path)}
              onSelect={onSelect}
              onDoubleClick={onDoubleClick}
              onStage={() => onToggleFile(e.path, "stage")}
              onUnstage={() => onToggleFile(e.path, "unstage")}
              onDiscard={onDiscardFile ? () => onDiscardFile(e.path) : undefined}
              onOpenFile={onOpenFile ? () => onOpenFile(e.path) : undefined}
              onContextMenu={onContextMenu}
            />
          ))}
          {workingEntries.length === 0 && (
            <div className="px-3 py-4 text-center text-[11px] text-muted-foreground italic">
              All changes are staged — ready to commit!
            </div>
          )}
        </ZoneSection>
      </Panel>
    </PanelGroup>
  );
}

// --- Zone Section ---

function ZoneSection({
  title,
  subtitle,
  count,
  collapsed,
  onToggleCollapse,
  accentColor,
  zone,
  isDragOver,
  onDragOver,
  onDragLeave,
  onDrop,
  children,
}: {
  title: string;
  subtitle: string;
  count: number;
  collapsed: boolean;
  onToggleCollapse: () => void;
  accentColor: string;
  zone: "staged" | "working";
  isDragOver: boolean;
  onDragOver: (e: React.DragEvent, zone: "staged" | "working") => void;
  onDragLeave: (e: React.DragEvent) => void;
  onDrop: (e: React.DragEvent, zone: "staged" | "working") => void;
  children: React.ReactNode;
}) {
  return (
    <div
      className={clsx(
        "flex min-h-0 flex-1 flex-col transition-colors",
        isDragOver && "bg-primary/5 ring-1 ring-inset ring-primary/30",
      )}
      onDragOver={(e) => onDragOver(e, zone)}
      onDragLeave={onDragLeave}
      onDrop={(e) => onDrop(e, zone)}
    >
      <Button
        variant="ghost"
        size="compact"
        type="button"
        onClick={onToggleCollapse}
        aria-expanded={!collapsed}
        className="justify-start grid shrink-0 grid-cols-[auto_minmax(0,1fr)_auto] items-center gap-x-2 gap-y-0.5 px-3 py-1.5 text-left hover:bg-accent transition"
      >
        {collapsed ? (
          <ChevronRight size={12} className="text-muted-foreground" />
        ) : (
          <ChevronDown size={12} className="text-muted-foreground" />
        )}
        <span className={clsx("min-w-0 text-[11px] font-semibold leading-4", accentColor)}>
          {title}
        </span>
        <span className="rounded-full bg-accent px-1.5 text-[10px] tabular-nums text-muted-foreground">
          {count}
        </span>
        <span className="col-span-2 col-start-2 text-[10px] leading-snug text-muted-foreground">
          {subtitle}
        </span>
      </Button>
      {!collapsed && (
        <div className="min-h-0 flex-1 overflow-auto">{children}</div>
      )}
    </div>
  );
}

// --- File Row ---

function FileRow({
  entry,
  state,
  zone,
  isSelected,
  isMultiSelected,
  toggling,
  onSelect,
  onDoubleClick,
  onStage,
  onUnstage,
  onDiscard,
  onOpenFile,
  onContextMenu,
}: {
  entry: StatusEntry;
  state: TriStateValue;
  zone: "working" | "staged";
  isSelected: boolean;
  isMultiSelected: boolean;
  toggling: boolean;
  onSelect: (path: string, e: React.MouseEvent, zone: "working" | "staged") => void;
  onDoubleClick: (path: string) => void;
  onStage: () => void;
  onUnstage: () => void;
  onDiscard?: () => void;
  onOpenFile?: () => void;
  onContextMenu: (e: React.MouseEvent, path: string) => void;
}) {
  const fileName = entry.path.split("/").pop() ?? entry.path;
  const dirPath = entry.path.includes("/")
    ? entry.path.slice(0, entry.path.lastIndexOf("/"))
    : "";

  // Partial paths can have different changes on each side, including a
  // staged deletion followed by an untracked replacement.
  const code = state !== "partial" ? entry.code : entry.code === "??"
    ? (zone === "staged" ? "D" : "??")
    : entry.code[zone === "staged" ? 0 : 1];
  const [isDragging, setIsDragging] = useState(false);

  const handleClick = useCallback(
    (e: React.MouseEvent) => {
      onSelect(entry.path, e, zone);
    },
    [entry.path, onSelect, zone],
  );

  const handleDragStart = useCallback(
    (e: React.DragEvent) => {
      const payload = JSON.stringify({ paths: [entry.path], sourceZone: zone });
      e.dataTransfer.setData(DND_MIME, payload);
      e.dataTransfer.effectAllowed = "move";
      setIsDragging(true);
    },
    [entry.path, zone],
  );

  const handleDragEnd = useCallback(() => {
    setIsDragging(false);
  }, []);

  return (
    <div
      draggable
      onDragStart={handleDragStart}
      onDragEnd={handleDragEnd}
      onClick={handleClick}
      onDoubleClick={() => onDoubleClick(entry.path)}
      onContextMenu={(e) => onContextMenu(e, entry.path)}
      className={clsx(
        "group/row flex h-7 items-center gap-2 px-3 pl-7 text-[12px] cursor-grab transition",
        isDragging && "opacity-40",
        isSelected && "bg-primary/20 text-foreground",
        isMultiSelected && !isSelected && "bg-primary/10 text-foreground",
        !isSelected && !isMultiSelected && "text-foreground hover:bg-accent",
      )}
      title={`${entry.path} — ${statusTooltip(code)}`}
    >
      {/* Status pill */}
      <span
        className={clsx(
          "inline-flex items-center gap-1 rounded-full px-1.5 py-0 text-[10px] font-medium",
          statusColor(code),
          "bg-current/10",
        )}
      >
        <span className="font-mono">{codeBadge(code)}</span>
      </span>

      <Button
        variant="ghost"
        size="compact"
        type="button"
        aria-label={`Review ${zone === "staged" ? "staged" : "unstaged"} ${entry.path}`}
        aria-pressed={isSelected || isMultiSelected}
        className="block min-w-0 flex-1 truncate p-0 text-left font-mono text-[11.5px]"
      >
        {fileName}
      </Button>
      <span className="max-w-[40%] truncate text-[10px] text-muted-foreground group-hover/row:hidden group-focus-within/row:hidden">
        {dirPath}
      </span>

      <span className="hidden shrink-0 items-center gap-0.5 group-hover/row:flex group-focus-within/row:flex">
        {zone === "working" && (
          <Button
            variant="ghost"
            size="compact"
            type="button"
            title={`Stage ${entry.path}`}
            aria-label={`Stage ${entry.path}`}
            disabled={toggling}
            onClick={(ev) => { ev.stopPropagation(); onStage(); }}
            className="flex h-5 w-5 items-center justify-center rounded text-muted-foreground hover:bg-success/20 hover:text-success disabled:opacity-50 transition"
          >
            <Plus size={12} />
          </Button>
        )}
        {zone === "staged" && (
          <Button
            variant="ghost"
            size="compact"
            type="button"
            title={`Unstage ${entry.path}`}
            aria-label={`Unstage ${entry.path}`}
            disabled={toggling}
            onClick={(ev) => { ev.stopPropagation(); onUnstage(); }}
            className="flex h-5 w-5 items-center justify-center rounded text-muted-foreground hover:bg-warning/20 hover:text-warning disabled:opacity-50 transition"
          >
            <Minus size={12} />
          </Button>
        )}
        {zone === "working" && (
          <Button
            variant="ghost"
            size="compact"
            type="button"
            title={`Discard changes in ${entry.path}`}
            aria-label={`Discard changes in ${entry.path}`}
            disabled={toggling || !onDiscard}
            onClick={(ev) => { ev.stopPropagation(); onDiscard?.(); }}
            className="flex h-5 w-5 items-center justify-center rounded text-muted-foreground hover:bg-destructive/20 hover:text-destructive disabled:opacity-50 transition"
          >
            <Undo2 size={12} />
          </Button>
        )}
        {onOpenFile && (
          <Button
            variant="ghost"
            size="compact"
            type="button"
            title={`Open file ${entry.path}`}
            aria-label={`Open file ${entry.path}`}
            onClick={(ev) => { ev.stopPropagation(); onOpenFile(); }}
            className="flex h-5 w-5 items-center justify-center rounded text-muted-foreground hover:bg-primary/20 hover:text-primary transition"
          >
            <FileText size={12} />
          </Button>
        )}
      </span>
    </div>
  );
}
