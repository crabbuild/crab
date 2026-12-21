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
  const all = parsePatch(patch).hunks;
  const lastSide = range.endSide ?? side;
  // The two gutters have independent line numbers. Compare hunk order,
  // never the numeric distance between lines on opposite sides.
  const intersects = (h: typeof all[number], column: typeof side, low: number, high: number) => {
    const line = column === "deletions" ? h.oldStart : h.newStart;
    const count = column === "deletions" ? h.oldLines : h.newLines;
    return count > 0 && line <= high && line + count > low;
  };
  const first = all.findIndex(h => intersects(h, side, range.start, range.start));
  const last = all.findIndex(h => intersects(h, lastSide, range.end, range.end));
  const hunks = side === lastSide ? all.filter(h => intersects(h, side, start, end))
    : first < 0 || last < 0 ? [] : all.slice(Math.min(first, last), Math.max(first, last) + 1);
  if (!hunks.length) throw new Error("Select lines inside a changed hunk");
  const location = side === lastSide ? side + " L" + start + "–" + end
    : side + " L" + range.start + " → " + lastSide + " L" + range.end;
  return { path, label: label + " · " + location, ...(side === lastSide && { start, end }),
    text: hunks.map(h => "@@ -" + h.oldStart + "," + h.oldLines + " +" + h.newStart + "," + h.newLines + " @@\n" + h.body).join("") };
}
