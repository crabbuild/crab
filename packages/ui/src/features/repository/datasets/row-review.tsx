import { useState } from "react";
import { Button } from "@/components/ui/button";
import { Badge } from "@/components/ui/badge";
import { Label } from "@/components/ui/label";
import { Input } from "@/components/ui/input";
import { Link } from "@/components/navigation/link";
import {
  endpoint,
  requestExactIntegers,
  useRequest,
  type Repository,
} from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
import { formatCount, short } from "@/lib/format";
import { changedCells, verifiedRows, windowSize } from "./row-diff";
import type { RowPage } from "./selection";
import type { DatasetRow } from "./chart-data";
import type { DatasetSplit } from "./model";

type Side = { repo: Pick<Repository, "id" | "owner" | "name">; rev: string };
function useRows(
  { repo, rev }: Side,
  { config, split }: DatasetSplit,
  offset: number | undefined,
) {
  const state = useRequest<RowPage>(
    offset === undefined
      ? null
      : endpoint(repo, "datasets/rows", {
          rev,
          config,
          split,
          offset: String(offset),
          length: String(windowSize),
        }),
    repo.id,
    requestExactIntegers<RowPage>,
  );
  return {
    loading: state.loading,
    retry: state.retry,
    page:
      state.data && offset !== undefined
        ? verifiedRows(state.data, rev, config, split, offset)
        : undefined,
  };
}

type Review = {
  before: Side;
  after: Side;
  split: Pick<DatasetSplit, "config" | "split">;
};
export function ChangeCard({
  before,
  after,
  split,
  base,
  head,
  title,
  cells = changedCells(base, head),
}: Review & {
  title: string;
  base?: DatasetRow;
  head?: DatasetRow;
  cells?: ReturnType<typeof changedCells>;
}) {
  const link = (side: Side, index: number) =>
    repoHref(side.repo, {
      view: "datasets",
      repository_id: side.repo.id,
      rev: side.rev,
      config: split.config,
      split: split.split,
      row: String(index + 1),
    });
  return (
    <div className="grid min-w-0 gap-2 rounded-md border bg-background p-3">
      <div className="flex flex-wrap items-center gap-2">
        <strong className="wrap-anywhere">{title}</strong>
        <Badge variant="secondary">
          {!base
            ? "Head only"
            : !head
              ? "Base only"
              : formatCount(cells.length, "field") + " changed"}
        </Badge>
        {base && (
          <Link className="underline" href={link(before, base.row_idx)}>
            Base row {base.row_idx + 1} · {short(before.rev)}
          </Link>
        )}
        {head && (
          <Link className="underline" href={link(after, head.row_idx)}>
            Head row {head.row_idx + 1} · {short(after.rev)}
          </Link>
        )}
      </div>
      {cells.slice(0, 40).map((cell) => (
        <div
          className="grid min-w-0 gap-1 border-t pt-2 sm:grid-cols-2"
          key={cell.name}
        >
          <strong className="wrap-anywhere sm:col-span-2">
            {cell.name || "Unnamed field"}
          </strong>
          <div className="min-w-0 rounded-sm bg-muted p-2">
            Base
            <pre className="max-h-32 overflow-auto text-xs">{cell.before}</pre>
          </div>
          <div className="min-w-0 rounded-sm bg-accent p-2">
            Head
            <pre className="max-h-32 overflow-auto text-xs">{cell.after}</pre>
          </div>
        </div>
      ))}
      {cells.length > 40 && (
        <p>
          First 40 changed fields shown. Open the pinned rows to review the
          rest.
        </p>
      )}
    </div>
  );
}

export function RowReview({
  before,
  after,
  split,
}: {
  before: Side;
  after: Side;
  split: DatasetSplit;
}) {
  const [offset, setOffset] = useState<number>();
  const [start, setStart] = useState("1");
  const a = useRows(before, split, offset),
    b = useRows(after, split, offset);
  const left = a.page,
    right = b.page;
  function jump(first: number) {
    setStart(String(first));
    setOffset(first - 1);
  }
  const valid =
    /^[1-9]\d*$/.test(start) &&
    Number.isSafeInteger(Number(start) + windowSize);
  // Either page can end early at the byte cap. Compare only positions known
  // on both sides, unless one revision has reached the end of its split.
  const length =
    left && right
      ? Math.min(
          Math.max(left.rows.length, right.rows.length),
          left.next_offset === null ? windowSize : left.rows.length,
          right.next_offset === null ? windowSize : right.rows.length,
        )
      : 0;
  const diffs = Array.from({ length }, (_, i) => {
    const base = left?.rows[i],
      head = right?.rows[i];
    return {
      base,
      head,
      index: (offset ?? 0) + i,
      cells: changedCells(base, head),
    };
  }).filter(({ cells, base, head }) => cells.length || !base || !head);
  return (
    <section
      aria-label="Dataset row review"
      className="my-3 grid min-w-0 gap-3 rounded-md border bg-muted/20 p-3"
    >
      <div>
        <h3 className="font-semibold">Row changes</h3>
        <p className="text-xs text-muted-foreground">
          Compare up to {windowSize} source positions at a time. Insertions and
          sorting can shift records. Check record IDs before drawing
          conclusions.
        </p>
      </div>
      <form
        className="flex flex-wrap items-center gap-2"
        onSubmit={(e) => {
          e.preventDefault();
          if (valid) jump(Number(start));
        }}
      >
        <Label>
          Start at row
          <Input
            inputMode="numeric"
            className="h-8 w-28"
            value={start}
            onChange={(e) => setStart(e.target.value)}
          />
        </Label>
        <Button size="sm" variant="outline" disabled={!valid} type="submit">
          Compare rows
        </Button>
        {offset !== undefined && (
          <Button
            size="sm"
            type="button"
            variant="ghost"
            onClick={() => setOffset(undefined)}
          >
            Hide rows
          </Button>
        )}
      </form>
      {!valid && <p role="alert">Enter a positive whole row number.</p>}
      {offset !== undefined &&
        (a.loading || b.loading ? (
          <p role="status">Loading both revisions…</p>
        ) : !left || !right ? (
          <div role="alert">
            Cannot compare these rows. Check access and prepare both pinned
            splits in Data Studio.{" "}
            <Button
              variant="outline"
              size="sm"
              onClick={() => {
                a.retry();
                b.retry();
              }}
            >
              Retry row comparison
            </Button>
          </div>
        ) : (
          <>
            <div className="flex flex-wrap items-center justify-between gap-2">
              <p role="status">
                {length
                  ? "Rows " +
                    (offset + 1) +
                    "–" +
                    (offset + length) +
                    " · " +
                    formatCount(diffs.length, "position") +
                    " changed"
                  : "No rows at this position."}
              </p>
              {(left.next_offset !== null || right.next_offset !== null) && (
                <Button
                  variant="outline"
                  size="sm"
                  onClick={() => jump(offset + length + 1)}
                >
                  Next rows
                </Button>
              )}
            </div>
            {diffs.map(({ base, head, index, cells }) => (
              <ChangeCard
                key={index}
                before={before}
                after={after}
                split={split}
                base={base}
                head={head}
                cells={cells}
                title={"Row " + (index + 1)}
              />
            ))}
          </>
        ))}
    </section>
  );
}
