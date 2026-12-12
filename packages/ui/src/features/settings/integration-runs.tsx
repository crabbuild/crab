import { useState } from "react";
import { Failure } from "@/components/discussion/failure";
import { useSubmission } from "@/components/discussion/hooks";
import { useMutation } from "@/components/discussion/mutations";
import { Link } from "@/components/navigation/link";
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
import { endpoint, useRequest, type Repository } from "@/lib/api";
import { providerName } from "@/lib/integrations";
import { repoHref } from "@/lib/repository-route";
import type { Connection } from "./integrations";

type Run = {
  id: string;
  updated_at_ms: number;
  oid: string;
  build: number | string | null;
  attempt: number;
  status: string;
  conclusion: string | null;
  details_url: string | null;
  can_retry?: boolean;
};

const updatedAt = new Intl.DateTimeFormat(undefined, {
  dateStyle: "medium",
  timeStyle: "medium",
});

export function IntegrationRuns({
  repo,
  connection,
  csrf,
}: {
  repo: Repository;
  connection: Connection;
  csrf: string;
}) {
  const [open, setOpen] = useState(false);
  const provider = providerName(connection.provider);
  const label = "Recent runs";
  const path = endpoint(
    repo,
    `settings/integrations/${encodeURIComponent(connection.id)}/runs`,
  );
  const request = useRequest<Run[]>(open ? path : null, repo.id);
  const mutation = useMutation(csrf, repo);
  const receipt = useSubmission();

  async function rerun(item: Run) {
    const path = endpoint(
      repo,
      `settings/integrations/${connection.id}/runs/${item.id}/retry`,
    );
    const accepted = await mutation.run<{ queued: boolean }>(path, "POST", {
      request_id: receipt({ id: item.id }),
    });
    if (accepted?.queued) request.retry();
  }

  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogTrigger asChild>
        <Button
          size="sm"
          variant="outline"
          aria-label={`${label} for ${connection.name}`}
        >
          {label}
        </Button>
      </DialogTrigger>
      <DialogContent className="max-h-[calc(100dvh-2rem)] overflow-y-auto sm:max-w-xl">
        <DialogHeader className="pr-6">
          <DialogTitle>{label}</DialogTitle>
          <DialogDescription>
            The latest {provider} runs for {connection.name}.
          </DialogDescription>
        </DialogHeader>
        {!request.error && (
          <Button
            size="sm"
            variant="outline"
            className="w-fit"
            disabled={request.loading}
            onClick={request.retry}
          >
            Refresh runs
          </Button>
        )}
        <Failure message={mutation.error} />
        <Result state={request} timingLabel={label}>
          {(items) =>
            items.length ? (
              <ul className="divide-y rounded-md border">
                {items.map((item) => (
                  <li key={item.id} className="grid gap-2 p-3">
                    <div className="flex flex-wrap items-baseline justify-between gap-x-3 gap-y-1">
                      <strong className="min-w-0 break-words">
                        {item.build === null
                          ? "Dispatch pending"
                          : `Run ${typeof item.build === "number" ? "#" : ""}${item.build}`}{" "}
                        · Attempt {item.attempt}
                      </strong>
                      <time
                        className="text-xs text-muted-foreground"
                        dateTime={new Date(item.updated_at_ms).toISOString()}
                      >
                        {updatedAt.format(item.updated_at_ms)}
                      </time>
                    </div>
                    <p className="text-xs capitalize text-muted-foreground">
                      {(item.conclusion ?? item.status).replaceAll("_", " ")}
                    </p>
                    <dl className="grid grid-cols-[auto_1fr] gap-x-2 gap-y-1 text-xs">
                      <dt>Commit</dt>
                      <dd className="min-w-0">
                        <Link
                          href={repoHref(repo, {
                            view: "commit",
                            rev: item.oid,
                            repository_id: repo.id,
                          })}
                          className="break-all font-mono underline"
                        >
                          {item.oid}
                        </Link>
                      </dd>
                      <dt>Dispatch ID</dt>
                      <dd className="break-all font-mono">{item.id}</dd>
                    </dl>
                    {item.can_retry && !repo.archived && (
                      <Button
                        size="sm"
                        variant="outline"
                        className="w-fit"
                        disabled={mutation.pending}
                        onClick={() => void rerun(item)}
                      >
                        Rerun check
                      </Button>
                    )}
                    {item.details_url && (
                      <a href={item.details_url} className="w-fit underline">
                        Open {provider} run
                      </a>
                    )}
                  </li>
                ))}
              </ul>
            ) : (
              <p className="text-muted-foreground">No runs yet.</p>
            )
          }
        </Result>
      </DialogContent>
    </Dialog>
  );
}
