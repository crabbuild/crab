import { exactJson } from "@/lib/exact-json";
import { serializeQueryResult } from "../files/previews/data/query";
import type { DatasetRow } from "./chart-data";

export type RowPage = {
  commit: string;
  config: string;
  split: string;
  rows: DatasetRow[];
  next_offset: number | null;
  next_cursor?: string | null;
};

export type Position = { offset: string } | { cursor: string };

// Cursor pages can be empty and still have more matches. Never restart a
// sharded scan from next_offset when its opaque continuation ends.
export function continuation(page: RowPage): Position | null {
  if ("next_cursor" in page)
    return page.next_cursor ? { cursor: page.next_cursor } : null;
  return page.next_offset == null ? null : { offset: String(page.next_offset) };
}

function collect() {
  const rows: DatasetRow[] = [];
  const chunks: Uint8Array[] = [];
  let size = 0;
  return {
    append(page: DatasetRow[]) {
      const chunk = new TextEncoder().encode(
        page.map(({ row }) => exactJson(row) + "\n").join(""),
      );
      size += chunk.length;
      if (size > 8 * 1024 * 1024)
        throw new Error(
          "Selection exceeds 8 MiB. Narrow the filters or use this page.",
        );
      chunks.push(chunk);
      rows.push(...page);
      return rows.length;
    },
    finish() {
      const bytes = new Uint8Array(size);
      let offset = 0;
      for (const chunk of chunks) {
        bytes.set(chunk, offset);
        offset += chunk.length;
      }
      return {
        rows,
        bytes,
        fields: Array.from(
          new Set(rows.flatMap(({ row }) => Object.keys(row))),
        ),
      };
    },
  };
}

export function snapshot(rows: DatasetRow[]) {
  const result = collect();
  result.append(rows);
  return result.finish();
}

export async function allMatches(
  first: Pick<RowPage, "commit" | "config" | "split">,
  load: (position: Position) => Promise<RowPage>,
  progress: (rows: number) => void,
) {
  let position: Position = { offset: "0" };
  const result = collect();
  const seen = new Set<string>();
  for (let i = 0; i < 10; i++) {
    const key = JSON.stringify(position);
    if (seen.has(key))
      throw new Error("The next page repeated. Retry the selection.");
    seen.add(key);
    const page = await load(position);
    if (
      page.commit !== first.commit ||
      page.config !== first.config ||
      page.split !== first.split ||
      !Array.isArray(page.rows) ||
      page.rows.length > 100 ||
      !("next_offset" in page)
    )
      throw new Error(
        "The selection changed or is not ready. Reload the split and retry.",
      );
    progress(result.append(page.rows));
    const next = continuation(page);
    if (!next) return result.finish();
    position = next;
  }
  throw new Error(
    "More than 10 pages of results. Narrow the filters or use this page.",
  );
}

// Treat user strings as text in spreadsheets, including column names.
// JSON Lines remains the lossless export for nested values and numeric IDs.
export function selectionCsv({ rows, fields }: ReturnType<typeof snapshot>) {
  const text = (value: unknown) => {
    if (typeof value === "string" && /^\s*[=+@-]|^[\t\r\n]/.test(value))
      return "'" + value;
    return value !== null && typeof value === "object"
      ? exactJson(value)
      : value;
  };
  return serializeQueryResult(
    {
      columns: fields.map((name) => String(text(name))),
      rows: rows.map(({ row }) =>
        fields.map((field) =>
          Object.hasOwn(row, field) ? text(row[field]) : null,
        ),
      ),
      totalRows: rows.length,
    },
    "csv",
  );
}
