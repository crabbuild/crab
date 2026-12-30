import {
  ArrowDownAZIcon,
  ArrowUpIcon,
  ArrowUpAZIcon,
  ListOrderedIcon,
  XIcon,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { FieldSelect } from "@/components/ui/field-select";
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover";
import type { Sort } from "./explorer";

export function SortControls({
  columns,
  sorts,
  update,
}: {
  columns: string[];
  sorts: Sort[];
  update: (sorts: Sort[]) => void;
}) {
  const choices = columns.map((label, id) => ({
    value: String(id),
    label,
    disabled: sorts.some((s) => s.column === id),
  }));
  return (
    <Popover>
      <PopoverTrigger asChild>
        <Button size="sm" variant="outline" aria-label="Sort rows">
          <ListOrderedIcon />
          Sort{sorts.length ? " · " + sorts.length : ""}
        </Button>
      </PopoverTrigger>
      <PopoverContent
        aria-label="Sort rows"
        align="end"
        collisionPadding={12}
        className="max-h-(--radix-popover-content-available-height) w-80 max-w-[calc(100vw-1.5rem)] overflow-auto p-3"
      >
        <div className="flex items-center justify-between">
          <strong>Sort loaded rows</strong>
          {!!sorts.length && (
            <Button variant="ghost" size="xs" onClick={() => update([])}>
              Clear sort
            </Button>
          )}
        </div>
        {sorts.map(({ column, direction }, i) => {
          const asc = direction === "ascending";
          return (
            <div key={column} className="flex items-center gap-1">
              <span className="text-xs text-muted-foreground">{i + 1}</span>
              <FieldSelect
                className="min-w-0 flex-1"
                label={"Sort column " + (i + 1)}
                value={String(column)}
                options={choices.map((item) => ({
                  ...item,
                  disabled: item.disabled && item.value !== String(column),
                }))}
                onValueChange={(v) =>
                  update(
                    sorts.map((s, j) =>
                      j === i ? { ...s, column: Number(v) } : s,
                    ),
                  )
                }
              />
              <Button
                size="sm"
                variant="outline"
                aria-label={columns[column] + " " + direction}
                onClick={() =>
                  update(
                    sorts.map((s, j) =>
                      j === i
                        ? { ...s, direction: asc ? "descending" : "ascending" }
                        : s,
                    ),
                  )
                }
              >
                {asc ? <ArrowDownAZIcon /> : <ArrowUpAZIcon />}
                {asc ? "Asc" : "Desc"}
              </Button>
              {sorts.length > 1 && (
                <Button
                  size="icon-sm"
                  variant="ghost"
                  aria-label={`Move ${columns[column]} up`}
                  title="Move up in sort order"
                  disabled={i === 0}
                  onClick={() => {
                    const next = sorts.slice();
                    next.splice(i - 1, 2, sorts[i], sorts[i - 1]);
                    update(next);
                  }}
                >
                  <ArrowUpIcon />
                </Button>
              )}
              <Button
                size="icon-sm"
                variant="ghost"
                aria-label={"Remove sort " + (i + 1)}
                onClick={() => update(sorts.filter((_, j) => j !== i))}
              >
                <XIcon />
              </Button>
            </div>
          );
        })}
        {sorts.length < columns.length && (
          <FieldSelect
            className="w-full"
            label="Add sort column"
            options={[
              { value: "", label: sorts.length ? "Then by…" : "Sort by…" },
              ...choices,
            ]}
            value=""
            onValueChange={(v) => {
              if (v)
                update([
                  ...sorts,
                  { column: Number(v), direction: "ascending" },
                ]);
            }}
          />
        )}
        <p className="m-0 text-xs text-muted-foreground">
          <span className="hidden sm:inline">
            Shift-click a header to add a sort.{" "}
          </span>
          <span className="sm:hidden">Sorts apply from top to bottom. </span>
          Nulls appear last.
        </p>
      </PopoverContent>
    </Popover>
  );
}
