import { type Change } from "@/lib/api";
import {
  prepareFileTreeInput,
  type FileTreeRowDecorationContext,
  type GitStatus,
} from "@pierre/trees";
import { FileTree, useFileTree, useFileTreeSearch } from "@pierre/trees/react";
import {
  Tooltip,
  TooltipContent,
  TooltipTrigger,
} from "@/components/ui/tooltip";
import { Button } from "@/components/ui/button";
import { ChevronsDownUp, ChevronsUpDown } from "lucide-react";
import { useEffect, useLayoutEffect, useMemo, useRef } from "react";
import type { DiffReviewState } from "./model";

function changeStatus(kind: string): GitStatus {
  if (kind === "Added") return "added";
  if (kind === "Deleted") return "deleted";
  return "modified";
}

export function ChangeTree({
  changes,
  query,
  selected,
  onSelect,
  review,
}: {
  changes: Change[];
  query: string;
  selected?: string;
  onSelect: (change: Change) => void;
  review?: DiffReviewState;
}) {
  const paths = useMemo(
    () => new Map(changes.map((change) => [change.path, change])),
    [changes],
  );
  const pathsRef = useRef(paths);
  pathsRef.current = paths;
  const treeInput = useMemo(
    () => ({
      preparedInput: prepareFileTreeInput(
        changes.map((change) => change.path),
        {
          flattenEmptyDirectories: false,
        },
      ),
      gitStatus: changes.map((change) => ({
        path: change.path,
        status: changeStatus(change.kind),
      })),
    }),
    [changes],
  );
  const previousInput = useRef(treeInput);
  const select = useRef(onSelect);
  select.current = onSelect;
  const fileSummary = review?.fileSummary;
  const fileSummaries = useMemo(
    () =>
      new Map(
        changes.map((change) => [
          change.path_hex,
          fileSummary?.(change.path_hex) ?? null,
        ]),
      ),
    [changes, fileSummary],
  );
  const fileSummariesRef = useRef(fileSummaries);
  fileSummariesRef.current = fileSummaries;
  const partial = useRef(review?.fileSummaryPartial);
  partial.current = review?.fileSummaryPartial;
  const isViewedRef = useRef(review?.isViewed);
  isViewedRef.current = review?.isViewed;
  const syncingSelection = useRef(false);
  const renderRowDecoration = useRef(
    ({ item }: FileTreeRowDecorationContext) => {
      if (item.kind !== "file") return null;
      const change = pathsRef.current.get(item.path);
      const viewed = Boolean(change && isViewedRef.current?.(change));
      const stats = fileSummariesRef.current.get(change?.path_hex ?? "");
      const threadCount = stats && stats.total > 0 ? String(stats.total) : null;
      const count =
        stats && stats.total > 0
          ? `${stats.total} ${stats.total === 1 ? "thread" : "threads"}`
          : null;
      const label = count && partial.current ? `${count} loaded` : count;
      if (!viewed && !threadCount) return null;
      const titleParts: string[] = [];
      if (viewed) titleParts.push("Viewed");
      if (label && stats) {
        titleParts.push(
          `${label}; ${stats.open} open, ${stats.resolved} resolved${stats.outdated ? `, ${stats.outdated} outdated` : ""}`,
        );
      }
      return {
        text: viewed
          ? threadCount
            ? `✓ · ${threadCount}`
            : "✓"
          : threadCount!,
        title: titleParts.join(" · "),
      };
    },
  ).current;
  const { model } = useFileTree({
    ...treeInput,
    initialExpansion: "open",
    initialSelectedPaths: selected ? [selected] : [],
    flattenEmptyDirectories: false,
    density: "default",
    itemHeight: 32,
    icons: "complete",
    search: true,
    fileTreeSearchMode: "hide-non-matches",
    searchBlurBehavior: "retain",
    renderRowDecoration,
    // Mirror RepositoryTree's directory styling so changed files show both the
    // disclosure chevron and blue folder icon with an active left indicator bar.
    unsafeCSS: `
      [data-file-tree-search-container] {
        display: none;
      }
      [data-file-tree-virtualized-scroll] {
        overscroll-behavior: contain;
      }
      [data-type="item"][data-item-selected="true"]::after {
        background: var(--info);
        border-radius: 2px;
        content: "";
        inset-block: 4px;
        inset-inline-start: calc(-0.5 * var(--trees-padding-inline));
        position: absolute;
        width: 4px;
      }
      [data-type="item"][data-item-selected="true"] > [data-item-section="icon"] {
        color: var(--trees-fg-muted);
      }
      [data-type="item"][data-item-type="folder"] > [data-item-section="content"] {
        align-items: center;
        display: flex;
        gap: 8px;
      }
      [data-type="item"][data-item-type="folder"] > [data-item-section="content"]::before {
        background: var(--trees-icon-blue);
        content: "";
        flex: 0 0 16px;
        height: 16px;
        -webkit-mask: url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 16 16'%3E%3Cpath d='M1.75 1A1.75 1.75 0 0 0 0 2.75v10.5C0 14.216.784 15 1.75 15h12.5A1.75 1.75 0 0 0 16 13.25v-8.5A1.75 1.75 0 0 0 14.25 3H7.5a.25.25 0 0 1-.2-.1l-.9-1.2C6.07 1.26 5.55 1 5 1H1.75Z'/%3E%3C/svg%3E") center / 16px 16px no-repeat;
        mask: url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 16 16'%3E%3Cpath d='M1.75 1A1.75 1.75 0 0 0 0 2.75v10.5C0 14.216.784 15 1.75 15h12.5A1.75 1.75 0 0 0 16 13.25v-8.5A1.75 1.75 0 0 0 14.25 3H7.5a.25.25 0 0 1-.2-.1l-.9-1.2C6.07 1.26 5.55 1 5 1H1.75Z'/%3E%3C/svg%3E") center / 16px 16px no-repeat;
        width: 16px;
      }
      [data-item-section="decoration"] {
        color: var(--trees-fg);
        flex-shrink: 0;
        font-size: 11px;
        font-variant-numeric: tabular-nums;
        font-weight: 600;
        white-space: nowrap;
      }
    `,
    renaming: false,
    dragAndDrop: false,
    onSelectionChange(selectedPaths) {
      if (syncingSelection.current) return;
      const change = pathsRef.current.get(selectedPaths[0] ?? "");
      if (change) select.current(change);
    },
  });
  const search = useFileTreeSearch(model);
  const searchRef = useRef(search);
  searchRef.current = search;
  // The workspace owns the only filter input; the tree mirrors it so its file
  // list hides non-matches alongside the diff pane.
  useEffect(() => {
    if ((searchRef.current.value ?? "") !== query)
      searchRef.current.setValue(query || null);
  }, [query]);
  function setExpanded(expanded: boolean) {
    const directories = new Set<string>();
    for (const path of treeInput.preparedInput.paths) {
      let end = path.lastIndexOf("/");
      while (end >= 0) {
        directories.add(path.slice(0, end + 1));
        end = path.lastIndexOf("/", end - 1);
      }
    }
    for (const path of directories) {
      const item = model.getItem(path);
      if (item && "expand" in item) {
        if (expanded) item.expand();
        else item.collapse();
      }
    }
  }
  useLayoutEffect(() => {
    syncingSelection.current = true;
    if (previousInput.current !== treeInput) {
      model.resetPaths({ preparedInput: treeInput.preparedInput });
      model.setGitStatus(treeInput.gitStatus);
      previousInput.current = treeInput;
    }
    if (selected && model.getSelectedPaths()[0] !== selected) {
      // A review-thread jump may target a file the active filter hides; reveal
      // it without discarding the reviewer's filter text.
      if (
        searchRef.current.value &&
        !searchRef.current.matchingPaths.includes(selected)
      )
        searchRef.current.setValue(null);
      for (const path of model.getSelectedPaths()) {
        if (path !== selected) model.getItem(path)?.deselect();
      }
      model.getItem(selected)?.select();
      model.scrollToPath(selected, { offset: "nearest" });
    }
    syncingSelection.current = false;
  }, [model, selected, treeInput]);
  useLayoutEffect(() => {
    model.setComposition(model.getComposition());
  }, [model, review?.fileSummaryVersion, review?.viewedVersion]);
  return (
    <div className="change-tree-shell">
      <header className="change-tree-header">
        <div className="change-tree-title">
          <strong>{review ? "Review files" : "Changed files"}</strong>
          <span className="change-tree-hint">
            {changes.length} {changes.length === 1 ? "file" : "files"}
          </span>
        </div>
        <div className="change-tree-actions">
          <Tooltip>
            <TooltipTrigger asChild>
              <Button
                variant="ghost"
                size="icon-sm"
                aria-label="Expand all"
                disabled={!!search.value}
                onClick={() => setExpanded(true)}
              >
                <ChevronsUpDown aria-hidden="true" />
              </Button>
            </TooltipTrigger>
            <TooltipContent>Expand all files</TooltipContent>
          </Tooltip>
          <Tooltip>
            <TooltipTrigger asChild>
              <Button
                variant="ghost"
                size="icon-sm"
                aria-label="Collapse all"
                disabled={!!search.value}
                onClick={() => setExpanded(false)}
              >
                <ChevronsDownUp aria-hidden="true" />
              </Button>
            </TooltipTrigger>
            <TooltipContent>Collapse all files</TooltipContent>
          </Tooltip>
        </div>
      </header>
      <FileTree
        model={model}
        className="change-file-tree"
        aria-label="Changed files"
      />
    </div>
  );
}
