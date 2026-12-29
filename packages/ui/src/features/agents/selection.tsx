import { useEffect, useState } from "react";
import { Paperclip } from "lucide-react";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Button } from "@/components/ui/button";
import { endpoint, type Repository } from "@/lib/api";
import { useRequestLifetime } from "@/lib/request-lifetime";

type LineRange = { start: number; end: number };

export function AttachFile({ attach }: { attach: (path: string) => void }) {
  const [open, setOpen] = useState(false);
  const [path, setPath] = useState("AGENTS.md");
  const invalid =
    path.split("/").some((part) => !part || part === "." || part === "..") ||
    /[\p{Control}\p{Surrogate}]/u.test(path) ||
    new TextEncoder().encode(path).length > 1024;
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogTrigger asChild>
        <Button size="sm" variant="outline">
          <Paperclip /> Attach file
        </Button>
      </DialogTrigger>
      <DialogContent className="sm:max-w-md">
        <DialogTitle>Attach a repository file</DialogTitle>
        <DialogDescription>
          Choose guidance or source code at the selected commit. Preview the
          excerpt and adjust the lines before sending it to the model.
        </DialogDescription>
        <form
          className="grid gap-3"
          onSubmit={(event) => {
            event.preventDefault();
            if (!invalid) attach(path);
          }}
        >
          <label className="grid min-w-0 gap-2 text-sm font-medium">
            Repository path
            <Input
              autoComplete="off"
              autoCapitalize="off"
              spellCheck={false}
              dir="ltr"
              value={path}
              onChange={(event) => setPath(event.target.value)}
              className="font-mono"
              aria-invalid={invalid}
              aria-describedby={invalid ? "agent-path-error" : undefined}
            />
          </label>
          {invalid && (
            <p id="agent-path-error" className="text-sm text-destructive">
              Enter a relative file path of up to 1,024 bytes without empty, dot
              or parent segments.
            </p>
          )}
          <Button type="submit" disabled={invalid}>
            Preview file
          </Button>
        </form>
      </DialogContent>
    </Dialog>
  );
}

interface Page {
  commit?: string;
  omitted?: string;
  truncated?: boolean;
  item?: { path: string; start: number; end: number; text: string };
  changes?: { path: string; kind: string }[];
  body?: string;
  lines?: string;
  range?: LineRange;
  annotations?: string[];
}

function excerpt(page: Page) {
  if (page.item) return page.item.text;
  if (page.changes?.length)
    return page.changes.map(({ kind, path }) => kind + "  " + path).join("\n");
  if (page.lines !== undefined)
    return [page.lines, ...(page.annotations ?? [])].join("\n");
  return page.body;
}

function unavailable(reason?: string) {
  switch (reason) {
    case "missing_path":
    case "missing_or_non_file":
      return "No file at this path in the selected commit.";
    case "range_outside_file":
      return "The selected lines are outside this file.";
    case "sensitive_file":
      return "Crab withheld this file because its name or contents may contain credentials.";
    case "binary_pointer_or_oversized":
      return "Crab cannot attach binary files, pointers or oversized files.";
    default:
      return "This selection is unavailable. Check the source and your access.";
  }
}

export function useSelectedSource(
  repo: Repository,
  csrf: string,
  body: string | null,
  head?: string,
  range?: LineRange & { path?: string },
) {
  const [result, setResult] = useState<{ page?: Page; error?: string }>();
  const [attempt, refresh] = useState(0);
  const capture = useRequestLifetime({
    scope: JSON.stringify([repo.id, body, attempt]),
    route: true,
    reset: () => setResult(undefined),
  });
  const url = endpoint(repo, "agents/selection");
  const path = range?.path;
  const start = range?.start;
  const end = range?.end;
  useEffect(() => {
    if (!body) return;
    const controller = new AbortController();
    const lifetime = capture(() => !controller.signal.aborted);
    async function load() {
      try {
        const response = await lifetime.fetch(url, {
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            "X-CSRF-Token": csrf,
            "X-Crab-Repository-Id": repo.id,
          },
          body,
          signal: controller.signal,
        });
        if (!response.ok) {
          setResult({
            error:
              response.status === 409
                ? "The source changed. Reopen it to select the current version."
                : response.status === 400 && start !== undefined && !path
                  ? "Choose lines on this log page that fit within 4 KiB."
                  : unavailable(),
          });
          return;
        }
        const page = await lifetime.read<Page>(() => response.json());
        if (
          page.omitted ||
          page.commit !== head ||
          (start !== undefined &&
            end !== undefined &&
            (path
              ? page.item?.path !== path ||
                page.item.start !== start ||
                !Number.isSafeInteger(page.item.end) ||
                page.item.end < start ||
                page.item.end > end ||
                typeof page.item.text !== "string"
              : page.range?.start !== start ||
                page.range.end !== end ||
                typeof page.lines !== "string" ||
                page.annotations?.length)) ||
          typeof excerpt(page) !== "string"
        )
          setResult({ error: unavailable(page.omitted) });
        else setResult({ page });
      } catch {
        if (lifetime.current())
          setResult({ error: "Could not verify the selected source." });
      }
    }
    // Editing a line number can produce several valid intermediate ranges.
    // Revalidate on return without polling or retaining a hidden excerpt.
    const timer = window.setTimeout(() => {
      if (!document.hidden) void load();
    }, 350);
    function visibility() {
      controller.abort();
      setResult(undefined);
      if (!document.hidden) refresh((n) => n + 1);
    }
    document.addEventListener("visibilitychange", visibility);
    return () => {
      window.clearTimeout(timer);
      controller.abort();
      document.removeEventListener("visibilitychange", visibility);
    };
  }, [body, capture, csrf, end, head, path, repo.id, start, url]);

  if (!body) return { blocked: false, preview: null };
  const page = result?.page;
  const preview = page ? (
    <details open className="min-w-0 rounded-lg border px-3 py-2 text-sm">
      <summary className="cursor-pointer font-medium">
        Attachment the model can read
      </summary>
      <section aria-label="Selected source" className="mt-2 min-w-0 space-y-2">
        {page.item && (
          <p className="text-xs text-muted-foreground [overflow-wrap:anywhere]">
            <bdi>{page.item.path}</bdi> · Lines {page.item.start}–
            {page.item.end}
          </p>
        )}
        <pre
          tabIndex={0}
          dir="ltr"
          className="max-h-[22dvh] overflow-auto overscroll-contain rounded-md bg-muted p-3 text-xs whitespace-pre-wrap [overflow-wrap:anywhere]"
        >
          <code>{excerpt(page)}</code>
        </pre>
        {page.truncated && (
          <p className="text-xs text-muted-foreground">
            This attachment includes only part of the source.
          </p>
        )}
        <details className="text-xs">
          <summary className="cursor-pointer">Exact attachment data</summary>
          <pre
            dir="ltr"
            tabIndex={0}
            className="mt-2 max-h-[22dvh] overflow-auto whitespace-pre-wrap [overflow-wrap:anywhere]"
          >
            {JSON.stringify(page, null, 2)}
          </pre>
        </details>
      </section>
    </details>
  ) : result?.error ? (
    <div role="alert" className="flex flex-wrap items-center gap-2 text-sm">
      {result.error}
      <Button variant="outline" size="sm" onClick={() => refresh((n) => n + 1)}>
        Retry source
      </Button>
    </div>
  ) : (
    <p role="status" className="text-sm">
      Checking selected source…
    </p>
  );
  return { blocked: !page, preview };
}
