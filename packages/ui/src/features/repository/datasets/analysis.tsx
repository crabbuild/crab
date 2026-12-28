import { lazy, Suspense, useEffect, useRef, useState } from "react";
import { DatabaseIcon, DownloadIcon } from "@primer/octicons-react";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import { endpoint, requestExactIntegers } from "@/lib/api";
import { formatBytes, formatCount, short } from "@/lib/format";
import { useRequestLifetime } from "@/lib/request-lifetime";
import { rowRequest, type Selection, type Sort } from "./filters";
import { allMatches, selectionCsv, snapshot, type RowPage } from "./selection";
import type { StudioView } from "./views";

const Workbench = lazy(() =>
  import("../files/previews/data/workbench").then((module) => ({
    default: module.DataWorkbench,
  })),
);

import { Exports } from "./exports";
type Props = {
  csrf: string;
  view: StudioView;
  page: RowPage;
  selection: Selection;
  sort?: Sort;
  columns?: string;
};

export function Analysis(props: Props) {
  return (
    <Dialog>
      <DialogTrigger asChild>
        <Button size="sm" variant="outline">
          <DatabaseIcon /> Analyze &amp; export
        </Button>
      </DialogTrigger>
      <DialogContent className="max-h-[92dvh] overflow-y-auto sm:max-w-5xl">
        <SelectionAnalysis {...props} />
      </DialogContent>
    </Dialog>
  );
}

function SelectionAnalysis({
  view,
  page,
  selection,
  sort,
  columns,
  csrf,
}: Props) {
  const { repo, rev, config, split, account } = view;
  const [result, setResult] = useState<ReturnType<typeof snapshot>>();
  const [all, setAll] = useState(false);
  const [sql, setSql] = useState(false);
  const [progress, setProgress] = useState<number>();
  const [error, setError] = useState("");
  const controller = useRef<AbortController | null>(null);
  const capture = useRequestLifetime({ scope: repo.id, route: true });
  useEffect(() => () => controller.current?.abort(), []);
  const busy = progress !== undefined;
  async function prepare(every: boolean) {
    if (controller.current) return;
    const active = new AbortController();
    controller.current = active;
    const lifetime = capture(() => controller.current === active);
    setSql(false);
    setError("");
    setResult(undefined);
    setAll(every);
    setProgress(0);
    try {
      const { action, ...predicate } = rowRequest(selection, sort);
      const data = every
        ? await allMatches(
            page,
            async (position) => {
              const url = endpoint(repo, "datasets/" + action, {
                rev,
                config,
                split,
                columns,
                ...predicate,
                ...position,
                length: "100",
              });
              const response = await requestExactIntegers<RowPage>(
                url,
                active.signal,
                repo.id,
                undefined,
                undefined,
                lifetime.current,
              );
              lifetime.check();
              return response.data;
            },
            setProgress,
          )
        : snapshot(page.rows);
      lifetime.check();
      if (!data.rows.length) setError("No rows to analyze.");
      else setResult(data);
    } catch (reason) {
      if (lifetime.current() && !active.signal.aborted)
        setError(
          reason instanceof Error
            ? reason.message
            : "Could not load all matches. Retry the selection.",
        );
    } finally {
      if (lifetime.current()) setProgress(undefined);
      controller.current = null;
    }
  }
  function download(format: "jsonl" | "csv") {
    if (!result) return;
    const blob =
      format === "jsonl"
        ? new Blob([result.bytes], { type: "application/x-ndjson" })
        : new Blob([selectionCsv(result)], { type: "text/csv;charset=utf-8" });
    const a = document.createElement("a");
    a.href = URL.createObjectURL(blob);
    a.download =
      [repo.name, config, split, short(rev), all ? "matches" : "page"].join(
        "-",
      ) +
      "." +
      format;
    a.click();
    window.setTimeout(() => URL.revokeObjectURL(a.href), 60000);
  }
  const scope = JSON.stringify([
    "selection",
    account,
    repo.id,
    rev,
    config,
    split,
  ]);
  return (
    <>
      <DialogHeader className="min-w-0 pr-6 text-left">
        <DialogTitle>Analyze &amp; export</DialogTitle>
        <DialogDescription className="break-all">
          {config} / {split} · {short(rev)} ·{" "}
          {selection.action === "search"
            ? "Search “" + selection.query + "”"
            : selection.action === "filter"
              ? formatCount(selection.conditions.length, "condition")
              : "All rows"}
          {sort && " · " + sort.column + (sort.descending ? " ↓" : " ↑")}
          {columns && " · Projected columns"}
        </DialogDescription>
      </DialogHeader>
      {repo.can_admin && !repo.archived && (
        <Exports
          view={view}
          rows={page.rows.length}
          csrf={csrf}
          matches={{ selection, sort, columns }}
        />
      )}
      <div className="min-w-0 space-y-2">
        <p className="text-xs text-muted-foreground">
          Use the current page without another request or load all matches from
          the beginning. Both keep the applied filters, order and projected
          fields, including hidden columns. Up to 1,000 rows, 10 requests and 8
          MiB of JSON Lines.
        </p>
        <div className="flex flex-wrap gap-2">
          <Button
            size="sm"
            variant="outline"
            disabled={busy || !page.rows.length}
            onClick={() => prepare(false)}
          >
            Use this page ({page.rows.length})
          </Button>
          <Button size="sm" disabled={busy} onClick={() => prepare(true)}>
            Load all matches
          </Button>
          {busy && (
            <Button
              size="sm"
              variant="ghost"
              onClick={() => controller.current?.abort()}
            >
              Cancel
            </Button>
          )}
        </div>
        {busy && <p role="status">{progress} rows loaded…</p>}
        {error && (
          <p role="alert" className="break-words text-destructive">
            {error}
          </p>
        )}
      </div>
      {result && (
        <div className="min-w-0 space-y-3 rounded-lg border p-3">
          <div className="flex flex-wrap items-center gap-2">
            <strong role="status" className="mr-auto">
              {all ? "All matches" : "This page"} ·{" "}
              {formatCount(result.rows.length, "row")} ·{" "}
              {formatCount(result.fields.length, "field")} ·{" "}
              {formatBytes(result.bytes.length)}
            </strong>
            <Button
              size="sm"
              variant="outline"
              onClick={() => download("jsonl")}
            >
              <DownloadIcon />
              Download JSONL
            </Button>
            {result.fields.length <= 256 && (
              <Button
                size="sm"
                variant="outline"
                onClick={() => download("csv")}
              >
                <DownloadIcon />
                Download CSV
              </Button>
            )}
            <Button size="sm" aria-expanded={sql} onClick={() => setSql(!sql)}>
              {sql ? "Close SQL" : "Analyze in SQL"}
            </Button>
          </div>
          <p className="text-xs text-muted-foreground">
            JSONL keeps nested values and exact integers.{" "}
            {result.fields.length <= 256
              ? "CSV escapes formula-like text."
              : "CSV supports up to 256 fields."}{" "}
            SQL infers types from these rows in your browser.
          </p>
          {sql && (
            <Suspense fallback={<p role="status">Loading SQL…</p>}>
              <Workbench
                format="jsonl"
                bytes={result.bytes}
                size={result.bytes.length}
                name="Selection"
                url={scope}
                historyId={scope}
              />
            </Suspense>
          )}
        </div>
      )}
    </>
  );
}
