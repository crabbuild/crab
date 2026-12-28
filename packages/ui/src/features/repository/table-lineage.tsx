import { useState } from "react";
import { ArrowRightIcon, WorkflowIcon } from "lucide-react";
import { Disclosure } from "@/components/ui/collapsible";
import { FieldSelect } from "@/components/ui/field-select";
import type { IcebergSource, IcebergQueryInput } from "@/lib/contracts";
import type { Lineage, Origin } from "./table-query";

export function ColumnLineage({
  columns,
  lineage,
  sources,
  bound,
}: {
  columns: string[];
  lineage: Lineage;
  sources?: IcebergSource[];
  bound: IcebergQueryInput[];
}) {
  const [filter, setFilter] = useState("");
  const names = new Map(
    sources?.map((s) => [s.alias, [...s.namespace, s.table].join(".")]),
  );
  const label = ([alias, field]: Origin) =>
    (names.get(alias) ?? alias) + "." + field;
  const upstream = new Map(
    lineage.outputs.flat().map((source) => [JSON.stringify(source), source]),
  );
  function origin(source: Origin) {
    return (
      <div key={JSON.stringify(source)} className="min-w-0 wrap-anywhere">
        <code>{label(source)}</code>
      </div>
    );
  }
  return (
    <Disclosure
      className="border-b px-4 py-3 text-xs"
      summaryClassName="font-medium"
      summary={
        <>
          <WorkflowIcon className="size-4 text-info" /> Column lineage ·{" "}
          {columns.length} {columns.length === 1 ? "output" : "outputs"}
        </>
      }
    >
      <div className="mt-3 flex flex-wrap items-center justify-between gap-2">
        <span className="text-muted-foreground">
          From the executed plan · Filter by source to trace affected outputs.
        </span>
        <FieldSelect
          label="Trace source column"
          value={filter}
          onValueChange={setFilter}
          options={[
            { value: "", label: "All source columns" },
            ...Array.from(upstream, ([value, source]) => ({
              value,
              label: label(source),
            })),
          ]}
        />
      </div>
      <div className="mt-3 flex flex-wrap gap-2 text-muted-foreground">
        {bound.map((s) => (
          <span className="wrap-anywhere" key={s.alias}>
            {s.alias} · Snapshot {s.snapshot ?? "none"}
          </span>
        ))}
      </div>
      <div className="mt-3 divide-y overflow-hidden rounded-md border">
        <div className="grid grid-cols-[minmax(0,3fr)_1rem_minmax(0,2fr)] gap-3 bg-muted px-3 py-2 font-medium">
          <span>Source</span>
          <span />
          <span>Result column</span>
        </div>
        {lineage.outputs.map((origins, i) =>
          !filter ||
          origins.some((source) => JSON.stringify(source) === filter) ? (
            <div
              key={i}
              className="grid grid-cols-[minmax(0,3fr)_1rem_minmax(0,2fr)] items-center gap-3 p-3"
            >
              <div className="space-y-2">
                {origins.length ? (
                  origins.map(origin)
                ) : (
                  <span className="text-muted-foreground">
                    No direct column
                  </span>
                )}
              </div>
              <ArrowRightIcon className="size-4 text-muted-foreground" />
              <code className="font-semibold wrap-anywhere text-info">
                {columns[i]}
              </code>
            </div>
          ) : null,
        )}
      </div>
      {!!lineage.controls.length && (
        <div className="mt-3 space-y-2">
          <strong className="block">
            Columns used for filtering, joins, grouping or order
          </strong>
          <div className="flex flex-wrap gap-4">
            {lineage.controls.map(origin)}
          </div>
        </div>
      )}
    </Disclosure>
  );
}
