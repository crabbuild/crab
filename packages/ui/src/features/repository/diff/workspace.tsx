import { PaneResizer } from "@/components/layout/pane-resizer";
import { useWorkspaceHeight } from "@/components/layout/use-workspace-height";
import { ChangeBreakdown } from "./breakdown";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { type Change, type Repository } from "@/lib/api";
import { useBrowserPreference } from "@/lib/browser-preference";
import { type CodeThemes } from "@/lib/code-theme";
import { useMediaQuery } from "@/lib/media-query";
import {
  CheckIcon,
  FocusIcon,
  ListEndIcon,
  ChevronLeftIcon,
  ChevronRightIcon,
  ChevronsDownUpIcon,
  ChevronsUpDownIcon,
  PanelLeftCloseIcon,
  PanelLeftOpenIcon,
  SearchIcon,
  SettingsIcon,
} from "lucide-react";
import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useEffectEvent,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type ReactNode,
} from "react";
import { reviewAsset } from "./asset-review";
import { DiffView } from "./file";
import type { DiffReviewState, DiffTarget } from "./model";
import { changePanelId } from "./model";
import { DiffThemeSection } from "./theme";
import {
  type ReviewFilters,
  matchesReviewFilters,
  ReviewFileFilters,
  ActiveReviewFilters,
} from "./review-filters";
import { ChangeTree } from "./tree";

const LARGE_PR_FILE_THRESHOLD = 100;
const ALL_FILES_BATCH_SIZE = 40;
const DEFAULT_CHANGE_TREE_WIDTH = 290;
const MIN_CHANGE_TREE_WIDTH = 220;
const MAX_CHANGE_TREE_WIDTH = 520;
const CHANGE_TREE_KEYBOARD_STEP = 24;

