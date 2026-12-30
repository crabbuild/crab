import {
  ActivityIcon,
  ArrowDownToLineIcon,
  ArrowRightIcon,
  CalendarClockIcon,
  CircleAlertIcon,
  DatabaseIcon,
  HardDriveIcon,
  LayersIcon,
  RefreshCwIcon,
  ShieldCheckIcon,
  WorkflowIcon,
} from "lucide-react";
import { useState, type ReactNode } from "react";
import { Result } from "@/components/request/result";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import { Label } from "@/components/ui/label";
import { Progress } from "@/components/ui/progress";
import { Tabs, TabsList, TabsTrigger, TabsContent } from "@/components/ui/tabs";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import type { IcebergOperations } from "@/lib/contracts";
import { formatBytes, formatCount } from "@/lib/format";
import { readTableMetadata } from "./table-read";
import { RunHistory } from "./tables-maintenance";

type Props = { repo: Repository; showQuality: () => void };

function time(ms: number) {
  return (
    <time dateTime={new Date(ms).toISOString()}>
      {new Date(ms).toLocaleString(undefined, {
        dateStyle: "medium",
        timeStyle: "short",
      })}
    </time>
  );
}

export function TableOperations({ repo, showQuality }: Props) {
  const [open, setOpen] = useState(false);
  const [watch, setWatch] = useState(true);
  const state = useRequest<IcebergOperations>(
    open ? endpoint(repo, "tables/operations") : null,
    repo.id,
    readTableMetadata<IcebergOperations>,
    { revision: repo.id, interval: watch ? () => 15_000 : undefined },
  );
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogTrigger asChild>
        <Button
          variant="outline"
          title="Table operations"
          aria-label="Table operations"
        >
          <WorkflowIcon />
          <span className="max-sm:hidden">Operations</span>
        </Button>
      </DialogTrigger>
      <DialogContent className="max-h-[92dvh] grid-cols-1 gap-3 overflow-auto wrap-anywhere sm:max-w-3xl sm:gap-4 sm:p-6">
        <DialogHeader className="gap-1">
          <DialogTitle className="flex items-center gap-2 pr-6">
            <WorkflowIcon className="size-5 text-info" /> Table operations
          </DialogTitle>
          <DialogDescription className="m-0">
            Live activity across all branches of {repo.name}.
          </DialogDescription>
        </DialogHeader>
        <Result state={state} timingLabel="Table operations">
          {(data) => (
            <Tabs
              defaultValue="activity"
              className="min-w-0 gap-3 text-sm sm:gap-4"
            >
              <TabsList aria-label="Table operations" className="w-full">
                <TabsTrigger value="activity">Activity</TabsTrigger>
                <TabsTrigger value="storage">Storage</TabsTrigger>
                <TabsTrigger value="runs">Runs</TabsTrigger>
              </TabsList>
              {state.refreshFailed && (
                <div
                  role="status"
                  className="flex items-start gap-2 rounded-lg border bg-muted p-3"
                >
                  <CircleAlertIcon className="mt-0.5 size-4 shrink-0" />
                  Refresh failed. Showing the last successful update.
                </div>
              )}
              <TabsContent value="activity">
                <Activity
                  data={data}
                  showQuality={() => {
                    setOpen(false);
                    showQuality();
                  }}
                />
              </TabsContent>
              <TabsContent value="storage">
                <Storage data={data} />
              </TabsContent>
              <TabsContent value="runs" className="space-y-3">
                <RunHistory runs={data.maintenance.history} />
              </TabsContent>
              <div className="flex flex-wrap items-center justify-between gap-2 border-t pt-3 text-xs text-muted-foreground">
                <span>Updated {time(data.observed_ms)}</span>
                <div className="flex items-center justify-between gap-3 max-sm:w-full">
                  <Label className="flex items-center gap-2 text-xs font-normal">
                    <Checkbox
                      checked={watch}
                      onCheckedChange={(v) => setWatch(v === true)}
                    />
                    Refresh every 15s
                  </Label>
                  <Button size="sm" variant="outline" onClick={state.retry}>
                    <RefreshCwIcon /> Refresh
                  </Button>
                </div>
              </div>
            </Tabs>
          )}
        </Result>
      </DialogContent>
    </Dialog>
  );
}

