import { useId, useState } from "react";
import {
  CalendarClockIcon,
  ShieldCheckIcon,
  CheckCircle2Icon,
  CircleAlertIcon,
  Clock3Icon,
  GitBranchIcon,
  RefreshCwIcon,
  Settings2Icon,
} from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Disclosure } from "@/components/ui/collapsible";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import { Field, FieldLabel, FieldSet } from "@/components/ui/field";
import { FieldSelect } from "@/components/ui/field-select";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { useMutation } from "@/components/discussion/mutations";
import { Result } from "@/components/request/result";
import { CopyButton } from "@/features/packages/copy-button";
import { endpoint, useRequest, type Refs, type Repository } from "@/lib/api";
import type {
  IcebergMaintenanceView,
  IcebergMaintenanceResult,
} from "@/lib/contracts";
import { formatBytes, formatCount } from "@/lib/format";

type Props = { repo: Repository; csrf: string; refs: Refs };
function branchName(reference: string | null) {
  return reference?.replace(/^refs\/heads\//, "") ?? "Repository default";
}
function policy(status: IcebergMaintenanceView) {
  return JSON.stringify([
    status.reference,
    status.compact,
    status.retention?.min_snapshots,
    status.retention?.max_snapshot_age_hours,
  ]);
}

export function TableMaintenance(props: Props) {
  const { repo, refs } = props;
  const [open, setOpen] = useState(false);
  const state = useRequest<IcebergMaintenanceView>(
    open ? endpoint(repo, "tables/maintenance") : null,
    repo.id,
    undefined,
    {
      interval: (status) => {
        if (status.running_since_ms !== null) return 10_000;
        const next = Math.min(
          status.due_ms ?? Infinity,
          status.cleanup_due_ms ?? Infinity,
        );
        return Number.isFinite(next)
          ? Math.max(10_000, next - Date.now())
          : null;
      },
    },
  );
  return (
    <Disclosure
      className="min-w-0 rounded-lg border text-sm"
      onOpenChange={setOpen}
      summaryClassName="w-full gap-2 p-3 font-medium"
      summary={
        <>
          <CalendarClockIcon className="size-4 text-muted-foreground" />
          Table maintenance
        </>
      }
    >
      <Result state={state} timingLabel="Table maintenance">
        {(status) => {
          const enabled = !!status.retention || status.compact;
          const running = status.running_since_ms !== null;
          const due = status.due_ms !== null && status.due_ms <= Date.now();
          return (
            <div className="min-w-0 space-y-4 px-3 pb-3">
              <section
                aria-label="Schedule"
                className="space-y-3 rounded-lg bg-muted/60 p-3 sm:p-4"
              >
                <div className="flex flex-wrap items-center gap-2">
                  <Badge
                    variant={
                      running
                        ? "info"
                        : due
                          ? "warning"
                          : enabled
                            ? "success"
                            : "secondary"
                    }
                  >
                    {running
                      ? status.recovering
                        ? "Recovering"
                        : "Running"
                      : due
                        ? "Due"
                        : enabled
                          ? "Daily"
                          : "Off"}
                  </Badge>
                  <span role="status" className="mr-auto font-medium">
                    {status.running_since_ms !== null
                      ? `Running since ${new Date(status.running_since_ms).toLocaleString()}`
                      : status.due_ms === null
                        ? "Scheduled maintenance is off."
                        : due
                          ? "Maintenance is due."
                          : `Next run ${new Date(status.due_ms).toLocaleString()}`}
                  </span>
                  <div className="flex items-center gap-2">
                    <Button
                      variant="outline"
                      size="icon"
                      aria-label="Refresh maintenance"
                      title="Refresh maintenance"
                      onClick={state.retry}
                    >
                      <RefreshCwIcon />
                    </Button>
                    {repo.can_admin && !repo.archived && (
                      <Schedule
                        {...props}
                        status={status}
                        refresh={state.retry}
                      />
                    )}
                  </div>
                </div>
                {enabled && (
                  <div className="flex flex-wrap items-center gap-x-5 gap-y-2 border-t pt-3 text-xs text-muted-foreground">
                    <span className="flex min-w-0 items-center gap-1.5 font-medium text-foreground">
                      <GitBranchIcon className="size-3.5 shrink-0" />
                      {branchName(status.reference ?? refs.head?.name ?? null)}
                      {!status.reference && refs.head && " (default)"}
                    </span>
                    {status.compact && <span>Compact small Parquet files</span>}
                    {status.retention && (
                      <span>
                        Keep at least{" "}
                        {formatCount(
                          status.retention.min_snapshots,
                          "snapshot",
                        )}{" "}
                        and all snapshots from the last{" "}
                        {formatCount(
                          status.retention.max_snapshot_age_hours,
                          "hour",
                        )}
                      </span>
                    )}
                  </div>
                )}
                {running && (
                  <p className="text-xs text-muted-foreground">
                    {enabled
                      ? "The active run keeps its original settings."
                      : "Future runs are off. The active run will finish."}
                  </p>
                )}
              </section>
              <section
                aria-label="Write recovery"
                className="space-y-2 rounded-lg border p-3 sm:p-4"
              >
                <div className="flex flex-wrap items-center gap-2">
                  <ShieldCheckIcon className="size-4 text-muted-foreground" />
                  <h3 className="m-0 text-sm font-semibold">Write recovery</h3>
                  <Badge variant="secondary">30 min replay window</Badge>
                </div>
                {status.recovering && (
                  <p role="status" className="text-sm">
                    Resuming interrupted maintenance with the original job ID.
                    No action needed.
                  </p>
                )}
                <p className="text-xs text-muted-foreground">
                  Retry an unconfirmed write with its original request ID and
                  unchanged content. Cleanup removes expired replay files and
                  keeps table data intact.
                </p>
                <dl className="grid gap-2 border-t pt-2 text-xs sm:grid-cols-2">
                  <div>
                    <dt className="text-muted-foreground">
                      Last cleanup batch
                    </dt>
                    <dd className="mt-1 font-medium">
                      {status.last_cleanup_ms
                        ? new Date(status.last_cleanup_ms).toLocaleString()
                        : "No completed batches"}
                    </dd>
                  </div>
                  <div>
                    <dt className="text-muted-foreground">Next cleanup</dt>
                    <dd className="mt-1 font-medium">
                      {status.cleanup_due_ms
                        ? status.cleanup_due_ms <= Date.now()
                          ? "Pending cleanup"
                          : new Date(status.cleanup_due_ms).toLocaleString()
                        : "Queue empty"}
                    </dd>
                  </div>
                </dl>
              </section>
              <RunHistory runs={status.history} />
            </div>
          );
        }}
      </Result>
    </Disclosure>
  );
}

export function RunHistory({ runs }: { runs: IcebergMaintenanceResult[] }) {
  const [failed, setFailed] = useState(false);
  const failures = runs.filter((run) => run.error !== null);
  const shown = failed ? failures : runs;
  return (
    <section aria-label="Recent runs">
      <div className="mb-2 flex flex-wrap items-center justify-between gap-2">
        <h3 className="m-0 flex items-center gap-2 text-sm font-semibold">
          Recent runs <Badge variant="secondary">{runs.length}</Badge>
        </h3>
        {(!!failures.length || failed) && (
          <Button
            variant={failed ? "secondary" : "ghost"}
            size="sm"
            aria-pressed={failed}
            onClick={() => setFailed(!failed)}
          >
            <CircleAlertIcon />
            Failed ({failures.length})
          </Button>
        )}
      </div>
      {shown.length ? (
        <ul className="divide-y rounded-lg border">
          {shown.map((run) => {
            const seconds = Math.max(
              0,
              Math.round((run.finished_ms - run.started_ms) / 1000),
            );
            const duration =
              seconds >= 60
                ? `${Math.floor(seconds / 60)}m ${seconds % 60}s`
                : `${seconds}s`;
            return (
              <li
                key={run.id}
                className="grid grid-cols-[minmax(0,1fr)_auto] items-center gap-x-2 gap-y-1 px-3 py-2.5 sm:grid-cols-[7rem_minmax(0,1fr)_auto_auto]"
              >
                {run.error !== null ? (
                  <Badge variant="destructive">
                    <CircleAlertIcon />
                    Failed
                  </Badge>
                ) : (
                  <Badge variant="success">
                    <CheckCircle2Icon />
                    Completed
                  </Badge>
                )}
                <div className="col-span-full min-w-0 space-y-1 sm:col-span-1">
                  <div className="font-medium">{branchName(run.reference)}</div>
                  <p
                    className={
                      run.error !== null
                        ? "m-0 text-destructive"
                        : "m-0 text-muted-foreground"
                    }
                  >
                    {run.error ??
                      [
                        run.expired_snapshots !== null &&
                          formatCount(run.expired_snapshots, "snapshot") +
                            " expired",
                        run.compacted_files !== null &&
                          formatCount(run.compacted_files, "input file") +
                            " compacted",
                      ]
                        .filter(Boolean)
                        .join(" · ")}
                  </p>
                  {run.rewrite && (
                    <p className="m-0 text-xs text-muted-foreground">
                      {formatBytes(run.rewrite.input_bytes)} →{" "}
                      {formatBytes(run.rewrite.output_bytes)} in{" "}
                      {formatCount(run.rewrite.outputs, "new file")}
                      <span className="block break-all">
                        Snapshot {run.rewrite.snapshot}
                      </span>
                    </p>
                  )}
                </div>
                <div className="col-span-full flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-muted-foreground sm:col-span-1">
                  <time dateTime={new Date(run.finished_ms).toISOString()}>
                    {new Date(run.finished_ms).toLocaleString()}
                  </time>
                  <span className="flex items-center gap-1 tabular-nums">
                    <Clock3Icon className="size-3.5" />
                    {duration}
                  </span>
                </div>
                <CopyButton
                  className="max-sm:col-start-2 max-sm:row-start-1"
                  label="Copy run ID"
                  size="icon-sm"
                  variant="ghost"
                  value={run.id}
                />
              </li>
            );
          })}
        </ul>
      ) : (
        <p className="rounded-lg border border-dashed p-4 text-center text-muted-foreground">
          {failed ? "No failed runs." : "No completed runs."}
        </p>
      )}
    </section>
  );
}

function Schedule({
  status,
  refresh,
  repo,
  refs,
  csrf,
}: Props & { status: IcebergMaintenanceView; refresh: () => void }) {
  const [draft, setDraft] = useState<string>();
  const mutation = useMutation(csrf, repo);
  const branches = refs.refs.filter((ref) =>
    ref.name.startsWith("refs/heads/"),
  );
  const changed = draft && draft !== policy(status);
  const branchId = useId();
  const [branch, setBranch] = useState("");
  const [compact, setCompact] = useState(false);
  const [expire, setExpire] = useState(false);
  const [minimum, setMinimum] = useState("");
  const [hours, setHours] = useState("");
  const enabled = compact || expire;
  const previous = status.compact || !!status.retention;
  const missing = branch && !branches.some((ref) => ref.name === branch);
  const next = {
    reference: enabled && branch ? branch : null,
    compact,
    retention: expire
      ? {
          min_snapshots: Number(minimum),
          max_snapshot_age_hours: Number(hours),
        }
      : null,
  };
  function edit() {
    mutation.reset();
    setDraft(policy(status));
    setBranch(status.reference ?? "");
    setCompact(status.compact);
    setExpire(!!status.retention);
    setMinimum(String(status.retention?.min_snapshots ?? 1));
    setHours(String(status.retention?.max_snapshot_age_hours ?? 120));
  }
  async function save() {
    if (changed || mutation.pending) return;
    const result = await mutation.run<IcebergMaintenanceView>(
      endpoint(repo, "tables/maintenance"),
      "PUT",
      next,
    );
    if (result) {
      setDraft(undefined);
      refresh();
    }
  }
  return (
    <Dialog
      open={!!draft}
      onOpenChange={(visible) => {
        if (!mutation.pending) {
          if (visible) edit();
          else setDraft(undefined);
        }
      }}
    >
      <DialogTrigger asChild>
        <Button variant="outline">
          <Settings2Icon />
          {previous ? "Edit schedule" : "Set schedule"}
        </Button>
      </DialogTrigger>
      <DialogContent
        showCloseButton={!mutation.pending}
        className="max-h-[92dvh] grid-cols-1 gap-4 overflow-auto sm:max-w-lg sm:p-6"
      >
        <DialogHeader>
          <DialogTitle className="pr-6 text-lg font-semibold">
            Maintenance schedule
          </DialogTitle>
          <DialogDescription className="m-0">
            Runs daily on one branch. Changes take effect immediately unless a
            run is active.
          </DialogDescription>
        </DialogHeader>
        <form
          className="min-w-0 space-y-4"
          onSubmit={(e) => {
            e.preventDefault();
            void save();
          }}
        >
          <FieldSet disabled={mutation.pending} className="min-w-0">
            <Field className="gap-1.5">
              <FieldLabel htmlFor={branchId}>Branch</FieldLabel>
              <FieldSelect
                id={branchId}
                disabled={mutation.pending}
                value={branch}
                onValueChange={setBranch}
                options={[
                  {
                    value: "",
                    label:
                      "Repository default" +
                      (refs.head ? " · " + branchName(refs.head.name) : ""),
                  },
                  ...(missing
                    ? [
                        {
                          value: branch,
                          label: branchName(branch) + " (unavailable)",
                        },
                      ]
                    : []),
                  ...branches.map((ref) => ({
                    value: ref.name,
                    label: branchName(ref.name),
                  })),
                ]}
              />
            </Field>
            <div className="divide-y rounded-lg border">
              <Label className="flex cursor-pointer items-start gap-3 p-3">
                <Checkbox
                  className="mt-0.5"
                  checked={compact}
                  onCheckedChange={(v) => setCompact(v === true)}
                />
                <span>
                  <span className="block font-medium">
                    Compact small Parquet files
                  </span>
                  <span className="mt-1 block text-xs leading-5 text-muted-foreground">
                    Combine eligible files to reduce the number of files read
                    per query.
                  </span>
                </span>
              </Label>
              <Label className="flex cursor-pointer items-start gap-3 p-3">
                <Checkbox
                  className="mt-0.5"
                  checked={expire}
                  onCheckedChange={(v) => setExpire(v === true)}
                />
                <span>
                  <span className="block font-medium">Expire snapshots</span>
                  <span className="mt-1 block text-xs leading-5 text-muted-foreground">
                    Remove old snapshots from the branch. Older Git revisions
                    keep their table files.
                  </span>
                </span>
              </Label>
              {expire && (
                <div className="grid grid-cols-2 gap-3 bg-muted/40 p-3">
                  <Label className="min-w-0 flex-col items-start justify-between gap-1 text-xs leading-4">
                    Minimum snapshots
                    <Input
                      type="number"
                      min={1}
                      max={10000}
                      required
                      value={minimum}
                      onChange={(e) => setMinimum(e.currentTarget.value)}
                    />
                  </Label>
                  <Label className="min-w-0 flex-col items-start justify-between gap-1 text-xs leading-4">
                    Maximum age (hours)
                    <Input
                      type="number"
                      min={1}
                      max={87600}
                      required
                      value={hours}
                      onChange={(e) => setHours(e.currentTarget.value)}
                    />
                  </Label>
                </div>
              )}
            </div>
            <p
              role="status"
              className="text-xs leading-5 wrap-anywhere text-muted-foreground"
            >
              {enabled ? (
                <>
                  Applies to eligible tables on{" "}
                  <strong className="text-foreground">
                    {branchName(branch || refs.head?.name || null)}
                  </strong>
                  . Branch protection rules apply. Limit of 256 tables and 256
                  namespaces.
                </>
              ) : previous ? (
                "This turns off future runs. Any active run will finish."
              ) : (
                "Choose at least one maintenance task."
              )}
            </p>
            {changed && (
              <p role="alert" className="text-destructive">
                The saved schedule changed. Close and reopen to review the
                latest settings.
              </p>
            )}
            {missing && enabled && (
              <p role="alert" className="text-destructive">
                Choose an available branch.
              </p>
            )}
            {mutation.error && (
              <p role="alert" className="text-destructive">
                {mutation.error}
              </p>
            )}
            <div className="sticky bottom-0 flex flex-wrap justify-end gap-2 bg-popover pt-2">
              <Button variant="outline" onClick={() => setDraft(undefined)}>
                Cancel
              </Button>
              <Button
                type="submit"
                disabled={
                  !!changed || !!(enabled && missing) || (!enabled && !previous)
                }
                variant={!enabled && previous ? "destructive" : "default"}
              >
                {mutation.pending
                  ? "Saving…"
                  : !enabled && previous
                    ? "Turn off schedule"
                    : "Save schedule"}
              </Button>
            </div>
          </FieldSet>
        </form>
      </DialogContent>
    </Dialog>
  );
}
