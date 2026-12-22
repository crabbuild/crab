import { ContextActions } from "@/components/AgentComposer";
import type { SelectedLineRange } from "@pierre/diffs";
import { Button } from "@/components/ui/button";
import {
  Collapsible,
  CollapsibleContent,
  CollapsibleTrigger,
} from "@/components/ui/collapsible";
import { PatchDiff } from "@pierre/diffs/react";
import { Trash2 } from "lucide-react";
import { Fragment, useMemo } from "react";
import { useEffectiveTheme } from "../hooks/useEffectiveTheme";
import { diffOptions } from "../lib/diffTheme";
import { ParsedFile, ParsedHunk, parsePatch } from "../lib/parse-patch";
import { pointerChange, type PointerPatchKind } from "../lib/pointer-detection";
import { HunkToolbar } from "./HunkToolbar";
import { PointerFileCard } from "./PointerFileCard";

export interface InlinePatchDiffAction {
  hunk: ParsedHunk;
}

export interface InlinePatchDiffLineAction {
  hunk: ParsedHunk;
  side: "add" | "del";
  /** Absolute line number in the respective (old/new) side. */
  absoluteLine: number;
  /** Raw body line (with `+` / `-` prefix). */
  rawLine: string;
}

export interface InlinePatchDiffProps {
  onLineSelected?: (lines: SelectedLineRange | null) => void;
  /** Unified patch string, e.g. the output of `git diff` for one
   *  file or for multiple files. Each hunk gets its own toolbar —
   *  except pointer-file blocks, which collapse to a single
   *  whole-file card (see `PointerFileCard`). */
  patch: string;
  staged?: boolean;
  onStageHunk: (action: InlinePatchDiffAction) => void;
  onUnstageHunk?: (action: InlinePatchDiffAction) => void;
  onDiscardHunk: (action: InlinePatchDiffAction) => void;
  onDiscardLine?: (action: InlinePatchDiffLineAction) => void;
  /** Whole-file owners handle pointers and binary/mode changes. Discard has
   * no text-hunk fallback: reconstruction and confirmation belong to its owner. */
  onStageFile: (path: string) => void;
  onUnstageFile: (path: string) => void;
  onDiscardFile?: (path: string) => void;
  /** Rendered inside the right pane's scroll container when there
   *  are no hunks (e.g. the user cleared all edits). */
  emptyState?: React.ReactNode;
}

/**
 * `<PatchDiff />` augmented with a per-hunk toolbar on top and a
 * minimal per-line discard affordance inline.
 *
 * Strategy: parse the patch once, then render one `<PatchDiff />`
 * per hunk. Each sub-patch carries the same `diff --git` /
 * `--- a/` / `+++ b/` header plus a single `@@` hunk, which gives
 * `@pierre/diffs` exactly what it expects and eliminates any need
 * to pixel-align an absolute-positioned overlay against the
 * shadow-dom contents.
 *
 * Pointer changes keep a read-only diff and whole-file actions.
 *
 * The per-line discard is rendered as a compact row list below
 * each hunk (only the `+`/`-` lines) — this keeps it decoupled
 * from the PatchDiff's internal DOM.
 */
export function InlinePatchDiff({
  onLineSelected,
  patch,
  staged = false,
  onStageHunk,
  onUnstageHunk,
  onDiscardHunk,
  onDiscardLine,
  onStageFile,
  onUnstageFile,
  onDiscardFile,
  emptyState,
}: InlinePatchDiffProps) {
  const parsed = useMemo(() => parsePatch(patch), [patch]);
  const effective = useEffectiveTheme();
  const options = useMemo(() => ({ ...diffOptions(effective), disableFileHeader: true,
    enableLineSelection: !!onLineSelected, onLineSelected }), [effective, onLineSelected]);

  if (parsed.files.length === 0) {
    return (
      <div className="p-6 text-center text-sm text-muted-foreground">
        {emptyState ?? "No hunks in this patch."}
      </div>
    );
  }

  // Group hunks by file so we can render a file header between
  // per-hunk sections.
  return (
    <div className="flex flex-col">
      {parsed.files.map((f) => {
        const fileHeader = buildFileHeader(f.oldPath, f.path);
        const pointer = pointerChange(f.hunks[0]);
        return (
          <Fragment key={f.path}>
            {(parsed.files.length > 1 || f.oldPath !== f.path) && (
              <div className="sticky top-0 z-10 truncate border-b border-border bg-card px-3 py-1.5 font-mono text-[11px]" title={f.path}>
                {f.oldPath !== f.path ? `${f.oldPath} → ${f.path}` : f.path}
              </div>
            )}
            {pointer || f.hunks.length === 0 ? (
              <PointerFileBlock
                file={f}
                kind={pointer}
                fileHeader={fileHeader}
                staged={staged}
                options={options}
                onStageFile={() => onStageFile(f.path)}
                onUnstageFile={() => onUnstageFile(f.path)}
                onDiscardFile={onDiscardFile ? () => onDiscardFile(f.path) : undefined}
              />
            ) : (
              f.hunks.map((hunk) => (
                <HunkBlock
                  key={`${hunk.oldStart}-${hunk.newStart}-${hunk.indexInFile}`}
                  hunk={hunk}
                  fileHeader={fileHeader}
                  hunkNumber={hunk.indexInFile + 1}
                  hunkCount={f.hunks.length}
                  staged={staged}
                  options={options}
                  onStage={() => onStageHunk({ hunk })}
                  onUnstage={onUnstageHunk ? () => onUnstageHunk({ hunk }) : undefined}
                  onDiscard={() => onDiscardHunk({ hunk })}
                  onDiscardLine={onDiscardLine}
                />
              ))
            )}
          </Fragment>
        );
      })}
    </div>
  );
}

