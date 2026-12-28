import { Button } from "@/components/ui/button";
import { Result } from "@/components/request/result";
import { Badge } from "@/components/ui/badge";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { Link } from "@/components/navigation/link";
import {
  endpoint,
  useRequest,
  type Change,
  type Diff,
  type Repository,
} from "@/lib/api";
import {
  diffColors,
  enableCodeKeyboardScroll,
  type CodeThemes,
} from "@/lib/code-theme";
import { repoHref } from "@/lib/repository-route";
import {
  parseDiffFromFile,
  type DiffLineAnnotation,
  type SelectedLineRange,
} from "@pierre/diffs";
import { FileDiff, type FileDiffOptions } from "@pierre/diffs/react";
import { CheckIcon, CodeIcon, CopyIcon } from "@primer/octicons-react";
import {
  ChevronDownIcon,
  ChevronRightIcon,
  MessageSquareTextIcon,
} from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import type {
  DiffReviewState,
  DiffSelection,
  DiffTarget,
  InlineDiffThread,
} from "./model";
import { RepositoryMarkdown } from "../files/markdown";
import { AssetReview, reviewAsset } from "./asset-review";
import { TableFileDiff } from "./table-file-diff";
import { commentedLinesCss } from "./highlights";
import { EditNavigation } from "./edit-navigation";
import { diffIgnoringWhitespace } from "./whitespace";

type DiffAnnotation =
  | { kind: "thread"; thread: InlineDiffThread }
  | { kind: "selection"; selection: DiffSelection };

// The syntax palettes assume plain backgrounds. Highlighted edits need
// darker tokens in light mode and lighter tokens on dark word highlights.
const lightChangeContrast = `
[data-line-type^="change-"] span[style*="--diffs-token-light"] {
  color: color-mix(in srgb, var(--diffs-token-light) 80%, black);
}`;

const darkChangeContrast = `
[data-diff-span] span[style*="--diffs-token-dark"] {
  color: color-mix(in srgb, var(--diffs-token-dark) 70%, white);
}`;

function enableContextButtons(container: HTMLElement) {
  // Pierre renders clickable divs inside the shadow root for hidden lines.
  container.shadowRoot
    ?.querySelectorAll<HTMLElement>("[data-expand-button]")
    .forEach((button) => {
      if (!button.textContent?.trim()) {
        button.ariaLabel = button.hasAttribute("data-expand-up")
          ? "Show first hidden lines"
          : button.hasAttribute("data-expand-down")
            ? "Show last hidden lines"
            : "Expand unchanged lines";
      }
      button.tabIndex = 0;
      button.onkeydown = (event) => {
        if (event.key !== "Enter" && event.key !== " ") return;
        event.preventDefault();
        button.click();
      };
    });
}

function isMarkdownPath(path: string) {
  return /\.(?:md|markdown)$/i.test(path);
}

function changeVariant(kind: string) {
  if (kind === "Added") return "success" as const;
  if (kind === "Deleted") return "destructive" as const;
  return "secondary" as const;
}

