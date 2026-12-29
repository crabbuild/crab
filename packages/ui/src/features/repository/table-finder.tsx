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
import { endpoint, type Repository } from "@/lib/api";
import type { IcebergBrowserView } from "@/lib/contracts";
import { short } from "@/lib/format";
import { repoHref } from "@/lib/repository-route";
import { useRequestLifetime } from "@/lib/request-lifetime";
import { readTableMetadata } from "./table-read";

type Results = { term: string; names: string[]; cursor: string | null };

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
  const [results, setResults] = useState<Results>();
  const term = query.trim().toLowerCase();
  // Narrowing a result set is local. A broader query needs its own cursor.
  const loaded = results && term.includes(results.term) ? results : undefined;
  const matches = loaded?.names.filter((name) => name.includes(term)) ?? [];
  const more = !loaded || !!loaded.cursor;
  const [limit, setLimit] = useState(30);
  const [error, setError] = useState("");
  const [loading, setLoading] = useState(false);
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
      const find = loaded?.term ?? term;
      const cursor = loaded?.cursor ?? undefined;
      const { data } = await readTableMetadata<IcebergBrowserView>(
        endpoint(repo, "tables", { rev: commit, find, cursor }),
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
          "The catalog returned a repeated page. Restart the search.",
        );
      setResults({
        term: find,
        names: [...(loaded?.names ?? []), ...data.tables],
        cursor: data.next_cursor,
      });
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
          Results open at the displayed commit.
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
            readOnly={loading}
            value={query}
            onChange={(event) => {
              setQuery(event.currentTarget.value);
              setError("");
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
              {error ? "Retry" : loaded ? "Continue" : "Search"}
            </Button>
          )
        )}
      </form>
      {error && (
        <div
          role="alert"
          className="flex flex-wrap items-center justify-between gap-2 text-destructive wrap-anywhere"
        >
          {error}
          {loaded && (
            <Button
              variant="outline"
              size="sm"
              onClick={() => {
                setResults(undefined);
                setError("");
                setLimit(30);
              }}
            >
              Restart search
            </Button>
          )}
        </div>
      )}
      <div
        role="status"
        className="flex flex-wrap items-center gap-x-2 gap-y-1 text-xs text-muted-foreground"
      >
        {loading && <Spinner />}
        {loaded || loading ? (
          <>
            <strong className="text-foreground">
              {matches.length.toLocaleString()}{" "}
              {matches.length === 1 ? "match" : "matches"}
            </strong>
            <span className="ml-auto">
              {loading
                ? "Searching catalog…"
                : more
                  ? "Partial results"
                  : "Search complete"}
            </span>
          </>
        ) : (
          "Search by table or namespace. Search reads catalog names only."
        )}
      </div>
      {matches.length ? (
        <div className="max-h-[46dvh] overflow-auto rounded-lg border">
          <ul className="divide-y">
            {matches.slice(0, limit).map((name) => {
              const dot = name.lastIndexOf(".");
              const namespace = name.slice(0, dot);
              const table = name.slice(dot + 1);
              return (
                <li key={name}>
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
              );
            })}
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
        loaded &&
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
