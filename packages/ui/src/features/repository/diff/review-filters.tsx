import { tablePointer } from "../table-read";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover";
import type { Change } from "@/lib/api";
import { ListFilterIcon, XIcon } from "lucide-react";
import { useMemo } from "react";
import { changeCategory } from "./breakdown";
import { reviewAsset } from "./asset-review";

export interface ReviewFilters {
  assets?: boolean;
  tables?: boolean;
  kind?: string;
  extensions?: string[];
  open?: boolean;
}

function extension(path: string) {
  const name = path.slice(path.lastIndexOf("/") + 1);
  const dot = name.lastIndexOf(".");
  return dot > 0 && dot < name.length - 1
    ? name.slice(dot).toLowerCase()
    : "No extension";
}

export function matchesReviewFilters(file: Change, filters: ReviewFilters) {
  return (
    (!filters.tables || !!tablePointer(file.path)) &&
    (!filters.assets || !!reviewAsset(file)) &&
    (!filters.kind || changeCategory(file.kind) === filters.kind) &&
    (!filters.extensions?.length ||
      filters.extensions.includes(extension(file.path)))
  );
}

interface FilterProps {
  filters: ReviewFilters;
  partial?: boolean;
  onChange: (filters: ReviewFilters) => void;
}
export function ReviewFileFilters({
  changes,
  filters,
  partial,
  onChange,
}: FilterProps & { changes: Change[] }) {
  const types = useMemo(() => {
    const counts = new Map<string, number>();
    for (const file of changes) {
      const ext = extension(file.path);
      counts.set(ext, (counts.get(ext) ?? 0) + 1);
    }
    return [...counts].sort(([a, n], [b, m]) => m - n || a.localeCompare(b));
  }, [changes]);
  const tables = changes.filter((file) => !!tablePointer(file.path)).length;
  const selected = filters.extensions ?? [];
  function toggle(ext: string) {
    onChange({
      ...filters,
      extensions: selected.includes(ext)
        ? selected.filter((item) => item !== ext)
        : [...selected, ext],
    });
  }
  return (
    <Popover>
      <PopoverTrigger asChild>
        <Button
          size="icon-sm"
          variant={
            filters.open || filters.tables || selected.length
              ? "secondary"
              : "ghost"
          }
          aria-label="Filter by file type or conversation"
          title="Filter by file type or conversation"
        >
          <ListFilterIcon aria-hidden="true" />
        </Button>
      </PopoverTrigger>
      <PopoverContent
        align="end"
        collisionPadding={8}
        aria-label="File filters"
        className="max-h-[min(24rem,var(--radix-popover-content-available-height))] w-64 overflow-y-auto"
      >
        <label className="flex items-center gap-2 px-1 py-1 text-sm">
          <Checkbox
            checked={!!filters.open}
            onCheckedChange={(checked) =>
              onChange({ ...filters, open: checked === true })
            }
          />
          Open conversations only
        </label>
        {!!tables && (
          <label className="flex items-center gap-2 px-1 py-1 text-sm">
            <Checkbox
              checked={!!filters.tables}
              onCheckedChange={(checked) =>
                onChange({
                  ...filters,
                  tables: checked === true,
                  assets: false,
                })
              }
            />
            Tables only ({tables})
          </label>
        )}
        {partial && (
          <p className="px-1 text-xs text-muted-foreground">
            Only loaded conversations are included.
          </p>
        )}
        <div className="border-t px-1 pt-2 text-xs font-semibold text-muted-foreground">
          File types
        </div>
        <div>
          {types.map(([ext, count]) => (
            <label
              key={ext}
              className="flex cursor-pointer items-center gap-2 rounded-md p-1.5 hover:bg-muted"
            >
              <Checkbox
                checked={selected.includes(ext)}
                onCheckedChange={() => toggle(ext)}
              />
              <span className="truncate">{ext}</span>
              <span
                aria-hidden="true"
                className="ml-auto text-xs tabular-nums text-muted-foreground"
              >
                {count}
              </span>
            </label>
          ))}
        </div>
      </PopoverContent>
    </Popover>
  );
}

export function ActiveReviewFilters({
  filters,
  partial,
  onChange,
}: FilterProps) {
  const types = filters.extensions?.join(", ");
  if (!filters.tables && !filters.open && !types) return null;
  return (
    <div className="flex flex-wrap gap-1 border-b px-2 py-1.5">
      {filters.tables && (
        <Button
          variant="secondary"
          size="sm"
          className="text-xs"
          aria-label="Remove tables filter"
          onClick={() => onChange({ ...filters, tables: false })}
        >
          Tables
          <XIcon />
        </Button>
      )}
      {filters.open && (
        <Button
          variant="secondary"
          size="sm"
          className="max-w-full text-xs"
          aria-label="Remove open conversations filter"
          onClick={() => onChange({ ...filters, open: false })}
        >
          <span className="truncate">
            Open conversations{partial ? " (loaded)" : ""}
          </span>
          <XIcon aria-hidden="true" />
        </Button>
      )}
      {types && (
        <Button
          variant="secondary"
          size="sm"
          className="max-w-full text-xs"
          aria-label={`Remove file type filter: ${types}`}
          title={types}
          onClick={() => onChange({ ...filters, extensions: [] })}
        >
          <span className="truncate">{types}</span>
          <XIcon aria-hidden="true" />
        </Button>
      )}
    </div>
  );
}
