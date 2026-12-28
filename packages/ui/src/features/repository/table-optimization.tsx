import { useState } from "react";
import { FilesIcon } from "lucide-react";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { endpoint, useRequest } from "@/lib/api";
import type { IcebergOptimization } from "@/lib/contracts";
import { formatBytes } from "@/lib/format";
import type { TableSource } from "./table-rows";

const labels = [
  "Under 1 MiB",
  "1 to <8 MiB",
  "8 to <32 MiB",
  "32 to <128 MiB",
  "128 MiB or more",
];

export function FileAnalysis({
  repo,
  commit,
  namespace,
  table,
  snapshot,
  current,
}: Omit<TableSource, "csrf">) {
  const [open, setOpen] = useState(false);
  const state = useRequest<IcebergOptimization | null>(
    open
      ? endpoint(repo, "tables/optimization", {
          rev: commit,
          namespace,
          table,
          snapshot,
        })
      : null,
    repo.id,
  );
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogTrigger asChild>
        <Button size="sm" variant="outline">
          <FilesIcon />
          Analyze files
        </Button>
      </DialogTrigger>
      <DialogContent className="max-h-[92dvh] grid-cols-1 overflow-auto sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>File distribution</DialogTitle>
          <DialogDescription className="wrap-anywhere">
            {namespace}.{table} · {commit.slice(0, 8)} · Snapshot{" "}
            {snapshot ?? current}
          </DialogDescription>
        </DialogHeader>
        <Result state={state} timingLabel="File sizes">
          {(report) =>
            report ? (
              <Distribution
                report={report}
                historical={!!snapshot && snapshot !== current}
              />
            ) : (
              <p className="text-sm">
                No estimate available. Analysis supports up to 4,096 live files
                in compatible unpartitioned Iceberg v2 Parquet tables within the
                manifest limits.
              </p>
            )
          }
        </Result>
      </DialogContent>
    </Dialog>
  );
}

function Distribution({
  report,
  historical,
}: {
  report: IcebergOptimization;
  historical: boolean;
}) {
  const { buckets, inputs, outputs, rewrite_bytes } = report;
  const total = buckets.reduce((sum, n) => sum + n, 0);
  const [scans, setScans] = useState("30");
  const [price, setPrice] = useState("");
  const saved = (inputs - outputs) * Number(scans);
  const amount = (saved * Number(price)) / 1000;
  return (
    <div className="space-y-4 text-sm">
      <div className="space-y-3">
        <h3 className="mt-0 mb-2 font-semibold">
          {total.toLocaleString()} data {total === 1 ? "file" : "files"}
        </h3>
        <dl className="space-y-2 text-xs tabular-nums">
          {buckets.map((count, index) => (
            <div key={index} className="flex items-center gap-2">
              <dt className="w-24">{labels[index]}</dt>
              <dd className="flex flex-1 items-center gap-2">
                <div className="h-2 flex-1 overflow-hidden rounded-full bg-muted">
                  <div
                    className="h-full rounded-full bg-info"
                    style={{
                      width: (100 * count) / Math.max(1, ...buckets) + "%",
                    }}
                  />
                </div>
                <span className="w-10 text-right">
                  {count.toLocaleString()}
                </span>
              </dd>
            </div>
          ))}
        </dl>
      </div>
      <section className="space-y-2 rounded-lg border border-info/25 bg-info/5 p-3">
        <h3 className="mt-0 mb-2 font-semibold">
          {historical
            ? "Historical snapshot"
            : inputs
              ? "Consider compaction"
              : "No packable file groups"}
        </h3>
        <p>
          {historical ? (
            "Open the current snapshot to estimate compaction."
          ) : inputs ? (
            <>
              {inputs} files → {outputs} in one pass ·{" "}
              {formatBytes(rewrite_bytes)} of input. Review automatic compaction
              in Table maintenance.
            </>
          ) : (
            "The current planner found no compatible size groups for a rewrite."
          )}
        </p>
      </section>
      {inputs > 0 && (
        <div className="space-y-3">
          <div className="grid grid-cols-2 items-end gap-3">
            <Label className="grid gap-2 text-xs">
              Full scans / month
              <Input
                type="number"
                min={0}
                value={scans}
                onChange={(e) => setScans(e.target.value)}
              />
            </Label>
            <Label className="grid gap-2 text-xs">
              USD / 1,000 GETs
              <Input
                type="number"
                min={0}
                step="any"
                value={price}
                placeholder="Optional"
                onChange={(e) => setPrice(e.target.value)}
              />
            </Label>
          </div>
          <p aria-live="polite" className="font-medium tabular-nums">
            {scans &&
            Number.isSafeInteger(saved) &&
            Number.isSafeInteger(Number(scans)) &&
            saved >= 0 &&
            Number(price) >= 0 &&
            Number.isFinite(amount) ? (
              <>
                {saved.toLocaleString()} fewer file opens / month
                {price &&
                  " · " +
                    amount.toLocaleString("en-US", {
                      style: "currency",
                      currency: "USD",
                      maximumFractionDigits: 6,
                    }) +
                    " saved"}
              </>
            ) : (
              "Enter a whole scan count and a non-negative rate."
            )}
          </p>
          <p className="text-xs leading-5 text-muted-foreground">
            Estimate assumes one GET per file and compatible Parquet encodings.
            Excludes rewrite cost, range reads and storage. Older snapshots can
            retain original files.
          </p>
        </div>
      )}
    </div>
  );
}