interface PointerFileBlockProps {
  file: ParsedFile;
  kind: PointerPatchKind | null;
  fileHeader: string;
  staged: boolean;
  options: ReturnType<typeof diffOptions>;
  onStageFile: () => void;
  onUnstageFile?: () => void;
  onDiscardFile?: () => void;
}

/**
 * Pointer-file block: the `<PointerFileCard />` controls up top,
 * then a read-only render of every hunk so users can verify what
 * they're about to stage. We intentionally drop the per-hunk
 * toolbars and the per-line discard strip here — the entire point
 * of this affordance is that hex-aware partial editing isn't
 * supported. Showing the diff keeps the signal-to-noise high
 * (pointer diffs are tiny anyway).
 */
function PointerFileBlock({
  file,
  kind,
  fileHeader,
  staged,
  options,
  onStageFile,
  onUnstageFile,
  onDiscardFile,
}: PointerFileBlockProps) {
  return (
    <div className="border-b border-border">
      <PointerFileCard
        path={file.path}
        kind={kind}
        staged={staged}
        onStageFile={onStageFile}
        onUnstageFile={onUnstageFile}
        onDiscardFile={onDiscardFile}
      />
      <div className="bg-background">
        {file.hunks.map((hunk) => (
          <PatchDiff
            key={`${hunk.oldStart}-${hunk.newStart}-${hunk.indexInFile}`}
            patch={`${fileHeader}${hunkHeader(hunk)}\n${hunk.body}`}
            options={options}
            className="gx-patch-diff"
          />
        ))}
      </div>
    </div>
  );
}

interface HunkBlockProps {
  hunk: ParsedHunk;
  fileHeader: string;
  hunkNumber: number;
  hunkCount: number;
  staged: boolean;
  options: ReturnType<typeof diffOptions>;
  onStage: () => void;
  onUnstage?: () => void;
  onDiscard: () => void;
  onDiscardLine?: (action: InlinePatchDiffLineAction) => void;
}

function HunkBlock({
  hunk,
  fileHeader,
  hunkNumber,
  hunkCount,
  staged,
  options,
  onStage,
  onUnstage,
  onDiscard,
  onDiscardLine,
}: HunkBlockProps) {
  // Assemble a minimal one-hunk patch for PatchDiff. The `@@`
  // header has to match the shape git originally emitted — `@@ -x
  // +y @@` when the count is 1, else `@@ -x,c +y,c @@`.
  const subPatch = useMemo(() => {
    const hdr = hunkHeader(hunk);
    return `${fileHeader}${hdr}\n${hunk.body}`;
  }, [hunk, fileHeader]);

  const header = hunkHeader(hunk);

  return (
    <div className="border-b border-border">
      <div className="flex flex-wrap items-center justify-between gap-1 bg-card">
        <HunkToolbar
          hunkNumber={hunkNumber}
          hunkCount={hunkCount}
          header={header}
          staged={staged}
          onStage={onStage}
          onUnstage={onUnstage}
          onDiscard={onDiscard}
        />
        <ContextActions label="Ask about hunk" source={() => ({ path: hunk.path, text: subPatch,
          label: (staged ? "Staged" : "Unstaged") + " · " + hunk.path + " · " + header })} />
      </div>
      <div className="bg-background">
        <PatchDiff
          patch={subPatch}
          options={options}
          className="gx-patch-diff"
        />
      </div>
      {onDiscardLine && (
        <LineDiscardStrip hunk={hunk} onDiscardLine={onDiscardLine} />
      )}
    </div>
  );
}

