import { useEffect, useState } from "react";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import {
  endpoint,
  request,
  RequestFailure,
  useRequest,
  type Repository,
} from "@/lib/api";

interface Stream {
  lines: string[];
  bytes: number;
}
interface LogPage {
  expired?: boolean;
  cursor: number;
  complete: boolean;
  eof: boolean;
  next: number;
  step: {
    index: number;
    part: number;
    stdout: Stream;
    stderr: Stream;
    exit: number | null;
    partial: boolean;
  } | null;
}

// Before the first flush, 404 means no output yet. Return a value so
// repeated misses use the same visibility-aware polling as an empty page.
async function firstPage(...args: Parameters<typeof request<LogPage>>) {
  const start = performance.now();
  try {
    return await request<LogPage>(...args);
  } catch (error) {
    if (!(error instanceof RequestFailure) || error.status !== 404) throw error;
    return {
      data: null,
      timing: {
        url: args[0],
        roundtrip: performance.now() - start,
        server: null,
      },
    };
  }
}

export function Logs({
  repo,
  id,
  job,
  attempt,
  live,
}: {
  repo: Repository;
  id: string;
  job: string;
  attempt: number;
  live: boolean;
}) {
  const [{ cursor, previous }, seek] = useState<{
    cursor: number;
    previous?: LogPage;
  }>({ cursor: 0 });
  const log = useRequest<LogPage | null>(
    endpoint(repo, `actions/runs/${id}/jobs/${encodeURIComponent(job)}/logs`, {
      cursor: String(cursor),
      attempt: String(attempt),
    }),
    repo.id,
    cursor === 0 ? firstPage : undefined,
    {
      revision: live ? "active" : "retired",
      interval: (page) =>
        live && !page?.complete && !page?.expired && !page?.step ? 3000 : null,
    },
  );
  const current = log.data;
  useEffect(() => {
    if (!previous) return;
    if (log.error || current?.expired || (current?.eof && current.step)) {
      seek({ cursor });
    } else if (current?.step && !document.hidden) {
      seek({ cursor: current.next, previous: current });
    }
  }, [cursor, previous, current, log.error]);

  // Keep only the last populated page while waiting for its successor.
  // A refusal or expiry must replace the previous output immediately.
  const waiting =
    previous && (log.loading || (current?.step === null && !current.expired));
  const visible = waiting ? { ...log, data: previous, loading: false } : log;
  return (
    <Result state={visible}>
      {(page) =>
        !page ? (
          <p className="text-sm" role="status">
            {live
              ? "Waiting for the first log page…"
              : "No log was recorded for this job."}
          </p>
        ) : page.expired ? (
          <p>These logs have expired.</p>
        ) : (
          <>
            {page.step ? (
              <div className="grid min-w-0 gap-2">
                <h3 aria-live="polite" className="text-sm font-medium">
                  Step {page.step.index + 1} · Part {page.step.part + 1}
                  {page.step.exit != null && ` · Exit ${page.step.exit}`}
                </h3>
                <pre className="max-h-96 overflow-auto rounded-md bg-muted p-4 font-mono text-xs">
                  {[
                    ...page.step.stdout.lines,
                    ...page.step.stderr.lines.map((line) => "stderr  " + line),
                  ].join("\n") || "No output"}
                </pre>
              </div>
            ) : (
              <p role="status">
                {live ? "Waiting for output…" : "End of available output."}
              </p>
            )}
            {!live && current && !current.complete && (
              <p className="text-sm text-muted-foreground" role="status">
                The job stopped before all output was collected.
              </p>
            )}
            <div className="flex flex-wrap items-center gap-3 text-xs">
              <Button
                size="sm"
                variant="outline"
                disabled={!page.cursor}
                onClick={() => seek({ cursor: page.cursor - 1 })}
              >
                Previous
              </Button>
              Page {page.cursor + 1}
              <Button
                size="sm"
                variant="outline"
                disabled={!!previous || page.eof || !page.step}
                onClick={() => seek({ cursor: page.next })}
              >
                Next
              </Button>
              {live && !page.eof && page.step && (
                <Button
                  size="sm"
                  variant="outline"
                  onClick={() =>
                    seek(
                      previous
                        ? { cursor: page.cursor }
                        : { cursor: page.next, previous: page },
                    )
                  }
                >
                  {previous ? "Pause" : "Follow output"}
                </Button>
              )}
            </div>
          </>
        )
      }
    </Result>
  );
}
