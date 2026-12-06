import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { navigate, useRequest } from "@/lib/api";
import { short } from "@/lib/format";
import { repoHref } from "@/lib/repository-route";
import {
  DatabaseIcon,
  GitCommitIcon,
  SearchIcon,
} from "@primer/octicons-react";
import { useState } from "react";

type DatasetPage = {
  items: {
    id: string;
    owner: string;
    name: string;
    description: string;
    commit: string;
    configurations: number;
    splits: number;
  }[];
  next: string | null;
  unavailable: number;
};

function address(path: string, query: string, after?: string) {
  const params = new URLSearchParams();
  if (query) params.set("q", query);
  if (after) params.set("after", after);
  return params.size ? `${path}?${params}` : path;
}

export default function DatasetCatalog({ url }: { url: URL }) {
  const query = url.searchParams.get("q") ?? "";
  const after = url.searchParams.get("after") ?? undefined;
  const state = useRequest<DatasetPage>(address("/api/datasets", query, after));
  const [search, setSearch] = useState(query);
  return (
    <section className="catalog min-w-0" aria-label="Dataset catalog">
      <header className="section-heading">
        <div>
          <h1>Datasets</h1>
          <p className="text-sm text-muted-foreground">
            Find versioned datasets across repositories you can read.
          </p>
        </div>
      </header>
      <form
        role="search"
        aria-label="Dataset catalog search"
        className="mb-4 flex max-w-xl flex-wrap gap-2"
        onSubmit={(event) => {
          event.preventDefault();
          navigate(address("/-/datasets", search.trim()));
        }}
      >
        <Input
          type="search"
          aria-label="Search datasets"
          placeholder="Repository name or description"
          maxLength={200}
          value={search}
          className="min-w-40 flex-1"
          onChange={(event) => setSearch(event.target.value)}
        />
        <Button type="submit">
          <SearchIcon /> Search
        </Button>
        {query && (
          <Button variant="ghost" asChild>
            <Link href="/-/datasets">Clear search</Link>
          </Button>
        )}
      </form>
      <Result state={state} timingLabel="Dataset catalog">
        {({ items, next, unavailable }) => (
          <>
            {items.length ? (
              <ul className="divide-y rounded-lg border">
                {items.map((dataset) => (
                  <li
                    key={`${dataset.owner}/${dataset.name}`}
                    className="grid gap-2 px-4 py-4 sm:grid-cols-[1fr_auto]"
                  >
                    <div className="min-w-0">
                      <Link
                        className="inline-flex items-center gap-2 break-all font-semibold"
                        href={repoHref(dataset, {
                          view: "datasets",
                          rev: dataset.commit,
                          repository_id: dataset.id,
                        })}
                      >
                        <DatabaseIcon className="shrink-0 text-muted-foreground" />
                        <span>
                          {dataset.owner}/{dataset.name}
                        </span>
                      </Link>
                      {dataset.description && (
                        <p className="mt-1 break-words text-sm text-muted-foreground">
                          {dataset.description}
                        </p>
                      )}
                    </div>
                    <div className="flex flex-wrap items-center gap-3 text-xs text-muted-foreground">
                      <span>
                        {dataset.configurations}{" "}
                        {dataset.configurations === 1
                          ? "configuration"
                          : "configurations"}
                      </span>
                      <span>
                        {dataset.splits}{" "}
                        {dataset.splits === 1 ? "split" : "splits"}
                      </span>
                      <span className="inline-flex items-center gap-1">
                        <GitCommitIcon />
                        <code>{short(dataset.commit)}</code>
                      </span>
                    </div>
                  </li>
                ))}
              </ul>
            ) : (
              <p className="notice" role="status">
                {next || after || unavailable
                  ? "No datasets on this page."
                  : query
                    ? `No datasets match “${query}”.`
                    : "No repositories with dataset manifests were found."}
              </p>
            )}
            {unavailable > 0 && (
              <div
                className="mt-3 flex flex-wrap items-center gap-2 text-sm text-muted-foreground"
                role="status"
              >
                <span>
                  {unavailable}{" "}
                  {unavailable === 1
                    ? "repository could"
                    : "repositories could"}{" "}
                  not be checked.
                </span>
                <Button variant="outline" size="sm" onClick={state.retry}>
                  Retry page
                </Button>
              </div>
            )}
            {(next || after) && (
              <nav
                aria-label="Dataset catalog pages"
                className="mt-4 flex gap-2"
              >
                {after && (
                  <Button asChild size="sm" variant="outline">
                    <Link href={address("/-/datasets", query)}>First page</Link>
                  </Button>
                )}
                {next && (
                  <Button asChild size="sm" variant="outline">
                    <Link href={address("/-/datasets", query, next)}>
                      Next page
                    </Link>
                  </Button>
                )}
              </nav>
            )}
          </>
        )}
      </Result>
    </section>
  );
}