export function DiffView({
  id,
  repo,
  rev,
  base,
  change,
  theme,
  codeThemes,
  eager,
  review,
  target,
  hideWhitespace,
  layout,
  overflow,
  fileAction,
  defaultMarkdownView = "preview",
  collapsed = false,
  onToggleCollapsed,
  forceExpanded = false,
}: {
  id: string;
  repo: Pick<Repository, "owner" | "name">;
  rev: string;
  theme: "light" | "dark";
  codeThemes: CodeThemes;
  base?: string;
  change: Change;
  eager: boolean;
  review?: DiffReviewState;
  target?: DiffTarget;
  hideWhitespace: boolean;
  overflow: "wrap" | "scroll";
  layout: "split" | "unified";
  fileAction?: string;
  defaultMarkdownView?: "preview" | "raw";
  collapsed?: boolean;
  onToggleCollapsed?: () => void;
  forceExpanded?: boolean;
}) {
  const container = useRef<HTMLElement | null>(null);
  const panel = useRef<HTMLElement>(null);
  const completeReviewJump = useRef<(() => void) | null>(null);
  const [load, setLoad] = useState(eager);
  const [copiedPath, setCopiedPath] = useState(false);
  const isCollapsed = !forceExpanded && collapsed;
  const markdown = isMarkdownPath(change.path);
  const [markdownMode, setMarkdownMode] = useState<"preview" | "raw">(
    defaultMarkdownView,
  );
  // A review jump must land on the diff annotation, not a rendered preview.
  useEffect(() => {
    if (target) setMarkdownMode("raw");
  }, [target]);
  useEffect(() => {
    const node = panel.current;
    if (!node || !target) return;
    setLoad(true);
    if (target.thread === undefined) {
      const frame = requestAnimationFrame(() => {
        node.scrollIntoView({ block: "start" });
        node.focus({ preventScroll: true });
      });
      return () => cancelAnimationFrame(frame);
    }
    const previousFocus = document.activeElement;
    node.scrollIntoView({ block: "nearest" });
    completeReviewJump.current = () => {
      const annotation = node.querySelector<HTMLElement>(
        `[data-thread-number="${target.thread}"]`,
      );
      // The diff can mount the annotation before its shadow slot is ready.
      if (!annotation?.getClientRects().length) return;
      completeReviewJump.current = null;
      annotation.scrollIntoView({ block: "nearest" });
      if (
        document.activeElement === previousFocus ||
        document.activeElement === document.body
      ) {
        annotation.focus({ preventScroll: true });
      }
    };
    completeReviewJump.current();
    return () => {
      completeReviewJump.current = null;
    };
  }, [target]);
  useEffect(() => {
    const node = panel.current;
    if (load || isCollapsed || !node) return;
    if (!("IntersectionObserver" in window)) {
      setLoad(true);
      return;
    }
    const pane = node.closest<HTMLElement>(".change-diff-pane");
    const paneScrolls =
      pane !== null &&
      ["auto", "scroll"].includes(getComputedStyle(pane).overflowY);
    const root = paneScrolls ? pane : null;
    const observer = new IntersectionObserver(
      (entries) => {
        if (!entries.some((entry) => entry.isIntersecting)) return;
        setLoad(true);
        observer.disconnect();
      },
      { root, rootMargin: "600px 0px" },
    );
    observer.observe(node);
    return () => observer.disconnect();
  }, [isCollapsed, load]);
  const state = useRequest<Diff>(
    !load || isCollapsed
      ? null
      : fileAction
        ? endpoint(repo, fileAction, {
            path_hex: change.path_hex,
          })
        : endpoint(repo, "diff", { rev, base, path_hex: change.path_hex }),
  );
  const fileThreads = useMemo(
    () =>
      (review?.threads ?? []).filter(
        (thread) =>
          thread.path_hex === change.path_hex &&
          !thread.outdated &&
          !thread.vanished,
      ),
    [change.path_hex, review?.threads],
  );
  const fileSelections = useMemo(
    () =>
      (review?.selections ?? []).filter(
        (selection) => selection.pathHex === change.path_hex,
      ),
    [change.path_hex, review?.selections],
  );
  const commentHighlightCss = useMemo(
    () =>
      review
        ? commentedLinesCss({
            threads: fileThreads,
            selections: fileSelections,
            layout,
            targetThread: target?.thread,
          })
        : undefined,
    [fileSelections, fileThreads, layout, review, target?.thread],
  );
  const options = useMemo<FileDiffOptions<DiffAnnotation, undefined>>(
    () => ({
      theme: codeThemes,
      themeType: theme,
      diffStyle: layout,
      overflow,
      // The panel header owns the filename once; the built-in header repeated it.
      disableFileHeader: true,
      preferredHighlighter: "highlights",
      onPostRender: (node, _instance, phase) => {
        if (phase === "unmount") return;
        container.current = node;
        enableCodeKeyboardScroll(node);
        enableContextButtons(node);
        completeReviewJump.current?.();
      },
      unsafeCSS:
        "[data-no-newline] > span { opacity: 0.8; }" +
        (theme === "light" ? lightChangeContrast : darkChangeContrast) +
        (commentHighlightCss ?? ""),
      ...(review
        ? {
            enableLineSelection: true,
            onLineSelected: (range: SelectedLineRange | null) =>
              review.onLineSelected(change, range),
          }
        : {}),
    }),
    [change, codeThemes, commentHighlightCss, layout, overflow, review, theme],
  );
  const files = useMemo(() => {
    const data = state.data;
    if (
      !data ||
      (!data.old && !data.new) ||
      (data.old && data.old.text === null) ||
      (data.new && data.new.text === null)
    )
      return null;
    const oldFile = data.old
      ? {
          name: data.path,
          contents: data.old.text ?? "",
          cacheKey: data.old.oid,
        }
      : null;
    const newFile = data.new
      ? {
          name: data.path,
          contents: data.new.text ?? "",
          cacheKey: data.new.oid,
        }
      : null;
    if (newFile) return { oldFile, newFile };
    if (oldFile) return { oldFile, newFile: null };
    return null;
  }, [state.data]);
  const asset = review && state.data ? reviewAsset(change) : undefined;
  const omitted = Boolean(
    state.data &&
    (state.data.old?.text === null || state.data.new?.text === null),
  );
  // text_truncated is set only when the server decoded text but omitted it for
  // size; a null text without that flag is binary or otherwise unrenderable.
  const largeText = Boolean(
    state.data &&
    (state.data.old?.text_truncated || state.data.new?.text_truncated),
  );
  const binary = omitted && !largeText;
  const markdownSource = markdown
    ? (state.data?.new?.text ?? state.data?.old?.text ?? null)
    : null;
  const previewing =
    markdown &&
    markdownMode === "preview" &&
    markdownSource !== null &&
    !omitted;
  const previewRev = change.kind === "Deleted" ? (base ?? rev) : rev;
  const directory = change.path_hex.split("2f").slice(0, -1).join("2f");
  const fileHref = repoHref(repo, {
    rev: previewRev,
    path: change.path_hex,
    kind: "Blob",
  });
  const lineAnnotations = useMemo<DiffLineAnnotation<DiffAnnotation>[]>(() => {
    const threads = fileThreads.map((thread) => ({
      side:
        thread.side === "old" ? ("deletions" as const) : ("additions" as const),
      lineNumber: thread.end_line,
      metadata: { kind: "thread" as const, thread },
    }));
    const selections = fileSelections.map((selection) => ({
      side:
        selection.side === "old"
          ? ("deletions" as const)
          : ("additions" as const),
      lineNumber: selection.end,
      metadata: { kind: "selection" as const, selection },
    }));
    return [...threads, ...selections];
  }, [fileSelections, fileThreads]);
  const complete =
    !state.data?.old?.text_truncated && !state.data?.new?.text_truncated;
  const filteredDiff = useMemo(
    () =>
      hideWhitespace && complete && files?.oldFile && files.newFile
        ? diffIgnoringWhitespace(files.oldFile, files.newFile)
        : undefined,
    [complete, files, hideWhitespace],
  );
  const anchorThread =
    target &&
    (review?.threads ?? []).find(
      (thread) =>
        thread.number === target.thread && thread.path_hex === change.path_hex,
    );
  const revealWhitespace = !!(
    filteredDiff &&
    anchorThread &&
    !filteredDiff.hunks.some((hunk) => {
      const start =
        anchorThread.side === "old" ? hunk.deletionStart : hunk.additionStart;
      const count =
        anchorThread.side === "old" ? hunk.deletionCount : hunk.additionCount;
      return (
        anchorThread.start_line >= start &&
        anchorThread.end_line < start + count
      );
    })
  );
  const renderedDiff = useMemo(() => {
    if (filteredDiff && !revealWhitespace) return filteredDiff;
    return files ? parseDiffFromFile(files.oldFile, files.newFile) : undefined;
  }, [files, filteredDiff, revealWhitespace]);
  const openThreads = fileThreads.filter((thread) => !thread.resolved);
  const openThread = openThreads[0];
  // Hunk counts include context. Only count the changed lines of the
  // rendered patch so whitespace filtering and thread reveals agree.
  const stats = useMemo(() => {
    if (!review || !renderedDiff || !complete || previewing || isCollapsed)
      return;
    let added = 0,
      removed = 0;
    for (const hunk of renderedDiff.hunks) {
      added += hunk.additionLines;
      removed += hunk.deletionLines;
    }
    if (added || removed) return { added, removed };
  }, [!!review, renderedDiff, complete, previewing, isCollapsed]);
  return (
    <section
      ref={panel}
      tabIndex={target && target.thread === undefined ? -1 : undefined}
      id={id}
      className={
        isCollapsed
          ? "panel diff-panel diff-panel-collapsed"
          : "panel diff-panel"
      }
      data-change-path={change.path}
      data-change-path-hex={change.path_hex}
      aria-labelledby={`${id}-heading`}
    >
      <div className="panel-header">
        <div className="diff-file-heading">
          {onToggleCollapsed && !forceExpanded && (
            <Button
              type="button"
              variant="ghost"
              size="icon-sm"
              className="diff-collapse-toggle"
              aria-expanded={!isCollapsed}
              aria-label={
                isCollapsed
                  ? `Expand diff for ${change.path}`
                  : `Collapse diff for ${change.path}`
              }
              onClick={() => {
                if (isCollapsed) setLoad(true);
                onToggleCollapsed();
              }}
            >
              {isCollapsed ? (
                <ChevronRightIcon aria-hidden="true" />
              ) : (
                <ChevronDownIcon aria-hidden="true" />
              )}
            </Button>
          )}
          <h4 title={change.path} id={`${id}-heading`}>
            {change.path}
          </h4>
          <Button
            type="button"
            variant="ghost"
            size="icon-sm"
            className="diff-copy-path"
            aria-label={`Copy path ${change.path}`}
            title={copiedPath ? "Copied" : "Copy file path"}
            onClick={async () => {
              try {
                await navigator.clipboard?.writeText(change.path);
                setCopiedPath(true);
                window.setTimeout(() => setCopiedPath(false), 2000);
              } catch {
                // Clipboard may be unavailable outside secure contexts.
              }
            }}
          >
            {copiedPath ? (
              <CheckIcon aria-hidden="true" />
            ) : (
              <CopyIcon aria-hidden="true" />
            )}
          </Button>
          <Badge variant={changeVariant(change.kind)}>
            {change.kind === "ModeChanged"
              ? "Mode changed"
              : change.kind === "TypeChanged"
                ? "Type changed"
                : change.kind}
          </Badge>
          {stats && (
            <span
              className="diff-line-counts"
              role="img"
              aria-label={`Lines added: ${stats.added}, lines removed: ${stats.removed}`}
            >
              {!!stats.added && (
                <span className="text-success">+{stats.added}</span>
              )}
              {!!stats.removed && (
                <span className="text-destructive">−{stats.removed}</span>
              )}
            </span>
          )}
          {change.old?.mode !== change.new?.mode &&
            (!review || (change.old && change.new)) && (
              <code>
                {change.old?.mode ?? "—"} → {change.new?.mode ?? "—"}
              </code>
            )}
        </div>
        <div className="diff-file-actions">
          {stats && renderedDiff && (
            <EditNavigation
              key={filteredDiff && !revealWhitespace ? "filtered" : "raw"}
              diff={renderedDiff}
              container={container}
            />
          )}
          {review && openThread && (
            <Button
              variant="ghost"
              size="sm"
              className="diff-open-thread"
              aria-label={`Jump to open conversation in ${change.path}`}
              onClick={() => review.onThreadSelected(openThread)}
            >
              <MessageSquareTextIcon aria-hidden="true" />
              {openThreads.length}
              {review.fileSummaryPartial ? "+" : ""} open
            </Button>
          )}
          <Button
            asChild
            variant="ghost"
            size="icon-sm"
            aria-label={`View file ${change.path}`}
            title="View file at this revision"
          >
            <Link href={fileHref}>
              <CodeIcon aria-hidden="true" />
            </Link>
          </Button>
          {markdown && markdownSource !== null && !omitted && (
            <ToggleGroup
              role="group"
              type="single"
              variant="outline"
              size="sm"
              spacing={0}
              aria-label="Markdown view"
              value={markdownMode}
              onValueChange={(value) => {
                if (value === "preview" || value === "raw")
                  setMarkdownMode(value);
              }}
            >
              <ToggleGroupItem
                value="preview"
                role="button"
                aria-pressed={markdownMode === "preview"}
                aria-checked={undefined}
              >
                Preview
              </ToggleGroupItem>
              <ToggleGroupItem
                value="raw"
                role="button"
                aria-pressed={markdownMode === "raw"}
                aria-checked={undefined}
              >
                Raw diff
              </ToggleGroupItem>
            </ToggleGroup>
          )}
          {review?.renderFileActions?.(change)}
        </div>
      </div>
      {!isCollapsed &&
        state.data &&
        (asset ? (
          <AssetReview
            key={JSON.stringify([
              repo.owner,
              repo.name,
              change.path_hex,
              state.data.base,
              state.data.commit,
            ])}
            repo={repo}
            pathHex={change.path_hex}
            file={state.data}
            descriptor={asset}
          />
        ) : (
          <TableFileDiff
            access={review?.tableAccess}
            repo={repo}
            file={state.data}
          />
        ))}
      {isCollapsed ? null : load ? (
        <Result state={state}>
          {() =>
            asset && omitted ? null : largeText ? (
              <div className="notice diff-content-omitted">
                <strong>This file is too large to display in the diff.</strong>
                <p>
                  <Link href={fileHref}>Open the file at this revision</Link> to
                  download it.
                </p>
              </div>
            ) : binary ? (
              <div className="notice diff-content-omitted">
                <strong>Binary content changed.</strong>
                <p>
                  <Link href={fileHref}>Open the file at this revision</Link> to
                  download it.
                </p>
              </div>
            ) : filteredDiff &&
              !revealWhitespace &&
              !filteredDiff.hunks.length ? (
              <div className="notice">
                No text changes with whitespace hidden.
              </div>
            ) : previewing ? (
              <div className="diff-markdown-preview">
                <RepositoryMarkdown
                  repo={repo}
                  rev={previewRev}
                  revision={previewRev}
                  directory={directory}
                  theme={theme}
                  codeThemes={codeThemes}
                >
                  {markdownSource ?? ""}
                </RepositoryMarkdown>
              </div>
            ) : renderedDiff ? (
              <>
                {revealWhitespace && (
                  <p className="notice">
                    Showing whitespace for the selected review comment.
                  </p>
                )}
                <FileDiff<DiffAnnotation>
                  key={`${theme}:${codeThemes.light}:${codeThemes.dark}:${layout}`}
                  fileDiff={renderedDiff}
                  options={options}
                  lineAnnotations={lineAnnotations}
                  renderAnnotation={(annotation) => {
                    const metadata = annotation.metadata;
                    if (metadata.kind === "selection")
                      return (
                        review?.renderSelection?.(change, metadata.selection) ??
                        null
                      );
                    const { thread } = metadata;
                    if (review?.renderAnnotation) {
                      return review.renderAnnotation(thread);
                    }
                    return (
                      <Button
                        variant="ghost"
                        type="button"
                        className="inline-review-annotation"
                        data-thread-number={thread.number}
                        aria-label={`Open review thread #${thread.number}`}
                        onClick={() => review?.onThreadSelected(thread)}
                      >
                        {`Comment #${thread.number}`}
                      </Button>
                    );
                  }}
                  style={diffColors}
                />
              </>
            ) : (
              <div className="notice diff-content-omitted">
                <strong>This file changed without inline content.</strong>
                <p>
                  <Link href={fileHref}>Open the file at this revision</Link> to
                  download it.
                </p>
              </div>
            )
          }
        </Result>
      ) : (
        <div className="diff-placeholder muted" aria-hidden="true">
          Diff loads as it comes into view.
        </div>
      )}
    </section>
  );
}
