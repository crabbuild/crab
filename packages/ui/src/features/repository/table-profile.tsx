import { useEffect, useRef, useState } from "react";
import { ChartNoAxesColumnIcon, PlayIcon } from "lucide-react";
import { Button } from "@/components/ui/button";
import { useRequestLifetime } from "@/lib/request-lifetime";
import { sqlIdentifier } from "./files/previews/data/query";
import {
  dataInput,
  type TableSource,
  type topLevelColumns,
} from "./table-rows";
import { runQuery } from "./table-query";

type Quality = {
  total: number;
  present: number;
  distinct: number;
  min: unknown;
  max: unknown;
  common: unknown[][];
};
function count(value: unknown) {
  const n = Number(value);
  if (value == null || !Number.isSafeInteger(n) || n < 0)
    throw new Error("Incomplete column statistics.");
  return n;
}

function percentage(n: number, total: number) {
  return total
    ? (n / total).toLocaleString(undefined, {
        style: "percent",
        maximumFractionDigits: 2,
      })
    : "—";
}

export default function ColumnProfile(
  props: TableSource & { schema: ReturnType<typeof topLevelColumns> },
) {
  const fields = props.schema.filter(
    ({ type }) =>
      ["int", "long", "boolean", "string", "float", "double", "date"].includes(
        type,
      ) || type.startsWith("decimal("),
  );
  const [field, setField] = useState(fields[0]?.name);
  const [quality, setQuality] = useState<Quality>();
  const [status, setStatus] = useState("");
  const [error, setError] = useState("");
  const request = useRef<AbortController | null>(null);
  const capture = useRequestLifetime();
  useEffect(() => () => request.current?.abort(), []);
  function cancel() {
    request.current?.abort();
    request.current = null;
    setStatus("");
  }
  async function profile() {
    if (request.current) return;
    const controller = new AbortController();
    request.current = controller;
    const lifetime = capture(() => !controller.signal.aborted);
    const column = sqlIdentifier(field);
    const display = (value: unknown) =>
      fields.find((f) => f.name === field)?.type === "date" &&
      typeof value === "number"
        ? new Date(value).toISOString().slice(0, 10)
        : value;
    const query = async (sql: string) => {
      const result = await runQuery(
        props.repo,
        props.csrf,
        props.commit,
        [dataInput(props)],
        sql,
        controller.signal,
        lifetime,
        false,
      );
      lifetime.check();
      if (!result.data) throw new Error("No column statistics returned.");
      return result.data.rows;
    };
    setError("");
    setQuality(undefined);
    try {
      setStatus("1 of 2 · Measuring quality…");
      const [summary] = await query(
        `SELECT count(*) AS total_rows, count(${column}) AS present_rows, count(DISTINCT ${column}) AS distinct_values, min(${column}) AS low_value, max(${column}) AS high_value FROM data`,
      );
      if (!summary || summary.length !== 5)
        throw new Error("No column statistics returned.");
      const total = count(summary[0]),
        present = count(summary[1]),
        distinct = count(summary[2]);
      if (present > total || distinct > present)
        throw new Error("Inconsistent column statistics.");
      setStatus("2 of 2 · Counting values…");
      const common = present
        ? await query(
            `SELECT ${column} AS field_value, count(*) AS frequency FROM data WHERE ${column} IS NOT NULL GROUP BY ${column} ORDER BY frequency DESC, field_value LIMIT 8`,
          )
        : [];
      if (
        common.length !== Math.min(8, distinct) ||
        common.reduce((n, r) => n + count(r[1]), 0) > present
      )
        throw new Error("Distribution does not match this column.");
      if (lifetime.current())
        setQuality({
          total,
          present,
          distinct,
          min: display(summary[3]),
          max: display(summary[4]),
          common: common.map(([v, n]) => [display(v), n]),
        });
    } catch (e) {
      if (lifetime.current())
        setError(
          e instanceof Error ? e.message : "Could not profile this column.",
        );
    } finally {
      if (request.current === controller) {
        request.current = null;
        setStatus("");
      }
    }
  }
  return (
    <section
      className="space-y-4 rounded-lg border p-4 text-sm sm:p-5"
      aria-label="Column profile"
    >
      <div className="flex flex-wrap items-center gap-3">
        <h3 className="mr-auto flex items-center gap-2 font-semibold max-sm:basis-full">
          <ChartNoAxesColumnIcon className="size-4 text-info" />
          Column profile
        </h3>
        {fields.length > 0 && (
          <>
            <select
              className="h-9 min-w-0 rounded-md border bg-background px-2 text-sm max-sm:flex-[1_1_9rem] sm:max-w-xs"
              aria-label="Column to profile"
              value={field}
              onChange={(e) => {
                cancel();
                setField(e.target.value);
                setQuality(undefined);
                setError("");
              }}
            >
              {fields.map((f) => (
                <option key={f.name} value={f.name}>
                  {f.name} · {f.type}
                </option>
              ))}
            </select>
            {status ? (
              <Button variant="outline" onClick={cancel}>
                Cancel
              </Button>
            ) : (
              <Button onClick={profile}>
                <PlayIcon data-icon="inline-start" />
                Profile column
              </Button>
            )}
          </>
        )}
      </div>
      <p className="text-xs text-muted-foreground wrap-anywhere">
        {fields.length
          ? `Up to two server queries across all rows · Snapshot ${props.snapshot ?? props.current ?? "none"} · ${props.commit.slice(0, 10)}`
          : "No supported scalar columns."}
      </p>
      {status && <p role="status">{status}</p>}
      {error && (
        <p role="alert" className="text-destructive">
          {error}
        </p>
      )}
      {quality && <Distribution quality={quality} />}
    </section>
  );
}

