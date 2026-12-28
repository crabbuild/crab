import { ChartColumnIcon, ChevronRightIcon } from "lucide-react";
import { Link } from "@/components/navigation/link";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import { Tabs, TabsList, TabsTrigger, TabsContent } from "@/components/ui/tabs";
import type { IcebergSnapshot } from "@/lib/contracts";
import { formatBytes } from "@/lib/format";

const metrics = [
  ["total-files-size", "File size"],
  ["total-data-files", "Data files"],
  ["total-delete-files", "Delete files"],
] as const;

type Props = {
  snapshots: IcebergSnapshot[];
  snapshotLink: (id: string) => string;
};

export function StorageTrends({ snapshots, snapshotLink }: Props) {
  const first = metrics.find(([key]) =>
    snapshots.some((s) => s.totals[key] !== undefined),
  );
  if (!first) return null;
  return (
    <Dialog>
      <DialogTrigger asChild>
        <Button size="sm" variant="outline">
          <ChartColumnIcon />
          Storage trends
        </Button>
      </DialogTrigger>
      <DialogContent className="max-h-[92dvh] grid-cols-1 gap-4 overflow-auto sm:max-w-2xl sm:p-6">
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2 pr-6 text-lg font-semibold">
            <ChartColumnIcon className="size-5 text-info" />
            Storage trends
          </DialogTitle>
          <DialogDescription className="m-0">
            Reported totals for the snapshots on this page, newest first. Select
            a snapshot to inspect it.
          </DialogDescription>
        </DialogHeader>
        <Tabs defaultValue={first[0]} className="min-w-0 gap-3">
          <TabsList aria-label="Storage metric" className="w-full">
            {metrics.map(([key, label]) => (
              <TabsTrigger value={key} key={key} className="max-sm:text-xs">
                {label}
              </TabsTrigger>
            ))}
          </TabsList>
          {metrics.map(([key, label]) => (
            <TabsContent key={key} value={key}>
              <Trend
                snapshots={snapshots}
                snapshotLink={snapshotLink}
                metric={key}
                label={label}
              />
            </TabsContent>
          ))}
        </Tabs>
        <div className="text-xs leading-5 text-muted-foreground">
          Changes reflect snapshot totals. Retained snapshots can share files,
          so a decrease does not measure reclaimed storage.
        </div>
      </DialogContent>
    </Dialog>
  );
}

function Trend({
  snapshots,
  snapshotLink,
  metric,
  label,
}: Props & { metric: string; label: string }) {
  // Keep missing reports distinct from a genuine zero, including at the two endpoints.
  const values = snapshots.map(({ totals }) =>
    totals[metric] === undefined ? undefined : BigInt(totals[metric]),
  );
  const peak = values.reduce<bigint>(
    (high, n) => (n !== undefined && n > high ? n : high),
    0n,
  );
  if (!values.some((n) => n !== undefined))
    return (
      <div className="rounded-lg border border-dashed p-5 text-center text-muted-foreground">
        No {label.toLowerCase()} reported on this page.
      </div>
    );
  const newest = values[0],
    oldest = values.at(-1);
  const change =
    values.length > 1 && newest !== undefined && oldest !== undefined
      ? newest - oldest
      : undefined;
  function display(n?: bigint) {
    if (n === undefined) return "—";
    if (metric !== "total-files-size") return n.toLocaleString();
    return (n < 0n ? "−" : "") + formatBytes(Math.abs(Number(n)));
  }
  return (
    <div className="space-y-3">
      <dl className="m-0 grid grid-cols-2 gap-3 rounded-lg bg-muted/60 p-3">
        {[
          ["Newest on page", display(newest)],
          [
            "Change from oldest",
            (change !== undefined && change > 0n ? "+" : "") + display(change),
          ],
        ].map(([title, value]) => (
          <div key={title}>
            <dt className="text-xs text-muted-foreground">{title}</dt>
            <dd className="mt-1 text-lg font-semibold tabular-nums wrap-anywhere">
              {value}
            </dd>
          </div>
        ))}
      </dl>
      <ul
        aria-label={label + " by snapshot"}
        className="max-h-[40dvh] divide-y overflow-auto rounded-lg border"
      >
        {snapshots.map((s, i) => {
          const value = values[i];
          return (
            <li key={s.id}>
              <Link
                href={snapshotLink(s.id)}
                title={"Snapshot " + s.id}
                className="grid grid-cols-[1fr_auto_auto] items-center gap-x-3 gap-y-2 p-3 text-foreground hover:bg-muted sm:grid-cols-[11rem_1fr_7rem_auto]"
              >
                <span className="min-w-0">
                  <span className="block font-medium capitalize">
                    {s.operation}
                  </span>
                  <time
                    dateTime={new Date(s.timestamp_ms).toISOString()}
                    className="block text-xs text-muted-foreground"
                  >
                    {new Date(s.timestamp_ms).toLocaleString()}
                  </time>
                </span>
                <span
                  aria-hidden="true"
                  className="h-2 overflow-hidden rounded-full bg-muted-foreground/15 max-sm:col-span-full max-sm:row-start-2"
                >
                  {value !== undefined && value > 0n && (
                    <span
                      className="block h-full min-w-px rounded-full bg-info"
                      style={{
                        width: Number((value * 10000n) / peak) / 100 + "%",
                      }}
                    />
                  )}
                </span>
                <span
                  className="text-right font-medium tabular-nums wrap-anywhere"
                  title={value?.toString()}
                >
                  {display(value)}
                </span>
                <ChevronRightIcon className="size-4 text-muted-foreground" />
              </Link>
            </li>
          );
        })}
      </ul>
    </div>
  );
}
