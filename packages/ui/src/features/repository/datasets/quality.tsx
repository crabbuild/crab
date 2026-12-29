import { maxScanRows, useWholeSplit } from "./whole-split";
import { useServerReview, serverRows } from "./server-review";
import { capture, workflow } from "./quality-workflow";
import { useDuplicates, Contract } from "./quality-checks";
import type { Repository } from "@/lib/api";
import { useMemo, useState } from "react";
import { DownloadIcon, GraphIcon } from "@primer/octicons-react";
import { Link } from "@/components/navigation/link";
import { Button } from "@/components/ui/button";
import { Badge } from "@/components/ui/badge";
import { Disclosure } from "@/components/ui/collapsible";
import { FieldSelect } from "@/components/ui/field-select";
import { formatCount, short } from "@/lib/format";
import type { Ready } from "./profile";

export function qualityReport(
  data: Ready,
  repositoryId: string,
  limit: number,
  uniqueness?: { field: string | null; duplicates: number },
) {
  const { commit, config, split, rows } = data;
  const fields = data.columns.map(
    ({ name, absent, nulls, types, numeric, categories }, index) => {
      const missing = nulls + absent;
      const observed = Object.entries(types)
        .filter(([, count]) => count > 0)
        .map(([kind]) => kind);
      const findings: string[] = [];
      if (rows > 0 && missing === rows) findings.push("No populated values");
      else if (missing * 100 > rows * limit)
        findings.push("Missing above limit");
      if (observed.length > 1) findings.push("Mixed types");
      // Top values are bounded. Only a count covering the entire split proves constancy.
      if (
        rows > 1 &&
        !missing &&
        ((types.number === rows && numeric && numeric.min === numeric.max) ||
          categories.some((c) => c.count === rows))
      )
        findings.push("Constant value");
      return { index, name, absent, nulls, types, missing, findings };
    },
  );
  const partial = !!(data.truncated || data.sharded || !fields.length);
  const flagged = fields.filter((f) => f.findings.length).length;
  const status = !rows
    ? "Empty split"
    : flagged
      ? "Review needed"
      : partial
        ? "Limited coverage"
        : "No findings";
  return {
    version: 1,
    class_names: data.class_names ?? {},
    uniqueness,
    repository_id: repositoryId,
    commit,
    config,
    split,
    rows,
    partial,
    missing_limit_percent: limit,
    status,
    flagged,
    fields,
  };
}

