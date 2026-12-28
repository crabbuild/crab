import { Disclosure } from "@/components/ui/collapsible";
import { Badge } from "@/components/ui/badge";
import { Link } from "@/components/navigation/link";
import { formatCount } from "@/lib/format";
import type { Repository } from "@/lib/api";
import { DatabaseIcon } from "@primer/octicons-react";
import type { DatasetManifest, DatasetSplit } from "./model";

const labels = new Map([
  ["format", "Format"],
  ["modality", "Modality"],
  ["language", "Language"],
  ["license", "License"],
  ["task_categories", "Task"],
  ["size_categories", "Size"],
]);

export function tagLabel(tag: string) {
  const at = tag.indexOf(":");
  const key = tag.slice(0, at);
  const value = tag.slice(at + 1);
  return [
    labels.get(key) ?? key,
    key === "format" ? value.toUpperCase() : value,
  ].join(" · ");
}

export function DatasetTags({
  tags,
  query,
}: {
  tags?: string[];
  query?: string;
}) {
  if (!tags?.length) return null;
  return (
    <div className="flex min-w-0 flex-wrap gap-1.5 text-xs">
      {tags.map((tag) => {
        const params = new URLSearchParams();
        if (query) params.set("q", query);
        params.set("tag", tag);
        return (
          <Badge
            asChild
            key={tag}
            variant="outline"
            className="h-auto max-w-full rounded-md bg-background py-1 break-all whitespace-normal text-muted-foreground hover:border-foreground"
          >
            <Link
              href={"/-/datasets?" + params}
              aria-label={"Find datasets · " + tagLabel(tag)}
            >
              {tagLabel(tag)}
            </Link>
          </Badge>
        );
      })}
    </div>
  );
}

export function DatasetOverview({
  repo,
  manifest,
  selected,
  href,
}: {
  repo: Repository;
  manifest: DatasetManifest;
  selected: DatasetSplit;
  href: (selection: Record<string, string>) => string;
}) {
  const configs = new Set(manifest.splits.map((s) => s.config));
  return (
    <section
      aria-label="Dataset overview"
      className="min-w-0 rounded-lg border bg-muted/20 px-3 py-2"
    >
      <Disclosure
        className="peer min-w-0 text-sm"
        summaryClassName="w-full min-w-0 gap-2"
        summary={
          <>
            <DatabaseIcon className="shrink-0" />
            <span
              className="min-w-0 flex-1 truncate font-semibold"
              title={repo.owner + "/" + repo.name}
            >
              {repo.owner}/{repo.name}
            </span>
            {repo.visibility && (
              <Badge
                variant="outline"
                className="hidden capitalize sm:inline-flex"
              >
                {repo.visibility}
              </Badge>
            )}
            <span className="text-xs font-medium text-muted-foreground">
              {formatCount(configs.size, "configuration")} ·{" "}
              {formatCount(manifest.splits.length, "split")}
            </span>
          </>
        }
      >
        {repo.description && (
          <p className="mt-2 text-sm break-words text-muted-foreground">
            {repo.description}
          </p>
        )}
        <nav
          aria-label="All dataset splits"
          className="mt-2 max-h-60 divide-y overflow-auto rounded-md border bg-background"
        >
          {manifest.splits.map((s) => (
            <Link
              key={JSON.stringify([s.config, s.split])}
              href={href({ config: s.config, split: s.split })}
              aria-current={s === selected ? "page" : undefined}
              className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1 px-3 py-2 hover:bg-muted aria-[current=page]:bg-accent"
            >
              <span className="break-all">
                {s.config} / <strong>{s.split}</strong>
              </span>
              <span className="text-xs text-muted-foreground">
                {s.sharded
                  ? "Sharded Parquet"
                  : formatCount(s.files.length, "file")}{" "}
                · {s.viewer ? "Rows" : "No row viewer"}
              </span>
            </Link>
          ))}
        </nav>
      </Disclosure>
      {manifest.tags?.length ? (
        <div className="mt-2 hidden peer-data-[state=open]:block sm:block">
          <DatasetTags tags={manifest.tags} />
        </div>
      ) : null}
    </section>
  );
}
