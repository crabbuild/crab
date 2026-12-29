import { useContext, useEffect, useRef, useState, type RefObject } from "react";
import {
  ArrowRightIcon,
  BookmarkIcon,
  StarIcon,
  XIcon,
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
} from "@/components/ui/dialog";
import {
  InputGroup,
  InputGroupAddon,
  InputGroupButton,
  InputGroupInput,
} from "@/components/ui/input-group";
import { Spinner } from "@/components/ui/spinner";
import { endpoint, type Repository } from "@/lib/api";
import type { IcebergBrowserView } from "@/lib/contracts";
import { short } from "@/lib/format";
import { repoHref } from "@/lib/repository-route";
import { RequestIdentity, useRequestLifetime } from "@/lib/request-lifetime";
import { CatalogTree } from "./table-explorer";
import { readTableMetadata } from "./table-read";

type Results = { term: string; names: string[]; cursor: string | null };

function useBookmarks(key: string, pattern: RegExp) {
  const [items, setItems] = useState<string[]>(() => {
    try {
      const saved: unknown = JSON.parse(localStorage.getItem(key) ?? "[]");
      if (Array.isArray(saved))
        return saved
          .filter((v): v is string => typeof v === "string" && pattern.test(v))
          .slice(0, 20);
    } catch {
      /* Private browsing can deny storage. */
    }
    return [];
  });
  const [error, setError] = useState("");
  function toggle(value: string) {
    const next = items.includes(value)
      ? items.filter((item) => item !== value)
      : [value, ...items];
    if (next.length > 20)
      return setError("Remove a saved item before adding another.");
    setItems(next);
    try {
      localStorage.setItem(key, JSON.stringify(next));
      setError("");
    } catch {
      setError("Changes apply to this visit only. Storage unavailable.");
    }
  }
  return { items, toggle, error };
}

