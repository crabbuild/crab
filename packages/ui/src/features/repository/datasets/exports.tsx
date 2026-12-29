import { Disclosure } from "@/components/ui/collapsible";
import { Checkbox } from "@/components/ui/checkbox";
import { Label } from "@/components/ui/label";
import { useState } from "react";
import { useMutation } from "@/components/discussion/mutations";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { endpoint, useRequest } from "@/lib/api";
import { formatBytes, short } from "@/lib/format";
import { useRequestLifetime } from "@/lib/request-lifetime";
import type { StudioView } from "./views";

import { FieldSelect } from "@/components/ui/field-select";
import { encodedConditions, type Selection, type Sort } from "./filters";
const formats = {
  jsonl: "application/x-ndjson",
  csv: "text/csv",
  parquet: "application/vnd.apache.parquet",
};
type Format = keyof typeof formats;
type Job = {
  format: Format;
  selection: boolean;
  matched: number | null;
  part_count: number;
  completed: number;
  view: Record<string, unknown> | null;
  parts: {
    offset: number;
    count: number;
    number: number;
    bytes: number;
    matched: number;
    blake3: string;
  }[];
  id: string;
  source: { commit: string; config: string; split: string };
  state: string;
  offset: number;
  count: number;
  bytes: number | null;
  blake3: string | null;
  created: number;
  expires: number;
  releases: number;
  last_release: number | null;
  revoked: number | null;
  attempts: number;
};

