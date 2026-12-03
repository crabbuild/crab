import type { DiffSelection, InlineDiffThread } from "./model";

const MAX_HIGHLIGHTED_SPAN = 500;

function collectRange(target: Set<number>, startLine: number, endLine: number) {
  const rawStart = Math.max(1, Math.trunc(Math.min(startLine, endLine)));
  const rawEnd = Math.max(rawStart, Math.trunc(Math.max(startLine, endLine)));
  const cappedEnd = Math.min(rawEnd, rawStart + MAX_HIGHLIGHTED_SPAN - 1);
  for (let line = rawStart; line <= cappedEnd; line++) target.add(line);
}

/** Build shadow-DOM CSS highlighting commented diff ranges in @pierre/diffs. */
export function commentedLinesCss({
  threads,
  selections,
  layout,
  targetThread,
}: {
  threads: readonly Pick<
    InlineDiffThread,
    | "number"
    | "side"
    | "start_line"
    | "end_line"
    | "resolved"
    | "outdated"
    | "vanished"
  >[];
  selections: readonly Pick<DiffSelection, "side" | "start" | "end">[];
  layout: "split" | "unified";
  targetThread?: number;
}): string | undefined {
  const oldLines = new Set<number>();
  const newLines = new Set<number>();

  for (const thread of threads) {
    if (thread.outdated || thread.vanished) continue;
    if (thread.resolved && thread.number !== targetThread) continue;
    collectRange(
      thread.side === "old" ? oldLines : newLines,
      thread.start_line,
      thread.end_line,
    );
  }
  for (const selection of selections) {
    collectRange(
      selection.side === "old" ? oldLines : newLines,
      selection.start,
      selection.end,
    );
  }

  if (oldLines.size === 0 && newLines.size === 0) return undefined;

  const lineSelectors: string[] = [];
  const gutterSelectors: string[] = [];

  const sortedNew = [...newLines].sort((a, b) => a - b);
  const sortedOld = [...oldLines].sort((a, b) => a - b);

  if (layout === "split") {
    for (const n of sortedNew) {
      lineSelectors.push(
        `[data-additions] [data-line="${n}"]:not([data-selected-line])`,
      );
      gutterSelectors.push(
        `[data-additions] [data-column-number="${n}"]:not([data-selected-line])`,
      );
    }
    for (const n of sortedOld) {
      lineSelectors.push(
        `[data-deletions] [data-line="${n}"]:not([data-selected-line])`,
      );
      gutterSelectors.push(
        `[data-deletions] [data-column-number="${n}"]:not([data-selected-line])`,
      );
    }
  } else {
    for (const n of sortedNew) {
      lineSelectors.push(
        `[data-unified] [data-line="${n}"]:not([data-line-type="change-deletion"]):not([data-selected-line])`,
      );
      gutterSelectors.push(
        `[data-unified] [data-column-number="${n}"]:not([data-line-type="change-deletion"]):not([data-selected-line])`,
      );
    }
    for (const n of sortedOld) {
      lineSelectors.push(
        `[data-unified] [data-line="${n}"][data-line-type="change-deletion"]:not([data-selected-line])`,
        `[data-unified] [data-alt-line="${n}"][data-line-type="context"]:not([data-selected-line])`,
      );
      gutterSelectors.push(
        `[data-unified] [data-column-number="${n}"][data-line-type="change-deletion"]:not([data-selected-line])`,
      );
    }
  }

  const lineDecl = `{
  background-color: light-dark(
    color-mix(in srgb, var(--diffs-warning-light) 18%, var(--diffs-bg)),
    color-mix(in srgb, var(--diffs-warning-dark) 14%, var(--diffs-bg))
  );
  box-shadow: inset 2px 0 0 var(--diffs-modified-base);
}`;
  const gutterDecl = `{
  background-color: light-dark(
    color-mix(in srgb, var(--diffs-warning-light) 22%, var(--diffs-bg)),
    color-mix(in srgb, var(--diffs-warning-dark) 18%, var(--diffs-bg))
  );
}`;

  return `${lineSelectors.join(",\n")} ${lineDecl}\n${gutterSelectors.join(",\n")} ${gutterDecl}`;
}
