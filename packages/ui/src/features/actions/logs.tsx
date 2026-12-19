import { useEffect, useState } from "react";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import { endpoint, useRequest, type Repository } from "@/lib/api";

interface Stream {
  lines: string[];
  bytes: number;
}
interface LogPage {
  expired?: boolean;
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

export function Logs({
  repo,
  id,
  job,
  live,
}: {
  repo: Repository;
  id: string;
  job: string;
  live: boolean;
}) {
  const [cursor, setCursor] = useState(0);
  const log = useRequest<LogPage>(
    endpoint(repo, `actions/runs/${id}/jobs/${encodeURIComponent(job)}/logs`, {
      cursor: String(cursor),
    }),
    repo.id,
    undefined,
    {
      // Recheck an empty page once when the final claim disappears.
      revision: live ? "active" : "retired",
      interval: (page) =>
        live && !page.complete && !page.expired && !page.step ? 3000 : null,
    },
  );
  // The first durable page does not exist until a step or stream flushes.
  const missing = log.status === 404;
  const retry = log.retry;
  useEffect(() => {
    if (!missing || !live) return;
    const timer = setTimeout(() => {
      if (!document.hidden) retry();
    }, 3000);
    const resume = () => {
      if (!document.hidden) retry();
    };
    document.addEventListener("visibilitychange", resume);
    return () => {
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", resume);
    };
  }, [missing, live, retry]);
  if (missing)
    return (
      <p className="text-sm" role="status">
        {live
          ? "Waiting for the first log page…"
          : "No log was recorded for this job."}
      </p>
    );
  return (
    <Result state={log}>
      {(page) =>
        page.expired ? (
          <p>These logs have expired.</p>
        ) : (
          <>
            {page.step ? (
              <div className="grid min-w-0 gap-2">
                <h3 className="text-sm font-medium">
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
            <div className="flex items-center gap-3 text-xs">
              <Button
                size="sm"
                variant="outline"
                disabled={!cursor}
                onClick={() => setCursor(cursor - 1)}
              >
                Previous
              </Button>
              Page {cursor + 1}
              <Button
                size="sm"
                variant="outline"
                disabled={page.eof || !page.step}
                onClick={() => setCursor(page.next)}
              >
                Next
              </Button>
            </div>
          </>
        )
      }
    </Result>
  );
}
