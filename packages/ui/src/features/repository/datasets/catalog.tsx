import { useState } from "react";
import { Checkbox } from "@/components/ui/checkbox";
import { Label } from "@/components/ui/label";
import {
  Dialog,
  DialogContent,
  DialogTitle,
  DialogDescription,
  DialogHeader,
  DialogFooter,
  DialogTrigger,
} from "@/components/ui/dialog";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import {
  BookmarkIcon,
  DatabaseIcon,
  GitCommitIcon,
  SearchIcon,
  FilterIcon,
  ListUnorderedIcon,
  TableIcon,
  XIcon,
} from "@primer/octicons-react";
import { FieldSelect } from "@/components/ui/field-select";
import { Card } from "@/components/ui/card";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { navigate, request, useRequest } from "@/lib/api";
import { short } from "@/lib/format";
import { repoHref } from "@/lib/repository-route";
import { DatasetTags, tagLabel } from "./overview";

type DatasetPage = {
  matches: number;
  partial: boolean;
  facets?: string[];
  counts?: Record<string, number>;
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

type Search = { query: string; tags: string[]; sort: string; list: boolean };

function address(search: Search, after?: string, api = false) {
  const params = new URLSearchParams();
  if (search.query) params.set("q", search.query);
  for (const tag of search.tags) params.append("tag", tag);
  if (search.sort !== "name") params.set("sort", search.sort);
  if (search.list && !api) params.set("view", "list");
  if (after) params.set("after", after);
  const path = api ? "/api/datasets" : "/-/datasets";
  return params.size ? path + "?" + params : path;
}

async function catalogPage(...args: Parameters<typeof request>) {
  // A successful cold read populates the revision-aware index. Rechecking
  // the same URL keeps counts, grants and facets on one catalog snapshot.
  const seen = new Set<string>();
  for (;;) {
    const result = await request<DatasetPage>(...args);
    const { items, partial, unavailable, next } = result.data;
    if (
      items.length ||
      !partial ||
      unavailable ||
      !next ||
      seen.has(next) ||
      seen.size === 2
    )
      return result;
    seen.add(next);
  }
}

function Facets({
  search,
  choices,
  counts,
  partial,
}: {
  partial?: boolean;
  search: Search;
  choices: Set<string>;
  counts?: Record<string, number>;
}) {
  const [open, setOpen] = useState(false);
  const [draft, setDraft] = useState(search.tags);
  const groups = new Map<string, string[]>();
  for (const tag of choices) {
    const group = tagLabel(tag).split(" · ")[0];
    const groupTags = groups.get(group) ?? [];
    groupTags.push(tag);
    groups.set(group, groupTags);
  }
  return (
    <Dialog
      open={open}
      onOpenChange={(value) => {
        if (value) setDraft(search.tags);
        setOpen(value);
      }}
    >
      <DialogTrigger asChild>
        <Button variant="outline" type="button">
          <FilterIcon /> Filters
          {search.tags.length ? " (" + search.tags.length + ")" : ""}
        </Button>
      </DialogTrigger>
      <DialogContent className="max-h-[90dvh] grid-rows-[auto_minmax(0,1fr)_auto] max-sm:top-auto max-sm:bottom-0 max-sm:max-w-full max-sm:translate-y-0 max-sm:rounded-b-none sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>Filter datasets</DialogTitle>
          <DialogDescription>
            Match any choice within each group and all selected groups. Counts
            reflect applied filters{" "}
            {partial ? "in the checked results only" : "across the catalog"}.
          </DialogDescription>
        </DialogHeader>
        <div className="grid gap-4 overflow-y-auto px-1">
          {[...groups].map(([label, values]) => (
            <fieldset key={label} className="min-w-0">
              <legend className="mb-1 font-semibold">{label}</legend>
              <div className="grid grid-cols-2 gap-x-4">
                {values.map((tag) => (
                  <Label
                    key={tag}
                    className="flex min-h-9 min-w-0 items-center gap-2 py-1"
                  >
                    <Checkbox
                      aria-description={
                        counts &&
                        `${counts[tag] ?? 0} ${partial ? "in checked results" : "across the catalog"}`
                      }
                      checked={draft.includes(tag)}
                      disabled={draft.length >= 16 && !draft.includes(tag)}
                      onCheckedChange={(on) =>
                        setDraft(
                          on ? [...draft, tag] : draft.filter((t) => t !== tag),
                        )
                      }
                    />
                    <span className="min-w-0 break-all">
                      {tagLabel(tag).split(" · ").slice(1).join(" · ")}
                    </span>
                    {counts && (
                      <span
                        aria-hidden="true"
                        className="ml-auto text-xs tabular-nums text-muted-foreground"
                      >
                        {counts[tag] ?? 0}
                      </span>
                    )}
                  </Label>
                ))}
              </div>
            </fieldset>
          ))}
          {draft.length >= 16 && <p role="status">Select up to 16 filters.</p>}
        </div>
        <DialogFooter className="flex-row justify-between">
          <Button variant="ghost" onClick={() => setDraft([])}>
            Reset
          </Button>
          <Button
            onClick={() => {
              setOpen(false);
              navigate(address({ ...search, tags: draft }));
            }}
          >
            Apply filters
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

function SavedSearches({
  account,
  search,
}: {
  account: string | null;
  search: Search;
}) {
  const key = JSON.stringify(["crab:dataset-searches", account]);
  const [saved, setSaved] = useState<string[]>(() => {
    try {
      const links: unknown = JSON.parse(localStorage.getItem(key) ?? "[]");
      if (Array.isArray(links))
        return links
          .filter(
            (link): link is string =>
              typeof link === "string" && link.startsWith("/-/datasets?"),
          )
          .slice(0, 20);
    } catch {
      /* Browsers can restrict storage. Saving reports the failure. */
    }
    return [];
  });
  const [failed, setFailed] = useState(false);
  const href = address(search);
  function save(next: string[]) {
    try {
      localStorage.setItem(key, JSON.stringify(next));
      setSaved(next);
      setFailed(false);
    } catch {
      setFailed(true);
    }
  }
  const active = saved.includes(href);
  return (
    <>
      {(search.query || search.tags.length > 0) && (
        <Button
          size="sm"
          variant="ghost"
          disabled={!active && saved.length >= 20}
          onClick={() =>
            save(
              active ? saved.filter((item) => item !== href) : [href, ...saved],
            )
          }
        >
          <BookmarkIcon />
          {active ? "Unsave search" : "Save search"}
        </Button>
      )}
      {saved.length > 0 && (
        <FieldSelect
          label="Saved dataset searches"
          className="max-w-52"
          value=""
          onValueChange={navigate}
          options={[
            { value: "", label: "Saved searches (" + saved.length + ")" },
            ...saved.map((link) => {
              const params = new URL(link, location.origin).searchParams;
              return {
                value: link,
                label: [
                  params.get("q"),
                  ...params.getAll("tag").map(tagLabel),
                  params.get("sort"),
                  params.get("view"),
                ]
                  .filter(Boolean)
                  .join(" · "),
              };
            }),
          ]}
        />
      )}
      {!active && saved.length >= 20 && (
        <span role="status">Remove a saved search to save another.</span>
      )}
      {failed && (
        <span role="alert">
          Could not save on this device. Bookmark the page to keep your search.
        </span>
      )}
    </>
  );
}

export default function DatasetCatalog({
  url,
  account,
}: {
  url: URL;
  account: string | null;
}) {
  const query = url.searchParams.get("q") ?? "";
  const tags = [...new Set(url.searchParams.getAll("tag"))];
  const sort = url.searchParams.get("sort") ?? "name";
  const list = url.searchParams.get("view") === "list";
  const after = url.searchParams.get("after") ?? undefined;
  const search = { query, tags, sort, list };
  const state = useRequest<DatasetPage>(
    address(search, after, true),
    undefined,
    catalogPage,
  );
  const choices = new Set([...(state.data?.facets ?? []), ...tags]);
  const addTag = (tag: string) =>
    address({
      ...search,
      tags: tags.includes(tag) || tags.length >= 16 ? tags : [...tags, tag],
    });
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
          navigate(address({ ...search, query: String(form.get("q")).trim() }));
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
          <Facets
            search={search}
            choices={choices}
            counts={state.data?.counts}
            partial={state.data?.partial}
          />
        )}
        {choices.size > 0 && tags.length < 2 && (
          <FieldSelect
            label="Filter datasets"
            className="sm:max-w-72"
            value={tags[0] ?? ""}
            onValueChange={(value) =>
              navigate(value ? addTag(value) : address({ ...search, tags: [] }))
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
        {(query || tags.length > 0) && (
          <Button variant="ghost" asChild>
            <Link href="/-/datasets">Clear filters</Link>
          </Button>
        )}
      </form>
      {tags.length > 0 && (
        <nav
          aria-label="Active dataset filters"
          className="mb-3 flex flex-wrap gap-1.5"
        >
          {tags.map((tag) => (
            <Button
              asChild
              variant="secondary"
              size="sm"
              key={tag}
              className="h-auto min-h-8 max-w-full whitespace-normal break-all"
            >
              <Link
                aria-label={"Remove " + tagLabel(tag)}
                href={address({
                  ...search,
                  tags: tags.filter((t) => t !== tag),
                })}
              >
                {tagLabel(tag)}
                <XIcon />
              </Link>
            </Button>
          ))}
        </nav>
      )}
      <div className="mb-3 flex flex-wrap items-center gap-2">
        <FieldSelect
          label="Sort datasets"
          value={sort}
          onValueChange={(sort) => navigate(address({ ...search, sort }))}
          options={{
            name: "Repository name",
            relevance: "Relevance",
            updated: "Repository metadata updated",
          }}
        />
        <ToggleGroup
          type="single"
          variant="outline"
          spacing={0}
          size="sm"
          aria-label="Dataset layout"
          value={list ? "list" : "grid"}
          onValueChange={(value) => {
            if (value)
              navigate(address({ ...search, list: value === "list" }, after));
          }}
        >
          <ToggleGroupItem value="grid" aria-label="Grid view">
            <TableIcon />
          </ToggleGroupItem>
          <ToggleGroupItem value="list" aria-label="List view">
            <ListUnorderedIcon />
          </ToggleGroupItem>
        </ToggleGroup>
        <SavedSearches key={account} account={account} search={search} />
        {state.data && (
          <span role="status" className="ml-auto text-xs text-muted-foreground">
            {state.data.matches}{" "}
            {state.data.matches === 1 ? "match" : "matches"}{" "}
            {state.data.partial ? "in checked results" : "across the catalog"}
          </span>
        )}
      </div>
      <Result state={state} timingLabel="Dataset catalog">
        {({ items, next, unavailable }) => (
          <>
            {items.length ? (
              <ul
                aria-label="Dataset results"
                className={list ? "grid gap-2" : "grid gap-3 lg:grid-cols-2"}
              >
                {items.map((dataset) => (
                  <li
                    key={`${dataset.owner}/${dataset.name}`}
                    className="min-w-0"
                  >
                    <Card
                      className={
                        list
                          ? "grid items-center gap-3 p-3 lg:grid-cols-[1fr_1fr_auto]"
                          : "h-full gap-3 p-4 transition-shadow hover:ring-foreground/30"
                      }
                    >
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
                      <DatasetTags tags={dataset.tags} href={addTag} />
                      <div
                        className={
                          list
                            ? "flex flex-wrap gap-2 text-xs text-muted-foreground lg:flex-col"
                            : "mt-auto flex flex-wrap items-center gap-3 border-t pt-3 text-xs text-muted-foreground"
                        }
                      >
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
                  ? next
                    ? "No datasets on this page. Continue to check more repositories."
                    : "No datasets on this page."
                  : tags.length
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
                    <Link href={address(search)}>First page</Link>
                  </Button>
                )}
                {next && (
                  <Button asChild size="sm" variant="outline">
                    <Link href={address(search, next)}>Next page</Link>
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
