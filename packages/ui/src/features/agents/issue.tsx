import { Button } from "@/components/ui/button";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import type { AgentIssue } from "@/lib/contracts";

// Only the server can apply the tool's whole-issue disclosure check. Never
// substitute the ordinary issue page or accept title/body text from the URL.
export function useSelectedIssue(
  repo: Repository,
  number: number | null | undefined,
  version: number | null | undefined,
  composing: boolean,
) {
  const valid = [number, version].every(
    (n) => n && Number.isSafeInteger(n) && n > 0,
  );
  const { data, loading, status, retry } = useRequest<AgentIssue | null>(
    valid
      ? endpoint(repo, "agents/issues/" + number, { version: String(version) })
      : null,
    repo.id,
    undefined,
    { interval: () => null },
  );
  const issue =
    data && data.number === number && data.version === version ? data : null;
  const blocked = valid && !issue;
  const preview = !valid ? null : issue ? (
    <details
      open={composing}
      className="min-w-0 rounded-lg border px-3 py-2 text-sm"
    >
      <summary className="cursor-pointer font-medium">
        Issue text the model can read
      </summary>
      <section
        aria-label="Selected issue"
        tabIndex={0}
        className="mt-2 grid max-h-[22dvh] gap-1 overflow-auto overscroll-contain [overflow-wrap:anywhere]"
      >
        <strong>
          <bdi>{issue.title}</bdi>
        </strong>
        <p className="whitespace-pre-wrap">
          <bdi>{issue.body}</bdi>
        </p>
        <p className="text-xs text-muted-foreground">
          {issue.truncated
            ? "Only this excerpt is available. "
            : "Full issue body shown. "}
          Comments and attachments are excluded.
        </p>
      </section>
    </details>
  ) : loading ? (
    <p role="status" className="text-sm">
      Checking the selected issue…
    </p>
  ) : (
    <div role="alert" className="text-sm">
      {data === null ? (
        "Crab withheld this issue because its title or body may contain credentials."
      ) : status === 409 ? (
        "The issue changed. Reopen it to start with the current version."
      ) : (
        <>
          Could not verify this issue version.{" "}
          <Button size="sm" variant="outline" onClick={retry}>
            Retry
          </Button>
        </>
      )}
    </div>
  );
  return { valid, preview, blocked, retry };
}
