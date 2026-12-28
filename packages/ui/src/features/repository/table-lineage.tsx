import { useState } from "react";
import { ArrowRightIcon, WorkflowIcon } from "lucide-react";
import { Button } from "@/components/ui/button";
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
  const [output, setOutput] = useState<number>();
  const names = new Map(
    sources?.map((s) => [s.alias, [...s.namespace, s.table].join(".")]),
  );
  const label = ([alias, field]: Origin) =>
    (names.get(alias) ?? alias) + "." + field;
  const upstream = new Map(
    lineage.outputs.flat().map((source) => [JSON.stringify(source), source]),
  );
  function trace(value: string) {
    setFilter(value);
    setOutput(undefined);
  }
  const affected = lineage.outputs.flatMap((origins, i) =>
    !filter || origins.some((origin) => JSON.stringify(origin) === filter)
      ? [i]
      : [],
  );
  const results = output === undefined ? affected : [output];
  const targets = results.slice(0, 10);
  const keys = new Set(
    targets.flatMap((i) =>
      lineage.outputs[i].map((source) => JSON.stringify(source)),
    ),
  );
  const sourcesShown = Array.from(upstream)
    .filter(([key]) => keys.has(key) && (!filter || filter === key))
    .slice(0, 10);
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
          Select a source or result to trace the executed plan.
        </span>
        <FieldSelect
          label="Trace source column"
          value={filter}
          onValueChange={trace}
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
      {upstream.size > 0 && (
        <section
          className="mt-3 space-y-3 rounded-lg border bg-muted/30 p-3"
          aria-label="Column dependency graph"
        >
          <div className="flex flex-wrap items-center justify-between gap-1">
            <strong aria-live="polite" className="font-medium">
              {output !== undefined
                ? lineage.outputs[output].length +
                  (lineage.outputs[output].length === 1
                    ? " source column"
                    : " source columns")
                : filter
                  ? affected.length +
                    (affected.length === 1
                      ? " affected output"
                      : " affected outputs")
                  : upstream.size + " sources · " + columns.length + " outputs"}
            </strong>
            <Button
              size="xs"
              variant="outline"
              disabled={!filter && output === undefined}
              onClick={() => trace("")}
            >
              Reset trace
            </Button>
          </div>
          <div className="grid grid-cols-[minmax(0,1fr)_16%_minmax(0,1fr)] items-stretch">
            <div className="flex flex-col justify-around">
              {sourcesShown.map(([key, [alias, column]]) => (
                <Button
                  key={key}
                  variant={filter === key ? "default" : "outline"}
                  aria-label={"Trace source " + label([alias, column])}
                  aria-pressed={filter === key}
                  className="my-1 h-10 min-w-0 justify-start text-xs"
                  onClick={() => trace(filter === key ? "" : key)}
                >
                  <span className="truncate">
                    {alias}.{column}
                  </span>
                </Button>
              ))}
            </div>
            <svg
              aria-hidden="true"
              className="h-full min-h-0 w-full text-info"
              viewBox="0 0 100 100"
              preserveAspectRatio="none"
            >
              {sourcesShown.flatMap(([key], i) =>
                targets.map((target, j) => {
                  if (
                    !lineage.outputs[target].some(
                      (origin) => JSON.stringify(origin) === key,
                    )
                  )
                    return null;
                  const from = (100 * (i + 0.5)) / sourcesShown.length,
                    to = (100 * (j + 0.5)) / targets.length;
                  return (
                    <path
                      key={key + target}
                      d={`M0 ${from} C50 ${from} 50 ${to} 100 ${to}`}
                      fill="none"
                      stroke="currentColor"
                      strokeWidth={filter || output !== undefined ? 2 : 1.5}
                      vectorEffect="non-scaling-stroke"
                    />
                  );
                }),
              )}
            </svg>
            <div className="flex flex-col justify-around">
              {targets.map((index) => (
                <Button
                  key={index}
                  variant={index === output ? "default" : "outline"}
                  aria-label={"Trace result " + columns[index]}
                  aria-pressed={output === index}
                  className="my-1 h-10 min-w-0 justify-start text-xs"
                  onClick={() => {
                    setFilter("");
                    setOutput(index === output ? undefined : index);
                  }}
                >
                  <span className="truncate">{columns[index]}</span>
                </Button>
              ))}
            </div>
          </div>
          {(results.length > 10 || (!filter && keys.size > 10)) && (
            <p className="text-muted-foreground">
              Graph shows up to 10 columns per side. All matches are listed
              below.
            </p>
          )}
        </section>
      )}
      <div className="mt-3 divide-y overflow-hidden rounded-md border">
        <div className="hidden sm:grid sm:grid-cols-[minmax(0,3fr)_1rem_minmax(0,2fr)] gap-3 bg-muted px-3 py-2 font-medium">
          <span>Source</span>
          <span />
          <span>Result column</span>
        </div>
        {results.map((i) => {
          const origins = lineage.outputs[i];
          return (
            <div
              key={i}
              className="grid grid-cols-[1rem_minmax(0,1fr)] sm:grid-cols-[minmax(0,3fr)_1rem_minmax(0,2fr)] items-center gap-2 sm:gap-3 p-3"
            >
              <div className="space-y-2 max-sm:col-span-2">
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
          );
        })}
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
