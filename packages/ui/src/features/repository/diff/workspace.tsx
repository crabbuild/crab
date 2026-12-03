import { Badge } from "@/components/ui/badge";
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
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { DiffView } from "./file";
import type { DiffReviewState, DiffTarget } from "./model";
import { changePanelId } from "./model";
import { DiffThemeSection } from "./theme";
import { ChangeTree } from "./tree";

const LARGE_PR_FILE_THRESHOLD = 100;
const ALL_FILES_BATCH_SIZE = 40;

export function ChangeWorkspace({
  changes,
  repo,
  rev,
  base,
  theme,
  codeThemes,
  sticky,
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
  idPrefix?: string;
  review?: DiffReviewState;
  fileAction?: string;
  sidePanel?: ReactNode;
}) {
  const diffPane = useRef<HTMLDivElement>(null);
  const heading = `${idPrefix}changed-files-heading`;
  const scope = review?.preferenceScope ?? "comparison";
  const [treeOpen, setTreeOpen] = useState(true);
  const [selectedPath, setSelectedPath] = useState<string>();
  const [query, setQuery] = useState("");
  const [hideViewed, setHideViewed] = useState(false);
  const [renderLimit, setRenderLimit] = useState(ALL_FILES_BATCH_SIZE);
  const [collapseOverrides, setCollapseOverrides] = useState<
    Record<string, boolean>
  >({});
  const pendingScrollHex = useRef<string | undefined>(undefined);

  const [whitespace, setWhitespace] = useBrowserPreference(
    `crab-diff-whitespace-${scope}`,
    ["show", "hide"],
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
    viewPreference === "auto"
      ? review !== undefined && changes.length >= LARGE_PR_FILE_THRESHOLD
        ? "single"
        : "all"
      : viewPreference;
  const narrow = useMediaQuery("(max-width: 900px)");
  const diffLayout = narrow ? "unified" : layout;
  const [dismissedTarget, setDismissedTarget] = useState<DiffTarget>();
  const target =
    review?.target === dismissedTarget ? undefined : review?.target;
  const revealedPath = target?.pathHex;
  const isViewed = review?.isViewed;
  const baseFiles = useMemo(
    () =>
      changes.filter(
        (file) =>
          file.path_hex === revealedPath || !(hideViewed && isViewed?.(file)),
      ),
    [changes, hideViewed, isViewed, revealedPath],
  );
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
  const filtered = Boolean(needle || hideViewed);
  const activePath = visible.some((file) => file.path === selectedPath)
    ? selectedPath
    : visible[0]?.path;
  const activeIndex = Math.max(
    0,
    visible.findIndex((file) => file.path === activePath),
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
  const counts = useMemo(() => {
    let added = 0;
    let deleted = 0;
    let modified = 0;
    for (const file of changes) {
      if (file.kind === "Added") added += 1;
      else if (file.kind === "Deleted") deleted += 1;
      else modified += 1;
    }
    return { added, modified, deleted };
  }, [changes]);
  const tracksScroll = review !== undefined && viewMode === "all";
  const renderedFiles = useMemo(
    () => (viewMode === "all" ? visible.slice(0, renderLimit) : visible),
    [renderLimit, viewMode, visible],
  );

  function resetView() {
    setDismissedTarget(review?.target);
    setSelectedPath(undefined);
    setRenderLimit(ALL_FILES_BATCH_SIZE);
    diffPane.current?.scrollTo({ top: 0 });
  }

  function updateQuery(next: string) {
    setQuery(next);
    resetView();
  }

  function updateViewed(hidden: boolean) {
    setHideViewed(hidden);
    resetView();
  }

  function clearFilters() {
    setQuery("");
    setHideViewed(false);
    resetView();
  }

  useEffect(() => {
    const pane = diffPane.current;
    if (!pane || !tracksScroll || visible.length < 2) return;
    let frame = 0;
    const updateSelection = () => {
      frame = 0;
      const paneTop = pane.getBoundingClientRect().top;
      // Panels are in file order. Find the last one at the top of the pane
      // without measuring every mounted panel each time the reviewer scrolls.
      let start = 0;
      let end = visible.length;
      while (start < end) {
        const middle = Math.floor((start + end) / 2);
        const panel = document.getElementById(
          idPrefix + changePanelId(visible[middle].path_hex),
        );
        if (panel && panel.getBoundingClientRect().top - paneTop <= 32) {
          start = middle + 1;
        } else {
          end = middle;
        }
      }
      setSelectedPath(visible[Math.max(0, start - 1)].path);
    };
    const onScroll = () => {
      if (frame) return;
      frame = requestAnimationFrame(updateSelection);
    };
    updateSelection();
    pane.addEventListener("scroll", onScroll, { passive: true });
    return () => {
      pane.removeEventListener("scroll", onScroll);
      if (frame) cancelAnimationFrame(frame);
    };
  }, [idPrefix, tracksScroll, visible]);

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
    [idPrefix],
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
    setSelectedPath(change.path);
    if (viewMode === "single") {
      diffPane.current?.scrollTo({ top: 0 });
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
    else diffPane.current?.scrollTo({ top: 0 });
  }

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
            disabled={activeIndex <= 0}
            onClick={() =>
              activeIndex > 0 && selectFile(visible[activeIndex - 1], false)
            }
          >
            <ChevronLeftIcon aria-hidden="true" />
            Previous file
          </Button>
          <Button
            type="button"
            variant="outline"
            size="sm"
            disabled={activeIndex >= visible.length - 1}
            onClick={() =>
              activeIndex < visible.length - 1 &&
              selectFile(visible[activeIndex + 1], false)
            }
          >
            Next file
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

  return (
    <>
      {changes.length ? (
        <section
          className={`change-workspace${sticky ? " change-workspace-sticky" : ""}`}
          aria-labelledby={heading}
        >
          <div className="change-workspace-toolbar">
            <div className="change-workspace-toolbar-left">
              <Button
                type="button"
                variant="ghost"
                size="icon-sm"
                aria-label={treeOpen ? "Hide file tree" : "Show file tree"}
                aria-pressed={!treeOpen}
                title={treeOpen ? "Hide file tree" : "Show file tree"}
                onClick={() => setTreeOpen((open) => !open)}
              >
                {treeOpen ? (
                  <PanelLeftCloseIcon aria-hidden="true" />
                ) : (
                  <PanelLeftOpenIcon aria-hidden="true" />
                )}
              </Button>
              <h3 id={heading} className="change-workspace-count">
                {changes.length} changed{" "}
                {changes.length === 1 ? "file" : "files"}
              </h3>
              <div
                className="change-workspace-breakdown"
                aria-label="Change summary"
              >
                {counts.added > 0 && (
                  <Badge variant="success">{counts.added} added</Badge>
                )}
                {counts.modified > 0 && (
                  <Badge variant="secondary">{counts.modified} modified</Badge>
                )}
                {counts.deleted > 0 && (
                  <Badge variant="destructive">{counts.deleted} deleted</Badge>
                )}
              </div>
              {!treeOpen && (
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
                <PopoverContent
                  align="end"
                  className="diff-settings-popover w-72"
                >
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
                        title={
                          narrow ? "Split view needs a wider screen" : undefined
                        }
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
                            setViewPreference(value);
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
                    <span className="diff-settings-label">
                      Whitespace & files
                    </span>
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
                    {review && (
                      <label className="change-display-toggle">
                        <Checkbox
                          aria-label="Hide viewed"
                          checked={hideViewed}
                          disabled={!review.isViewed}
                          onCheckedChange={(checked) =>
                            updateViewed(checked === true)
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
          </div>
          {review !== undefined &&
            changes.length >= LARGE_PR_FILE_THRESHOLD &&
            viewPreference === "auto" &&
            viewMode === "single" && (
              <div className="diff-large-pr-banner" role="status">
                <span>
                  Large pull request ({changes.length} files) · Reviewing file
                  by file for fast navigation.
                </span>
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  onClick={() => setViewPreference("all")}
                >
                  Show all files
                </Button>
              </div>
            )}
          <div
            className={`change-workspace-body${!treeOpen ? " tree-collapsed" : ""}${sidePanel ? " has-side-panel" : ""}`}
          >
            {treeOpen && (
              <div className="change-tree-pane">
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
                </div>
                <ChangeTree
                  key={`${scope}:${hideViewed ? "hide-viewed" : "all"}`}
                  changes={baseFiles}
                  query={query}
                  selected={activePath}
                  onSelect={selectFile}
                  review={review}
                />
              </div>
            )}
            <div
              ref={diffPane}
              className="change-diff-pane"
              aria-label="Changed file diffs"
            >
              {visible.length ? (
                viewMode === "single" && activeChange ? (
                  <div className="change-diff-list">
                    {renderSingleFileNav("top")}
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
                      layout={diffLayout}
                      hideWhitespace={whitespace === "hide"}
                      target={
                        activeChange.path_hex === revealedPath
                          ? target
                          : undefined
                      }
                    />
                    {visible.length > 1 && renderSingleFileNav("bottom")}
                  </div>
                ) : (
                  <div className="change-diff-list">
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
                          layout={diffLayout}
                          hideWhitespace={whitespace === "hide"}
                          target={
                            change.path_hex === revealedPath
                              ? target
                              : undefined
                          }
                        />
                      );
                    })}
                    {renderedFiles.length < visible.length && (
                      <div className="diff-batch-footer" role="status">
                        <span>
                          Showing {renderedFiles.length} of {visible.length}{" "}
                          files
                        </span>
                        <div className="flex flex-wrap gap-2">
                          <Button
                            type="button"
                            variant="outline"
                            size="sm"
                            onClick={() =>
                              setRenderLimit(
                                (limit) => limit + ALL_FILES_BATCH_SIZE,
                              )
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
            {sidePanel}
          </div>
        </section>
      ) : (
        <p className="muted">This comparison has no changed files.</p>
      )}
    </>
  );
}