function Metric({
  icon: Icon,
  label,
  count,
}: {
  icon: typeof ActivityIcon;
  label: string;
  count: number;
}) {
  return (
    <div className="flex flex-col justify-between gap-1 rounded-lg border p-3">
      <dt className="flex items-center gap-1.5 text-xs text-muted-foreground">
        <Icon className="size-4 shrink-0 text-info" />
        {label}
      </dt>
      <dd className="m-0 text-xl font-semibold tabular-nums">
        {count.toLocaleString()}
      </dd>
    </div>
  );
}

function Row({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="flex flex-wrap items-center justify-between gap-x-4 gap-y-1 py-2">
      <dt className="text-muted-foreground">{label}</dt>
      <dd className="m-0 font-medium tabular-nums">{children}</dd>
    </div>
  );
}

function Activity({
  data,
  showQuality,
}: {
  data: IcebergOperations;
  showQuality: () => void;
}) {
  const { maintenance, awaiting_recovery: recovery } = data;
  const enabled = maintenance.compact || maintenance.retention;
  const latest = maintenance.history[0];
  return (
    <div className="grid min-w-0 grid-cols-1 gap-3 sm:gap-4">
      <dl className="m-0 grid grid-cols-2 gap-2 sm:grid-cols-4">
        <Metric
          icon={ArrowDownToLineIcon}
          label="Append grants"
          count={data.append_turns}
        />
        <Metric
          icon={DatabaseIcon}
          label="Running queries"
          count={data.running_queries}
        />
        <Metric
          icon={LayersIcon}
          label="Queued queries"
          count={data.queued_queries}
        />
        <Metric
          icon={RefreshCwIcon}
          label="Awaiting recovery"
          count={recovery}
        />
      </dl>
      {(recovery > 0 || maintenance.recovering) && (
        <div
          role="status"
          className="flex items-start gap-2 rounded-lg bg-info/10 p-3 text-info-foreground"
        >
          <ActivityIcon className="mt-0.5 size-4 shrink-0" />
          <div>
            {maintenance.recovering && (
              <div>Resuming interrupted maintenance.</div>
            )}
            {recovery > 0 && (
              <div>
                {recovery.toLocaleString()}{" "}
                {recovery === 1 ? "query" : "queries"} waiting to resume at the
                original commit.
              </div>
            )}
          </div>
        </div>
      )}
      <section className="rounded-lg border px-4 py-3">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <h3 className="m-0 flex items-center gap-2 text-sm font-semibold">
            <CalendarClockIcon className="size-4" /> Maintenance
          </h3>
          <Badge
            variant={
              maintenance.running_since_ms !== null ? "info" : "secondary"
            }
          >
            {maintenance.recovering
              ? "Recovering"
              : maintenance.running_since_ms !== null
                ? "Running"
                : enabled
                  ? "Scheduled"
                  : "Off"}
          </Badge>
        </div>
        <dl className="mt-2 mb-0 divide-y">
          {enabled && (
            <Row label="Branch">
              {maintenance.reference?.replace(/^refs\/heads\//, "") ??
                "Repository default"}
            </Row>
          )}
          <Row label="Pending compactions">{data.pending_compactions}</Row>
          {maintenance.running_since_ms !== null ? (
            <Row label="Started">{time(maintenance.running_since_ms)}</Row>
          ) : (
            maintenance.due_ms !== null && (
              <Row label="Next run">{time(maintenance.due_ms)}</Row>
            )
          )}
        </dl>
        {latest?.error && (
          <p className="mt-2 mb-0 flex gap-2 text-destructive">
            <CircleAlertIcon className="mt-0.5 size-4 shrink-0" />
            Last run failed. {latest.error}
          </p>
        )}
      </section>
      <section className="flex flex-wrap items-center justify-between gap-3 rounded-lg border px-4 py-3">
        <div className="space-y-1">
          <h3 className="m-0 flex items-center gap-2 text-sm font-semibold">
            <ShieldCheckIcon className="size-4" /> Data quality
            {data.failing > 0 && (
              <Badge variant="destructive">{data.failing} failing</Badge>
            )}
          </h3>
          <div className="text-muted-foreground">
            {data.monitors
              ? `${data.monitors - data.unchecked - data.failing} passed · ${data.unchecked} pending · ${data.monitors} scheduled`
              : "No scheduled checks"}
          </div>
        </div>
        <Button size="sm" variant="outline" onClick={showQuality}>
          View checks <ArrowRightIcon />
        </Button>
      </section>
    </div>
  );
}

function Storage({ data }: { data: IcebergOperations }) {
  const { maintenance: status } = data;
  const measured = status.history.flatMap((run) =>
    run.rewrite ? [run.rewrite] : [],
  );
  const before = measured.reduce((total, item) => total + item.input_bytes, 0);
  const after = measured.reduce((total, item) => total + item.output_bytes, 0);
  return (
    <div className="grid min-w-0 grid-cols-1 gap-3 sm:gap-4">
      <section className="flex flex-col gap-2.5 rounded-lg border p-4">
        <h3 className="m-0 flex items-center gap-2 text-sm font-semibold">
          <HardDriveIcon className="size-4" /> Query result capacity
        </h3>
        <Progress
          value={data.reserved_bytes}
          max={data.result_limit}
          aria-label="Reserved query result capacity"
          className="h-2 [&_[data-slot=progress-indicator]]:bg-info"
        />
        <div className="tabular-nums">
          {formatBytes(data.reserved_bytes)} of {formatBytes(data.result_limit)}{" "}
          reserved
        </div>
        <div className="text-xs text-muted-foreground">
          Includes unfinished uploads and results awaiting deletion.
        </div>
      </section>
      <section className="rounded-lg border px-4 py-3">
        <h3 className="m-0 text-sm font-semibold">Compaction</h3>
        {measured.length ? (
          <dl className="m-0 divide-y">
            <Row label={formatCount(measured.length, "measured rewrite")}>
              {formatBytes(before)} → {formatBytes(after)}
            </Row>
            <Row
              label={
                after > before
                  ? "Increase across rewrites"
                  : "Reduction across rewrites"
              }
            >
              {formatBytes(Math.abs(before - after))}
            </Row>
          </dl>
        ) : (
          <p className="my-2">No measured rewrites in recent runs.</p>
        )}
        <div className="text-xs leading-5 text-muted-foreground">
          These totals count each rewrite. Earlier Git commits, tags and
          snapshots can keep the original files in storage.
        </div>
      </section>
      <section className="rounded-lg border px-4 py-3">
        <h3 className="m-0 text-sm font-semibold">Retention and cleanup</h3>
        <div className="mt-2 text-xs leading-5 text-muted-foreground">
          {status.retention
            ? `Keep at least ${formatCount(status.retention.min_snapshots, "snapshot")} and all snapshots from the past ${formatCount(status.retention.max_snapshot_age_hours, "hour")}. Named references can extend retention.`
            : "Scheduled snapshot expiration is off."}
        </div>
        <dl className="m-0 divide-y">
          <Row label="Retired retry records">
            {data.retired_requests.toLocaleString()}
          </Row>
          <Row label="Last cleanup">
            {status.last_cleanup_ms === null
              ? "No cleanup recorded"
              : time(status.last_cleanup_ms)}
          </Row>
          <Row label="Next cleanup">
            {status.cleanup_due_ms === null
              ? "None pending"
              : status.cleanup_due_ms <= data.observed_ms
                ? "Due now"
                : time(status.cleanup_due_ms)}
          </Row>
        </dl>
      </section>
    </div>
  );
}
