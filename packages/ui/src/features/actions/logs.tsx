import { CircleAlert, ChevronRight, Download, Clock } from "lucide-react";
import { Link } from "@/components/navigation/link";
import { repoHref } from "@/lib/repository-route";
import { Disclosure } from "@/components/ui/collapsible";
import { sourceError } from "./annotation";
import { useEffect, useState } from "react";
import { Result } from "@/components/request/result";
import { Input } from "@/components/ui/input";
import { Button } from "@/components/ui/button";
import {
  encodePath,
  endpoint,
  request,
  RequestFailure,
  useRequest,
  type Repository,
} from "@/lib/api";

interface Stream {
  lines: string[];
  times_ms?: number[] | null;
  bytes: number;
}
interface LogPage {
  expired?: boolean;
  steps?: [number, number][];
  annotations?: Record<string, number>;
  labels?: (string | null)[];
  failures?: Record<number, [number, number]>;
  cursor: number;
  complete: boolean;
  eof: boolean;
  next: number;
  step: {
    index: number;
    recorded_ms?: number | null;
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
  commit,
  id,
  job,
  attempt,
  live,
}: {
  repo: Repository;
  commit: string;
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
            {Object.entries(page.annotations ?? {}).map(([command, offset]) => {
              const error = sourceError(command);
              if (!error) return null;
              const href =
                repoHref(repo, {
                  rev: commit,
                  kind: "Blob",
                  path: encodePath(error.file),
                }) +
                "#L" +
                error.line;
              return (
                <div
                  key={command}
                  className="grid min-w-0 gap-1 rounded-lg border border-destructive/25 bg-destructive/5 px-3 py-2 text-sm"
                >
                  <div className="flex flex-wrap items-center gap-2">
                    <CircleAlert
                      className="size-4 shrink-0 text-destructive"
                      aria-hidden
                    />
                    <strong>{error.title || "Error"}</strong>
                    <Link
                      className="min-w-0 font-mono text-xs wrap-anywhere"
                      href={href}
                    >
                      {error.file}:{error.line}
                      {error.col && ":" + error.col}
                    </Link>
                    {offset !== page.cursor && (
                      <Button
                        className="ml-auto"
                        size="xs"
                        variant="link"
                        onClick={() => seek({ cursor: offset })}
                      >
                        Show log page
                      </Button>
                    )}
                  </div>
                  <p className="whitespace-pre-line wrap-anywhere">
                    {error.message}
                  </p>
                </div>
              );
            })}
            {page.step ? (
              <StepLog
                key={page.step.index}
                page={page}
                step={page.step}
                jump={(cursor) => seek({ cursor })}
              />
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

// The manifest supplies step boundaries. Fetch only the selected page so
// opening a long job never downloads every object or retains expired output.
function StepLog({
  page,
  step,
  jump,
}: {
  page: LogPage;
  step: NonNullable<LogPage["step"]>;
  jump: (cursor: number) => void;
}) {
  const [search, setSearch] = useState("");
  const [timestamps, setTimestamps] = useState(true);
  const lines = [step.stdout, step.stderr].flatMap((stream, err) =>
    stream.lines.map((text, index) => ({
      line: (err ? "stderr  " : "") + text,
      error: !!err || !!sourceError(text),
      at: stream.times_ms?.[index],
    })),
  );
  if (lines.every((l) => l.at != null)) lines.sort((a, b) => a.at! - b.at!);
  const failure = Object.values(page.failures ?? {}).find(
    ([cursor]) => cursor !== page.cursor,
  );
  const matches = lines
    .map((entry, i) => ({ ...entry, i }))
    .filter(({ line }) => line.toLowerCase().includes(search.toLowerCase()));
  function download() {
    const href = URL.createObjectURL(
      new Blob(
        [
          lines
            .map(({ line, at }) =>
              at == null ? line : new Date(at).toISOString() + " " + line,
            )
            .join("\n") + "\n",
        ],
        { type: "text/plain;charset=utf-8" },
      ),
    );
    const link = document.createElement("a");
    link.href = href;
    link.download = `step-${step.index + 1}-part-${step.part + 1}.txt`;
    link.click();
    window.setTimeout(() => URL.revokeObjectURL(href), 0);
  }
  return (
    <div className="min-w-0 divide-y divide-[#30363d] overflow-hidden rounded-lg border border-[#30363d] bg-[#0d1117] text-sm text-[#f0f6fc] [color-scheme:dark]">
      {(page.steps ?? [[step.index, page.cursor]]).map(([index, cursor]) =>
        index === step.index ? (
          <Disclosure
            expanded
            key={index}
            summaryClassName={
              "w-full flex-wrap rounded-none px-4 py-3 font-medium wrap-anywhere [&>svg]:text-current " +
              (step.exit ? "bg-[#402028] text-[#ffb4ae]" : "bg-[#212830]")
            }
            summary={
              <>
                {page.labels?.[index] && (
                  <span className="mr-2">{page.labels[index]}</span>
                )}
                <span className="text-xs">
                  Step {step.index + 1} · Part {step.part + 1}
                  {step.exit != null && ` · Exit ${step.exit}`}
                </span>
              </>
            }
          >
            <div className="flex flex-wrap items-center gap-2 px-3 py-2">
              {step.recorded_ms != null && !lines.some((l) => l.at != null) && (
                <time
                  className="font-mono text-xs text-[#a4afbc]"
                  title="Log page recorded at"
                  dateTime={new Date(step.recorded_ms).toISOString()}
                >
                  Recorded{" "}
                  {new Date(step.recorded_ms).toISOString().slice(11, 19)} UTC
                </time>
              )}
              {lines.some((l) => l.at != null) && (
                <Button
                  variant="ghost"
                  size="sm"
                  aria-label="Show line timestamps"
                  aria-pressed={timestamps}
                  className="font-mono text-[#a4afbc] aria-pressed:bg-[#212830] aria-pressed:text-[#f0f6fc] hover:bg-[#30363d] hover:text-white"
                  onClick={() => setTimestamps((v) => !v)}
                >
                  <Clock data-icon="inline-start" /> UTC
                </Button>
              )}
              {failure && (
                <Button
                  size="sm"
                  variant="ghost"
                  className="text-[#ffb4ae] hover:bg-[#402028] hover:text-white"
                  onClick={() => jump(failure[0])}
                >
                  Jump to failure
                </Button>
              )}
              <Input
                aria-label="Search this log page"
                placeholder="Search this page"
                type="search"
                value={search}
                onChange={(e) => setSearch(e.target.value)}
                className="min-w-32 flex-1 border-[#484f58] bg-[#151b23] text-[#f0f6fc] placeholder:text-[#a4afbc] placeholder:opacity-100"
              />
              <Button
                size="sm"
                variant="ghost"
                className="text-[#f0f6fc] hover:bg-[#30363d] hover:text-white"
                onClick={download}
              >
                <Download data-icon="inline-start" /> Download page
              </Button>
            </div>
            <div className="max-h-96 min-w-0 overflow-auto py-3 font-mono text-xs leading-6">
              {matches.length
                ? matches.map(({ line, i, error, at }) => (
                    <div
                      key={i}
                      className={
                        "flex flex-wrap items-start gap-x-2 px-2 sm:gap-x-3 sm:px-3 " +
                        (error
                          ? "bg-[#3a2027] text-[#ffb4ae]"
                          : "hover:bg-[#151b23]")
                      }
                    >
                      <span
                        aria-hidden
                        className="w-7 shrink-0 text-right text-[#9198a1] select-none"
                      >
                        {i + 1}
                      </span>
                      {timestamps && at != null && (
                        <time
                          className="shrink-0 tabular-nums text-[#a4afbc]"
                          dateTime={new Date(at).toISOString()}
                          title={new Date(at).toISOString()}
                        >
                          {new Date(at).toISOString().slice(11, 23)}
                        </time>
                      )}
                      <pre className="min-w-0 flex-1 basis-24 whitespace-pre-wrap wrap-anywhere bg-transparent text-inherit">
                        {line}
                      </pre>
                    </div>
                  ))
                : search
                  ? "No matching lines on this page."
                  : "No output"}
            </div>
            {!!step.exit && (
              <p className="border-l-3 border-[#f85149] bg-[#3a2027] px-4 py-2 font-mono text-xs text-[#ffb4ae]">
                Process exited with code {step.exit}.
              </p>
            )}
          </Disclosure>
        ) : (
          <Button
            variant="ghost"
            key={index}
            aria-expanded={false}
            className="h-auto w-full justify-start rounded-none px-4 py-3 text-left whitespace-normal text-[#f0f6fc] hover:bg-[#212830] hover:text-white"
            onClick={() => jump(cursor)}
          >
            <ChevronRight className="text-[#a4afbc]" aria-hidden />
            {page.labels?.[index]}{" "}
            <span className="text-xs text-[#a4afbc]">Step {index + 1}</span>
            {page.failures?.[index] && (
              <span className="ml-2 text-xs text-[#ffb4ae]">
                Exit {page.failures[index][1]}
              </span>
            )}
          </Button>
        ),
      )}
    </div>
  );
}
