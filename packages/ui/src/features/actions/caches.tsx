import { useState } from "react";
import {
  ArrowLeft,
  ArrowRight,
  Database,
  RefreshCw,
  Search,
  Trash2,
} from "lucide-react";
import { useMutation } from "@/components/discussion/mutations";
import { RelativeTime } from "@/components/discussion/time";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import {
  Empty,
  EmptyDescription,
  EmptyHeader,
  EmptyMedia,
  EmptyTitle,
} from "@/components/ui/empty";
import {
  InputGroup,
  InputGroupAddon,
  InputGroupInput,
} from "@/components/ui/input-group";
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import { date, formatBytes } from "@/lib/format";
import { repoHref } from "@/lib/repository-route";
import { events } from "./filters";

interface Cache {
  id: string;
  key: string;
  bytes: number;
  last_used_ms: number;
  expires_ms: number;
  run: {
    id: string;
    attempt: number;
    path: string;
    event: string;
    reference: string;
  } | null;
}
interface Inventory {
  caches: Cache[];
  next: number | null;
  usage: {
    entries: number;
    bytes: number;
    max_entries: number;
    max_bytes: number;
  };
}

export function Caches({
  repo,
  csrf,
  before,
}: {
  repo: Repository;
  csrf: string;
  before?: string;
}) {
  const [query, setQuery] = useState("");
  const write = repo.access === "write";
  const mutation = useMutation(csrf, repo);
  const inventory = useRequest<Inventory>(
    write ? endpoint(repo, "actions/caches", { before }) : null,
    repo.id,
  );
  async function remove(id: string) {
    await mutation.run(endpoint(repo, `actions/caches/${id}`), "DELETE", {});
    // The entry can also expire or lose a race with another writer.
    inventory.retry();
  }
  const href = (before?: number) =>
    repoHref(repo, {
      view: "actions",
      storage: "caches",
      before: before?.toString(),
    });
  return (
    <section
      aria-label="Dependency caches"
      className="grid min-w-0 grid-cols-1 content-start gap-3"
    >
      <div className="flex min-h-8 items-center justify-between">
        <h2 className="flex items-center gap-2 text-lg font-semibold">
          <Database className="size-5" />
          Caches
        </h2>
        {write && (
          <Button size="sm" variant="ghost" onClick={inventory.retry}>
            <RefreshCw />
            Refresh
          </Button>
        )}
      </div>
      {!write ? (
        <p className="text-sm">Viewing caches requires write access.</p>
      ) : (
        <>
          {mutation.error && mutation.status !== 404 && (
            <p role="alert" className="text-sm text-destructive">
              {mutation.error}
            </p>
          )}
          <Result state={inventory}>
            {({ caches, next, usage }) => {
              const filter = query.trim().toLowerCase();
              const rows = caches.filter(({ key, run }) =>
                [key, run?.path, run?.reference].some((value) =>
                  value?.toLowerCase().includes(filter),
                ),
              );
              return (
                <>
                  <p className="text-sm text-muted-foreground">
                    {usage.entries.toLocaleString()} of{" "}
                    {usage.max_entries.toLocaleString()} entries ·{" "}
                    {formatBytes(usage.bytes)} of {formatBytes(usage.max_bytes)}{" "}
                    reserved. Crab removes the least recently used entries when
                    space runs low.
                  </p>
                  {!caches.length ? (
                    <Empty className="border border-solid">
                      <EmptyHeader>
                        <EmptyMedia variant="icon">
                          <Database />
                        </EmptyMedia>
                        <EmptyTitle>No saved caches</EmptyTitle>
                        <EmptyDescription>
                          Entries appear here after a job that uses{" "}
                          <code>actions/cache@v4</code> succeeds.
                        </EmptyDescription>
                      </EmptyHeader>
                    </Empty>
                  ) : (
                    <>
                      <InputGroup>
                        <InputGroupAddon>
                          <Search />
                        </InputGroupAddon>
                        <InputGroupInput
                          aria-label="Search caches on this page"
                          placeholder="Filter caches on this page"
                          value={query}
                          onChange={(e) => setQuery(e.target.value)}
                        />
                      </InputGroup>
                      <ul className="divide-y overflow-hidden rounded-lg border">
                        {!rows.length && (
                          <li className="p-6 text-center text-sm text-muted-foreground">
                            No matching caches on this page.
                          </li>
                        )}
                        {rows.map((cache) => (
                          <li
                            key={cache.id}
                            className="flex flex-wrap items-center justify-between gap-3 px-4 py-3"
                          >
                            <div className="grid min-w-0 flex-1 basis-52 gap-1">
                              <strong className="text-sm wrap-anywhere">
                                {cache.key}
                              </strong>
                              {cache.run && (
                                <Link
                                  className="w-fit text-xs wrap-anywhere"
                                  href={repoHref(repo, {
                                    view: "actions",
                                    run: cache.run.id,
                                    attempt: String(cache.run.attempt),
                                    storage: "caches",
                                    before,
                                  })}
                                >
                                  {cache.run.path.split("/").at(-1)} ·{" "}
                                  {events.get(cache.run.event) ??
                                    cache.run.event}{" "}
                                  ·{" "}
                                  {cache.run.reference.replace(
                                    /^refs\/heads\//,
                                    "",
                                  )}
                                </Link>
                              )}
                              <span className="text-xs text-muted-foreground">
                                {formatBytes(cache.bytes)} · Last used{" "}
                                <RelativeTime value={cache.last_used_ms} /> ·
                                Expires {date(cache.expires_ms / 1000)}
                              </span>
                            </div>
                            {!repo.archived && (
                              <Popover>
                                <PopoverTrigger asChild>
                                  <Button
                                    size="icon-sm"
                                    variant="ghost"
                                    title="Remove cache"
                                    aria-label={"Remove cache " + cache.key}
                                    disabled={mutation.pending}
                                  >
                                    <Trash2 />
                                  </Button>
                                </PopoverTrigger>
                                <PopoverContent
                                  align="end"
                                  className="grid gap-3 text-sm"
                                >
                                  <strong className="wrap-anywhere">
                                    Remove {cache.key}?
                                  </strong>
                                  <p className="text-muted-foreground">
                                    Later jobs miss this key and can save it
                                    again. Restores that already started finish
                                    normally.
                                  </p>
                                  <Button
                                    variant="destructive"
                                    disabled={mutation.pending}
                                    onClick={() => remove(cache.id)}
                                  >
                                    Remove cache
                                  </Button>
                                </PopoverContent>
                              </Popover>
                            )}
                          </li>
                        ))}
                      </ul>
                    </>
                  )}
                  {(before || next) && (
                    <nav
                      aria-label="Cache pages"
                      className="flex justify-center gap-2"
                    >
                      {before && (
                        <Button asChild variant="outline" size="sm">
                          <Link href={href()}>
                            <ArrowLeft />
                            Newest caches
                          </Link>
                        </Button>
                      )}
                      {next && (
                        <Button asChild variant="outline" size="sm">
                          <Link href={href(next)}>
                            Older caches
                            <ArrowRight />
                          </Link>
                        </Button>
                      )}
                    </nav>
                  )}
                </>
              );
            }}
          </Result>
        </>
      )}
    </section>
  );
}
