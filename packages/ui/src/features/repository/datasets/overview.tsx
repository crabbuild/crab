import { Link } from "@/components/navigation/link";
import { formatCount, short } from "@/lib/format";
import type { Repository } from "@/lib/api";
import {
  ChevronDownIcon,
  DatabaseIcon,
  GitCommitIcon,
} from "@primer/octicons-react";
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
          <Link
            key={tag}
            href={"/-/datasets?" + params}
            className="max-w-full rounded-md border bg-background px-2 py-1 break-all text-muted-foreground hover:border-foreground hover:text-foreground"
            aria-label={"Find datasets · " + tagLabel(tag)}
          >
            {tagLabel(tag)}
          </Link>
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
      className="min-w-0 space-y-2 rounded-lg border bg-gradient-to-br from-muted/40 to-background px-4 py-3"
    >
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        <h2 className="m-0 flex min-w-0 items-center gap-2 text-base font-semibold">
          <DatabaseIcon className="shrink-0" />
          <span className="break-all">
            {repo.owner}/{repo.name}
          </span>
        </h2>
        {repo.visibility && (
          <span className="rounded border px-1.5 text-xs capitalize">
            {repo.visibility}
          </span>
        )}
        <span className="inline-flex items-center gap-1 text-xs text-muted-foreground sm:ml-auto">
          <GitCommitIcon />
          <code title={manifest.commit}>{short(manifest.commit)}</code>
        </span>
      </div>
      {repo.description && (
        <p className="m-0 line-clamp-2 text-sm break-words text-muted-foreground">
          {repo.description}
        </p>
      )}
      <DatasetTags tags={manifest.tags} />
      <details className="group text-sm">
        <summary className="flex w-fit cursor-pointer list-none items-center gap-2 font-medium">
          {formatCount(configs.size, "configuration")} ·{" "}
          {formatCount(manifest.splits.length, "split")}
          <ChevronDownIcon className="group-open:rotate-180" />
        </summary>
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
      </details>
    </section>
  );
}
