import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { type Change, type Repository } from "@/lib/api";
import { useBrowserPreference } from "@/lib/browser-preference";
import { type CodeThemes } from "@/lib/code-theme";
import { useMediaQuery } from "@/lib/media-query";
import { useEffect, useMemo, useRef, useState } from "react";
import { DiffView } from "./file";
import type { DiffReviewState, DiffTarget } from "./model";
import { changePanelId } from "./model";
import { DiffThemeControl } from "./theme";
import { ChangeTree } from "./tree";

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
}) {
  const diffPane = useRef<HTMLDivElement>(null);
  const heading = `${idPrefix}changed-files-heading`;
  const scope = review?.preferenceScope ?? "comparison";
  const [selectedPath, setSelectedPath] = useState<string>();
  const [query, setQuery] = useState("");
  const [hideViewed, setHideViewed] = useState(false);

  const [whitespace, setWhitespace] = useBrowserPreference(
    `crab-diff-whitespace-${scope}`,
    ["show", "hide"],
  );
  const [layout, setLayout] = useBrowserPreference(
    `crab-diff-layout-${scope}`,
    ["split", "unified"],
  );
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
  const tracksScroll = review !== undefined;

  function resetView() {
    setDismissedTarget(review?.target);
    setSelectedPath(undefined);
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

  function scrollToChange(change: Change) {
    const pane = diffPane.current;
    const panel = document.getElementById(
      idPrefix + changePanelId(change.path_hex),
    );
    if (!pane || !panel) return;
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
      return;
    }
    // Stacked narrow layouts scroll the page instead of the pane; without this
    // the selected diff stays off-screen below the 240px file tree.
    panel.scrollIntoView({
      block: "start",
      behavior: window.matchMedia("(prefers-reduced-motion: reduce)").matches
        ? "auto"
        : "smooth",
    });
  }

  return (
    <>
      <h3 id={heading}>
        {changes.length} changed {changes.length === 1 ? "file" : "files"}
      </h3>
      {changes.length ? (
        <section
          className={`change-workspace${sticky ? " change-workspace-sticky" : ""}`}
          aria-labelledby={heading}
        >
          <div className="change-workspace-toolbar">
            <Input
              type="search"
              aria-label="Filter changed files"
              placeholder="Filter by path"
              value={query}
              className="change-filter"
              onChange={(event) => updateQuery(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === "Escape") updateQuery("");
              }}
            />
            <div className="change-display-controls">
              <ToggleGroup
                role="group"
                type="single"
                variant="outline"
                spacing={0}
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
                  aria-pressed={diffLayout === "unified"}
                  aria-checked={undefined}
                >
                  Unified
                </ToggleGroupItem>
              </ToggleGroup>
              <DiffThemeControl />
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
          </div>
          <div className="change-workspace-body">
            <div className="change-tree-pane">
              <ChangeTree
                key={`${scope}:${hideViewed ? "hide-viewed" : "all"}`}
                changes={baseFiles}
                query={query}
                selected={activePath}
                onSelect={scrollToChange}
                review={review}
              />
            </div>
            <div
              ref={diffPane}
              className="change-diff-pane"
              aria-label="Changed file diffs"
            >
              {visible.length ? (
                <div className="change-diff-list">
                  {visible.map((change, index) => (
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
                      review={review}
                      fileAction={fileAction}
                      defaultMarkdownView={review ? "raw" : "preview"}
                      layout={diffLayout}
                      hideWhitespace={whitespace === "hide"}
                      target={
                        change.path_hex === revealedPath ? target : undefined
                      }
                    />
                  ))}
                </div>
              ) : (
                <p className="muted change-workspace-empty">
                  No changed files match these filters.
                </p>
              )}
            </div>
          </div>
        </section>
      ) : (
        <p className="muted">This comparison has no changed files.</p>
      )}
    </>
  );
}
