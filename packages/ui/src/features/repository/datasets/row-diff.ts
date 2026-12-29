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
  limit = windowSize,
) {
  if (
    page.commit !== rev ||
    page.config !== config ||
    page.split !== split ||
    !Array.isArray(page.rows) ||
    page.rows.length > limit ||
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

export function recordKey({ row, row_idx }: DatasetRow, fields: string[]) {
  return exactJson(
    fields.map((field) => {
      const v = Object.hasOwn(row, field) ? row[field] : undefined;
      if (
        typeof v === "string" ||
        typeof v === "boolean" ||
        typeof v === "bigint" ||
        (typeof v === "number" &&
          Number.isFinite(v) &&
          (!Number.isInteger(v) || Number.isSafeInteger(v)))
      )
        return v;
      throw new Error(
        "Row " +
          (row_idx + 1) +
          " needs a non-null scalar key in " +
          field +
          ".",
      );
    }),
  );
}
function indexRows(rows: DatasetRow[], fields: string[], side: string) {
  const index = new Map<string, DatasetRow>();
  try {
    for (const row of rows) {
      const key = recordKey(row, fields);
      const first = index.get(key);
      if (first)
        throw new Error(
          "Duplicate key on rows " +
            (first.row_idx + 1) +
            " and " +
            (row.row_idx + 1) +
            ".",
        );
      index.set(key, row);
    }
  } catch (e) {
    throw new Error(
      side + " · " + (e instanceof Error ? e.message : "Invalid key."),
    );
  }
  return index;
}
export function keyedReview(
  base: DatasetRow[],
  head: DatasetRow[],
  fields: string[],
) {
  if (!fields.length) throw new Error("Choose at least one key field.");
  const a = indexRows(base, fields, "Base"),
    b = indexRows(head, fields, "Head");
  const counts = { added: 0, removed: 0, modified: 0, unchanged: 0 };
  const changes: {
    key: string;
    kind: "added" | "removed" | "modified";
    base?: DatasetRow;
    head?: DatasetRow;
  }[] = [];
  for (const key of new Set([...a.keys(), ...b.keys()])) {
    const before = a.get(key),
      after = b.get(key);
    const kind = !before
      ? "added"
      : !after
        ? "removed"
        : equal(before.row, after.row)
          ? "unchanged"
          : "modified";
    counts[kind]++;
    if (kind !== "unchanged")
      changes.push({ key, kind, base: before, head: after });
  }
  return { counts, changes };
}
