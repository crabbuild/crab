import { useState } from "react";
import { AlertCircleIcon, RotateCwIcon, StarIcon } from "lucide-react";
import { Button } from "@/components/ui/button";
import { useMutation } from "@/components/discussion/mutations";
import { endpoint, useRequest, type Repository } from "@/lib/api";

interface Stars {
  count: number;
  starred: boolean;
  version: number;
}

export function RepositoryStar({
  repo,
  csrf,
  signedIn,
}: {
  repo: Repository;
  csrf: string;
  signedIn: boolean;
}) {
  const path = endpoint(repo, "star");
  const stars = useRequest<Stars>(path, repo.id);
  const mutation = useMutation(csrf, repo);
  const [saved, setSaved] = useState<Stars>();
  const current = saved ?? stars.data;
  const error = mutation.error ?? stars.error;
  return (
    <>
      <Button
        variant="outline"
        size="sm"
        aria-label={current?.starred ? "Unstar repository" : "Star repository"}
        aria-pressed={current?.starred ?? false}
        aria-busy={mutation.pending || stars.loading}
        title={signedIn ? undefined : "Sign in to star this repository"}
        disabled={
          !signedIn ||
          !current ||
          stars.loading ||
          mutation.pending ||
          mutation.conflict
        }
        onClick={async () => {
          if (!current) return;
          const updated = await mutation.run<Stars>(path, "PUT", {
            starred: !current.starred,
            version: current.version,
          });
          if (updated) setSaved(updated);
        }}
      >
        <StarIcon
          data-icon="inline-start"
          fill={current?.starred ? "currentColor" : "none"}
        />
        {current?.starred ? "Starred" : "Star"}
        {current && <span className="tabular-nums">{current.count}</span>}
      </Button>
      {error && (
        <div className="order-last flex basis-full justify-end">
          <div className="inline-flex max-w-full flex-wrap items-center justify-end gap-x-2.5 gap-y-1.5 rounded-md border border-destructive-border bg-destructive-muted/70 px-2.5 py-1.5 text-xs text-destructive-muted-foreground">
            <span className="inline-flex min-w-0 items-center gap-1.5">
              <AlertCircleIcon
                className="size-3.5 shrink-0 text-destructive"
                aria-hidden="true"
              />
              <p role="alert" className="m-0 leading-snug text-pretty">
                {error}
              </p>
            </span>
            {(stars.error || mutation.conflict) && (
              <Button
                variant="outline"
                size="xs"
                className="bg-background/80 hover:bg-background"
                onClick={() => {
                  setSaved(undefined);
                  mutation.reset();
                  stars.retry();
                }}
              >
                <RotateCwIcon data-icon="inline-start" aria-hidden="true" />
                Reload stars
              </Button>
            )}
          </div>
        </div>
      )}
    </>
  );
}
