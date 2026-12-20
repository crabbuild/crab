import { useRequestLifetime } from "@/lib/request-lifetime";
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { FileTree, useFileTree } from "@pierre/trees/react";
import { Button } from "@/components/ui/button";
import {
  InputGroup,
  InputGroupAddon,
  InputGroupInput,
} from "@/components/ui/input-group";
import { SearchIcon } from "@primer/octicons-react";
import { FileTypeIcon } from "../file-type-icon";
import { fileTreeNavigationCSS, hideTreeSearchCSS } from "./navigation-style";
import {
  displayHex,
  endpoint,
  parentHex,
  request,
  type Entry,
  type Page,
  type Repository,
  type SearchResults,
} from "@/lib/api";

type SearchState = {
  query: string;
  loading: boolean;
  items: Entry[];
  truncated: boolean;
  error?: string;
};

type TreeLayout = { expanded: string[]; scrollTop: number; path?: string };

function readTree(key: string): TreeLayout | undefined {
  try {
    const saved = JSON.parse(sessionStorage.getItem(key) ?? "null");
    if (
      Array.isArray(saved?.expanded) &&
      saved.expanded.every((path: unknown) => typeof path === "string") &&
      Number.isFinite(saved.scrollTop) &&
      saved.scrollTop >= 0 &&
      (saved.path === undefined || typeof saved.path === "string")
    )
      return saved;
  } catch {
    // Storage can be blocked or contain invalid JSON.
  }
}

