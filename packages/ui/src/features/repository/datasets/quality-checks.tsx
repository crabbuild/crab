import { useServerReview, serverRows } from "./server-review";
import { useMemo, useState } from "react";
import { Link } from "@/components/navigation/link";
import { Button } from "@/components/ui/button";
import { FieldSelect } from "@/components/ui/field-select";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import type { Repository } from "@/lib/api";
import { exactJson } from "@/lib/exact-json";
import { short } from "@/lib/format";
import { repoHref } from "@/lib/repository-route";
import type { DatasetRow } from "./chart-data";
import type { Ready } from "./profile";
import type { qualityReport } from "./quality";
import { qualityGate } from "./quality-gate";
import { recordKey } from "./row-diff";
import { useWholeSplit, maxScanRows } from "./whole-split";

type Report = ReturnType<typeof qualityReport>;

// Preserve order within arrays and sort object fields at every level.
function canonical(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(canonical);
  if (!value || typeof value !== "object") return value;
  return Object.fromEntries(
    Object.keys(value)
      .sort()
      .map((k) => [k, canonical(Reflect.get(value, k))]),
  );
}
export function duplicates(rows: DatasetRow[], field: string | null) {
  const seen = new Map<string, number>();
  const examples: { first: number; repeat: number }[] = [];
  let count = 0;
  for (const row of rows) {
    const key =
      field === null ? exactJson(canonical(row.row)) : recordKey(row, [field]);
    const first = seen.get(key);
    if (first === undefined) seen.set(key, row.row_idx + 1);
    else {
      count++;
      if (examples.length < 5)
        examples.push({ first, repeat: row.row_idx + 1 });
    }
  }
  return { count, examples };
}
export function useDuplicates(repo: Repository, data: Ready) {
  const [by, setBy] = useState("all"),
    [active, start] = useState(false);
  const field = data.columns[Number(by)]?.name ?? null;
  const available = data.rows > 0 && data.rows <= serverRows;
  const remote = !!data.sharded || data.rows > maxScanRows;
  const review = useServerReview<{
    duplicates: number;
    examples: { first: number; repeat: number }[];
  }>(repo, data, field === null ? [] : [field], active && available && remote);
  const scan = useWholeSplit(repo, data, active && available && !remote);
  const outcome = useMemo(() => {
    if (remote) {
      if (!review.result) return;
      const { duplicates: count, examples } = review.result;
      if (
        !Number.isSafeInteger(count) ||
        count < 0 ||
        count >= data.rows ||
        !Array.isArray(examples)
      )
        return { error: "Incomplete duplicate scan." };
      return { count, examples };
    }
    if (!scan.data) return;
    try {
      return duplicates(scan.data, field);
    } catch (e) {
      return { error: e instanceof Error ? e.message : "Invalid field." };
    }
  }, [scan.data, field, review.result, remote, data.rows]);
  const error =
    review.error ||
    scan.error ||
    (outcome && "error" in outcome ? outcome.error : undefined);
  const result = outcome && "count" in outcome ? outcome : undefined;
  const rowLink = (n: number) => (
    <Link
      className="underline"
      href={repoHref(repo, {
        repository_id: repo.id,
        view: "datasets",
        rev: data.commit,
        config: data.config,
        split: data.split,
        row: String(n),
      })}
    >
      Row {n}
    </Link>
  );
  return {
    blocked: active && !result,
    uniqueness:
      active && result?.count !== undefined
        ? { field, duplicates: result.count }
        : undefined,
    controls: available ? (
      <div className="grid gap-2 border-t pt-3">
        <h4 className="font-medium">Duplicate check</h4>
        <p className="text-xs text-muted-foreground">
          {remote
            ? "Checks up to 250,000 rows and 256 MiB on the server."
            : "Reads up to 100 pages and 16 MiB locally."}{" "}
          A completed scan adds a uniqueness requirement to the downloaded
          contract.
        </p>
        <div className="flex flex-wrap gap-2">
          <FieldSelect
            label="Match duplicates by"
            options={[
              { label: "Entire record", value: "all" },
              ...data.columns.map((c, i) => ({
                value: String(i),
                label: c.name || "Unnamed field",
              })),
            ]}
            value={by}
            onValueChange={(v) => {
              setBy(v);
              start(false);
            }}
          />
          <Button size="sm" variant="outline" onClick={() => start(!active)}>
            {active ? "Clear scan" : "Check duplicates"}
          </Button>
        </div>
        {active &&
          (error ? (
            <p role="alert">{error}</p>
          ) : !result ? (
            <p role="status">Checking all rows…</p>
          ) : (
            <>
              <p role="status">
                Duplicate rows beyond first occurrences · {result.count}
              </p>
              {result.examples.map(({ first, repeat }) => (
                <div key={repeat}>
                  {rowLink(repeat)} repeats {rowLink(first)}
                </div>
              ))}
            </>
          ))}
      </div>
    ) : (
      <p>Duplicate scans need 1–250,000 rows.</p>
    ),
  };
}

export function GateResult({
  baseline,
  current,
  tolerance = 0,
}: {
  baseline: Report;
  current: Report;
  tolerance?: number;
}) {
  try {
    const gate = qualityGate(baseline, current, current.commit, tolerance);
    return (
      <div className="grid gap-1 rounded-md border p-3 wrap-anywhere">
        <strong>
          Schema gate {gate.passed ? "passed" : "failed"} ·{" "}
          {short(gate.baseline)} → {short(gate.commit)}
        </strong>
        <span className="text-xs">
          Observed field names and types must match. Missing rates may rise by{" "}
          {tolerance} pp.{baseline.uniqueness && " Uniqueness required."}
        </span>
        {!!gate.failures.length && (
          <ul className="max-h-40 overflow-auto">
            {gate.failures.map((message, i) => (
              <li key={i}>{message}</li>
            ))}
          </ul>
        )}
      </div>
    );
  } catch (error) {
    return (
      <p>
        Schema gate unavailable ·{" "}
        {error instanceof Error ? error.message : "Invalid baseline."}
      </p>
    );
  }
}
export function Contract({ current }: { current: Report }) {
  const [tolerance, setTolerance] = useState("0");
  const [source, setSource] = useState<File>();
  const [loaded, setLoaded] = useState<{ file: File; report?: Report }>();
  return (
    <div className="grid gap-2 min-w-0 border-t pt-3">
      <Label>
        Baseline quality report
        <Input
          type="file"
          accept=".json"
          className="min-w-0"
          onChange={async (e) => {
            const file = e.target.files?.[0];
            setSource(file);
            if (!file) return;
            try {
              if (file.size > 1024 * 1024) throw new Error();
              setLoaded({ file, report: JSON.parse(await file.text()) });
            } catch {
              setLoaded({ file });
            }
          }}
        />
      </Label>
      <p className="text-xs text-muted-foreground">
        Select a trusted report for this split to compare schema and missing
        rates locally. Maximum 1 MiB.
      </p>
      {source &&
        loaded?.file === source &&
        (loaded.report ? (
          <>
            <div className="flex flex-wrap items-center gap-2">
              Allowed missing increase
              <FieldSelect
                label="Allowed missing increase"
                options={["0", "1", "5", "10"].map((value) => ({
                  value,
                  label: value + " pp",
                }))}
                value={tolerance}
                onValueChange={setTolerance}
              />
            </div>
            <GateResult
              current={current}
              baseline={loaded.report}
              tolerance={Number(tolerance)}
            />
          </>
        ) : (
          <p role="alert">Choose a valid quality report up to 1 MiB.</p>
        ))}
    </div>
  );
}