export function QualityReport({
  definition,
  files,
  data,
  repo,
  columnHref,
}: {
  data: Ready;
  definition: import("./model").DatasetManifest["definition"];
  files: string[];
  repo: Repository;
  columnHref: (index: number) => string;
}) {
  const [limit, setLimit] = useState("0");
  const scan = useDuplicates(repo, data);
  const report = qualityReport(data, repo.id, Number(limit), scan.uniqueness);
  const issues = report.fields
    .filter((f) => f.findings.length)
    .sort((a, b) => b.missing - a.missing);
  return (
    <Disclosure
      className="border-b bg-muted/20 px-4 py-3 text-sm"
      summaryLabel="Quality report"
      summaryClassName="flex w-full flex-wrap gap-2 font-medium"
      summary={
        <>
          <GraphIcon /> Quality report{" "}
          <Badge
            variant={report.status === "No findings" ? "success" : "warning"}
          >
            {report.status}
          </Badge>
        </>
      }
    >
      <section
        aria-label="Dataset quality report"
        className="mt-3 grid min-w-0 gap-3"
      >
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex flex-wrap items-center gap-2">
            Missing limit
            <FieldSelect
              label="Missing limit"
              value={limit}
              onValueChange={setLimit}
              options={["0", "1", "5", "10", "25"].map((value) => ({
                value,
                label: value + "%",
              }))}
            />
          </div>
          <Button
            size="sm"
            variant="outline"
            disabled={scan.blocked}
            onClick={() =>
              download(
                ["quality", data.config, data.split, short(data.commit)].join(
                  "-",
                ) + ".json",
                JSON.stringify(report, null, 2) + "\n",
                "application/json",
              )
            }
          >
            <DownloadIcon />
            Download report
          </Button>
        </div>
        <p role="status" className="text-sm tabular-nums">
          {report.status} · {report.flagged} of{" "}
          {formatCount(report.fields.length, "field")} flagged ·{" "}
          {short(data.commit)}
        </p>
        <p className="text-xs text-muted-foreground">
          Checks cover profiled fields across the split. Missing includes null
          and absent values above the selected percentage. Mixed types, constant
          values and empty fields are always flagged.
          {report.partial &&
            " Coverage is limited. Unprofiled fields are unknown."}
        </p>
        {scan.controls}
        <Contract current={report} />
        <Disclosure summary="Require a quality check">
          <Workflow
            repo={repo}
            report={report}
            definition={definition}
            files={files}
            blocked={scan.blocked}
          />
        </Disclosure>
        {!data.rows && (
          <p>Check source files and split paths before training.</p>
        )}
        {!!issues.length && (
          <ul className="max-h-64 divide-y overflow-auto rounded-md border bg-background">
            {issues.map((f) => (
              <li
                key={f.index}
                className="flex flex-wrap items-center justify-between gap-2 p-3"
              >
                <div className="min-w-0">
                  <Link
                    href={columnHref(f.index)}
                    className="font-mono underline wrap-anywhere"
                    aria-label={"Inspect quality for " + f.name}
                  >
                    {f.name || "Unnamed column"}
                  </Link>
                  <p className="mt-1 text-xs text-muted-foreground">
                    {f.nulls.toLocaleString()} null ·{" "}
                    {f.absent.toLocaleString()} absent
                  </p>
                </div>
                <div className="flex flex-wrap gap-1">
                  {f.findings.map((issue) => (
                    <Badge key={issue} variant="secondary">
                      {issue}
                    </Badge>
                  ))}
                </div>
              </li>
            ))}
          </ul>
        )}
      </section>
    </Disclosure>
  );
}

function download(name: string, content: string, type: string) {
  const a = document.createElement("a");
  a.href = URL.createObjectURL(new Blob([content], { type }));
  a.download = name;
  a.click();
  window.setTimeout(() => URL.revokeObjectURL(a.href), 60000);
}

