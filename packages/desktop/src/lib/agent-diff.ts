import type { SelectedLineRange } from "@pierre/diffs";
import { parsePatch } from "./parse-patch";
import type { Snapshot } from "./agent-composer";

export function diffSnapshot(path: string, patch: string, comparison: string, range: SelectedLineRange | null): Snapshot {
  if (!patch.trim()) throw new Error("No patch available");
  const label = comparison + " · " + path;
  if (!range) return { label, path, text: patch };
  const start = Math.min(range.start, range.end);
  const end = Math.max(range.start, range.end);
  const side = range.side ?? "additions";
  const hunks = parsePatch(patch).hunks.filter(h => {
    const overlaps = (line: number, count: number) => count && line <= end && line + count > start;
    return (side === "deletions" || range.endSide === "deletions") && overlaps(h.oldStart, h.oldLines) ||
      (side === "additions" || range.endSide === "additions") && overlaps(h.newStart, h.newLines);
  });
  if (!hunks.length) throw new Error("Select lines inside a changed hunk");
  return { path, start, end, label: label + " · " + side + " L" + start + "–" + end,
    text: hunks.map(h => "@@ -" + h.oldStart + "," + h.oldLines + " +" + h.newStart + "," + h.newLines + " @@\n" + h.body).join("") };
}
