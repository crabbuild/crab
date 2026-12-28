import { exactJson } from "@/lib/exact-json";
import type { RowPage } from "./selection";
import type { DatasetRow } from "./chart-data";

export const windowSize = 10;
export function verifiedRows(
  page: RowPage,
  rev: string,
  config: string,
  split: string,
  offset: number,
) {
  if (
    page.commit !== rev ||
    page.config !== config ||
    page.split !== split ||
    !Array.isArray(page.rows) ||
    page.rows.length > windowSize ||
    page.rows.some(
      ({ row_idx, row }, i) =>
        row_idx !== offset + i ||
        !row ||
        typeof row !== "object" ||
        Array.isArray(row),
    ) ||
    (page.next_offset !== null &&
      (!page.rows.length || page.next_offset !== offset + page.rows.length))
  )
    return;
  return page;
}

// Object order has no semantic meaning. Keep array order and integer tokens exact.
function equal(a: unknown, b: unknown): boolean {
  if (a === b) return true;
  if (
    !a ||
    !b ||
    typeof a !== "object" ||
    typeof b !== "object" ||
    Array.isArray(a) !== Array.isArray(b)
  )
    return false;
  const keys = Object.keys(a);
  return (
    keys.length === Object.keys(b).length &&
    keys.every(
      (key) =>
        Object.hasOwn(b, key) &&
        equal(Reflect.get(a, key), Reflect.get(b, key)),
    )
  );
}
export function changedCells(base?: DatasetRow, head?: DatasetRow) {
  const a = base?.row,
    b = head?.row;
  const names = new Set([...Object.keys(a ?? {}), ...Object.keys(b ?? {})]);
  const value = (row: DatasetRow["row"] | undefined, key: string) =>
    row && Object.hasOwn(row, key) ? row[key] : undefined;
  return Array.from(names).flatMap((name) => {
    const left = value(a, name),
      right = value(b, name);
    return equal(left, right)
      ? []
      : [
          {
            name,
            before: left === undefined ? "Absent" : exactJson(left),
            after: right === undefined ? "Absent" : exactJson(right),
          },
        ];
  });
}