export function Exports({
  view,
  rows,
  csrf,
  matches,
}: {
  matches?: { selection: Selection; sort?: Sort; columns?: string };
  view: StudioView;
  rows: number;
  csrf: string;
}) {
  const { repo, rev, config, split } = view;
  const [partitioned, partition] = useState(false);
  const [format, setFormat] = useState<Format>("jsonl");
  const [open, setOpen] = useState(false);
  const [first, setFirst] = useState(1);
  const [count, setCount] = useState(Math.min(rows, 1000));
  const [downloading, setDownloading] = useState(false);
  const [error, setError] = useState("");
  const capture = useRequestLifetime({ scope: repo.id, route: true });
  const mutation = useMutation(csrf, repo);
  const url = endpoint(repo, "datasets/exports");
  const history = useRequest<{ items: Job[] }>(
    open ? url : null,
    repo.id,
    undefined,
    {
      interval: ({ items }) =>
        items.some(({ state }) => ["queued", "running"].includes(state))
          ? 5000
          : null,
    },
  );
  const [requestId, setRequestId] = useState(() => crypto.randomUUID());
  async function download({ id, format }: Job, part?: number) {
    const lifetime = capture();
    setDownloading(true);
    setError("");
    try {
      const response = await lifetime.fetch(
        endpoint(repo, "datasets/exports/" + id, { part: part?.toString() }),
        {
          method: "POST",
          headers: {
            "X-CSRF-Token": csrf,
            "X-Crab-Repository-Id": repo.id,
            "Content-Type": "application/json",
          },
          body: "{}",
          signal: AbortSignal.timeout(35000),
        },
      );
      if (
        !response.ok ||
        !response.headers.get("content-type")?.startsWith(formats[format])
      )
        throw new Error();
      const blob = await lifetime.read(() => response.blob());
      lifetime.check();
      const link = document.createElement("a");
      link.href = URL.createObjectURL(blob);
      link.download =
        "dataset-" + id + (part ? "-part-" + part : "") + "." + format;
      link.click();
      setTimeout(() => URL.revokeObjectURL(link.href), 60000);
    } catch {
      if (lifetime.current())
        setError(
          "Download unavailable. Check export expiry and repository access.",
        );
    } finally {
      if (lifetime.current()) {
        setDownloading(false);
        history.retry();
      }
    }
  }
  return (
    <Disclosure
      className="border-b px-3 py-2 text-sm"
      onOpenChange={setOpen}
      summaryClassName="font-medium"
      summary={
        matches
          ? "Background export · All matches"
          : "Export source rows · JSONL"
      }
    >
      <p className="my-2 text-xs text-muted-foreground">
        {partitioned
          ? "Up to 64 parts. Ranges start at 50,000 source rows and split if JSONL exceeds 64 MiB. Applied filters and projection are preserved. Download nonempty parts in order. CSV and Parquet schemas may differ between parts."
          : matches
            ? "Keeps the applied filters, sorting and projected fields from the beginning. Up to 100,000 matches, 256 pages and 64 MiB. Narrow the selection if it exceeds a limit."
            : "In source order, ignoring filters and sorting. Up to 10,000 rows and 16 MiB."}{" "}
        Only you can download with current admin access for 24 hours.
      </p>
      {matches && !matches.sort && (
        <Label className="mb-3">
          <Checkbox
            checked={partitioned}
            onCheckedChange={(on) => {
              partition(on === true);
              setRequestId(crypto.randomUUID());
            }}
          />
          Partition by source row · Up to 2,000,000 rows
        </Label>
      )}
      {matches?.sort && (
        <p className="mb-2 text-xs">Clear sorting for partitioned exports.</p>
      )}
      <form
        className="grid grid-cols-2 items-end gap-2 sm:flex sm:flex-wrap"
        onChange={() => setRequestId(crypto.randomUUID())}
        onSubmit={async (event) => {
          event.preventDefault();
          const result = await mutation.run<{ id: string }>(url, "POST", {
            rev,
            config,
            split,
            ...(matches
              ? {
                  view: {
                    format,
                    ...(partitioned ? { partitioned: true } : {}),
                    columns: matches.columns,
                    query:
                      matches.selection.action === "search"
                        ? matches.selection.query
                        : undefined,
                    conditions:
                      matches.selection.action === "filter"
                        ? encodedConditions(matches.selection.conditions)
                        : undefined,
                    sort:
                      matches.selection.action !== "search"
                        ? matches.sort?.column
                        : undefined,
                    descending:
                      matches.selection.action !== "search"
                        ? matches.sort?.descending
                        : undefined,
                  },
                }
              : { offset: first - 1, count }),
            request_id: requestId,
          });
          if (result) {
            setRequestId(crypto.randomUUID());
            history.retry();
          }
        }}
      >
        {matches ? (
          <FieldSelect
            label="Background format"
            options={{ jsonl: "JSONL", csv: "CSV", parquet: "Parquet" }}
            value={format}
            onValueChange={(v) => {
              setFormat(v as Format);
              setRequestId(crypto.randomUUID());
            }}
          />
        ) : (
          <>
            <Label className="grid min-w-28 flex-1 gap-1.5 text-xs font-medium sm:max-w-44">
              First row
              <Input
                type="number"
                required
                min={1}
                max={rows}
                value={first || ""}
                onChange={(e) => setFirst(e.target.valueAsNumber)}
              />
            </Label>
            <Label className="grid min-w-28 flex-1 gap-1.5 text-xs font-medium sm:max-w-44">
              Row count
              <Input
                type="number"
                required
                min={1}
                max={Math.min(10000, rows - first + 1)}
                value={count || ""}
                onChange={(e) => setCount(e.target.valueAsNumber)}
              />
            </Label>
          </>
        )}
        <Button
          type="submit"
          disabled={(!matches && !rows) || mutation.pending}
        >
          {matches ? "Queue all matches" : "Queue export"}
        </Button>
        <Button type="button" variant="outline" onClick={() => history.retry()}>
          Refresh history
        </Button>
      </form>
      {(error || mutation.error || history.error) && (
        <p role="alert">
          {error || mutation.error || "Could not read export history."}
        </p>
      )}
      <h3 className="mt-3 mb-1 text-sm font-medium">
        Your recent exports in this repository
      </h3>
      <ul className="divide-y" aria-live="polite">
        {history.data?.items.map((job) => (
          <li key={job.id} className="flex flex-wrap items-center gap-2 py-2">
            <div className="min-w-0 flex-1 basis-56 break-words">
              <strong>
                {job.source.config} / {job.source.split}
              </strong>{" "}
              ·{" "}
              <code title={job.source.commit}>{short(job.source.commit)}</code>{" "}
              ·{" "}
              {job.selection
                ? job.matched == null
                  ? "All matches"
                  : job.matched.toLocaleString() + " matched"
                : "rows " +
                  (job.offset + 1) +
                  "–" +
                  (job.offset + job.count)}{" "}
              · {job.format.toUpperCase()} · {job.state}
              {job.part_count > 0 && (
                <p>
                  {job.completed} of {job.part_count} parts complete
                </p>
              )}
              {job.bytes !== null && " · " + formatBytes(job.bytes)}
              <div className="text-xs text-muted-foreground">
                Created {new Date(job.created).toLocaleString()} ·{" "}
                {job.revoked
                  ? "Revoked " + new Date(job.revoked).toLocaleString()
                  : "Expiry " + new Date(job.expires).toLocaleString()}{" "}
                · {job.attempts} {job.attempts === 1 ? "attempt" : "attempts"} ·{" "}
                {job.releases} download{" "}
                {job.releases === 1 ? "authorization" : "authorizations"}
                {job.last_release
                  ? " · Last " + new Date(job.last_release).toLocaleString()
                  : ""}
              </div>
              {job.blake3 && (
                <code className="block break-all text-xs">
                  BLAKE3 {job.blake3}
                </code>
              )}
              {(job.state === "failed" ||
                (job.state === "removed" &&
                  !job.revoked &&
                  !job.bytes &&
                  job.attempts > 0)) && (
                <p>
                  Export failed. Check source availability and try a smaller
                  nonempty selection.
                </p>
              )}
            </div>
            {job.state === "ready" && job.part_count > 0 && (
              <div className="w-full space-y-2">
                <Button
                  size="sm"
                  variant="outline"
                  onClick={() => {
                    const { id, source, view, count, matched, parts, expires } =
                      job;
                    const manifest = {
                      repository: repo.id,
                      id,
                      source,
                      view,
                      count,
                      matched,
                      parts,
                      expires,
                    };
                    const link = document.createElement("a");
                    link.href = URL.createObjectURL(
                      new Blob([JSON.stringify(manifest, null, 2)], {
                        type: "application/json",
                      }),
                    );
                    link.download = "dataset-" + id + "-manifest.json";
                    link.click();
                    setTimeout(() => URL.revokeObjectURL(link.href), 60000);
                  }}
                >
                  Download manifest
                </Button>
                {!job.parts.length && <p>No matching rows.</p>}
                {job.parts.map((p) => (
                  <div className="break-all" key={p.number}>
                    <Button
                      size="sm"
                      variant="outline"
                      disabled={downloading}
                      onClick={() => download(job, p.number)}
                    >
                      Download part {p.number} · {job.format.toUpperCase()}
                    </Button>{" "}
                    Source rows {(p.offset + 1).toLocaleString()}–
                    {(p.offset + p.count).toLocaleString()} ·{" "}
                    {p.matched.toLocaleString()} rows · {formatBytes(p.bytes)}
                    <code className="block text-xs">BLAKE3 {p.blake3}</code>
                  </div>
                ))}
              </div>
            )}
            {job.state === "ready" && !job.part_count && (
              <Button
                size="sm"
                disabled={downloading}
                onClick={() => download(job)}
              >
                {job.selection ? "Download matches · " : "Download "}
                {job.format.toUpperCase()}
              </Button>
            )}
            {["ready", "queued", "running"].includes(job.state) && (
              <Button
                size="sm"
                variant="outline"
                disabled={mutation.pending}
                onClick={async () => {
                  await mutation.run(
                    endpoint(repo, "datasets/exports/" + job.id),
                    "DELETE",
                    {},
                  );
                  history.retry();
                }}
              >
                Revoke
              </Button>
            )}
          </li>
        ))}
      </ul>
    </Disclosure>
  );
}
