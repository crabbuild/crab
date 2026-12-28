import { useDuplicates, Contract } from "./quality-checks";
import type { Repository } from "@/lib/api";
import { useState } from "react";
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
  data,
  repo,
  columnHref,
}: {
  data: Ready;
  repo: Repository;
  columnHref: (index: number) => string;
}) {
  const [limit, setLimit] = useState("0");
  const scan = useDuplicates(repo, data);
  const report = qualityReport(data, repo.id, Number(limit), scan.uniqueness);
  const issues = report.fields
    .filter((f) => f.findings.length)
    .sort((a, b) => b.missing - a.missing);
  function download() {
    const a = document.createElement("a");
    a.href = URL.createObjectURL(
      new Blob([JSON.stringify(report, null, 2) + "\n"], {
        type: "application/json",
      }),
    );
    a.download =
      ["quality", data.config, data.split, short(data.commit)].join("-") +
      ".json";
    a.click();
    window.setTimeout(() => URL.revokeObjectURL(a.href), 60000);
  }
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
            onClick={download}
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
