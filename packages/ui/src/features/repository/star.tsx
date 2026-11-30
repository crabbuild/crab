import { useState } from "react";
import { StarIcon } from "lucide-react";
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
    <div className="flex flex-col items-end gap-1">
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
        <div className="flex max-w-64 flex-col items-end gap-1 text-xs">
          <p role="alert" className="m-0 text-destructive">
            {error}
          </p>
          {(stars.error || mutation.conflict) && (
            <Button
              variant="outline"
              size="xs"
              onClick={() => {
                setSaved(undefined);
                mutation.reset();
                stars.retry();
              }}
            >
              Reload stars
            </Button>
          )}
        </div>
      )}
    </div>
  );
}