export function ChangeWorkspace({
  changes,
  repo,
  rev,
  base,
  theme,
  codeThemes,
  sticky,
  fullScreen = false,
  reviewControls,
  idPrefix = "",
  review,
  fileAction,
  sidePanel,
}: {
  changes: Change[];
  repo: Pick<Repository, "owner" | "name">;
  rev: string;
  base?: string;
  theme: "light" | "dark";
  codeThemes: CodeThemes;
  sticky: boolean;
  fullScreen?: boolean;
  reviewControls?: ReactNode;
  idPrefix?: string;
  review?: DiffReviewState;
  fileAction?: string;
  sidePanel?: ReactNode;
}) {
  const [workspaceEl, setWorkspaceEl] = useState<HTMLElement | null>(null);
  const diffPane = useRef<HTMLDivElement>(null);
  const toolbarEl = useRef<HTMLDivElement>(null);
  const heading = `${idPrefix}changed-files-heading`;
  const scope = review?.preferenceScope ?? "comparison";
  const phone = useMediaQuery("(max-width: 640px)");
  const [treeOpen, setTreeOpen] = useState(true);
  const reviewWorkspace = !!review && fullScreen;
  const [treePaneWidth, setTreePaneWidth] = useState(DEFAULT_CHANGE_TREE_WIDTH);
  const [contextBarHeight, setContextBarHeight] = useState(45);
  const [selectedPath, setSelectedPath] = useState<string>();
  const [query, setQuery] = useState("");
  const [filters, setFilters] = useState<ReviewFilters>({});
  const [fileFilter, setFileFilter] = useState<"all" | "unviewed" | "viewed">(
    review?.initialUnviewed ? "unviewed" : "all",
  );
  const [renderLimit, setRenderLimit] = useState(ALL_FILES_BATCH_SIZE);
  const [collapseOverrides, setCollapseOverrides] = useState<
    Record<string, boolean>
  >({});
  const pendingScrollHex = useRef<string | undefined>(undefined);

  useLayoutEffect(() => {
    if (!fullScreen || !workspaceEl) return;
    const contextBar = workspaceEl
      .closest(".pull-detail")
      ?.querySelector<HTMLElement>(".pull-context-bar");
    if (!contextBar) {
      setContextBarHeight(0);
      return;
    }
    const measure = () => {
      const next =
        getComputedStyle(contextBar).position === "sticky"
          ? Math.round(contextBar.getBoundingClientRect().height)
          : 0;
      setContextBarHeight(next);
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(contextBar);
    window.addEventListener("resize", measure);
    return () => {
      observer.disconnect();
      window.removeEventListener("resize", measure);
    };
  }, [fullScreen, workspaceEl]);

  useLayoutEffect(() => {
    const bar = toolbarEl.current;
    if (!reviewWorkspace || !bar || !workspaceEl) return;
    const observer = new ResizeObserver(() =>
      workspaceEl.style.setProperty(
        "--diff-toolbar-height",
        bar.offsetHeight + "px",
      ),
    );
    observer.observe(bar);
    return () => observer.disconnect();
  }, [reviewWorkspace, workspaceEl]);

  useWorkspaceHeight(
    fullScreen ? workspaceEl : null,
    fullScreen ? contextBarHeight : 0,
  );

  const [whitespace, setWhitespace] = useBrowserPreference(
    `crab-diff-whitespace-${scope}`,
    ["show", "hide"],
  );
  const [overflow, setOverflow] = useBrowserPreference(
    `crab-diff-overflow-${scope}`,
    ["scroll", "wrap"],
  );
  const [layout, setLayout] = useBrowserPreference(
    `crab-diff-layout-${scope}`,
    ["split", "unified"],
  );
  const [viewPreference, setViewPreference] = useBrowserPreference(
    `crab-diff-view-${scope}`,
    ["auto", "all", "single"],
  );
  const viewMode: "all" | "single" =
    viewPreference === "auto" ? "all" : viewPreference;
  const narrow = useMediaQuery("(max-width: 900px)");
  const diffLayout = narrow ? "unified" : layout;
  const [dismissedTarget, setDismissedTarget] = useState<DiffTarget>();
  const target =
    review?.target === dismissedTarget ? undefined : review?.target;
  const revealedPath = target?.pathHex;
  const isViewed = review?.isViewed;
  const viewedCount = useMemo(
    () => (isViewed ? changes.filter(isViewed).length : 0),
    [changes, isViewed],
  );
  const assetCount = useMemo(
    () => (reviewWorkspace ? changes.filter(reviewAsset).length : 0),
    [changes, reviewWorkspace],
  );
  const fileSummary = filters.open ? review?.fileSummary : undefined;
  const extraFilters = !!(
    filters.tables ||
    filters.assets ||
    filters.kind ||
    filters.extensions?.length ||
    filters.open
  );
  const baseFiles = useMemo(() => {
    if (!extraFilters && (!isViewed || fileFilter === "all")) return changes;
    // Direct discussion links must still reveal their file through every filter.
    return changes.filter(
      (file) =>
        file.path_hex === revealedPath ||
        ((!isViewed ||
          fileFilter === "all" ||
          isViewed(file) === (fileFilter === "viewed")) &&
          matchesReviewFilters(file, filters) &&
          (!filters.open || !!fileSummary?.(file.path_hex)?.open)),
    );
  }, [
    changes,
    extraFilters,
    filters,
    fileFilter,
    fileSummary,
    isViewed,
    revealedPath,
  ]);
  const needle = query.trim().toLowerCase();
  const visible = useMemo(
    () =>
      baseFiles.filter(
        (file) =>
          file.path_hex === revealedPath ||
          !needle ||
          file.path.toLowerCase().includes(needle),
      ),
    [baseFiles, needle, revealedPath],
  );
  const filtered = Boolean(needle || extraFilters || fileFilter !== "all");
  const activeIndex = Math.max(
    0,
    visible.findIndex((file) => file.path === selectedPath),
  );
  const activeChange = visible[activeIndex];
  const nextUnviewed = useMemo(() => {
    if (!isViewed || visible.length < 2) return undefined;
    for (let offset = 1; offset < visible.length; offset++) {
      const candidate = visible[(activeIndex + offset) % visible.length];
      if (!isViewed(candidate)) return candidate;
    }
    return undefined;
  }, [activeIndex, isViewed, visible]);
  const tracksScroll = review !== undefined && viewMode === "all";
  const renderedFiles = useMemo(
    () => (viewMode === "all" ? visible.slice(0, renderLimit) : visible),
    [renderLimit, viewMode, visible],
  );

  const scrollDiffPaneToTop = useCallback(() => {
    const pane = diffPane.current;
    if (!pane) return;
    if (!fullScreen) {
      pane.scrollTo({ top: 0 });
      return;
    }
    // On narrow screens the toolbar scrolls away with the file tree.
    const toolbarBottom = Math.max(
      contextBarHeight,
      toolbarEl.current?.getBoundingClientRect().bottom ?? 0,
    );
    const paneTop = pane.getBoundingClientRect().top;
    if (paneTop < toolbarBottom) {
      window.scrollTo({
        top: Math.max(0, window.scrollY + paneTop - toolbarBottom),
      });
    }
  }, [contextBarHeight, fullScreen]);

  function resetView() {
    setDismissedTarget(review?.target);
    setSelectedPath(undefined);
    setRenderLimit(ALL_FILES_BATCH_SIZE);
    scrollDiffPaneToTop();
  }

  function updateQuery(next: string) {
    setQuery(next);
    resetView();
  }

  function updateViewed(filter: typeof fileFilter) {
    setFileFilter(filter);
    resetView();
  }

  function updateFilters(next: ReviewFilters) {
    setFilters(next);
    resetView();
  }

  function clearFilters() {
    setFilters({});
    setQuery("");
    setFileFilter("all");
    resetView();
  }

  useEffect(() => {
    const pane = diffPane.current;
    if (!pane || !tracksScroll || renderedFiles.length < 2) return;
    let frame = 0;
    const updateSelection = () => {
      frame = 0;
      const anchorTop = fullScreen
        ? Math.max(
            contextBarHeight,
            toolbarEl.current?.getBoundingClientRect().bottom ?? 0,
          )
        : pane.getBoundingClientRect().top;
      // Short diffs near the bottom cannot reach the sticky toolbar. Keep a
      // focused overview link selected while its panel is still in view.
      const focused = document.activeElement;
      if (
        focused instanceof HTMLElement &&
        focused.dataset.changePath &&
        pane.contains(focused)
      ) {
        const bounds = focused.getBoundingClientRect();
        if (bounds.bottom > anchorTop && bounds.top < window.innerHeight) {
          setSelectedPath(focused.dataset.changePath);
          return;
        }
      }
      // Panels are in file order. Find the last one at the top of the pane
      // without measuring every mounted panel each time the reviewer scrolls.
      let start = 0;
      let end = renderedFiles.length;
      while (start < end) {
        const middle = Math.floor((start + end) / 2);
        const panel = document.getElementById(
          idPrefix + changePanelId(renderedFiles[middle].path_hex),
        );
        if (panel && panel.getBoundingClientRect().top - anchorTop <= 32) {
          start = middle + 1;
        } else {
          end = middle;
        }
      }
      // Near the end of the page short files cannot reach the top. Keep
      // explicit navigation to one of those files until it leaves the viewport.
      const anchored = renderedFiles[Math.max(0, start - 1)];
      const atEnd =
        fullScreen &&
        pane.getBoundingClientRect().bottom <= window.innerHeight + 1;
      setSelectedPath((current) => {
        if (atEnd && current) {
          const index = renderedFiles.findIndex(
            (file) => file.path === current,
          );
          if (index >= start) return current;
        }
        return anchored.path;
      });
    };
    const onScroll = () => {
      if (frame) return;
      frame = requestAnimationFrame(updateSelection);
    };
    updateSelection();
    const target: EventTarget = fullScreen ? window : pane;
    target.addEventListener("scroll", onScroll, { passive: true });
    return () => {
      target.removeEventListener("scroll", onScroll);
      if (frame) cancelAnimationFrame(frame);
    };
  }, [contextBarHeight, fullScreen, idPrefix, renderedFiles, tracksScroll]);

  const scrollToChange = useCallback(
    (change: Change) => {
      const pane = diffPane.current;
      const panel = document.getElementById(
        idPrefix + changePanelId(change.path_hex),
      );
      if (!pane || !panel) return false;
      setSelectedPath(change.path);
      const paneScrolls =
        getComputedStyle(pane).overflowY !== "visible" &&
        pane.scrollHeight > pane.clientHeight + 1;
      if (paneScrolls) {
        pane.scrollTo({
          top:
            pane.scrollTop +
            panel.getBoundingClientRect().top -
            pane.getBoundingClientRect().top,
        });
        return true;
      }
      if (reviewWorkspace) {
        // Use the actual sticky toolbar height. scrollIntoView also applies
        // document scroll padding and can leave the previous file selected.
        const inset =
          contextBarHeight +
          (phone ? 0 : (toolbarEl.current?.offsetHeight ?? 0));
        window.scrollBy({
          top: panel.getBoundingClientRect().top - inset - 12,
          behavior: "instant",
        });
        return true;
      }
      // Stacked narrow layouts scroll the page instead of the pane; without this
      // the selected diff stays off-screen below the 240px file tree.
      panel.scrollIntoView({
        block: "start",
        behavior: window.matchMedia("(prefers-reduced-motion: reduce)").matches
          ? "auto"
          : "smooth",
      });
      return true;
    },
    [idPrefix, reviewWorkspace, phone, contextBarHeight],
  );

  useEffect(() => {
    if (!target) return;
    setCollapseOverrides((current) =>
      current[target.pathHex] === false
        ? current
        : { ...current, [target.pathHex]: false },
    );
    const index = visible.findIndex((file) => file.path_hex === target.pathHex);
    if (index >= 0) {
      setSelectedPath(visible[index].path);
      setRenderLimit((limit) => Math.max(limit, index + 10));
    }
  }, [target, visible]);

  useEffect(() => {
    const hex = pendingScrollHex.current;
    if (!hex || viewMode !== "all") return;
    const match = renderedFiles.find((file) => file.path_hex === hex);
    if (!match) return;
    if (scrollToChange(match)) pendingScrollHex.current = undefined;
  }, [renderedFiles, scrollToChange, viewMode]);

  function selectFile(change: Change, revealMobile = true) {
    const focused = document.activeElement;
    if (
      focused instanceof HTMLElement &&
      focused.dataset.changePath &&
      diffPane.current?.contains(focused)
    )
      focused.blur();
    setSelectedPath(change.path);
    if (viewMode === "single") {
      scrollDiffPaneToTop();
      if (revealMobile && window.matchMedia("(max-width: 640px)").matches) {
        requestAnimationFrame(() => {
          document
            .getElementById(idPrefix + changePanelId(change.path_hex))
            ?.scrollIntoView({
              block: "start",
              behavior: window.matchMedia("(prefers-reduced-motion: reduce)")
                .matches
                ? "auto"
                : "smooth",
            });
        });
      }
      return;
    }
    if (scrollToChange(change)) return;
    const index = visible.findIndex(
      (file) => file.path_hex === change.path_hex,
    );
    if (index >= 0) {
      pendingScrollHex.current = change.path_hex;
      setRenderLimit((limit) => Math.max(limit, index + 10));
    }
  }

  async function markViewedAndNext() {
    if (!review?.markViewed || !activeChange) return;
    const nextTarget =
      nextUnviewed ??
      (activeIndex + 1 < visible.length ? visible[activeIndex + 1] : undefined);
    const saved = await review.markViewed(activeChange, true);
    if (!saved) return;
    setDismissedTarget(review.target);
    if (nextTarget) selectFile(nextTarget, false);
    else scrollDiffPaneToTop();
  }

  function changeMode(next: "single" | "all") {
    if (next === viewMode) return;
    if (reviewWorkspace && next === "all" && activeChange) {
      // A focused file may be outside the last batch rendered in All files.
      pendingScrollHex.current = activeChange.path_hex;
      setRenderLimit((limit) => Math.max(limit, activeIndex + 1));
    }
    setViewPreference(next);
    if (reviewWorkspace && next === "single") scrollDiffPaneToTop();
  }

  const moveFile = useEffectEvent((event: KeyboardEvent) => {
    if (
      !workspaceEl?.getClientRects().length ||
      event.defaultPrevented ||
      event.isComposing ||
      event.altKey ||
      event.ctrlKey ||
      event.metaKey ||
      event.shiftKey ||
      !(event.target instanceof HTMLElement) ||
      (event.target !== document.body &&
        event.target !== workspaceEl.closest("main") &&
        (!workspaceEl.contains(event.target) ||
          !event.target.matches(
            ".change-workspace-toolbar button, .diff-file-nav button, .change-tree-pane button, .diff-panel[tabindex]",
          ))) ||
      document.querySelector(
        ':is([role="dialog"], [role="menu"]):not([data-state="closed"])',
      )
    )
      return;
    const next =
      event.key === "u"
        ? nextUnviewed
        : visible[activeIndex + (event.key === "j" ? 1 : -1)];
    if (!next) return;
    event.preventDefault();
    selectFile(next);
  });
  useEffect(() => {
    if (!reviewWorkspace) return;
    function handle(event: KeyboardEvent) {
      if (event.key === "j" || event.key === "k" || event.key === "u")
        moveFile(event);
    }
    document.addEventListener("keydown", handle);
    return () => document.removeEventListener("keydown", handle);
  }, [reviewWorkspace]);

  const allExpanded =
    renderedFiles.length > 0 &&
    renderedFiles.every(
      (file) =>
        !(collapseOverrides[file.path_hex] ?? Boolean(isViewed?.(file))),
    );

  function setAllCollapsed(collapsed: boolean) {
    setCollapseOverrides((current) => {
      const next = { ...current };
      for (const file of visible) next[file.path_hex] = collapsed;
      return next;
    });
  }

  function renderSingleFileNav(position: "top" | "bottom") {
    if (viewMode !== "single" || !activeChange) return null;
    const activeViewed = Boolean(isViewed?.(activeChange));
    return (
      <div
        className="diff-file-nav"
        role="navigation"
        aria-label={
          position === "top"
            ? "File by file navigation"
            : "File by file footer navigation"
        }
      >
        <div className="diff-file-nav-status">
          <strong>
            File {activeIndex + 1} of {visible.length}
          </strong>
          <span className="diff-file-nav-path" title={activeChange.path}>
            {activeChange.path}
          </span>
        </div>
        <div className="diff-file-nav-actions">
          <Button
            type="button"
            variant="outline"
            size="sm"
            title="Previous file"
            disabled={activeIndex <= 0}
            onClick={() =>
              activeIndex > 0 && selectFile(visible[activeIndex - 1], false)
            }
          >
            <ChevronLeftIcon aria-hidden="true" />
            <span className={reviewWorkspace ? "sr-only" : undefined}>
              Previous file
            </span>
          </Button>
          <Button
            type="button"
            variant="outline"
            size="sm"
            title="Next file"
            disabled={activeIndex >= visible.length - 1}
            onClick={() =>
              activeIndex < visible.length - 1 &&
              selectFile(visible[activeIndex + 1], false)
            }
          >
            <span className={reviewWorkspace ? "sr-only" : undefined}>
              Next file
            </span>
            <ChevronRightIcon aria-hidden="true" />
          </Button>
          {isViewed && (
            <Button
              type="button"
              variant="outline"
              size="sm"
              disabled={!nextUnviewed}
              onClick={() => nextUnviewed && selectFile(nextUnviewed, false)}
            >
              Next unviewed
            </Button>
          )}
          {review?.markViewed && activeChange.view_id && (
            <Button
              type="button"
              variant={activeViewed ? "secondary" : "default"}
              size="sm"
              disabled={review.viewedPending || activeViewed}
              onClick={() => void markViewedAndNext()}
            >
              <CheckIcon aria-hidden="true" />
              {activeViewed
                ? "Viewed"
                : nextUnviewed || activeIndex < visible.length - 1
                  ? "Mark viewed & next"
                  : "Mark as viewed"}
            </Button>
          )}
        </div>
      </div>
    );
  }

  const toolbar = (
    <div ref={toolbarEl} className="change-workspace-toolbar">
      <div className="change-workspace-toolbar-left">
        <Button
          type="button"
          variant="ghost"
          size="icon-sm"
          aria-label={treeOpen ? "Hide file tree" : "Show file tree"}
          aria-pressed={!treeOpen}
          title={treeOpen ? "Hide file tree" : "Show file tree"}
          onClick={() => {
            setTreeOpen(!treeOpen);
            if (!treeOpen && phone)
              requestAnimationFrame(() =>
                workspaceEl?.scrollIntoView({ block: "start" }),
              );
          }}
        >
          {treeOpen ? (
            <PanelLeftCloseIcon aria-hidden="true" />
          ) : (
            <PanelLeftOpenIcon aria-hidden="true" />
          )}
        </Button>
        <h3 id={heading} className="change-workspace-count">
          {changes.length} changed {changes.length === 1 ? "file" : "files"}
        </h3>
        {review && changes.length > 1 && (
          <>
            <Button
              variant={viewMode === "single" ? "secondary" : "outline"}
              size="sm"
              aria-pressed={viewMode === "single"}
              className="review-focus"
              title="Review one file at a time"
              onClick={() =>
                changeMode(viewMode === "single" ? "all" : "single")
              }
            >
              <FocusIcon aria-hidden="true" />
              Focus mode
            </Button>
            {assetCount > 0 &&
              (assetCount < changes.length || filters.assets) && (
                <Button
                  size="sm"
                  variant={filters.assets ? "secondary" : "outline"}
                  aria-pressed={!!filters.assets}
                  title="Filter to images, PDFs, audio and video"
                  onClick={() =>
                    updateFilters({
                      ...filters,
                      assets: !filters.assets,
                      tables: false,
                    })
                  }
                >
                  Assets {assetCount}
                </Button>
              )}
            {viewMode === "all" && isViewed && (
              <Button
                size="sm"
                variant="ghost"
                aria-label="Next unviewed"
                aria-keyshortcuts="u"
                title="Next unviewed (U)"
                disabled={!nextUnviewed}
                onClick={() => nextUnviewed && selectFile(nextUnviewed)}
              >
                <ListEndIcon aria-hidden="true" />{" "}
                <span className="max-sm:sr-only">Next unviewed</span>
              </Button>
            )}
          </>
        )}
        {!reviewWorkspace && <ChangeBreakdown changes={changes} />}
        {!treeOpen && (!review || !phone || query) && (
          <div className="change-filter-inline">
            <SearchIcon aria-hidden="true" size={14} />
            <Input
              type="search"
              aria-label="Filter changed files"
              placeholder="Filter files…"
              value={query}
              className="change-filter"
              onChange={(event) => updateQuery(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === "Escape") updateQuery("");
              }}
            />
          </div>
        )}
        {filtered && (
          <Button size="sm" variant="ghost" onClick={clearFilters}>
            Clear filters
          </Button>
        )}
        {filtered && (
          <p className="change-filter-status" role="status">
            {visible.length} of {changes.length} files shown
          </p>
        )}
      </div>
      <div className="change-workspace-toolbar-right">
        {reviewControls}
        <Popover modal={false}>
          <PopoverTrigger asChild>
            <Button
              type="button"
              variant="ghost"
              size="icon-sm"
              aria-label="Diff settings"
              title="Diff settings"
            >
              <SettingsIcon aria-hidden="true" />
            </Button>
          </PopoverTrigger>
          <PopoverContent align="end" className="diff-settings-popover w-72">
            <div className="diff-settings-section">
              <span className="diff-settings-label">Diff view</span>
              <ToggleGroup
                role="group"
                type="single"
                variant="outline"
                spacing={0}
                className="w-full"
                aria-label="Diff layout"
                value={diffLayout}
                onValueChange={(value) => {
                  if (value === "split" || value === "unified")
                    setLayout(value);
                }}
              >
                <ToggleGroupItem
                  value="split"
                  role="button"
                  className="flex-1"
                  aria-pressed={diffLayout === "split"}
                  aria-checked={undefined}
                  disabled={narrow}
                  title={narrow ? "Split view needs a wider screen" : undefined}
                >
                  Split
                </ToggleGroupItem>
                <ToggleGroupItem
                  value="unified"
                  role="button"
                  className="flex-1"
                  aria-pressed={diffLayout === "unified"}
                  aria-checked={undefined}
                >
                  Unified
                </ToggleGroupItem>
              </ToggleGroup>
            </div>
            {changes.length > 1 && (
              <div className="diff-settings-section">
                <span className="diff-settings-label">Review mode</span>
                <ToggleGroup
                  role="group"
                  type="single"
                  variant="outline"
                  spacing={0}
                  className="w-full"
                  aria-label="Review view"
                  value={viewMode}
                  onValueChange={(value) => {
                    if (value === "all" || value === "single")
                      changeMode(value);
                  }}
                >
                  <ToggleGroupItem
                    value="all"
                    role="button"
                    className="flex-1"
                    aria-pressed={viewMode === "all"}
                    aria-checked={undefined}
                  >
                    All files
                  </ToggleGroupItem>
                  <ToggleGroupItem
                    value="single"
                    role="button"
                    className="flex-1"
                    aria-pressed={viewMode === "single"}
                    aria-checked={undefined}
                  >
                    File by file
                  </ToggleGroupItem>
                </ToggleGroup>
              </div>
            )}
            <div className="diff-settings-section">
              <span className="diff-settings-label">Whitespace & files</span>
              <label className="change-display-toggle">
                <Checkbox
                  aria-label="Hide whitespace"
                  checked={whitespace === "hide"}
                  onCheckedChange={(checked) => {
                    setDismissedTarget(review?.target);
                    setWhitespace(checked === true ? "hide" : "show");
                  }}
                />
                Hide whitespace
              </label>
              {reviewWorkspace && (
                <label className="change-display-toggle">
                  <Checkbox
                    checked={overflow === "wrap"}
                    onCheckedChange={(checked) =>
                      setOverflow(checked === true ? "wrap" : "scroll")
                    }
                  />
                  Wrap long lines
                </label>
              )}
              {review && (
                <label className="change-display-toggle">
                  <Checkbox
                    aria-label="Hide viewed"
                    checked={fileFilter === "unviewed"}
                    disabled={!review.isViewed}
                    onCheckedChange={(checked) =>
                      updateViewed(checked === true ? "unviewed" : "all")
                    }
                  />
                  Hide viewed
                </label>
              )}
              {viewMode === "all" && visible.length > 1 && (
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  className="mt-1 w-full justify-center"
                  onClick={() => setAllCollapsed(allExpanded)}
                >
                  {allExpanded ? (
                    <>
                      <ChevronsDownUpIcon aria-hidden="true" />
                      Collapse all diffs
                    </>
                  ) : (
                    <>
                      <ChevronsUpDownIcon aria-hidden="true" />
                      Expand all diffs
                    </>
                  )}
                </Button>
              )}
            </div>
            <div className="my-1 h-px bg-border" />
            <DiffThemeSection />
          </PopoverContent>
        </Popover>
      </div>
      {reviewWorkspace && !phone && renderSingleFileNav("top")}
    </div>
  );

  const largePrBanner =
    review !== undefined && changes.length >= LARGE_PR_FILE_THRESHOLD ? (
      <div className="diff-large-pr-banner" role="status">
        <span>
          {viewMode === "all"
            ? `This page is optimized for large pull requests (${changes.length} files). Files load progressively as you scroll.`
            : `Large pull request (${changes.length} files) · Reviewing one file at a time.`}
        </span>
        {viewMode === "all" ? (
          <Button
            type="button"
            variant="outline"
            size="sm"
            onClick={() => changeMode("single")}
          >
            Switch to single file mode
          </Button>
        ) : (
          <Button
            type="button"
            variant="outline"
            size="sm"
            onClick={() => changeMode("all")}
          >
            Show all files
          </Button>
        )}
      </div>
    ) : null;

  const progressFilters = [
    ["all", "All", changes.length],
    ["unviewed", "Unviewed", changes.length - viewedCount],
    ["viewed", "Viewed", viewedCount],
  ] as const;
  const treePane = treeOpen ? (
    <div id={`${idPrefix}change-tree-pane`} className="change-tree-pane">
      <div className="change-tree-search">
        <SearchIcon aria-hidden="true" size={14} />
        <Input
          type="search"
          aria-label="Filter changed files"
          placeholder="Filter files…"
          value={query}
          className="change-tree-filter-input"
          onChange={(event) => updateQuery(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === "Escape") updateQuery("");
          }}
        />
        {reviewWorkspace && (
          <ReviewFileFilters
            changes={changes}
            filters={filters}
            partial={review?.fileSummaryPartial}
            onChange={updateFilters}
          />
        )}
      </div>
      {reviewWorkspace && (
        <>
          <ChangeBreakdown
            changes={changes}
            selected={filters.kind}
            onSelect={(kind) => updateFilters({ ...filters, kind })}
          />
          <ActiveReviewFilters
            filters={filters}
            partial={review?.fileSummaryPartial}
            onChange={updateFilters}
          />
        </>
      )}
      {isViewed && (
        <div
          className="review-file-filters"
          role="group"
          aria-label="Filter by review progress"
        >
          {progressFilters.map(([filter, label, count]) => (
            <button
              key={filter}
              type="button"
              aria-pressed={fileFilter === filter}
              onClick={() => updateViewed(filter)}
            >
              {label} <span>{count}</span>
            </button>
          ))}
        </div>
      )}
      <ChangeTree
        key={`${scope}:${fileFilter}`}
        changes={baseFiles}
        query={query}
        selected={activeChange?.path}
        onSelect={selectFile}
        review={review}
      />
      {review && changes.length > 1 && (
        <div className="review-file-keys">
          <span>
            <kbd>J</kbd> <kbd>K</kbd> Navigate files
          </span>
          {isViewed && (
            <span>
              <kbd>U</kbd> Next unviewed
            </span>
          )}
        </div>
      )}
    </div>
  ) : null;

  const diffPaneContent = (
    <div
      ref={diffPane}
      id={`${idPrefix}change-diff-pane`}
      className="change-diff-pane"
      aria-label="Changed file diffs"
    >
      {visible.length ? (
        viewMode === "single" && activeChange ? (
          <div className="change-diff-list">
            {fullScreen && largePrBanner}
            {(!reviewWorkspace || phone) && renderSingleFileNav("top")}
            <DiffView
              key={activeChange.path_hex}
              id={idPrefix + changePanelId(activeChange.path_hex)}
              repo={repo}
              rev={rev}
              base={base}
              change={activeChange}
              theme={theme}
              codeThemes={codeThemes}
              eager
              forceExpanded
              review={review}
              fileAction={fileAction}
              defaultMarkdownView={review ? "raw" : "preview"}
              overflow={overflow}
              layout={diffLayout}
              hideWhitespace={whitespace === "hide"}
              target={
                activeChange.path_hex === revealedPath ? target : undefined
              }
            />
            {(!reviewWorkspace || phone) &&
              visible.length > 1 &&
              renderSingleFileNav("bottom")}
          </div>
        ) : (
          <div className="change-diff-list">
            {fullScreen && largePrBanner}
            {renderedFiles.map((change, index) => {
              const collapsed =
                collapseOverrides[change.path_hex] ??
                Boolean(isViewed?.(change));
              return (
                <DiffView
                  key={change.path_hex}
                  id={idPrefix + changePanelId(change.path_hex)}
                  repo={repo}
                  rev={rev}
                  base={base}
                  change={change}
                  theme={theme}
                  codeThemes={codeThemes}
                  eager={index === 0}
                  collapsed={collapsed}
                  onToggleCollapsed={() =>
                    setCollapseOverrides((current) => ({
                      ...current,
                      [change.path_hex]: !collapsed,
                    }))
                  }
                  review={review}
                  fileAction={fileAction}
                  defaultMarkdownView={review ? "raw" : "preview"}
                  overflow={overflow}
                  layout={diffLayout}
                  hideWhitespace={whitespace === "hide"}
                  target={change.path_hex === revealedPath ? target : undefined}
                />
              );
            })}
            {renderedFiles.length < visible.length && (
              <div className="diff-batch-footer" role="status">
                <span>
                  Showing {renderedFiles.length} of {visible.length} files
                </span>
                <div className="flex flex-wrap gap-2">
                  <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    onClick={() =>
                      setRenderLimit((limit) => limit + ALL_FILES_BATCH_SIZE)
                    }
                  >
                    Show{" "}
                    {Math.min(
                      ALL_FILES_BATCH_SIZE,
                      visible.length - renderedFiles.length,
                    )}{" "}
                    more
                  </Button>
                  <Button
                    type="button"
                    variant="ghost"
                    size="sm"
                    onClick={() => setRenderLimit(visible.length)}
                  >
                    Show all {visible.length}
                  </Button>
                </div>
              </div>
            )}
          </div>
        )
      ) : (
        <p className="muted change-workspace-empty">
          No changed files match these filters.
        </p>
      )}
    </div>
  );

  return (
    <>
      {changes.length ? (
        <section
          ref={setWorkspaceEl}
          className={`change-workspace${sticky ? " change-workspace-sticky" : ""}${fullScreen ? " change-workspace-full" : ""}`}
          style={
            fullScreen
              ? ({
                  "--change-tree-width": `${treePaneWidth}px`,
                  "--pull-context-h": `${contextBarHeight}px`,
                } as CSSProperties)
              : undefined
          }
          aria-labelledby={heading}
        >
          {!fullScreen && toolbar}
          {!fullScreen && largePrBanner}
          <div
            className={`change-workspace-body${!treeOpen ? " tree-collapsed" : ""}${sidePanel ? " has-side-panel" : ""}`}
          >
            {treePane}
            {fullScreen && treeOpen && (
              <PaneResizer
                className="change-tree-resizer"
                label="Resize changed files tree"
                controls={`${idPrefix}change-tree-pane ${idPrefix}change-diff-pane`}
                value={treePaneWidth}
                min={MIN_CHANGE_TREE_WIDTH}
                max={MAX_CHANGE_TREE_WIDTH}
                defaultValue={DEFAULT_CHANGE_TREE_WIDTH}
                step={CHANGE_TREE_KEYBOARD_STEP}
                unit="pixels"
                valueText={`${treePaneWidth} pixels wide`}
                onChange={setTreePaneWidth}
              />
            )}
            {fullScreen ? (
              <div className="change-diff-column">
                {toolbar}
                {diffPaneContent}
              </div>
            ) : (
              diffPaneContent
            )}
            {sidePanel}
          </div>
        </section>
      ) : (
        <>
          {reviewControls && (
            <div className="pull-files-notice">{reviewControls}</div>
          )}
          <p className="muted pull-files-notice">
            This comparison has no changed files.
          </p>
        </>
      )}
    </>
  );
}
