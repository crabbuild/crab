import { useMutation } from "@/components/discussion/mutations";
import { Badge } from "@/components/ui/badge";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { short } from "@/lib/format";
import { Button } from "@/components/ui/button";
import { Progress } from "@/components/ui/progress";
import { endpoint, type Repository } from "@/lib/api";
import type {
  DatasetJob,
  DatasetJobRequest,
  DatasetJobState,
} from "@/lib/contracts";
import { PlayIcon, SyncIcon, XIcon } from "@primer/octicons-react";
import { useRef } from "react";

export type PendingPreparation = { state: "pending"; job?: DatasetJob | null };

export function matchingJob(
  job: DatasetJob | null | undefined,
  rev: string,
  config: string,
  split: string,
) {
  return job?.commit === rev && job.config === config && job.split === split
    ? job
    : undefined;
}

export function PreparationBadge({ state }: { state: DatasetJobState }) {
  const variant = {
    queued: "secondary",
    running: "info",
    retrying: "warning",
    cancelled: "outline",
    failed: "destructive",
    ready: "success",
  } as const;
  return (
    <Badge variant={variant[state]} className="capitalize">
      {state}
    </Badge>
  );
}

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
  const current = matchingJob(job, rev, config, split);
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
  const failed = current?.state === "failed";
  const cancelled = current?.state === "cancelled";
  const retry = failed || cancelled;
  const delay = preparationPoll({ state: "pending", job: current });
  const title = failed
    ? "Preparation failed"
    : cancelled
      ? "Preparation cancelled"
      : running
        ? profile
          ? "Preparing this split profile"
          : "Preparing rows for this split"
        : "This revision has no published index yet";
  const guidance =
    current?.state === "queued"
      ? "Waiting for a preparation worker."
      : current?.state === "retrying"
        ? "Crab will retry automatically from the last saved checkpoint."
        : running
          ? "This view will open automatically when preparation finishes."
          : !canWrite
            ? repo.public_read_only
              ? "Sign in with repository write access to prepare this split."
              : "A repository writer can prepare this split."
            : retry
              ? "Retry at this commit to reuse verified checkpoints."
              : "Prepare this split to browse its indexed data.";

  if (job && !current)
    return (
      <Alert variant="destructive">
        <AlertDescription>
          Preparation status belongs to another split or revision.
        </AlertDescription>
        <Button size="sm" variant="outline" onClick={onRetry}>
          Check status
        </Button>
      </Alert>
    );

  return (
    <section
      aria-label="Split preparation"
      className="min-w-0 space-y-3 rounded-lg border p-4"
    >
      <div role="status" className="space-y-2">
        <div className="flex flex-wrap items-center gap-2">
          <p className="font-medium">{title}</p>
          {current && <PreparationBadge state={current.state} />}
        </div>
        <div className="flex flex-wrap items-center gap-x-2 gap-y-1 text-xs text-muted-foreground">
          <span className="font-medium break-all">
            {config} / {split}
          </span>
          <span className="font-mono" title={rev}>
            {short(rev)}
          </span>
          {current && current.attempt > 0 && (
            <span>Attempt {current.attempt}</span>
          )}
        </div>
        {progress && progress.total_shards > 0 && (
          <>
            <p className="flex justify-between gap-2 text-sm tabular-nums">
              <span>
                {progress.completed_shards.toLocaleString()} of{" "}
                {progress.total_shards.toLocaleString()} shards verified
              </span>
              <span>
                {Math.floor(
                  (progress.completed_shards * 100) / progress.total_shards,
                )}
                %
              </span>
            </p>
            <Progress
              aria-label="Verified dataset shards"
              value={progress.completed_shards}
              max={progress.total_shards}
            />
          </>
        )}
        {(failed || current?.message) && (
          <Alert variant={failed ? "destructive" : "default"}>
            <AlertDescription className="break-words">
              {current?.message && <p>{current.message}</p>}
              {failed && (
                <p>
                  Check the column types and shard paths at this commit. For
                  large Parquet files use a version-2 inventory with scalar
                  columns. Commit corrections on a branch.
                </p>
              )}
            </AlertDescription>
          </Alert>
        )}
        <p className="break-words text-sm text-muted-foreground">{guidance}</p>
      </div>
      {mutation.error && (
        <Alert variant="destructive">
          <AlertDescription className="break-words">
            {mutation.error}
          </AlertDescription>
        </Alert>
      )}
      <div className="flex flex-wrap gap-2">
        {canWrite && current?.state !== "ready" && (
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
        {delay !== null && (
          <span className="self-center text-xs text-muted-foreground">
            Checks every {delay / 1000}s while visible
          </span>
        )}
      </div>
    </section>
  );
}
