import { type Change } from "@/lib/api";
import {
  prepareFileTreeInput,
  type FileTreeRowDecorationContext,
  type GitStatus,
} from "@pierre/trees";
import { FileTree, useFileTree, useFileTreeSearch } from "@pierre/trees/react";
import { Button } from "@/components/ui/button";
import {
  InputGroup,
  InputGroupAddon,
  InputGroupInput,
} from "@/components/ui/input-group";
import { SearchIcon } from "@primer/octicons-react";
import { useLayoutEffect, useMemo, useRef } from "react";
import type { DiffReviewState } from "./model";

function changeStatus(kind: string): GitStatus {
  if (kind === "Added") return "added";
  if (kind === "Deleted") return "deleted";
  return "modified";
}

export function ChangeTree({
  changes,
  selected,
  onSelect,
  review,
}: {
  changes: Change[];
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
  const syncingSelection = useRef(false);
  const renderRowDecoration = useRef(
    ({ item }: FileTreeRowDecorationContext) => {
      if (item.kind !== "file") return null;
      const change = pathsRef.current.get(item.path);
      const stats = fileSummariesRef.current.get(change?.path_hex ?? "");
      if (!stats || stats.total === 0) return null;
      const count = `${stats.total} ${stats.total === 1 ? "thread" : "threads"}`;
      const label = partial.current ? `${count} loaded` : count;
      return {
        text: label,
        title: `${label}; ${stats.open} open, ${stats.resolved} resolved${stats.outdated ? `, ${stats.outdated} outdated` : ""}`,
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
    unsafeCSS: `
      [data-file-tree-search-container] { display: none; }
      [data-item-section="decoration"] {
        color: var(--trees-fg);
        font-size: 11px;
        font-variant-numeric: tabular-nums;
        font-weight: 600;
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
      // Review-thread jumps must reveal their file even with a filtered tree.
      model.setSearch(null);
      for (const path of model.getSelectedPaths()) {
        if (path !== selected) model.getItem(path)?.deselect();
      }
      model.getItem(selected)?.select();
      model.scrollToPath(selected, { offset: "nearest" });
    }
    syncingSelection.current = false;
  }, [model, selected, treeInput]);
  return (
    <div className="change-tree-shell">
      <header className="change-tree-header">
        <div>
          <strong>{review ? "Review files" : "Changed files"}</strong>
          <span className="change-tree-hint">
            {changes.length} {changes.length === 1 ? "file" : "files"}
          </span>
        </div>
      </header>
      <div className="change-tree-controls">
        <InputGroup>
          <InputGroupAddon>
            <SearchIcon aria-hidden="true" />
          </InputGroupAddon>
          <InputGroupInput
            type="search"
            aria-label="Find in changed file tree"
            placeholder="Find in file tree…"
            value={search.value}
            onChange={(event) => search.setValue(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Escape") search.setValue(null);
              if (event.key === "ArrowDown" || event.key === "Enter") {
                event.preventDefault();
                search.focusNextMatch();
              }
            }}
          />
        </InputGroup>
        <div className="change-tree-actions">
          <Button
            variant="ghost"
            size="sm"
            onClick={() => setExpanded(true)}
            disabled={!!search.value}
          >
            Expand all
          </Button>
          <Button
            variant="ghost"
            size="sm"
            onClick={() => setExpanded(false)}
            disabled={!!search.value}
          >
            Collapse all
          </Button>
        </div>
        {search.value && (
          <p className="change-tree-hint" role="status">
            {search.matchingPaths.filter((path) => paths.has(path)).length}{" "}
            matching files
          </p>
        )}
      </div>
      <FileTree
        model={model}
        className="change-file-tree"
        aria-label="Changed files"
      />
    </div>
  );
}
