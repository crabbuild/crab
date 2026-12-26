import { useEffect, useRef, useState } from "react";
import { Download, Search, X } from "lucide-react";
import { Link } from "@/components/navigation/link";
import { Button } from "@/components/ui/button";
import {
  InputGroup,
  InputGroupAddon,
  InputGroupInput,
} from "@/components/ui/input-group";
import { request, type Repository } from "@/lib/api";
import { useRequestLifetime } from "@/lib/request-lifetime";
import { sourceError } from "./annotation";
import type { LogPage } from "./logs";

export function linesOf(
  step: Pick<NonNullable<LogPage["step"]>, "stdout" | "stderr">,
) {
  const lines = [step.stdout, step.stderr].flatMap((stream, err) =>
    stream.lines.map((text, index) => ({
      line: (err ? "stderr  " : "") + text,
      error: !!err || !!sourceError(text),
      at: stream.times_ms?.[index],
    })),
  );
  if (lines.every((l) => l.at != null)) lines.sort((a, b) => a.at! - b.at!);
  return lines;
}
export function pageText(lines: ReturnType<typeof linesOf>) {
  return (
    lines
      .map(({ line, at }) =>
        at == null ? line : new Date(at).toISOString() + " " + line,
      )
      .join("\n") + "\n"
  );
}
export function saveText(parts: string[], name: string) {
  const link = document.createElement("a");
  link.href = URL.createObjectURL(
    new Blob(parts, { type: "text/plain;charset=utf-8" }),
  );
  link.download = name;
  link.click();
  window.setTimeout(() => URL.revokeObjectURL(link.href), 0);
}

