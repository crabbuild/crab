import { EditorTerminal } from "./EditorTerminal";
import { Toggle } from "@/components/ui/toggle";
import { tabVariants } from "@/components/ui/tabs";
import { ResizableHandle } from "@/components/ui/resizable";
import clsx from "clsx";
import { createContext, useCallback, useContext, useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import {
  ImperativePanelHandle,
  Panel,
  PanelGroup,
} from "react-resizable-panels";
import {
  navigationGroup,
  VIEW_GROUPS,
  VIEW_LABELS,
  type SidebarView,
} from "../lib/navigation";
import { useSetting } from "../settings";
import { ActivityBar } from "./ActivityBar";

interface Props {
  /** Only views with a contextual panel reserve space beside the main content. */
  views: Partial<Record<SidebarView, React.ReactNode>>;
  main: React.ReactNode;
  activeView: SidebarView;
  onViewChange: (view: SidebarView) => void;
  /** Views to hide from the activity bar entirely (e.g. pull-requests
   *  when no forge provider is detected for the repo). */
  hiddenViews?: SidebarView[];
  /** Badge counts to display on activity bar icons. */
  badges?: Partial<Record<SidebarView, number>>;
}

const LS_WIDTH_KEY = "crab.sidebarPct";
const LS_OPEN_KEY = "crab.sidebarOpen";

const ExplorerActions = createContext<HTMLDivElement | null>(null);

export function ExplorerToolbar({ children }: { children: React.ReactNode }) {
  const target = useContext(ExplorerActions);
  return target && createPortal(children, target);
}

/**
 * VS Code-style workspace shell:
 * - Activity bar (48 px) on the far left.
 * - Resizable sidebar (persisted width + collapsed state).
 * - Main content to the right.
 *
 * Keyboard: Cmd-B / Ctrl-B toggles sidebar visibility, matching VS
 * Code. The sidebar "collapses" by dropping to 0 % — we keep the
 * sibling panel alive so state (open files, scroll offsets) survives
 * across toggles.
 */
export function WorkspaceShell({
  views,
  main,
  activeView,
  onViewChange,
  hiddenViews = [],
  badges = {},
}: Props) {
  const lastGroupView = useRef({ files: "explorer", git: "changes" } as Record<
    "files" | "git",
    SidebarView
  >);
  const dock = useContext(EditorTerminal);
  const group = navigationGroup(activeView);
  const [explorerActions, setExplorerActions] = useState<HTMLDivElement | null>(null);
  if (group) lastGroupView.current[group] = activeView;
  const [open, setOpen] = useState<boolean>(() => {
    const saved = localStorage.getItem(LS_OPEN_KEY);
    return saved == null ? true : saved === "1";
  });

  // Remember the last non-zero sidebar width so collapse/expand
  // restores it. Defaults to 22 % which is close to VS Code's own
  // sensible default.
  const lastWidthRef = useRef<number>(
    Number(localStorage.getItem(LS_WIDTH_KEY)) || 22,
  );

  const sidebarPanelRef = useRef<ImperativePanelHandle | null>(null);

  const showActivityBar = useSetting("showActivityBar");
  const activeContent = views[activeView];
  const isFullPane = activeContent === undefined;
  const sidebarVisible = open && !isFullPane;

  // Track whether the panel collapse was triggered programmatically
  // (by a full-pane view) vs. by the user dragging it shut. We skip
  // updating `open` for programmatic collapses so the activity bar
  // indicator stays lit.
  const programmaticCollapseRef = useRef(false);

  // Persist whenever the user drags the divider. Only writes the
  // localStorage entry when the width is reasonably large — a tiny
  // sliver is almost certainly about to become "collapsed".
  const onResize = useCallback((size: number) => {
    if (size >= 8) {
      lastWidthRef.current = size;
      localStorage.setItem(LS_WIDTH_KEY, String(size));
    }
  }, []);

  useEffect(() => {
    localStorage.setItem(LS_OPEN_KEY, open ? "1" : "0");
    const panel = sidebarPanelRef.current;
    if (!panel) return;
    if (sidebarVisible) {
      panel.resize(lastWidthRef.current);
    } else {
      // Mark this collapse as programmatic so the onCollapse callback
      // doesn't flip `open` to false (which would kill the indicator).
      programmaticCollapseRef.current = true;
      panel.collapse();
    }
  }, [open, sidebarVisible]);

  // Cmd-B / Ctrl-B toggles this workspace's sidebar. The app shell owns
  // Settings navigation so it also works before any repository is open.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (
        (e.metaKey || e.ctrlKey) &&
        !e.altKey &&
        !e.shiftKey &&
        e.key === "b"
      ) {
        e.preventDefault();
        setOpen((o) => !o);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const onActivitySelect = (view: SidebarView) => {
    const selectedGroup = navigationGroup(view);
    const target = selectedGroup ? lastGroupView.current[selectedGroup] : view;
    if (target === activeView && !isFullPane) setOpen((value) => !value);
    else {
      onViewChange(target);
      setOpen(true);
    }
  };

  const groupNavigation = group && (
    <nav
      aria-label={group === "files" ? "Files" : "Git"}
      className={clsx(
        "flex shrink-0 gap-1 border-b border-border bg-card px-2 py-1",
        group === "files" ? "h-9 min-w-0 items-center overflow-x-auto" : "flex-wrap",
      )}
    >
      {VIEW_GROUPS[group]
        .filter((view) => !hiddenViews.includes(view))
        .map((view) => (
          <Toggle
            size="sm"
            key={view}
            type="button"
            pressed={activeView === view}
            onClick={() => {
              onViewChange(view);
              setOpen(true);
            }}
            className={clsx(
              tabVariants({ active: activeView === view }),
              "px-2",
            )}
          >
            {VIEW_LABELS[view]}
          </Toggle>
        ))}
      {activeView === "explorer" && (
        <div ref={setExplorerActions} className="sticky right-0 ml-auto flex shrink-0 items-center bg-card" />
      )}
    </nav>
  );

  return (
    <div className="flex h-full min-h-0 w-full">
      {showActivityBar && (
        <ActivityBar
          active={activeView}
          onSelect={onActivitySelect}
          hiddenViews={hiddenViews}
          badges={badges}
        />
      )}
      <div className={clsx("isolate flex min-h-0 min-w-0 flex-1 flex-col", dock?.active?.maximized && "invisible")}
        style={{ height: "calc(100% - var(--terminal-panel-height, 0%))" }}>
        {group === "git" && groupNavigation}
        <PanelGroup direction="horizontal" className="flex min-h-0 flex-1">
          <Panel
            ref={sidebarPanelRef}
            defaultSize={sidebarVisible ? lastWidthRef.current : 0}
            minSize={sidebarVisible ? 12 : 0}
            maxSize={60}
            collapsible
            collapsedSize={0}
            onResize={onResize}
            onCollapse={() => {
              // Only update `open` if this was a user-initiated collapse
              // (dragging the handle). Programmatic collapses (full-pane
              // views hiding the sidebar) should not change `open` so the
              // activity bar indicator stays visible.
              if (programmaticCollapseRef.current) {
                programmaticCollapseRef.current = false;
              } else {
                setOpen(false);
              }
            }}
            onExpand={() => setOpen(true)}
            className={clsx(
              "flex min-h-0 flex-col bg-card",
              !sidebarVisible && "hidden",
            )}
          >
            {group === "files" ? (
              groupNavigation
            ) : (
              <div className="flex shrink-0 items-center justify-between border-b border-border px-3 py-2 text-[11px] uppercase tracking-wider text-muted-foreground">
                <span>{VIEW_LABELS[activeView]}</span>
              </div>
            )}
            <div className="flex min-h-0 flex-1 flex-col">
              <ExplorerActions.Provider value={explorerActions}>
                {activeContent}
              </ExplorerActions.Provider>
            </div>
          </Panel>
          <ResizableHandle aria-label="Resize workspace sidebar" className={!sidebarVisible ? "hidden" : undefined} />
          <Panel minSize={20} className="min-h-0 min-w-0">
            {main}
          </Panel>
        </PanelGroup>
      </div>
    </div>
  );
}
