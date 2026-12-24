import { RelativeTime } from "@/components/discussion/time";
import { Link } from "@/components/navigation/link";
import { Disclosure } from "@/components/ui/collapsible";
import { encodePath, endpoint, useRequest, type Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
import { events } from "./filters";

interface Skip {
  id: string;
  trigger: string;
  path: string;
  reference: string;
  commit: string;
  pull: number | null;
  skipped_ms: number;
  reason: string;
  remediation: string;
  source: { path: string; line: number } | null;
}

/** Explains recent events that the approved workflow started no run for. */
export function Skipped({
  repo,
  workflow,
}: {
  repo: Repository;
  workflow?: string;
}) {
  const { data } = useRequest<{ events: Skip[] }>(
    endpoint(repo, "actions/skipped"),
    repo.id,
  );
  // The run list stays useful without these reasons, so a failed read hides
  // them instead of covering the page.
  const skips = (data?.events ?? []).filter(
    (skip) => !workflow || skip.path === workflow,
  );
  if (!skips.length) return null;
  return (
    <Disclosure
      className="rounded-lg border px-3 py-2.5 text-sm"
      summaryClassName="font-medium"
      summary={
        skips.length === 1
          ? "1 recent event started no run"
          : `${skips.length} recent events started no run`
      }
    >
      <ul
        aria-label="Events without a run"
        className="mt-2.5 max-h-96 divide-y overflow-y-auto border-t"
      >
        {skips.map((skip) => (
          <li key={skip.id + skip.path} className="grid min-w-0 gap-1 py-2.5">
            <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1 text-xs text-muted-foreground">
              <span>{events.get(skip.trigger) ?? skip.trigger}</span>
              {skip.pull ? (
                <Link
                  href={repoHref(repo, {
                    view: "pulls",
                    pull: String(skip.pull),
                  })}
                >
                  #{skip.pull}
                </Link>
              ) : (
                <span className="font-mono wrap-anywhere">
                  {skip.reference.replace(/^refs\/heads\//, "")}
                </span>
              )}
              <Link
                className="font-mono"
                title={skip.commit}
                href={repoHref(repo, { view: "commit", rev: skip.commit })}
              >
                {skip.commit.slice(0, 8)}
              </Link>
              <RelativeTime value={skip.skipped_ms} />
            </div>
            <p className="m-0 wrap-anywhere">
              {skip.path.split("/").at(-1)}: {skip.reason}.{" "}
              <span className="text-muted-foreground">{skip.remediation}</span>
            </p>
            {skip.source && (
              <Link
                className="w-fit font-mono text-xs wrap-anywhere"
                href={
                  repoHref(repo, {
                    // Pull requests run the definition of their base branch.
                    rev: skip.pull ? skip.reference : skip.commit,
                    path: encodePath(skip.source.path),
                    kind: "Blob",
                  }) +
                  "#L" +
                  skip.source.line
                }
              >
                {skip.source.path}:{skip.source.line}
              </Link>
            )}
          </li>
        ))}
      </ul>
    </Disclosure>
  );
}