// Match literal log text (including brackets and backslashes). Highlight just
// the first hit per line to keep the DOM bounded for repetitive output.
export function logPattern(query: string) {
  return new RegExp(query.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"), "iu");
}

export function LogMatch({ line, pattern }: { line: string; pattern: RegExp }) {
  const match = pattern.exec(line);
  if (!match) return line;
  return (
    <>
      {line.slice(0, match.index)}
      <mark className="rounded-xs bg-warning/20 text-warning-foreground">
        {match[0]}
      </mark>
      {line.slice(match.index + match[0].length)}
    </>
  );
}

type Hit = { cursor: number; number: number; step: string; text: string };
export function JobLogTools({
  repo,
  url,
  href,
  attempt,
  job,
}: {
  repo: Repository;
  url: (n: number) => string;
  href: (n: number) => string;
  attempt: number;
  job: string;
}) {
  const [query, setQuery] = useState("");
  const [progress, setProgress] = useState(0);
  const [error, setError] = useState("");
  const [result, setResult] = useState<{
    hits: Hit[];
    offset: number;
    until: number;
  }>();
  const controller = useRef<AbortController | null>(null);
  const capture = useRequestLifetime({
    route: true,
    reset: () => {
      setResult(undefined);
      setProgress(0);
      setError("");
    },
  });
  useEffect(() => () => controller.current?.abort(), []);
  useEffect(() => {
    if (!result || !Number.isFinite(result.until)) return;
    // Job retention can exceed the browser's signed 32-bit timeout limit.
    const until = result.until;
    let timer: number;
    function expire() {
      const remaining = until - Date.now();
      if (remaining > 0) {
        timer = window.setTimeout(expire, Math.min(remaining, 2_147_483_647));
        return;
      }
      setResult(undefined);
      setError("These logs have expired.");
    }
    expire();
    return () => window.clearTimeout(timer);
  }, [result]);
  const pattern = logPattern(query.trim());
  async function read(download: boolean) {
    if (controller.current) return;
    const task = new AbortController();
    controller.current = task;
    const lifetime = capture(() => controller.current === task);
    setResult(undefined);
    setError("");
    const hits: Hit[] = [];
    const parts: string[] = [];
    let until = Infinity;
    try {
      // The server admits at most 32 steps that share 64 immutable parts.
      // Recheck writer access on every page. Publish only after a verified EOF.
      for (let cursor = 0; cursor < 64; cursor++) {
        setProgress(cursor + 1);
        const { data: page } = await request<LogPage>(
          url(cursor),
          task.signal,
          repo.id,
          undefined,
          null,
          lifetime.current,
        );
        if (!lifetime.current()) return;
        const step = page.step;
        if (
          !step ||
          page.expired ||
          !page.complete ||
          page.cursor !== cursor ||
          page.next !== cursor + 1
        )
          throw new Error();
        until = Math.min(until, page.expires_ms ?? Infinity);
        if (until <= Date.now()) throw new Error();
        const label =
          "Step " +
          (step.index + 1) +
          (page.labels?.[step.index] ? " · " + page.labels[step.index] : "");
        const lines = linesOf(step);
        if (download) {
          if (step.part === 0) parts.push("## " + label + "\n");
          parts.push(pageText(lines));
          if (step.exit != null) parts.push("Exit code " + step.exit + "\n\n");
        } else {
          lines.forEach(({ line }, i) => {
            if (!pattern.test(line)) return;
            hits.push({ step: label, cursor, number: i + 1, text: line });
          });
        }
        if (page.eof) {
          if (download)
            saveText(
              parts,
              job.replace(/[^\w.-]+/g, "-") + "-attempt-" + attempt + ".txt",
            );
          else setResult({ hits, offset: 0, until });
          return;
        }
      }
      throw new Error();
    } catch {
      if (lifetime.current() && !task.signal.aborted)
        setError(
          "Could not read the complete job log. Check access and expiration, then try again.",
        );
    } finally {
      if (lifetime.current()) setProgress(0);
      if (controller.current === task) controller.current = null;
    }
  }
  return (
    <div className="grid min-w-0 gap-2">
      <form
        className="flex min-w-0 flex-wrap items-center gap-2"
        onSubmit={(e) => {
          e.preventDefault();
          if (query.trim()) void read(false);
        }}
      >
        <InputGroup className="min-w-40 flex-1">
          <InputGroupAddon>
            <Search />
          </InputGroupAddon>
          <InputGroupInput
            aria-label="Search all job logs"
            placeholder="Search all steps"
            value={query}
            maxLength={200}
            disabled={!!progress}
            onChange={(e) => {
              setQuery(e.target.value);
              setError("");
              setResult(undefined);
            }}
          />
        </InputGroup>
        <Button
          variant="secondary"
          type="submit"
          disabled={!!progress || !query.trim()}
        >
          Search job
        </Button>
        {progress ? (
          <Button
            variant="outline"
            type="button"
            onClick={() => {
              controller.current?.abort();
              controller.current = null;
              setProgress(0);
            }}
          >
            <X />
            Stop · Page {progress}
          </Button>
        ) : (
          <Button
            variant="outline"
            type="button"
            onClick={() => void read(true)}
          >
            <Download />
            Download job log
          </Button>
        )}
      </form>
      {error && (
        <p role="alert" className="text-sm text-destructive">
          {error}
        </p>
      )}
      {result && (
        <div className="overflow-hidden rounded-md border text-xs">
          <div className="flex flex-wrap items-center justify-between gap-2 bg-muted/50 px-3 py-2 font-medium">
            <span role="status">
              {result.hits.length}{" "}
              {result.hits.length === 1 ? "match" : "matches"} across all steps
            </span>
            {result.hits.length > 100 && (
              <span className="flex items-center gap-2">
                <Button
                  variant="outline"
                  size="xs"
                  disabled={!result.offset}
                  onClick={() =>
                    setResult({ ...result, offset: result.offset - 100 })
                  }
                >
                  Previous matches
                </Button>
                {result.offset + 1}–
                {Math.min(result.offset + 100, result.hits.length)}
                <Button
                  variant="outline"
                  size="xs"
                  disabled={result.offset + 100 >= result.hits.length}
                  onClick={() =>
                    setResult({ ...result, offset: result.offset + 100 })
                  }
                >
                  Next matches
                </Button>
              </span>
            )}
          </div>
          <div
            key={result.offset}
            className="max-h-64 divide-y overflow-y-auto"
          >
            {result.hits
              .slice(result.offset, result.offset + 100)
              .map((hit) => (
                <Link
                  key={hit.cursor + "-" + hit.number}
                  href={href(hit.cursor) + "#L" + hit.number}
                  className="action-row-link grid min-w-0 gap-1 px-3 py-2 focus-visible:bg-muted hover:bg-muted"
                >
                  <span className="action-row-title">
                    {hit.step} · Page {hit.cursor + 1} · Line {hit.number}
                  </span>
                  <code className="text-foreground wrap-anywhere">
                    <LogMatch line={hit.text} pattern={pattern} />
                  </code>
                </Link>
              ))}
          </div>
        </div>
      )}
    </div>
  );
}