export function TableFinder({
  repo,
  commit,
  view,
  namespace,
  cursor,
  close,
  docked,
  input,
  trigger,
}: {
  repo: Repository;
  commit: string;
  view: IcebergBrowserView;
  namespace?: string;
  cursor?: string;
  close: () => void;
  docked: boolean;
  input: RefObject<HTMLInputElement | null>;
  trigger: RefObject<HTMLButtonElement | null>;
}) {
  const identity = useContext(RequestIdentity);
  const scope = JSON.stringify([identity, repo.id]);
  const capture = useRequestLifetime({ scope: commit });
  const pins = useBookmarks(
    "crab:tables:pins:" + scope,
    /^[a-f0-9]{40}:(?:[a-z0-9_]+\.)+[a-z0-9_]+$/,
  );
  const searches = useBookmarks("crab:tables:searches:" + scope, /^.{1,160}$/);
  const last = "crab:tables:find:" + scope + commit;
  const [query, setQuery] = useState(() => {
    try {
      return identity
        ? (sessionStorage.getItem(last)?.slice(0, 160) ?? "")
        : "";
    } catch {
      return "";
    }
  });
  function edit(text: string) {
    setQuery(text);
    if (!text.trim()) setResults(undefined);
    setLimit(30);
    setError("");
    if (identity)
      try {
        if (text) sessionStorage.setItem(last, text);
        else sessionStorage.removeItem(last);
      } catch {
        /* Search also works without local storage. */
      }
  }
  const name = view.table?.name;
  const pin = commit + ":" + name;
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

  async function search(saved?: string) {
    if (abort.current) return;
    const controller = new AbortController();
    abort.current = controller;
    const operation = capture(() => !controller.signal.aborted);
    setError("");
    setLoading(true);
    try {
      const find = saved ?? loaded?.term ?? term;
      const cursor = saved ? undefined : (loaded?.cursor ?? undefined);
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
        names: [...(saved ? [] : (loaded?.names ?? [])), ...data.tables],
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

  const content = (
    <>
      <form
        className="flex min-w-0 gap-2"
        onSubmit={(event) => {
          event.preventDefault();
          if (term && more) void search();
        }}
      >
        <InputGroup className="h-9 min-w-0">
          <InputGroupAddon>
            <SearchIcon />
          </InputGroupAddon>
          <InputGroupInput
            ref={input}
            maxLength={160}
            type="search"
            className="[&::-webkit-search-cancel-button]:hidden"
            aria-label="Table or namespace"
            placeholder="Find tables…"
            readOnly={loading}
            value={query}
            onChange={(event) => edit(event.currentTarget.value)}
          />
          {query && !loading && (
            <InputGroupAddon align="inline-end">
              <InputGroupButton
                aria-label="Clear table search"
                size="icon-xs"
                onClick={() => {
                  edit("");
                  input.current?.focus();
                }}
              >
                <XIcon />
              </InputGroupButton>
            </InputGroupAddon>
          )}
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
            <Button
              key="submit"
              disabled={!term}
              size={docked ? "icon" : "lg"}
              aria-label={error ? "Retry" : loaded ? "Continue" : "Search"}
              title={error ? "Retry" : loaded ? "Continue" : "Search"}
              type="submit"
            >
              {docked ? (
                <ArrowRightIcon />
              ) : error ? (
                "Retry"
              ) : loaded ? (
                "Continue"
              ) : (
                "Search"
              )}
            </Button>
          )
        )}
      </form>
      {term && identity && (
        <Button
          size="xs"
          variant="ghost"
          className="w-fit text-muted-foreground"
          aria-pressed={searches.items.includes(term)}
          onClick={() => searches.toggle(term)}
        >
          <BookmarkIcon
            className={
              searches.items.includes(term) ? "fill-current" : undefined
            }
          />
          {searches.items.includes(term)
            ? "Remove saved search"
            : "Save search"}
        </Button>
      )}
      {(pins.error || searches.error) && (
        <p role="alert" className="text-xs text-destructive">
          {pins.error || searches.error}
        </p>
      )}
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
      {(term || loaded || loading || !docked) && (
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
          ) : term || !docked ? (
            "Search by table or namespace. Search reads catalog names only."
          ) : null}
        </div>
      )}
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
      {!term && !loaded && !loading && (
        <>
          {name && (
            <div className="flex items-center gap-2 rounded-lg border border-info/20 bg-info/5 p-2">
              <Table2Icon className="size-4 shrink-0 text-info" />
              <div className="min-w-0 grow">
                <div className="truncate font-medium" title={name}>
                  {name.split(".").at(-1)}
                </div>
                <div className="truncate text-xs text-muted-foreground">
                  {namespace}
                </div>
              </div>
              {identity && (
                <Button
                  variant="ghost"
                  size="icon-sm"
                  title="Pin this table revision"
                  aria-label="Pin this table revision"
                  aria-pressed={pins.items.includes(pin)}
                  onClick={() => pins.toggle(pin)}
                >
                  <StarIcon
                    className={
                      pins.items.includes(pin)
                        ? "fill-current text-info"
                        : undefined
                    }
                  />
                </Button>
              )}
            </div>
          )}
          {identity && !!pins.items.length && (
            <section aria-label="Pinned tables" className="space-y-1">
              <h3 className="text-xs font-medium text-muted-foreground">
                Pinned revisions
              </h3>
              {pins.items.map((value) => {
                const [rev, label] = value.split(":");
                const dot = label.lastIndexOf(".");
                return (
                  <div className="flex items-center gap-1" key={value}>
                    <Link
                      className="flex min-w-0 grow items-center gap-2 rounded-md p-1 text-foreground hover:bg-muted"
                      title={label}
                      onClick={close}
                      href={repoHref(repo, {
                        view: "tables",
                        rev,
                        namespace: label.slice(0, dot),
                        table: label.slice(dot + 1),
                      })}
                    >
                      <StarIcon className="size-3.5 shrink-0 text-info" />
                      <span className="truncate">{label}</span>
                      <code className="ml-auto text-xs text-muted-foreground">
                        {short(rev)}
                      </code>
                    </Link>
                    <Button
                      size="icon-xs"
                      variant="ghost"
                      aria-label={"Unpin " + label + " at " + short(rev)}
                      onClick={() => pins.toggle(value)}
                    >
                      <XIcon />
                    </Button>
                  </div>
                );
              })}
            </section>
          )}
          {identity && !!searches.items.length && (
            <section aria-label="Saved searches">
              <h3 className="mb-1 text-xs font-medium text-muted-foreground">
                Saved searches
              </h3>
              {searches.items.map((text) => (
                <div key={text} className="flex items-center gap-1">
                  <Button
                    size="sm"
                    className="min-w-0 flex-1 justify-start gap-2 px-1 font-normal"
                    variant="ghost"
                    onClick={() => {
                      edit(text);
                      void search(text);
                    }}
                  >
                    <SearchIcon />
                    <span className="truncate text-left">{text}</span>
                  </Button>
                  <Button
                    variant="ghost"
                    size="icon-xs"
                    aria-label={"Remove search " + text}
                    onClick={() => searches.toggle(text)}
                  >
                    <XIcon />
                  </Button>
                </div>
              ))}
            </section>
          )}
          <CatalogTree
            repo={repo}
            view={view}
            namespace={namespace}
            cursor={cursor}
            commit={commit}
            close={close}
          />
        </>
      )}
    </>
  );
  const badge = (
    <Badge variant="secondary" className="font-mono" title={commit}>
      <GitCommitHorizontalIcon />
      {short(commit)}
    </Badge>
  );
  if (docked)
    return (
      <aside
        aria-label="Table explorer"
        className="sticky top-4 flex max-h-[calc(100dvh-6rem)] min-w-0 flex-col gap-3 overflow-auto rounded-xl border bg-card p-3 text-sm [&>*]:shrink-0"
      >
        <div className="flex items-center justify-between gap-1">
          <h2 className="text-sm font-semibold">Explorer</h2>
          {badge}
        </div>
        {content}
      </aside>
    );
  return (
    <Dialog
      open
      onOpenChange={(v) => {
        if (!v) close();
      }}
    >
      <DialogContent
        className="max-h-[88dvh] grid-cols-1 gap-3 overflow-auto sm:max-w-xl sm:p-6"
        onCloseAutoFocus={(event) => {
          event.preventDefault();
          trigger.current?.focus({ preventScroll: true });
        }}
      >
        <DialogHeader>
          <DialogTitle className="flex flex-wrap items-center gap-2 pr-6 text-lg font-semibold">
            Find tables {badge}
          </DialogTitle>
          <DialogDescription>
            Results open at the displayed commit.
          </DialogDescription>
        </DialogHeader>
        {content}
      </DialogContent>
    </Dialog>
  );
}
