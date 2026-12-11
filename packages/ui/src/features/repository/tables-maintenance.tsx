import { useState } from "react";
import { useMutation } from "@/components/discussion/mutations";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import type { IcebergMaintenanceView, IcebergRetention } from "@/lib/contracts";

export function TableMaintenance({
  repo,
  csrf,
}: {
  repo: Repository;
  csrf: string;
}) {
  const path = endpoint(repo, "tables/maintenance");
  const state = useRequest<IcebergMaintenanceView>(path, repo.id);
  const mutation = useMutation(csrf, repo);
  const [minimum, setMinimum] = useState<string>();
  const [hours, setHours] = useState<string>();

  async function configure(retention: IcebergRetention | null) {
    const updated = await mutation.run<IcebergMaintenanceView>(path, "PUT", {
      retention,
    });
    if (updated) {
      state.retry();
      setMinimum(undefined);
      setHours(undefined);
    }
  }

  return (
    <section className="space-y-3 rounded-md border px-4 py-3">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <h2 className="font-medium">Snapshot maintenance</h2>
        <Button variant="outline" size="sm" onClick={state.retry}>
          Refresh
        </Button>
      </div>
      <Result state={state} timingLabel="Snapshot maintenance">
        {(status) => (
          <div className="space-y-3 text-sm">
            <p>
              {status.running_since_ms !== null
                ? `Running since ${new Date(status.running_since_ms).toLocaleString()}`
                : status.retention && status.due_ms !== null
                  ? `Next run ${new Date(status.due_ms).toLocaleString()}`
                  : "Scheduled expiration is off."}
            </p>
            {repo.can_admin && !repo.archived ? (
              <form
                onSubmit={(event) => {
                  event.preventDefault();
                  void configure({
                    min_snapshots: Number(
                      minimum ?? status.retention?.min_snapshots ?? 1,
                    ),
                    max_snapshot_age_hours: Number(
                      hours ?? status.retention?.max_snapshot_age_hours ?? 120,
                    ),
                  });
                }}
                className="space-y-2"
              >
                <p className="text-muted-foreground">
                  Runs daily on the default branch. Older Git revisions keep
                  their table files.
                </p>
                <div className="flex flex-wrap items-end gap-3">
                  <label className="space-y-1">
                    <span>Minimum snapshots</span>
                    <Input
                      type="number"
                      min={1}
                      max={10000}
                      step={1}
                      required
                      value={minimum ?? status.retention?.min_snapshots ?? 1}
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
                        hours ?? status.retention?.max_snapshot_age_hours ?? 120
                      }
                      onChange={(event) => setHours(event.currentTarget.value)}
                    />
                  </label>
                  <Button type="submit" disabled={mutation.pending} size="sm">
                    Save schedule
                  </Button>
                  {status.retention && (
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
            ) : status.retention ? (
              <p>
                Retains at least {status.retention.min_snapshots} snapshots and
                all snapshots newer than{" "}
                {status.retention.max_snapshot_age_hours} hours.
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
                      <span>
                        {run.error ??
                          `${run.expired_snapshots} snapshots expired`}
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
    </section>
  );
}
