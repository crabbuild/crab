import type { RequestLifetime } from "@/lib/request-lifetime";
import { sqlIdentifier } from "./files/previews/data/query";
import { dataInput, type TableSource } from "./table-rows";

export type Profile = { rows: number; nulls: number; duplicates: number };
function profile(row: unknown[], unique: boolean): Profile {
  if (row.length !== (unique ? 3 : 2))
    throw new Error("Incomplete quality statistics.");
  const [rows, present, distinct = present] = row.map((n) =>
    n == null ? NaN : Number(n),
  );
  if (
    ![rows, present, distinct].every(Number.isSafeInteger) ||
    rows < present ||
    present < distinct ||
    distinct < 0
  )
    throw new Error("Incomplete quality statistics.");
  return { rows, nulls: rows - present, duplicates: present - distinct };
}

export function evaluate(
  policy: { unique: boolean; minRows: number; maxNullPercent: number },
  stats: Profile,
) {
  const { rows, nulls, duplicates } = stats;
  return [
    {
      name: "Minimum rows",
      value: rows.toLocaleString(),
      pass: rows >= policy.minRows,
    },
    {
      name: "Null rate",
      value: rows
        ? (nulls / rows).toLocaleString(undefined, {
            style: "percent",
            maximumFractionDigits: 4,
          })
        : "No rows",
      pass: rows > 0 && nulls * 100 <= rows * policy.maxNullPercent,
    },
    ...(policy.unique
      ? [
          {
            name: "Duplicate values",
            value: duplicates.toLocaleString(),
            pass: duplicates === 0,
          },
        ]
      : []),
  ];
}

export async function measureQuality(
  source: TableSource,
  column: string,
  unique: boolean,
  signal: AbortSignal,
  lifetime: RequestLifetime,
  tableId?: string,
) {
  const { runQuery } = await import("./table-query");
  lifetime.check();
  const key = sqlIdentifier(column);
  const distinct = unique ? `, count(DISTINCT ${key}) AS distinct_values` : "";
  const sql = `SELECT count(*) AS total_rows, count(${key}) AS present_rows${distinct} FROM data`;
  const result = await runQuery(
    source.repo,
    source.csrf,
    source.commit,
    [dataInput(source)],
    sql,
    signal,
    lifetime,
    false,
  );
  lifetime.check();
  if (tableId && result.bound?.[0]?.uuid !== tableId)
    throw new Error(
      "The query returned a different table. Refresh the branch.",
    );
  if (!result.data || result.data.rows.length !== 1)
    throw new Error("Missing quality statistics.");
  return profile(result.data.rows[0], unique);
}
