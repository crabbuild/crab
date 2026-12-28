import { FieldSelect } from "@/components/ui/field-select";
import { Card } from "@/components/ui/card";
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
import { DatasetTags, tagLabel } from "./overview";

type DatasetPage = {
  facets?: string[];
  items: {
    tags?: string[];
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

function address(path: string, query: string, tag: string, after?: string) {
  const params = new URLSearchParams();
  if (query) params.set("q", query);
  if (tag) params.set("tag", tag);
  if (after) params.set("after", after);
  return params.size ? `${path}?${params}` : path;
}

export default function DatasetCatalog({ url }: { url: URL }) {
  const query = url.searchParams.get("q") ?? "";
  const tag = url.searchParams.get("tag") ?? "";
  const after = url.searchParams.get("after") ?? undefined;
  const state = useRequest<DatasetPage>(
    address("/api/datasets", query, tag, after),
  );
  const choices = new Set(state.data?.facets);
  if (tag) choices.add(tag);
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
        className="mb-4 flex min-w-0 flex-wrap gap-2"
        onSubmit={(event) => {
          event.preventDefault();
          const form = new FormData(event.currentTarget);
          navigate(address("/-/datasets", String(form.get("q")).trim(), tag));
        }}
      >
        <Input
          type="search"
          aria-label="Search datasets"
          placeholder="Repository name or description"
          maxLength={200}
          name="q"
          defaultValue={query}
          className="min-w-40 flex-1"
        />
        <Button type="submit">
          <SearchIcon /> Search
        </Button>
        {choices.size > 0 && (
          <FieldSelect
            label="Filter datasets"
            className="sm:max-w-72"
            value={tag}
            onValueChange={(value) =>
              navigate(address("/-/datasets", query, value))
            }
            options={[
              { value: "", label: "All metadata" },
              ...Array.from(choices, (value) => ({
                value,
                label: tagLabel(value),
              })),
            ]}
          />
        )}
        {(query || tag) && (
          <Button variant="ghost" asChild>
            <Link href="/-/datasets">Clear filters</Link>
          </Button>
        )}
      </form>
      <Result state={state} timingLabel="Dataset catalog">
        {({ items, next, unavailable }) => (
          <>
            {items.length ? (
              <ul className="grid gap-3 lg:grid-cols-2">
                {items.map((dataset) => (
                  <li
                    key={`${dataset.owner}/${dataset.name}`}
                    className="min-w-0"
                  >
                    <Card className="h-full gap-3 p-4 transition-shadow hover:ring-foreground/30">
                      <div className="min-w-0">
                        <Link
                          className="inline-flex max-w-full items-center gap-2 break-all font-semibold hover:underline"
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
                          <p className="mt-1 line-clamp-3 break-words text-sm text-muted-foreground">
                            {dataset.description}
                          </p>
                        )}
                      </div>
                      <DatasetTags tags={dataset.tags} query={query} />
                      <div className="mt-auto flex flex-wrap items-center gap-3 border-t pt-3 text-xs text-muted-foreground">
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
                    </Card>
                  </li>
                ))}
              </ul>
            ) : (
              <p className="notice" role="status">
                {next || after || unavailable
                  ? "No datasets on this page."
                  : tag
                    ? "No datasets match this filter."
                    : query
                      ? `No datasets match “${query}”.`
                      : "No datasets found. Add a README with dataset configurations or upload supported data files to a repository."}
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
                    <Link href={address("/-/datasets", query, tag)}>
                      First page
                    </Link>
                  </Button>
                )}
                {next && (
                  <Button asChild size="sm" variant="outline">
                    <Link href={address("/-/datasets", query, tag, next)}>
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