function Workflow({
  repo,
  report,
  definition,
  files,
  blocked,
}: {
  repo: Repository;
  report: ReturnType<typeof qualityReport>;
  definition: import("./model").DatasetManifest["definition"];
  files: string[];
  blocked: boolean;
}) {
  const [shrink, setShrink] = useState("0");
  const [cadence, setCadence] = useState("daily");
  const [tolerance, setTolerance] = useState("0");
  const [active, setActive] = useState(false);
  const [shift, setShift] = useState("5");
  const hasClasses = Object.keys(report.class_names).length > 0;
  const detailed =
    hasClasses || report.fields.some((f) => f.types.array || f.types.object);
  const large = report.rows > maxScanRows;
  const scan = useWholeSplit(repo, report, active && !large);
  const remote = useServerReview<ReturnType<typeof capture>>(
    repo,
    report,
    [],
    active && large,
    undefined,
    true,
  );
  const evidence = useMemo(() => {
    if (!active) return;
    if (large) return remote.result;
    if (!scan.data) return;
    try {
      return capture(scan.data, report.class_names);
    } catch (error) {
      return {
        error:
          error instanceof Error ? error.message : "Cannot capture schema.",
      };
    }
  }, [scan.data, active, report.class_names, large, remote.result]);
  const scanFailure =
    remote.error ||
    scan.error ||
    (evidence && "error" in evidence ? evidence.error : undefined);
  let source, failure;
  try {
    source = workflow(
      report,
      files,
      cadence,
      Number(tolerance),
      definition,
      Number(shrink),
      evidence && !("error" in evidence)
        ? { ...evidence, shift: Number(shift) }
        : undefined,
    );
  } catch (error) {
    failure =
      error instanceof Error ? error.message : "Cannot generate this contract.";
  }
  return (
    <div className="grid gap-3 text-sm">
      <p>
        Check schema and missing values on pull requests and on a schedule.{" "}
        {report.uniqueness
          ? "Uniqueness required."
          : "Run a duplicate scan first to require uniqueness."}{" "}
        Changes to split membership, file order or class labels require a new
        approved workflow.
      </p>
      <Disclosure
        summary={`Approved split · ${formatCount(files.length, "file")} · ${report.rows} rows`}
      >
        <ul className="max-h-40 overflow-auto font-mono text-xs wrap-anywhere">
          {files.map((path) => (
            <li key={path}>{path}</li>
          ))}
        </ul>
      </Disclosure>
      {detailed &&
        !report.partial &&
        (report.rows <= serverRows ? (
          <div className="grid gap-2 rounded-md border p-3">
            <p>
              Scan all rows to check nested fields, types and declared class
              shares. Includes nested field names in the workflow.{" "}
              {large
                ? "Crab Server scans up to 250,000 rows, 512 pages and 256 MiB. Only counts and field types return to your browser."
                : "Up to 100 pages and 16 MiB."}
            </p>
            <div className="flex flex-wrap items-center gap-2">
              <Button
                size="sm"
                variant="outline"
                onClick={() => setActive(!active)}
              >
                {active ? "Clear detailed checks" : "Scan for detailed checks"}
              </Button>
              {active && hasClasses && (
                <>
                  Allowed class share change
                  <FieldSelect
                    label="Allowed class share change"
                    value={shift}
                    onValueChange={setShift}
                    options={["0", "1", "5", "10", "25"].map((value) => ({
                      value,
                      label: value + " pp",
                    }))}
                  />
                </>
              )}
            </div>
            {active &&
              (scanFailure ? (
                <p role="alert">{scanFailure}</p>
              ) : (
                <p role="status">
                  {evidence && !failure
                    ? "Detailed checks included"
                    : failure
                      ? "Detailed checks unavailable"
                      : "Reading the pinned split…"}
                </p>
              ))}
          </div>
        ) : (
          <p>
            Detailed checks require at most 250,000 rows. Top-level monitoring
            is still available.
          </p>
        ))}
      <div className="flex flex-wrap items-center gap-2">
        Monitor at 05:30 UTC
        <FieldSelect
          label="Drift schedule"
          value={cadence}
          onValueChange={setCadence}
          options={[
            { value: "daily", label: "Daily" },
            { value: "weekly", label: "Mondays" },
          ]}
        />
        Allowed missing increase
        <FieldSelect
          label="Workflow missing increase"
          value={tolerance}
          onValueChange={setTolerance}
          options={["0", "1", "5", "10", "25"].map((value) => ({
            value,
            label: value + " pp",
          }))}
        />
        Allowed row decrease
        <FieldSelect
          label="Allowed row decrease"
          value={shrink}
          onValueChange={setShrink}
          options={["0", "1", "5", "10", "25", "100"].map((value) => ({
            value,
            label: value + "%",
          }))}
        />
        {source && (
          <Button
            size="sm"
            variant="outline"
            disabled={blocked || (active && (!evidence || !!scanFailure))}
            onClick={() =>
              download("dataset-quality.yml", source, "application/yaml")
            }
          >
            <DownloadIcon />
            Download workflow
          </Button>
        )}
        {failure && <p role="alert">{failure}</p>}
      </div>
      <p className="text-muted-foreground">
        Save in <code>.github/workflows/</code>. Have an operator approve PRs
        with updates and the schedule. Require the workflow in branch
        protection. Check drift in Actions. The runner needs Python 3, datasets
        5.2.0 and a clean checkout of materialized files
        {files.some((path) => path.endsWith(".parquet"))
          ? " with PyArrow installed"
          : ""}
        .
      </p>
    </div>
  );
}