function Distribution({ quality: q }: { quality: Quality }) {
  const { total, present, distinct, common } = q;
  const remaining = present - common.reduce((n, r) => n + Number(r[1]), 0);
  const rows = common.map(([value, n]) => ({
    label: value === "" ? '""' : String(value),
    n: Number(n),
    kind: "value",
  }));
  if (remaining)
    rows.push({ label: "Other values", n: remaining, kind: "other" });
  if (total - present)
    rows.push({ label: "Null", n: total - present, kind: "null" });
  return (
    <>
      <dl className="grid grid-cols-2 gap-3 rounded-lg bg-muted/60 p-4 sm:grid-cols-4">
        {(
          [
            ["Rows", total],
            ["Distinct", distinct],
            ["Repeated", present - distinct],
            ["Nulls", total - present],
          ] as const
        ).map(([label, n]) => (
          <div key={label}>
            <dt className="text-xs text-muted-foreground">{label}</dt>
            <dd className="mt-1 text-base font-semibold tabular-nums wrap-anywhere sm:text-lg">
              {n.toLocaleString()}
            </dd>
          </div>
        ))}
      </dl>
      {total === 0 ? (
        <p role="status">No rows in this snapshot.</p>
      ) : (
        <>
          <div className="flex flex-wrap justify-between gap-2 text-xs">
            <strong>Completeness</strong>
            <span>{percentage(present, total)} populated</span>
          </div>
          <div className="flex h-2 overflow-hidden rounded-full bg-muted">
            <div
              className="bg-success-foreground"
              style={{ width: (100 * present) / total + "%" }}
            />
          </div>
          {present > 0 && (
            <dl className="grid grid-cols-2 gap-4 border-b pb-4 text-xs">
              {[
                ["Minimum", q.min],
                ["Maximum", q.max],
              ].map(([label, v]) => (
                <div key={String(label)}>
                  <dt className="text-muted-foreground">{String(label)}</dt>
                  <dd className="mt-1 font-mono wrap-anywhere">
                    {v === "" ? '""' : String(v)}
                  </dd>
                </div>
              ))}
            </dl>
          )}
          <h4 className="font-semibold">Value distribution</h4>
          <ul className="space-y-3">
            {rows.map(({ label, n, kind }, i) => (
              <li
                className="grid grid-cols-[minmax(4rem,1fr)_minmax(2rem,2fr)_auto_3.5rem] items-center gap-3 text-xs tabular-nums"
                key={i}
              >
                <span
                  title={label}
                  className={
                    kind === "value"
                      ? "wrap-anywhere font-mono"
                      : "wrap-anywhere italic"
                  }
                >
                  {label}
                </span>
                <div className="h-2 overflow-hidden rounded-full bg-muted">
                  <div
                    className={
                      kind === "value"
                        ? "h-full rounded-full bg-info"
                        : "h-full rounded-full bg-muted-foreground"
                    }
                    style={{ width: (100 * n) / total + "%" }}
                  />
                </div>
                <span>{n.toLocaleString()}</span>
                <span className="text-right text-muted-foreground">
                  {percentage(n, total)}
                </span>
              </li>
            ))}
          </ul>
          <p className="text-xs text-muted-foreground">
            Shares use all rows. Repeated counts non-null occurrences after the
            first of each value.
          </p>
        </>
      )}
    </>
  );
}
