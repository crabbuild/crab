import { Disclosure } from "@/components/ui/collapsible";
import { Badge } from "@/components/ui/badge";
import { Link } from "@/components/navigation/link";
import { formatCount, formatBytes, short } from "@/lib/format";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import type { DatasetJobState } from "@/lib/contracts";
import { useState } from "react";
import { Button } from "@/components/ui/button";
import {
  Table,
  TableHeader,
  TableRow,
  TableHead,
  TableBody,
  TableCell,
} from "@/components/ui/table";
import { repoHref } from "@/lib/repository-route";
import { columnTypes } from "./profile";
import { PreparationBadge, matchingJob } from "./preparation";
import type { useSplitIndex } from "./indexed-rows";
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

type Summaries = {
  commit: string;
  offset: number;
  summaries: {
    config: string;
    split: string;
    state: DatasetJobState | null;
    rows: number | null;
    converted_bytes: number | null;
  }[];
};

const PAGE_SIZE = 16;

type OverviewProps = {
  repo: Repository;
  manifest: DatasetManifest;
  selected: DatasetSplit;
  indexState: ReturnType<typeof useSplitIndex>;
};

export function DatasetOverview(props: OverviewProps) {
  const { repo, manifest } = props;
  const [open, setOpen] = useState(false);
  const configs = new Set(manifest.splits.map((s) => s.config));
  return (
    <section
      aria-label="Dataset overview"
      className="min-w-0 rounded-lg border bg-muted/20 px-3 py-2"
    >
      <Disclosure
        onOpenChange={setOpen}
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
            <span className="hidden text-xs text-muted-foreground sm:inline">
              Overview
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
        {open && <SplitDetails {...props} />}
      </Disclosure>
      {manifest.tags?.length ? (
        <div className="mt-2 hidden peer-data-[state=open]:block sm:block">
          <DatasetTags tags={manifest.tags} />
        </div>
      ) : null}
    </section>
  );
}

