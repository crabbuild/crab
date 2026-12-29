import { useBrowserPreference } from "@/lib/browser-preference";
import {
  JobLogTools,
  LogMatch,
  logPattern,
  linesOf,
  pageText,
  saveText,
} from "./job-log";
import {
  CircleAlert,
  ChevronRight,
  ChevronDown,
  ChevronUp,
  ChevronLeft,
  Download,
  Clock,
  Link2,
  WrapText,
  Search,
  Pause,
  Radio,
} from "lucide-react";
import { Link } from "@/components/navigation/link";
import { repoHref } from "@/lib/repository-route";
import { Disclosure } from "@/components/ui/collapsible";
import { sourceError } from "./annotation";
import { useEffect, useState, useRef } from "react";
import { Result } from "@/components/request/result";
import {
  InputGroup,
  InputGroupAddon,
  InputGroupButton,
  InputGroupInput,
} from "@/components/ui/input-group";
import { useCopy } from "./run-menu";
import { cn } from "@/lib/utils";
import { Button } from "@/components/ui/button";
import {
  encodePath,
  navigate,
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
interface LogStep {
  index: number;
  recorded_ms?: number | null;
  part: number;
  stdout: Stream;
  stderr: Stream;
  exit: number | null;
  partial: boolean;
}
export interface LogPage {
  expires_ms?: number | null;
  expired?: boolean;
  steps?: [number, number][];
  annotations?: Record<string, number>;
  labels?: (string | null)[];
  failures?: Record<number, [number, number]>;
  cursor: number;
  complete: boolean;
  eof: boolean;
  next: number;
  step: LogStep | null;
  /** The lines so far of a page that is not complete. */
  open?: (LogStep & { label: string | null }) | null;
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
  failureSource,
  repo,
  commit,
  initialCursor,
  selectedLine,
  pinned,
  pageLink,
  expanded,
  id,
  job,
  attempt,
  live,
}: {
  repo: Repository;
  commit: string;
  failureSource?: {
    from_branch: string;
    at: string;
    failed_pull?: string;
    review_base?: string;
    tested?: string;
  };
  expanded: boolean;
  initialCursor: number;
  selectedLine?: number;
  pinned: string;
  pageLink: (cursor: number, pin?: boolean) => string;
  id: string;
  job: string;
  attempt: number;
  live: boolean;
}) {
  const [{ cursor, previous }, seek] = useState<{
    cursor: number;
    previous?: LogPage;
  }>({ cursor: initialCursor });
  function jump(next: number) {
    if (next === initialCursor) seek({ cursor: next });
    else navigate(pageLink(next));
  }
  const url = (cursor: number) =>
    endpoint(repo, `actions/runs/${id}/jobs/${encodeURIComponent(job)}/logs`, {
      cursor: String(cursor),
      attempt: String(attempt),
    });
  const log = useRequest<LogPage | null>(
    url(cursor),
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
    previous &&
    (log.loading ||
      (current?.step === null && !current.open && !current.expired));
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
            {repo.agent_review_context &&
              failureSource &&
              page.complete &&
              !!page.step?.exit && (
                <Button asChild variant="outline" size="sm">
                  <Link
                    href={repoHref(repo, {
                      view: "agents",
                      from_run: id,
                      ...failureSource,
                      attempt: String(attempt),
                      job,
                      cursor: String(page.cursor),
                      ...(page.cursor === initialCursor && selectedLine
                        ? {
                            from_line: String(selectedLine),
                            through_line: String(selectedLine),
                          }
                        : {}),
                    })}
                  >
                    Investigate failure
                  </Link>
                </Button>
              )}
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
                        onClick={() => jump(offset)}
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
            {page.complete && page.step && (
              <JobLogTools
                repo={repo}
                job={job}
                attempt={attempt}
                url={url}
                href={(n) => pageLink(n, true)}
              />
            )}
            {(page.step ?? page.open) ? (
              <StepLog
                key={(page.step ?? page.open)!.index}
                page={page}
                step={(page.step ?? page.open)!}
                running={live && !page.step}
                following={!!previous}
                jump={jump}
                pinned={pinned}
                pageHref={pageLink(page.cursor, true)}
                selectedLine={
                  page.cursor === initialCursor ? selectedLine : undefined
                }
                expanded={expanded}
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
                onClick={() => jump(page.cursor - 1)}
              >
                <ChevronLeft data-icon="inline-start" />
                Previous
              </Button>
              Page {page.cursor + 1}
              <Button
                size="sm"
                variant="outline"
                disabled={!!previous || page.eof || !page.step}
                onClick={() => jump(page.next)}
              >
                Next
                <ChevronRight data-icon="inline-end" />
              </Button>
              {live && !page.eof && (page.step ?? page.open) && (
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
                  {previous ? <Pause /> : <Radio />}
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
  running,
  following,
  selectedLine,
  pinned,
  pageHref,
  expanded,
  jump,
}: {
  page: LogPage;
  step: LogStep;
  running: boolean;
  following: boolean;
  jump: (cursor: number) => void;
  selectedLine?: number;
  pinned: string;
  pageHref: string;
  expanded: boolean;
}) {
  const [wrapping, setWrapping] = useBrowserPreference(
    "crab-actions-log-wrap",
    ["wrap", "scroll"] as const,
  );
  const wrap = wrapping === "wrap";
  const { copy, feedback } = useCopy();
  const highlighted = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (selectedLine) {
      highlighted.current?.querySelector("a")?.focus({ preventScroll: true });
      highlighted.current?.scrollIntoView({ block: "center" });
    }
  }, [selectedLine]);
  const [search, setSearch] = useState("");
  const [timeDisplay, setTimeDisplay] = useBrowserPreference(
    "crab-actions-log-time",
    ["utc", "hidden"] as const,
  );
  const timestamps = timeDisplay === "utc";
  const [position, setMatchIndex] = useState(0);
  const pattern = logPattern(search);
  const lines = linesOf(step);
  const failure = Object.values(page.failures ?? {}).find(
    ([cursor]) => cursor !== page.cursor,
  );
  const matches = lines
    .map((entry, i) => ({ ...entry, i }))
    .filter(({ line }) => !search || pattern.test(line));
  // Following a live step can replace a page with fewer matching lines.
  const matchIndex = position < matches.length ? position : 0;
  const currentLine = search ? matches[matchIndex]?.i : (selectedLine ?? 0) - 1;
  function moveMatch(direction: number) {
    if (!matches.length) return;
    setMatchIndex((matchIndex + direction + matches.length) % matches.length);
  }
  useEffect(() => {
    if (search) highlighted.current?.scrollIntoView({ block: "nearest" });
  }, [currentLine, search]);
  const output = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (following && !search)
      output.current?.scrollTo({ top: output.current.scrollHeight });
  }, [following, search, step.part, lines.length]);
  // A step appears in the manifest with its first complete page.
  const steps = [...(page.steps ?? [])];
  if (!steps.some(([index]) => index === step.index))
    steps.push([step.index, page.cursor]);
  function download() {
    saveText(
      [pageText(lines)],
      `step-${step.index + 1}-part-${step.part + 1}.txt`,
    );
  }
  return (
    <div className="min-w-0 divide-y overflow-hidden rounded-lg border bg-background text-sm text-foreground">
      {steps.map(([index, cursor]) =>
        index === step.index ? (
          <Disclosure
            expanded
            key={index}
            summaryClassName={cn(
              "w-full flex-wrap rounded-none px-4 py-3 font-medium wrap-anywhere [&>svg]:text-current",
              step.exit
                ? "bg-destructive-muted text-destructive-muted-foreground"
                : "bg-muted",
            )}
            summary={
              <>
                {(page.labels?.[index] ?? page.open?.label) && (
                  <span className="mr-2">
                    {page.labels?.[index] ?? page.open?.label}
                  </span>
                )}
                <span className="text-xs">
                  Step {step.index + 1} · Part {step.part + 1}
                  {step.exit != null && ` · Exit ${step.exit}`}
                  {running && " · Running"}
                </span>
              </>
            }
          >
            <div className="flex flex-wrap items-center gap-2 border-b px-3 py-2">
              {step.recorded_ms != null && !lines.some((l) => l.at != null) && (
                <time
                  className="font-mono text-xs text-muted-foreground"
                  title="Log page recorded at"
                  dateTime={new Date(step.recorded_ms).toISOString()}
                >
                  Recorded{" "}
                  {new Date(step.recorded_ms).toISOString().slice(11, 19)} UTC
                </time>
              )}
              {lines.some((l) => l.at != null) && (
                <Button
                  variant={timestamps ? "secondary" : "ghost"}
                  size="sm"
                  aria-label="Show line timestamps"
                  aria-pressed={timestamps}
                  onClick={() => setTimeDisplay(timestamps ? "hidden" : "utc")}
                >
                  <Clock data-icon="inline-start" /> UTC
                </Button>
              )}
              {failure && (
                <Button
                  size="sm"
                  variant="ghost"
                  onClick={() => jump(failure[0])}
                >
                  Jump to failure
                </Button>
              )}
              <InputGroup className="min-w-40 flex-1 max-sm:order-first max-sm:basis-full">
                <InputGroupInput
                  aria-label="Search this log page"
                  placeholder="Search this page"
                  maxLength={200}
                  type="search"
                  value={search}
                  onChange={(e) => {
                    setSearch(e.target.value);
                    setMatchIndex(0);
                  }}
                  onKeyDown={(event) => {
                    if (
                      event.key === "Enter" &&
                      search &&
                      !event.nativeEvent.isComposing
                    ) {
                      event.preventDefault();
                      moveMatch(event.shiftKey ? -1 : 1);
                    }
                  }}
                />
                <InputGroupAddon>
                  <Search />
                </InputGroupAddon>
                {search && (
                  <InputGroupAddon align="inline-end">
                    <span role="status" className="text-xs tabular-nums">
                      {matches.length ? matchIndex + 1 : 0} / {matches.length}
                    </span>
                    <InputGroupButton
                      size="icon-xs"
                      aria-label="Previous matching line"
                      disabled={matches.length < 2}
                      onClick={() => moveMatch(-1)}
                    >
                      <ChevronUp />
                    </InputGroupButton>
                    <InputGroupButton
                      size="icon-xs"
                      aria-label="Next matching line"
                      disabled={matches.length < 2}
                      onClick={() => moveMatch(1)}
                    >
                      <ChevronDown />
                    </InputGroupButton>
                  </InputGroupAddon>
                )}
              </InputGroup>
              <Button
                size="icon-sm"
                variant={wrap ? "secondary" : "ghost"}
                aria-label="Wrap lines"
                title="Wrap lines"
                aria-pressed={wrap}
                onClick={() => setWrapping(wrap ? "scroll" : "wrap")}
              >
                <WrapText />
              </Button>
              <Button size="sm" variant="ghost" onClick={download}>
                <Download data-icon="inline-start" /> Download page
              </Button>
            </div>
            {selectedLine && selectedLine > lines.length && (
              <p role="status" className="px-4 text-xs">
                This line is unavailable on this page.
              </p>
            )}
            {feedback && (
              <p role="status" className="px-4 text-xs">
                {feedback}
              </p>
            )}
            <div
              ref={output}
              className={cn(
                "min-w-0 overflow-auto py-2 font-mono text-xs leading-6",
                expanded ? "max-h-[68vh]" : "max-h-96",
              )}
            >
              {matches.length
                ? matches.map(({ line, i, error, at }) => (
                    <div
                      key={i}
                      ref={currentLine === i ? highlighted : undefined}
                      className={cn(
                        "group/line flex items-start gap-x-2 px-2 sm:gap-x-3 sm:px-3",
                        wrap ? "flex-wrap" : "w-max min-w-full",
                        error
                          ? "bg-destructive-muted text-destructive-muted-foreground"
                          : "hover:bg-muted",
                        currentLine === i &&
                          "bg-warning/10 text-warning-foreground ring-1 ring-inset ring-warning/50",
                      )}
                    >
                      <Link
                        aria-label={"Link to line " + (i + 1)}
                        aria-current={
                          selectedLine === i + 1 ? "location" : undefined
                        }
                        href={pageHref + "#L" + (i + 1)}
                        className="w-6 shrink-0 text-right text-muted-foreground select-none hover:underline"
                      >
                        {i + 1}
                      </Link>
                      {timestamps && at != null && (
                        <time
                          className="shrink-0 tabular-nums text-muted-foreground"
                          dateTime={new Date(at).toISOString()}
                          title={new Date(at).toISOString()}
                        >
                          {new Date(at).toISOString().slice(11, 23)}
                        </time>
                      )}
                      <pre
                        className={cn(
                          "min-w-0 flex-1 bg-transparent text-inherit",
                          wrap
                            ? "basis-20 whitespace-pre-wrap wrap-anywhere"
                            : "whitespace-pre",
                        )}
                      >
                        {search ? (
                          <LogMatch line={line} pattern={pattern} />
                        ) : (
                          line
                        )}
                      </pre>
                      {selectedLine === i + 1 && (
                        <Button
                          size="icon-xs"
                          variant="ghost"
                          aria-label="Copy line link"
                          title="Copy line link"
                          onClick={() =>
                            copy(
                              new URL(
                                pinned +
                                  "&cursor=" +
                                  page.cursor +
                                  "#L" +
                                  (i + 1),
                                window.location.origin,
                              ).href,
                              "Line link copied",
                            )
                          }
                        >
                          <Link2 />
                        </Button>
                      )}
                    </div>
                  ))
                : search
                  ? "No matching lines on this page."
                  : "No output"}
            </div>
            {!!step.exit && (
              <p className="border-l-3 border-destructive bg-destructive-muted px-4 py-2 font-mono text-xs text-destructive-muted-foreground">
                Process exited with code {step.exit}.
              </p>
            )}
          </Disclosure>
        ) : (
          <Button
            variant="ghost"
            key={index}
            aria-expanded={false}
            className="h-auto w-full justify-start rounded-none px-4 py-3 text-left whitespace-normal"
            onClick={() => jump(cursor)}
          >
            <ChevronRight className="text-muted-foreground" aria-hidden />
            {page.labels?.[index]}{" "}
            <span className="text-xs text-muted-foreground">
              Step {index + 1}
            </span>
            {page.failures?.[index] && (
              <span className="ml-2 text-xs text-destructive-muted-foreground">
                Exit {page.failures[index][1]}
              </span>
            )}
          </Button>
        ),
      )}
    </div>
  );
}
