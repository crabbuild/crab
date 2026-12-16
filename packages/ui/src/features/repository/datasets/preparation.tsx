import { useMutation } from "@/components/discussion/mutations";
import { Button } from "@/components/ui/button";
import { Progress } from "@/components/ui/progress";
import { endpoint, type Repository } from "@/lib/api";
import type { DatasetJob, DatasetJobRequest } from "@/lib/contracts";
import { PlayIcon, SyncIcon, XIcon } from "@primer/octicons-react";
import { useRef } from "react";

export type PendingPreparation = { state: "pending"; job?: DatasetJob | null };

const active = (job: DatasetJob) =>
  job.state === "queued" || job.state === "running" || job.state === "retrying";

export function preparationPoll(data: PendingPreparation) {
  if (data.job && !active(data.job)) return null;
  return Math.max(2000, Math.min(10000, data.job?.retry_after_ms ?? 5000));
}

export function IndexPreparing({
  repo,
  rev,
  config,
  split,
  csrf,
  job,
  onRetry,
  profile = false,
}: {
  repo: Repository;
  rev: string;
  config: string;
  split: string;
  csrf: string;
  job?: DatasetJob | null;
  onRetry: () => void;
  profile?: boolean;
}) {
  const mutation = useMutation(csrf, repo);
  const intent = useRef<{ key: string; request_id: string } | null>(null);
  const current =
    job?.commit === rev && job.config === config && job.split === split
      ? job
      : undefined;
  const running = current && active(current) ? current : undefined;
  const canWrite = repo.access === "write" && !repo.archived;
  const action = running ? "cancel" : "prepare";

  async function submit() {
    const key = JSON.stringify([
      repo.id,
      rev,
      config,
      split,
      action,
      current?.id,
    ]);
    const request_id =
      intent.current?.key === key
        ? intent.current.request_id
        : crypto.randomUUID();
    intent.current = { key, request_id };
    const request: DatasetJobRequest = {
      operation: "prepare",
      rev,
      config,
      split,
      request_id,
    };
    const result = await mutation.run<DatasetJob>(
      endpoint(
        repo,
        running ? `datasets/jobs/${running.id}/cancel` : "datasets/jobs",
      ),
      "POST",
      running ? { request_id } : request,
    );
    if (result) {
      intent.current = null;
      onRetry();
    }
  }

  const progress = current?.progress;
  return (
    <div className="min-w-0 space-y-3 rounded-lg border p-4">
      <div role="status" className="space-y-1">
        <p className="font-medium">
          {current?.state === "cancelled"
            ? "Preparation cancelled"
            : current?.state === "failed"
              ? "Preparation failed"
              : running
                ? profile
                  ? "Preparing this split profile"
                  : "Preparing rows for this split"
                : "This revision has no published index yet"}
        </p>
        <p className="break-words text-sm text-muted-foreground">
          {current?.message ??
            (current?.state === "retrying"
              ? "Crab will retry from the last saved checkpoint."
              : current?.state === "queued"
                ? "Waiting for a preparation worker."
                : running
                  ? "The split will be available once preparation finishes."
                  : repo.public_read_only
                    ? "Sign in with repository write access to prepare this split."
                    : canWrite
                      ? "Prepare this split to browse its indexed data."
                      : "A repository writer can prepare this split.")}
        </p>
        {current?.state === "failed" && (
          <p className="text-sm">
            Check the column types and shard paths at this commit. For large
            Parquet files use a version-2 inventory with scalar columns. Commit
            corrections on a branch, or retry here after a temporary storage
            error.
          </p>
        )}
        {progress && (
          <p className="text-sm tabular-nums text-muted-foreground">
            {progress.completed_shards.toLocaleString()} of{" "}
            {progress.total_shards.toLocaleString()} shards verified
          </p>
        )}
      </div>
      {progress && (
        <Progress
          aria-label="Verified dataset shards"
          value={progress.completed_shards}
          max={progress.total_shards}
        />
      )}
      {mutation.error && (
        <p className="break-words text-sm text-destructive" role="alert">
          {mutation.error}
        </p>
      )}
      <div className="flex flex-wrap gap-2">
        {canWrite && (
          <Button
            size="sm"
            variant={running ? "outline" : "default"}
            disabled={mutation.pending}
            onClick={() => void submit()}
          >
            {running ? <XIcon /> : <PlayIcon />}
            {running
              ? "Cancel preparation"
              : current
                ? "Retry preparation"
                : "Prepare split"}
          </Button>
        )}
        <Button
          size="sm"
          variant="outline"
          onClick={onRetry}
          disabled={mutation.pending}
        >
          <SyncIcon /> Check status
        </Button>
      </div>
    </div>
  );
}