function SplitDetails({
  repo,
  manifest,
  selected,
  indexState: { state, profile },
}: OverviewProps) {
  const { commit, splits } = manifest;
  const [offset, setOffset] = useState(
    () => Math.floor(splits.indexOf(selected) / PAGE_SIZE) * PAGE_SIZE,
  );
  const page = splits.slice(offset, offset + PAGE_SIZE);
  const index = state.data;
  const ready =
    index?.state === "ready" && index.commit === commit ? index : undefined;
  const job =
    index?.state === "pending"
      ? matchingJob(index.job, commit, selected.config, selected.split)
      : undefined;
  // Rows already observes the active index. Fetch other split states as a
  // single snapshot only while the comparison is open.
  const observing = !!(state.loading || index || state.error);
  const compare = page.some((s) => s.viewer && (s !== selected || !observing));
  const batch = useRequest<Summaries>(
    compare
      ? endpoint(repo, "datasets/splits", {
          rev: commit,
          summary_offset: String(offset),
        })
      : null,
    repo.id,
  );
  const summaries =
    batch.data?.commit === commit && batch.data.offset === offset
      ? batch.data.summaries
      : undefined;
  function href(s: DatasetSplit, column?: number) {
    return repoHref(repo, {
      view: "datasets",
      rev: commit,
      repository_id: repo.id,
      config: s.config,
      split: s.split,
      ...(column === undefined
        ? {}
        : { panel: "profile", column: String(column) }),
    });
  }
  return (
    <>
      {repo.description && (
        <p className="mt-2 text-sm break-words text-muted-foreground">
          {repo.description}
        </p>
      )}
      <div className="mt-3 flex flex-wrap items-center gap-2 text-xs">
        <span className="font-medium break-all">
          {selected.config} / {selected.split}
        </span>
        <Link
          className="font-mono text-muted-foreground underline"
          href={href(selected)}
          title={commit}
        >
          {short(commit)}
        </Link>
        {ready && (
          <>
            <Badge variant="secondary">{formatCount(ready.rows, "row")}</Badge>
            {profile && (
              <Badge variant="secondary">
                {formatCount(profile.columns.length, "field")}
                {profile.truncated && " shown"}
              </Badge>
            )}
            {ready.converted_bytes != null && (
              <span>
                Converted Parquet · {formatBytes(ready.converted_bytes)}
              </span>
            )}
          </>
        )}
      </div>
      {profile && profile.columns.length > 0 && (
        <nav
          aria-label="Profile fields"
          className="mt-2 flex flex-wrap gap-1.5"
        >
          {profile.columns.slice(0, 8).map((field, i) => {
            const labels =
              profile.class_names &&
              Object.hasOwn(profile.class_names, field.name)
                ? profile.class_names[field.name]
                : undefined;
            const kinds = columnTypes(field);
            return (
              <Badge
                variant="outline"
                asChild
                key={field.name}
                className="h-auto max-w-full rounded-md bg-background py-1 hover:border-foreground"
              >
                <Link href={href(selected, i)}>
                  <span className="truncate">
                    {field.name || "Unnamed column"}
                  </span>
                  <span className="text-muted-foreground">
                    ·{" "}
                    {labels
                      ? formatCount(labels.length, "label")
                      : kinds.length > 1
                        ? "mixed"
                        : (kinds[0] ?? "null")}
                  </span>
                </Link>
              </Badge>
            );
          })}
          {profile.columns.length > 8 && (
            <Link
              className="self-center text-xs underline"
              href={href(selected, 8)}
            >
              More fields
            </Link>
          )}
        </nav>
      )}
      <div
        key={offset}
        className="mt-3 rounded-md border bg-background [&>[data-slot=table-container]]:max-h-72"
      >
        <Table aria-label="Dataset splits" className="text-xs">
          <TableHeader className="sticky top-0 bg-background">
            <TableRow>
              <TableHead className="h-8">Configuration / split</TableHead>
              <TableHead className="h-8">Viewer</TableHead>
              <TableHead className="h-8 text-right">Rows</TableHead>
              <TableHead className="hidden h-8 text-right sm:table-cell">
                Converted Parquet
              </TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {page.map((s, i) => {
              const active = s === selected;
              const live = active && observing;
              const summary = summaries?.[i];
              const record =
                summary?.config === s.config && summary.split === s.split
                  ? summary
                  : undefined;
              const detail = live ? ready : record;
              const status = live
                ? (ready?.state ?? job?.state)
                : record?.state;
              const loading = live ? state.loading : batch.loading;
              return (
                <TableRow
                  key={JSON.stringify([s.config, s.split])}
                  data-state={active ? "selected" : undefined}
                >
                  <TableCell className="break-all whitespace-normal">
                    <Link
                      href={href(s)}
                      aria-current={active ? "page" : undefined}
                      className="font-medium hover:underline"
                    >
                      {s.config} / <strong>{s.split}</strong>
                    </Link>
                    <span className="block text-muted-foreground">
                      {s.sharded
                        ? "Sharded Parquet"
                        : formatCount(s.files.length, "file")}
                    </span>
                  </TableCell>
                  <TableCell>
                    {!s.viewer ? (
                      "Files only"
                    ) : status ? (
                      <PreparationBadge state={status} />
                    ) : loading ? (
                      "Checking…"
                    ) : live && index?.state === "pending" && !index.job ? (
                      "Not prepared"
                    ) : (
                      "Unknown"
                    )}
                  </TableCell>
                  <TableCell className="text-right tabular-nums">
                    {detail?.rows?.toLocaleString() ?? "—"}
                  </TableCell>
                  <TableCell className="hidden text-right tabular-nums sm:table-cell">
                    {detail?.converted_bytes != null
                      ? formatBytes(detail.converted_bytes)
                      : "—"}
                  </TableCell>
                </TableRow>
              );
            })}
          </TableBody>
        </Table>
      </div>
      {compare && (batch.error || (batch.data && !summaries)) && (
        <p role="alert" className="mt-2 text-xs">
          Could not confirm split status for this commit. Refresh the
          comparison.
        </p>
      )}
      {(compare || splits.length > PAGE_SIZE) && (
        <div className="mt-2 flex flex-wrap items-center justify-end gap-2 text-xs">
          {compare && (
            <Button
              variant="outline"
              size="sm"
              className="mr-auto"
              aria-label="Refresh comparison"
              onClick={batch.retry}
              disabled={batch.loading}
            >
              Refresh
            </Button>
          )}
          {splits.length > PAGE_SIZE && (
            <>
              <span className="tabular-nums">
                {offset + 1}–{offset + page.length} of {splits.length}
              </span>
              <Button
                size="sm"
                variant="outline"
                aria-label="Previous splits"
                disabled={!offset}
                onClick={() => setOffset(offset - PAGE_SIZE)}
              >
                Previous
              </Button>
              <Button
                size="sm"
                variant="outline"
                aria-label="Next splits"
                disabled={offset + page.length >= splits.length}
                onClick={() => setOffset(offset + PAGE_SIZE)}
              >
                Next
              </Button>
            </>
          )}
        </div>
      )}
    </>
  );
}
