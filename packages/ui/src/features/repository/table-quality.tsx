import { useEffect, useId, useRef, useState } from "react";
import {
  CheckCircle2Icon,
  CircleAlertIcon,
  ShieldCheckIcon,
  PlayIcon,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Field, FieldLabel, FieldSet } from "@/components/ui/field";
import { FieldSelect } from "@/components/ui/field-select";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { endpoint, encodePath } from "@/lib/api";
import type { FilePreview } from "@/lib/contracts";
import { useRequestLifetime } from "@/lib/request-lifetime";
import type { Version } from "./table-compare";
import { sqlIdentifier } from "./files/previews/data/query";
import { MonitorSetup } from "./table-monitor";
import { CommitFile } from "./table-library";
import { runQuery } from "./table-query";
import type { Pair } from "./table-diff";
import type { TableSource } from "./table-rows";

type Profile = { rows: number; nulls: number; duplicates: number };
type Policy = {
  version: 1;
  table: string;
  column: string;
  unique: boolean;
  maxNullPercent: number;
  minRows: number;
};

function profile(row: unknown[]): Profile {
  const [rows, present, distinct] = row.map((n) =>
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

export function evaluate(policy: Policy, stats: Profile) {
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

export function Quality({
  source,
  from,
  to,
  fields,
  branch,
  left,
  right,
}: {
  source: TableSource;
  from: Version;
  to: Version;
  fields: Pair[];
  branch: string;
  left: string | null;
  right: string | null;
}) {
  const columnId = useId();
  const options = fields.flatMap(({ after }) =>
    after ? [{ value: after.name, label: after.name }] : [],
  );
  const { repo, csrf, table, namespace } = source;
  const name = namespace + "." + table;
  const [column, setColumn] = useState(options[0]?.value ?? "");
  const [unique, setUnique] = useState(true);
  const [min, setMin] = useState("1");
  const [max, setMax] = useState("0");
  const [status, setStatus] = useState("");
  const [original, setOriginal] = useState<{ oid: string; policy: Policy }>();
  const [error, setError] = useState("");
  const [stats, setStats] = useState<{ base?: Profile; target: Profile }>();
  const pending = useRef<AbortController | null>(null);
  const capture = useRequestLifetime({ route: true });
  useEffect(() => () => pending.current?.abort(), []);
  const field = fields.find((f) => f.after?.name === column);
  const policy: Policy = {
    version: 1,
    table: name,
    column,
    unique,
    minRows: Number(min),
    maxNullPercent: Number(max),
  };
  const rules = JSON.stringify(policy, null, 2) + "\n";
  const loaded =
    original &&
    Object.entries(original.policy).every(
      ([key, value]) => policy[key as keyof Policy] === value,
    );
  const valid =
    !!field &&
    min !== "" &&
    max !== "" &&
    Number.isSafeInteger(policy.minRows) &&
    policy.minRows >= 0 &&
    policy.maxNullPercent >= 0 &&
    policy.maxNullPercent <= 100;
  function cancel() {
    pending.current?.abort();
    pending.current = null;
    setStatus("");
  }
  async function run(load = false) {
    if (pending.current) return;
    const task = new AbortController();
    pending.current = task;
    const lifetime = capture(() => !task.signal.aborted);
    setStats(undefined);
    setError("");
    async function measure(
      version: Version,
      current: string | null,
      name: string,
    ) {
      const key = sqlIdentifier(name);
      const sql = `SELECT count(*) AS total_rows, count(${key}) AS present_rows, count(DISTINCT ${key}) AS distinct_values FROM data`;
      const result = await runQuery(
        repo,
        csrf,
        version.commit,
        [
          {
            alias: "data",
            namespace: namespace.split("."),
            table,
            snapshot: version.snapshot ?? null,
            current,
          },
        ],
        sql,
        task.signal,
        lifetime,
        false,
      );
      lifetime.check();
      if (!result.data || result.data.rows.length !== 1)
        throw new Error("Missing quality statistics.");
      return profile(result.data.rows[0]);
    }
    try {
      if (load) {
        setStatus("Reading rules…");
        const response = await lifetime.fetch(
          endpoint(repo, "file-preview", {
            rev: to.commit,
            path_hex: encodePath("queries/" + name + ".checks.json"),
          }),
          { signal: task.signal },
        );
        if (!response.ok)
          throw new Error(
            response.status === 404
              ? "No checks file at the target revision. Define rules below."
              : "Unable to load rules.",
          );
        const data: FilePreview = await lifetime.read(() => response.json());
        if (
          data.commit !== to.commit ||
          data.preview.state !== "inline" ||
          data.size > 65536
        )
          throw new Error("The checks file is unavailable.");
        const rules: Policy = JSON.parse(data.preview.text);
        if (
          rules?.version !== 1 ||
          Object.keys(rules).length !== Object.keys(policy).length ||
          rules.table !== name ||
          typeof rules.unique !== "boolean" ||
          !Number.isSafeInteger(rules.minRows) ||
          rules.minRows < 0 ||
          !Number.isFinite(rules.maxNullPercent) ||
          rules.maxNullPercent < 0 ||
          rules.maxNullPercent > 100 ||
          !options.some((f) => f.value === rules.column)
        )
          throw new Error(
            "Invalid rules or missing column. Review the checks file.",
          );
        setColumn(rules.column);
        setUnique(rules.unique);
        setMin(String(rules.minRows));
        setMax(String(rules.maxNullPercent));
        setOriginal({ oid: data.oid, policy: rules });
        return;
      }
      setStatus("Checking target…");
      const target = await measure(to, right, column);
      setStatus("Checking base…");
      const base = field?.before
        ? await measure(from, left, field.before.name)
        : undefined;
      lifetime.check();
      setStats({ target, base });
    } catch (e) {
      if (lifetime.current())
        setError(e instanceof Error ? e.message : "Could not check quality.");
    } finally {
      if (lifetime.current()) {
        pending.current = null;
        setStatus("");
      }
    }
  }
  const before = stats?.base ? evaluate(policy, stats.base) : undefined;
  const write =
    repo.access === "write" &&
    branch.startsWith("refs/heads/") &&
    !repo.archived &&
    source.commit === to.commit &&
    !to.snapshot;
  return (
    <section
      className="space-y-4 rounded-lg border p-4"
      aria-label="Quality checks"
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h4 className="flex items-center gap-2 font-semibold">
          <ShieldCheckIcon className="size-4 text-info" />
          Quality checks
        </h4>
        <Button
          size="sm"
          variant="outline"
          disabled={!!status}
          onClick={() => void run(true)}
        >
          Load rules from Git
        </Button>
      </div>
      <FieldSet
        disabled={!!status}
        className="grid min-w-0 gap-3 sm:grid-cols-3"
      >
        <Field className="min-w-0 gap-1.5">
          <FieldLabel htmlFor={columnId} className="text-xs">
            Column
          </FieldLabel>
          <FieldSelect
            id={columnId}
            disabled={!!status}
            value={column}
            onValueChange={(value) => {
              setColumn(value);
              setStats(undefined);
            }}
            options={options}
          />
        </Field>
        <Label className="grid gap-1.5 text-xs font-medium">
          Minimum rows
          <Input
            type="number"
            min="0"
            value={min}
            onChange={(e) => setMin(e.target.value)}
          />
        </Label>
        <Label className="grid gap-1.5 text-xs font-medium">
          Maximum nulls (%)
          <Input
            type="number"
            min="0"
            max="100"
            step="any"
            value={max}
            onChange={(e) => setMax(e.target.value)}
          />
        </Label>
        <Label className="flex items-center gap-2 sm:col-span-3">
          <Checkbox
            checked={unique}
            onCheckedChange={(v) => setUnique(v === true)}
          />
          Require unique non-null values
        </Label>
      </FieldSet>
      {!valid && (
        <p role="alert" className="text-xs text-destructive">
          {field
            ? "Enter a whole number of rows at least 0 and a null limit from 0 to 100%."
            : "Choose a column in the target schema."}
        </p>
      )}
      <div className="flex flex-wrap items-center gap-3">
        {status ? (
          <>
            <Button size="sm" variant="outline" onClick={cancel}>
              Cancel
            </Button>
            <span role="status">{status}</span>
          </>
        ) : (
          <Button size="sm" disabled={!valid} onClick={() => void run()}>
            <PlayIcon />
            Run checks
          </Button>
        )}
        {valid && !status && <MonitorSetup table={name} rules={rules} />}
        <span className="text-xs text-muted-foreground">
          {loaded ? "Git rules · " : ""}Up to two server scans. Only target
          values determine pass or fail.
        </span>
      </div>
      {stats && valid && (
        <div
          className="overflow-hidden rounded-lg border text-xs tabular-nums"
          role="status"
        >
          <div className="grid grid-cols-[1.4fr_1fr_1fr] gap-1 bg-muted px-3 py-2 text-muted-foreground">
            <span>Check</span>
            <span>Base</span>
            <span>Target</span>
          </div>
          {evaluate(policy, stats.target).map((item, i) => (
            <div
              key={item.name}
              className="grid grid-cols-[1.4fr_1fr_1fr] items-center gap-1 border-t px-3 py-3 wrap-anywhere"
            >
              <span className="font-medium">{item.name}</span>
              <span>{before?.[i].value ?? "—"}</span>
              <span className="flex flex-wrap items-center gap-1">
                {item.value}
                <span
                  className={
                    item.pass
                      ? "inline-flex items-center gap-1 text-success-foreground"
                      : "inline-flex items-center gap-1 text-destructive"
                  }
                >
                  {item.pass ? (
                    <CheckCircle2Icon className="size-3.5" />
                  ) : (
                    <CircleAlertIcon className="size-3.5" />
                  )}
                  {item.pass ? "Pass" : "Fail"}
                </span>
              </span>
            </div>
          ))}
        </div>
      )}
      {error && (
        <p role="alert" className="text-sm text-destructive">
          {error}
        </p>
      )}
      {valid && write && !loaded && !status && (
        <CommitFile
          checks={{ oid: original?.oid }}
          repo={repo}
          branch={branch}
          commit={source.commit}
          inputs={[]}
          tab={{ name, sql: rules }}
        />
      )}
      <p className="text-xs text-muted-foreground">
        Interactive checks are advisory. Require the CI check in branch rules to
        block failed merges.
      </p>
    </section>
  );
}
