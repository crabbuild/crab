import { useEffect, useRef, useState } from "react";
import {
  ArrowRightIcon,
  GitCommitHorizontalIcon,
  SearchIcon,
  Table2Icon,
} from "lucide-react";
import { Link } from "@/components/navigation/link";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import {
  InputGroup,
  InputGroupAddon,
  InputGroupInput,
} from "@/components/ui/input-group";
import { Spinner } from "@/components/ui/spinner";
import { endpoint, request, type Repository } from "@/lib/api";
import type { IcebergBrowserView } from "@/lib/contracts";
import { formatCount, short } from "@/lib/format";
import { repoHref } from "@/lib/repository-route";
import { useRequestLifetime } from "@/lib/request-lifetime";

type Page = { namespace?: string; cursor?: string };
type Entry = { namespace: string; table: string };
const PAGE_BUDGET = 8;

export function TableFinder({
  repo,
  commit,
}: {
  repo: Repository;
  commit: string;
}) {
  const [open, setOpen] = useState(false);
  const close = () => setOpen(false);
  const capture = useRequestLifetime({ route: true, reset: close });
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogTrigger asChild>
        <Button aria-label="Find tables" variant="outline" title="Find tables">
          <SearchIcon />
          <span className="max-sm:hidden">Find tables</span>
        </Button>
      </DialogTrigger>
      {open && (
        <Finder repo={repo} commit={commit} close={close} capture={capture} />
      )}
    </Dialog>
  );
}