/**
 * Per-line discard affordance. Lists every `+`/`-` line in the hunk
 * with a hover-revealed trash icon. Deliberately lightweight —
 * the full per-line staging UX is out of scope for task 1.2 and a
 * dedicated line-level discard is enough to deliver on the
 * requirement text ("per-hunk / per-line toolbar").
 */
function LineDiscardStrip({
  hunk,
  onDiscardLine,
}: {
  hunk: ParsedHunk;
  onDiscardLine: (action: InlinePatchDiffLineAction) => void;
}) {
  const lines = useMemo(() => {
    const out: Array<{
      side: "add" | "del";
      absoluteLine: number;
      raw: string;
    }> = [];
    const bodyLines = hunk.body.split("\n");
    if (bodyLines.length > 0 && bodyLines[bodyLines.length - 1] === "") {
      bodyLines.pop();
    }
    let oldCursor = hunk.oldStart;
    let newCursor = hunk.newStart;
    for (const bl of bodyLines) {
      if (bl.startsWith("\\ ")) continue;
      const prefix = bl[0];
      if (prefix === "+") {
        out.push({ side: "add", absoluteLine: newCursor, raw: bl });
        newCursor += 1;
      } else if (prefix === "-") {
        out.push({ side: "del", absoluteLine: oldCursor, raw: bl });
        oldCursor += 1;
      } else if (prefix === " ") {
        oldCursor += 1;
        newCursor += 1;
      }
    }
    return out;
  }, [hunk]);

  if (lines.length === 0) return null;

  return (
    <Collapsible className="group border-t border-border/50 bg-background text-[11px]">
      <CollapsibleTrigger className="cursor-pointer px-3 py-1 text-muted-foreground hover:text-foreground">
        Discard individual line{lines.length === 1 ? "" : "s"} ({lines.length})
      </CollapsibleTrigger>
      <CollapsibleContent>
      <ul className="divide-y divide-border/30">
        {lines.map((l, i) => (
          <li
            key={`${l.side}-${l.absoluteLine}-${i}`}
            className="group/row flex items-center gap-2 px-3 py-0.5 font-mono text-[11px] hover:bg-accent"
          >
            <span
              className={
                l.side === "add"
                  ? "w-10 shrink-0 text-right text-success"
                  : "w-10 shrink-0 text-right text-destructive"
              }
            >
              {l.side === "add" ? `+${l.absoluteLine}` : `-${l.absoluteLine}`}
            </span>
            <span className="min-w-0 flex-1 truncate text-foreground">
              {l.raw}
            </span>
            <Button
                variant="ghost"
                size="compact"
                type="button"
              aria-label={`Discard line ${l.absoluteLine}`}
              title={`Discard this ${l.side === "add" ? "added" : "deleted"} line`}
              onClick={() =>
                onDiscardLine({
                  hunk,
                  side: l.side,
                  absoluteLine: l.absoluteLine,
                  rawLine: l.raw,
                })
              }
              className="opacity-0 transition group-hover/row:opacity-100 hover:text-destructive"
            >
              <Trash2 size={11} />
            </Button>
          </li>
        ))}
      </ul>
    </CollapsibleContent>
    </Collapsible>
  );
}

// --- helpers -----------------------------------------------------

/**
 * Rebuild the `diff --git` + `--- a/` + `+++ b/` preamble from a
 * file path. This is what `@pierre/diffs`'s `PatchDiff` expects to
 * see before any `@@` header — without it the hunk is parsed but
 * not associated with a file name and the syntax-highlighting
 * language inference fails.
 *
 * Trailing newline included so callers can concatenate `\${hdr}@@
 * …`.
 */
function buildFileHeader(oldPath: string, newPath: string): string {
  return [
    `diff --git a/${oldPath} b/${newPath}`,
    `--- a/${oldPath}`,
    `+++ b/${newPath}`,
    "",
  ].join("\n");
}

function hunkHeader(h: {
  oldStart: number;
  oldLines: number;
  newStart: number;
  newLines: number;
}): string {
  // Match git's convention: omit the count when it's exactly 1.
  const oldPart = h.oldLines === 1 ? String(h.oldStart) : `${h.oldStart},${h.oldLines}`;
  const newPart = h.newLines === 1 ? String(h.newStart) : `${h.newStart},${h.newLines}`;
  return `@@ -${oldPart} +${newPart} @@`;
}
