import { useCallback } from "react";
import {
  endpoint,
  requestExactIntegers,
  useRequest,
  type Repository,
} from "@/lib/api";
import { exactJson } from "@/lib/exact-json";
import type { DatasetRow } from "./chart-data";
import type { RowPage } from "./selection";
import { verifiedRows } from "./row-diff";

export const maxScanRows = 10_000;
export function useWholeSplit(
  repo: Pick<Repository, "id" | "owner" | "name">,
  {
    commit: rev,
    config,
    split,
    rows: expected,
  }: Pick<RowPage, "commit" | "config" | "split"> & { rows: number },
  enabled = true,
) {
  const length = 100;
  const url = endpoint(repo, "datasets/rows", {
    rev,
    config,
    split,
    length: String(length),
  });
  const load = useCallback(
    async (...[address, ...args]: Parameters<typeof requestExactIntegers>) => {
      const rows: DatasetRow[] = [];
      let bytes = 0;
      if (
        !Number.isSafeInteger(expected) ||
        expected < 0 ||
        expected > maxScanRows
      )
        throw new Error("Needs a prepared split of at most 10,000 rows.");
      for (let i = 0; i < 100; i++) {
        const { data, timing } = await requestExactIntegers<RowPage>(
          address + "&offset=" + rows.length,
          ...args,
        );
        const page = verifiedRows(
          data,
          rev,
          config,
          split,
          rows.length,
          length,
        );
        if (
          !page ||
          page.next_cursor != null ||
          rows.length + page.rows.length > expected
        )
          break;
        bytes += new TextEncoder().encode(exactJson(page.rows)).length;
        if (bytes > 16 * 1024 * 1024)
          throw new Error("Split exceeds the 16 MiB scan limit.");
        rows.push(...page.rows);
        if (page.next_offset === null) {
          if (rows.length !== expected) break;
          return { data: rows, timing };
        }
      }
      throw new Error(
        "Incomplete split within 100 pages. Verify the pinned profile and retry.",
      );
    },
    [rev, config, split, expected],
  );
  return useRequest<DatasetRow[]>(enabled ? url : null, repo.id, load);
}