function Finder({
  repo,
  commit,
  close,
  capture,
}: {
  repo: Repository;
  commit: string;
  close: () => void;
  capture: ReturnType<typeof useRequestLifetime>;
}) {
  const [query, setQuery] = useState("");
  const [results, setResults] = useState<Entry[]>([]);
  const [pages, setPages] = useState(0);
  const [limit, setLimit] = useState(30);
  const [error, setError] = useState("");
  const [loading, setLoading] = useState(false);
  const queue = useRef<Page[]>([{}]);
  const abort = useRef<AbortController | null>(null);
  useEffect(() => () => abort.current?.abort(), []);

  async function search() {
    if (abort.current) return;
    const controller = new AbortController();
    abort.current = controller;
    const operation = capture(() => !controller.signal.aborted);
    setError("");
    setLoading(true);
    try {
      // A cursor belongs to the exact reference that issued it. Start at
      // the commit even when the visible catalog is browsing a branch.
      for (let i = 0; i < PAGE_BUDGET && queue.current.length; i++) {
        const { namespace, cursor } = queue.current[0];
        const { data } = await request<IcebergBrowserView>(
          endpoint(repo, "tables", { rev: commit, namespace, cursor }),
          controller.signal,
          repo.id,
          undefined,
          undefined,
          operation.current,
        );
        operation.check();
        if (!data.connection || data.commit !== commit)
          throw new Error(
            "The catalog revision changed. Close search and refresh the catalog.",
          );
        if (cursor && cursor === data.next_cursor)
          throw new Error(
            "The catalog returned a repeated page. Refresh the catalog.",
          );
        queue.current.shift();
        if (data.next_cursor)
          queue.current.unshift({ namespace, cursor: data.next_cursor });
        queue.current.push(
          ...data.namespaces.map((namespace) => ({ namespace })),
        );
        if (namespace && data.tables.length)
          setResults((previous) => [
            ...previous,
            ...data.tables.map((table) => ({ namespace, table })),
          ]);
        setPages((count) => count + 1);
      }
    } catch (reason) {
      if (operation.current())
        setError(
          reason instanceof Error
            ? reason.message
            : "Could not load this catalog page.",
        );
    } finally {
      if (operation.current()) setLoading(false);
      if (abort.current === controller) abort.current = null;
    }
  }

  const term = query.trim().toLowerCase();
  const matches = results.filter(({ namespace, table }) =>
    (namespace + "." + table).toLowerCase().includes(term),
  );
  const more = queue.current.length > 0;
  return (
    <DialogContent className="max-h-[88dvh] grid-cols-1 gap-4 overflow-auto sm:max-w-xl sm:p-6">
      <DialogHeader>
        <DialogTitle className="flex flex-wrap items-center gap-2 pr-6 text-lg font-semibold">
          Find tables
          <Badge variant="secondary" className="font-mono" title={commit}>
            <GitCommitHorizontalIcon />
            {short(commit)}
          </Badge>
        </DialogTitle>
        <DialogDescription className="m-0">
          Search across namespaces. Results open at this commit.
        </DialogDescription>
      </DialogHeader>
      <form
        className="flex min-w-0 gap-2"
        onSubmit={(event) => {
          event.preventDefault();
          if (more) void search();
        }}
      >
        <InputGroup className="h-9">
          <InputGroupAddon>
            <SearchIcon />
          </InputGroupAddon>
          <InputGroupInput
            type="search"
            aria-label="Table or namespace"
            placeholder="Table or namespace"
            value={query}
            onChange={(event) => {
              setQuery(event.currentTarget.value);
              setLimit(30);
            }}
          />
        </InputGroup>
        {loading ? (
          <Button
            key="stop"
            variant="outline"
            size="lg"
            onClick={() => {
              abort.current?.abort();
              abort.current = null;
              setLoading(false);
            }}
          >
            Cancel
          </Button>
        ) : (
          more && (
            <Button key="submit" size="lg" type="submit">
              {error ? "Retry" : pages ? "Continue" : "Search"}
            </Button>
          )
        )}
      </form>
      {error && (
        <p role="alert" className="text-destructive wrap-anywhere">
          {error}
        </p>
      )}
      <div
        role="status"
        className="flex flex-wrap items-center gap-x-2 gap-y-1 text-xs text-muted-foreground"
      >
        {loading && <Spinner />}
        {pages || loading ? (
          <>
            <strong className="text-foreground">
              {matches.length} {matches.length === 1 ? "match" : "matches"}
            </strong>
            <span>·</span>
            <span>{formatCount(results.length, "table")} checked</span>
            <span className="ml-auto">
              {loading
                ? `Searching page ${pages + 1}…`
                : more
                  ? "Partial results"
                  : "Search complete"}
            </span>
          </>
        ) : (
          `Search reads up to ${PAGE_BUDGET} catalog pages at a time. No table rows are loaded.`
        )}
      </div>
      {matches.length ? (
        <div className="max-h-[46dvh] overflow-auto rounded-lg border">
          <ul className="divide-y">
            {matches.slice(0, limit).map(({ namespace, table }) => (
              <li key={namespace + "." + table}>
                <Link
                  href={repoHref(repo, {
                    view: "tables",
                    rev: commit,
                    namespace,
                    table,
                  })}
                  onClick={close}
                  className="group flex items-center gap-3 p-3 text-foreground hover:bg-muted focus-visible:bg-muted"
                >
                  <span className="rounded-md bg-info/10 p-2 text-info">
                    <Table2Icon className="size-4" />
                  </span>
                  <span className="min-w-0 grow wrap-anywhere">
                    <span className="block font-medium group-hover:text-info">
                      {table}
                    </span>
                    <span className="block text-xs text-muted-foreground">
                      {namespace}
                    </span>
                  </span>
                  <ArrowRightIcon className="size-4 shrink-0 text-muted-foreground" />
                </Link>
              </li>
            ))}
          </ul>
          {matches.length > limit && (
            <Button
              className="w-full"
              variant="ghost"
              onClick={() => setLimit(limit + 30)}
            >
              Show more matches
            </Button>
          )}
        </div>
      ) : (
        !!pages &&
        !error &&
        !loading && (
          <p className="rounded-lg border border-dashed p-6 text-center text-muted-foreground">
            {more
              ? "No matches yet. Continue searching the remaining pages."
              : "No matching tables. Try another name."}
          </p>
        )
      )}
    </DialogContent>
  );
}
