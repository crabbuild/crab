import { useState } from "react";
import { useMutation } from "@/components/discussion/mutations";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { endpoint, useRequest, type Refs, type Repository } from "@/lib/api";
import type { IcebergMaintenanceView, IcebergRetention } from "@/lib/contracts";

export function TableMaintenance({
  repo,
  csrf,
  refs,
}: {
  repo: Repository;
  csrf: string;
  refs: Refs;
}) {
  const [open, setOpen] = useState(false);
  const path = endpoint(repo, "tables/maintenance");
  const state = useRequest<IcebergMaintenanceView>(
    open ? path : null,
    repo.id,
    undefined,
    {
      interval: (status) => {
        if (status.running_since_ms !== null) return 10_000;
        if (status.due_ms === null) return null;
        return Math.max(10_000, status.due_ms - Date.now());
      },
    },
  );
  const mutation = useMutation(csrf, repo);
  const [minimum, setMinimum] = useState<string>();
  const [hours, setHours] = useState<string>();
  const [branch, setBranch] = useState<string>();
  const [compact, setCompact] = useState<boolean>();
  const [expire, setExpire] = useState<boolean>();
  const branches = refs.refs.filter((ref) =>
    ref.name.startsWith("refs/heads/"),
  );

  async function configure(
    retention: IcebergRetention | null,
    reference: string | null = null,
    compact = false,
  ) {
    const updated = await mutation.run<IcebergMaintenanceView>(path, "PUT", {
      retention,
      reference,
      compact,
    });
    if (updated) {
      state.retry();
      setMinimum(undefined);
      setHours(undefined);
      setBranch(undefined);
      setCompact(undefined);
      setExpire(undefined);
    }
  }

  return (
    <details
      className="space-y-3 rounded-md border p-3 text-sm"
      onToggle={(e) => setOpen(e.currentTarget.open)}
    >
      <summary className="cursor-pointer font-medium">
        Table maintenance
      </summary>

      <div className="flex flex-wrap items-center justify-between gap-3">
        <h2 className="font-medium">Schedule</h2>
        <Button variant="outline" size="sm" onClick={state.retry}>
          Refresh
        </Button>
      </div>
      <Result state={state} timingLabel="Table maintenance">
        {(status) => (
          <div className="space-y-3 text-sm">
            <p role="status">
              {status.running_since_ms !== null
                ? `Running since ${new Date(status.running_since_ms).toLocaleString()}`
                : status.due_ms === null
                  ? "Scheduled maintenance is off."
                  : status.due_ms <= Date.now()
                    ? "Maintenance is due."
                    : `Next run ${new Date(status.due_ms).toLocaleString()}`}
            </p>
            {repo.can_admin && !repo.archived ? (
              <form
                onSubmit={(event) => {
                  event.preventDefault();
                  void configure(
                    (expire ?? Boolean(status.retention))
                      ? {
                          min_snapshots: Number(
                            minimum ?? status.retention?.min_snapshots ?? 1,
                          ),
                          max_snapshot_age_hours: Number(
                            hours ??
                              status.retention?.max_snapshot_age_hours ??
                              120,
                          ),
                        }
                      : null,
                    (expire ?? Boolean(status.retention)) ||
                      (compact ?? status.compact)
                      ? (branch ?? status.reference) || null
                      : null,
                    compact ?? status.compact,
                  );
                }}
                className="space-y-2"
              >
                <p className="text-muted-foreground">
                  Runs daily on the selected branch and follows its protection
                  rules. Older Git revisions keep their table files.
                </p>
                <div className="flex flex-wrap gap-x-5 gap-y-2">
                  <label className="flex items-center gap-2">
                    <input
                      type="checkbox"
                      checked={expire ?? Boolean(status.retention)}
                      onChange={(event) =>
                        setExpire(event.currentTarget.checked)
                      }
                    />
                    Expire snapshots
                  </label>
                  <label className="flex items-center gap-2">
                    <input
                      type="checkbox"
                      checked={compact ?? status.compact}
                      onChange={(event) =>
                        setCompact(event.currentTarget.checked)
                      }
                    />
                    Compact small Parquet files
                  </label>
                </div>
                <div className="flex flex-wrap items-end gap-3">
                  <label className="space-y-1">
                    <span className="block">Branch</span>
                    <select
                      className="h-9 max-w-64 rounded-md border bg-background px-2"
                      value={branch ?? status.reference ?? ""}
                      onChange={(event) => setBranch(event.currentTarget.value)}
                    >
                      <option value="">Repository default</option>
                      {status.reference &&
                        !branches.some(
                          (ref) => ref.name === status.reference,
                        ) && (
                          <option value={status.reference}>
                            {status.reference.replace(/^refs\/heads\//, "")}{" "}
                            (unavailable)
                          </option>
                        )}
                      {branches.map((ref) => (
                        <option key={ref.name} value={ref.name}>
                          {ref.name.replace(/^refs\/heads\//, "")}
                        </option>
                      ))}
                    </select>
                  </label>
                  {(expire ?? Boolean(status.retention)) && (
                    <>
                      <label className="space-y-1">
                        <span>Minimum snapshots</span>
                        <Input
                          type="number"
                          min={1}
                          max={10000}
                          step={1}
                          required
                          value={
                            minimum ?? status.retention?.min_snapshots ?? 1
                          }
                          onChange={(event) =>
                            setMinimum(event.currentTarget.value)
                          }
                        />
                      </label>
                      <label className="space-y-1">
                        <span>Maximum snapshot age in hours</span>
                        <Input
                          type="number"
                          min={1}
                          max={87600}
                          step={1}
                          required
                          value={
                            hours ??
                            status.retention?.max_snapshot_age_hours ??
                            120
                          }
                          onChange={(event) =>
                            setHours(event.currentTarget.value)
                          }
                        />
                      </label>
                    </>
                  )}
                  <Button type="submit" disabled={mutation.pending} size="sm">
                    Save schedule
                  </Button>
                  {(status.retention || status.compact) && (
                    <Button
                      type="button"
                      variant="outline"
                      size="sm"
                      disabled={mutation.pending}
                      onClick={() => void configure(null)}
                    >
                      Turn off
                    </Button>
                  )}
                </div>
                {mutation.error && (
                  <p role="alert" className="text-destructive">
                    {mutation.error}
                  </p>
                )}
              </form>
            ) : status.retention || status.compact ? (
              <p>
                On{" "}
                {status.reference?.replace(/^refs\/heads\//, "") ??
                  "the default branch"}
                {status.retention &&
                  `, retains at least ${status.retention.min_snapshots} snapshots and all snapshots newer than ${status.retention.max_snapshot_age_hours} hours`}
                {status.compact && ", compacts eligible small Parquet files"}.
              </p>
            ) : null}
            <div>
              <h3 className="mb-1 font-medium">Recent runs</h3>
              {status.history.length ? (
                <ul className="divide-y">
                  {status.history.map((run) => (
                    <li
                      key={run.id}
                      className="grid gap-1 py-2 sm:grid-cols-[minmax(10rem,1fr)_2fr]"
                    >
                      <span>
                        {new Date(run.finished_ms).toLocaleString()} ·{" "}
                        {run.reference.replace(/^refs\/heads\//, "")}
                      </span>
                      <span className="min-w-0 break-words">
                        <strong>
                          {run.error !== null ? "Failed" : "Completed"}
                        </strong>{" "}
                        {run.error ??
                          [
                            run.expired_snapshots !== null &&
                              `${run.expired_snapshots} snapshots expired`,
                            run.compacted_files !== null &&
                              `${run.compacted_files} input files compacted`,
                          ]
                            .filter(Boolean)
                            .join(" · ")}
                      </span>
                    </li>
                  ))}
                </ul>
              ) : (
                <p className="text-muted-foreground">No completed runs.</p>
              )}
            </div>
          </div>
        )}
      </Result>
    </details>
  );
}