export function RepositoryTree({
  repo,
  rev,
  storageKey,
  activePath,
  activePathHex,
  touchTargets = false,
  focusRequest,
  onSelect,
}: {
  repo: Repository;
  rev: string;
  storageKey: string;
  activePath?: string;
  activePathHex?: string;
  touchTargets?: boolean;
  focusRequest: number;
  onSelect: (entry: Entry) => void;
}) {
  const [saved] = useState(() => readTree(storageKey));
  const initialPath = useRef(
    saved?.path === activePath ? activePath : undefined,
  );
  const entries = useRef(new Map<string, Entry>());
  const select = useRef(onSelect);
  const syncingSelection = useRef(false);
  const loadDirectory = useRef(
    (_path: string, _pathHex: string): Promise<void> => Promise.resolve(),
  );
  select.current = onSelect;
  const [error, setError] = useState("");
  const [attempt, setAttempt] = useState(0);
  const [pending, setPending] = useState(0);
  const captureTree = useRequestLifetime({
    scope: JSON.stringify([repo.id, rev]),
    reset: () => {
      setPending(0);
      setError("");
    },
  });
  const captureSelection = useRequestLifetime({
    scope: JSON.stringify([repo.id, rev, activePath]),
  });
  const ancestors = useMemo(() => {
    const paths: { path: string; pathHex: string }[] = [];
    let pathHex = parentHex(activePathHex ?? "");
    while (pathHex) {
      paths.unshift({ path: displayHex(pathHex), pathHex });
      pathHex = parentHex(pathHex);
    }
    return paths;
  }, [activePathHex]);
  const { model } = useFileTree({
    paths: [],
    initialExpansion: "closed",
    flattenEmptyDirectories: false,
    fileTreeSearchMode: "hide-non-matches",
    search: true,
    density: "default",
    itemHeight: touchTargets ? 44 : 32,
    icons: "complete",
    renaming: false,
    dragAndDrop: false,
    // Pierre exposes one leading icon slot for directories. GitHub uses both a
    // disclosure chevron and a folder, so its supported CSS escape hatch adds it.
    unsafeCSS: fileTreeNavigationCSS + hideTreeSearchCSS,
    onSelectionChange(paths) {
      if (syncingSelection.current) return;
      const entry = entries.current.get((paths[0] ?? "").replace(/\/$/, ""));
      if (entry) select.current(entry);
    },
  });
  const [query, setQuery] = useState("");
  const searchInput = useRef<HTMLInputElement>(null);
  const [activeResult, setActiveResult] = useState(0);
  const [searchState, setSearchState] = useState<SearchState>({
    query: "",
    loading: false,
    items: [],
    truncated: false,
  });
  const normalizedQuery = query.trim();
  // The virtual list lives in Pierre's shadow root. Browsers reset its native
  // scroll offset when the sidebar moves, even though the model survives.
  const scrollTop = useRef(
    saved?.path === activePath ? (saved?.scrollTop ?? 0) : 0,
  );
  useLayoutEffect(() => {
    const viewport = model
      .getFileTreeContainer()
      ?.shadowRoot?.querySelector<HTMLElement>(
        "[data-file-tree-virtualized-scroll]",
      );
    if (!viewport) return;
    const remember = () => {
      if (viewport.isConnected && viewport.clientHeight)
        scrollTop.current = viewport.scrollTop;
    };
    viewport.addEventListener("scroll", remember);
    // Wait for the portal and expanded folders. A partial list would clamp
    // the saved offset and overwrite it with a position near the top.
    const frame = requestAnimationFrame(() => {
      if (
        !pending &&
        viewport.isConnected &&
        !viewport.scrollTop &&
        scrollTop.current
      )
        viewport.scrollTop = scrollTop.current;
    });
    return () => {
      cancelAnimationFrame(frame);
      viewport.removeEventListener("scroll", remember);
    };
  });
  const captureSearch = useRequestLifetime({
    scope: JSON.stringify([repo.id, rev, normalizedQuery]),
  });
  const searchResults =
    searchState.query === normalizedQuery ? searchState.items : [];
  // TreePortal attaches the retained tree in its parent layout effect.
  // Focusing a detached input when the shortcut reopens the tree is a no-op.
  useEffect(() => {
    if (focusRequest > 0) searchInput.current?.focus();
  }, [focusRequest]);
  useEffect(() => {
    if (!normalizedQuery || !searchResults[activeResult]) return;
    document
      .getElementById(`repository-search-result-${activeResult}`)
      ?.scrollIntoView({ block: "nearest" });
  }, [activeResult, normalizedQuery, searchResults]);
  useEffect(() => {
    setActiveResult(0);
    if (!normalizedQuery) {
      setSearchState({
        query: "",
        loading: false,
        items: [],
        truncated: false,
      });
      return;
    }
    const controller = new AbortController();
    const operation = captureSearch(() => !controller.signal.aborted);
    setSearchState({
      query: normalizedQuery,
      loading: true,
      items: [],
      truncated: false,
    });
    const timer = window.setTimeout(() => {
      void request<SearchResults>(
        endpoint(repo, "search", {
          rev,
          q: normalizedQuery,
          limit: "50",
        }),
        controller.signal,
        repo.id,
        undefined,
        undefined,
        operation.current,
      )
        .then(({ data }) => {
          if (operation.current())
            setSearchState({
              query: normalizedQuery,
              loading: false,
              items: data.items,
              truncated: data.truncated,
            });
        })
        .catch((failure: unknown) => {
          if (operation.current())
            setSearchState({
              query: normalizedQuery,
              loading: false,
              items: [],
              truncated: false,
              error:
                failure instanceof Error
                  ? failure.message
                  : "Could not search repository files",
            });
        });
    }, 200);
    return () => {
      window.clearTimeout(timer);
      controller.abort();
    };
  }, [repo.owner, repo.name, rev, normalizedQuery, captureSearch]);
  function openSearchResult(entry: Entry) {
    setQuery("");
    select.current(entry);
  }
  useEffect(() => {
    const controller = new AbortController();
    const operation = captureTree(() => !controller.signal.aborted);
    const loads = new Map<string, Promise<void>>();
    const toExpand = new Set(saved?.expanded);
    entries.current.clear();
    model.resetPaths([]);
    setError("");
    setPending(0);
    async function load(path: string, pathHex: string) {
      if (!operation.current()) return;
      const existing = loads.get(path);
      if (existing) return existing;
      const pendingLoad = (async () => {
        setPending((value) => value + 1);
        try {
          let cursor: string | undefined;
          do {
            const result = await request<Page<Entry>>(
              endpoint(repo, "tree", {
                rev,
                path_hex: pathHex,
                limit: "200",
                cursor,
              }),
              controller.signal,
              repo.id,
              undefined,
              undefined,
              operation.current,
            );
            if (!operation.current()) return;
            const additions = result.data.items.filter(
              (entry) => !entries.current.has(entry.path),
            );
            for (const entry of additions)
              entries.current.set(entry.path, entry);
            // Batch additions preserve focus and expansion while a directory streams in.
            model.batch(
              additions.map((entry) => ({
                type: "add",
                path: entry.path + (entry.kind === "Tree" ? "/" : ""),
              })),
            );
            cursor = result.data.next ?? undefined;
          } while (cursor);
        } catch (error: unknown) {
          if (operation.current())
            setError(
              error instanceof Error
                ? error.message
                : "Could not load directory",
            );
        } finally {
          if (operation.current()) setPending((value) => value - 1);
        }
      })();
      loads.set(path, pendingLoad);
      return pendingLoad;
    }
    const unsubscribe = model.subscribe(() => {
      const restore: string[] = [];
      for (const row of model.getVisibleRows(0, model.getVisibleCount())) {
        if (row.kind !== "directory") continue;
        if (toExpand.delete(row.path) && !row.isExpanded)
          restore.push(row.path);
        if (!row.isExpanded) continue;
        const entry = entries.current.get(row.path.replace(/\/$/, ""));
        if (entry) void load(entry.path, entry.path_hex);
      }
      // Expand only paths returned by this revision. Expansion synchronously
      // notifies subscribers, so consume the whole batch before opening it.
      for (const path of restore) {
        const item = model.getItem(path);
        if (item && "expand" in item) item.expand();
      }
    });
    // Snapshot only on navigation or refresh, never on each scroll event.
    // Unseen descendants of collapsed folders stay dormant until reopened.
    function save() {
      if (!entries.current.size) return;
      const expanded = new Set(toExpand);
      for (const path of loads.keys()) {
        if (!path) continue;
        const item = model.getItem(path);
        if (item && "isExpanded" in item && item.isExpanded())
          expanded.add(item.getPath());
      }
      const layout: TreeLayout = {
        expanded: [...expanded],
        scrollTop: scrollTop.current,
        path: model.getSelectedPaths()[0]?.replace(/\/$/, ""),
      };
      try {
        sessionStorage.setItem(storageKey, JSON.stringify(layout));
      } catch {
        // Navigation still works in memory if storage is full or disabled.
      }
    }
    window.addEventListener("pagehide", save);
    loadDirectory.current = load;
    void load("", "");
    return () => {
      window.removeEventListener("pagehide", save);
      save();
      controller.abort();
      unsubscribe();
      if (loadDirectory.current === load)
        loadDirectory.current = () => Promise.resolve();
    };
  }, [
    repo.owner,
    repo.name,
    rev,
    model,
    attempt,
    captureTree,
    saved,
    storageKey,
  ]);
  useEffect(() => {
    let frame: number | undefined;
    let cancelled = false;
    const operation = captureSelection(() => !cancelled);
    void (async () => {
      await loadDirectory.current("", "");
      for (const ancestor of ancestors) {
        if (!operation.current()) return;
        const item = model.getItem(`${ancestor.path}/`);
        if (item && "expand" in item) item.expand();
        await loadDirectory.current(ancestor.path, ancestor.pathHex);
      }
      if (!operation.current() || !activePath) return;
      const item = model.getItem(activePath);
      if (!item) return;
      frame = requestAnimationFrame(() => {
        if (!operation.current()) return;
        const selected = model.getSelectedPaths();
        if (selected.length === 1 && item.isSelected()) return;
        // Pierre's select() is additive. Replace the previous tab's highlight
        // without treating the selection changes as clicks on the tree.
        syncingSelection.current = true;
        try {
          for (const path of selected) {
            if (path !== item.getPath()) model.getItem(path)?.deselect();
          }
          item.select();
        } finally {
          syncingSelection.current = false;
        }
        // A refresh may intentionally leave the active file off screen.
        // Subsequent tab switches and new deep links must still reveal it.
        if (initialPath.current !== activePath)
          model.scrollToPath(activePath, { offset: "nearest" });
        initialPath.current = undefined;
      });
    })();
    return () => {
      cancelled = true;
      if (frame !== undefined) cancelAnimationFrame(frame);
    };
  }, [
    repo.owner,
    repo.name,
    rev,
    model,
    attempt,
    activePath,
    ancestors,
    captureSelection,
  ]);
  return (
    <>
      <InputGroup className="tree-search">
        <InputGroupAddon>
          <SearchIcon aria-hidden="true" />
        </InputGroupAddon>
        <InputGroupInput
          ref={searchInput}
          id="repository-tree-search"
          type="search"
          role="combobox"
          aria-label="Go to file"
          aria-autocomplete="list"
          aria-expanded={searchResults.length > 0}
          aria-controls={
            searchResults.length ? "repository-search-results" : undefined
          }
          aria-activedescendant={
            searchResults[activeResult]
              ? `repository-search-result-${activeResult}`
              : undefined
          }
          placeholder="Go to file"
          value={query}
          onChange={(event) => setQuery(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === "Escape") {
              setQuery("");
              event.currentTarget.blur();
              return;
            }
            if (event.key === "ArrowDown" && searchResults.length) {
              event.preventDefault();
              setActiveResult((value) =>
                Math.min(value + 1, searchResults.length - 1),
              );
            } else if (event.key === "ArrowUp" && searchResults.length) {
              event.preventDefault();
              setActiveResult((value) => Math.max(value - 1, 0));
            } else if (event.key === "Enter" && searchResults[activeResult]) {
              event.preventDefault();
              openSearchResult(searchResults[activeResult]);
            }
          }}
        />
        <InputGroupAddon align="inline-end">
          <kbd aria-hidden="true">T</kbd>
        </InputGroupAddon>
      </InputGroup>
      {normalizedQuery ? (
        <div
          className="tree-search-results"
          aria-label="Repository file search results"
        >
          {searchState.loading ? (
            <p role="status">Searching repository…</p>
          ) : searchState.error ? (
            <p className="error" role="alert">
              {searchState.error}
            </p>
          ) : searchResults.length ? (
            <>
              <ul id="repository-search-results" role="listbox">
                {searchResults.map((entry, index) => (
                  <li
                    id={`repository-search-result-${index}`}
                    key={entry.path_hex}
                    role="option"
                    className={index === activeResult ? "active" : undefined}
                    aria-selected={index === activeResult}
                    onMouseDown={(event) => event.preventDefault()}
                    onMouseEnter={() => setActiveResult(index)}
                    onClick={() => openSearchResult(entry)}
                  >
                    <FileTypeIcon path={entry.path} />
                    <span>{entry.path}</span>
                  </li>
                ))}
              </ul>
              {searchState.truncated && (
                <p role="status">
                  Showing the first 50 matches. Refine your search.
                </p>
              )}
            </>
          ) : (
            <p>No files match “{normalizedQuery}”.</p>
          )}
        </div>
      ) : (
        <>
          <FileTree
            model={model}
            className="repository-tree"
            aria-label="Repository files"
          />
          {pending > 0 && (
            <p className="tree-hint" role="status">
              Loading {pending} {pending === 1 ? "folder" : "folders"}…
            </p>
          )}
          {error && (
            <div className="error tree-hint" role="alert">
              {error}
              <Button
                variant="outline"
                onClick={() => setAttempt((value) => value + 1)}
              >
                Reload tree
              </Button>
            </div>
          )}
        </>
      )}
    </>
  );
}
