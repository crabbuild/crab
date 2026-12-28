import { useMemo, useState } from "react";
import { DownloadIcon, LinkIcon } from "@primer/octicons-react";
import { Button } from "@/components/ui/button";
import { Disclosure } from "@/components/ui/collapsible";
import { formatCount, short } from "@/lib/format";
import type { TableData } from "../files/previews/model";
import { pinned, type StudioView } from "./views";
import { analysisRecord, type AnalysisSource } from "./analysis-record";

export function Reproduce({
  view,
  engine,
  scan,
  sql,
  data,
  expected,
}: {
  view: StudioView;
  engine: AnalysisSource["engine"];
  scan: AnalysisSource["scan"];
  sql: string;
  data: TableData;
  expected?: string | null;
}) {
  const [open, setOpen] = useState(false);
  const { repo, rev, config, split } = view;
  const enabled = open || expected != null;
  const result = useMemo(() => {
    if (!enabled) return;
    try {
      return analysisRecord(
        {
          repository_id: repo.id,
          commit: rev,
          config,
          split,
          engine,
          scan,
          sql,
        },
        data,
      );
    } catch (error) {
      return error instanceof Error
        ? error.message
        : "Unable to compare this result.";
    }
  }, [enabled, data, repo.id, rev, config, split, engine, scan, sql]);
  return (
    <div className="grid min-w-0 gap-1 border-y bg-muted/20 px-3 py-2 text-sm">
      {expected != null &&
        typeof result === "object" &&
        (expected === result.sha256 ? (
          <p role="status" className="font-medium">
            Analysis matches the shared fingerprint.
          </p>
        ) : (
          <p role="alert" className="font-medium text-destructive">
            Analysis differs from the shared fingerprint. Check the source,
            executed SQL, scan and row order.
          </p>
        ))}
      {typeof result === "string" && <p role="alert">{result}</p>}
      <Disclosure
        onOpenChange={setOpen}
        summary="Reproduce analysis"
        summaryClassName="font-medium"
      >
        {open && typeof result === "object" && (
          <RecordDetails key={result.sha256} view={view} record={result} />
        )}
      </Disclosure>
    </div>
  );
}

function RecordDetails({
  view,
  record,
}: {
  view: StudioView;
  record: ReturnType<typeof analysisRecord>;
}) {
  const [message, setMessage] = useState("");
  const { sql, engine, scan, sha256 } = record;
  const url = new URL(
    pinned(view, {
      panel: "sql",
      engine,
      scan: scan === "full" ? "full" : undefined,
      sql,
      verify: sha256,
    }),
    window.location.origin,
  ).href;
  const tooLong = url.length > 7500;
  function download() {
    const link = document.createElement("a");
    link.download = "analysis-" + short(record.commit) + ".json";
    link.href = URL.createObjectURL(
      new Blob(
        [
          JSON.stringify(
            { ...record, url: tooLong ? undefined : url },
            null,
            2,
          ) + "\n",
        ],
        { type: "application/json" },
      ),
    );
    link.click();
    window.setTimeout(() => URL.revokeObjectURL(link.href), 60000);
  }
  return (
    <section
      className="mt-2 grid min-w-0 gap-2 text-xs"
      aria-label="Analysis record"
    >
      <strong className="wrap-anywhere">
        {record.config} / {record.split} · {short(record.commit)} · {engine} ·{" "}
        {scan} · {formatCount(record.rows, "row")}
      </strong>
      <pre className="max-h-32 overflow-auto rounded-md border bg-background p-2">
        {sql}
      </pre>
      <p className="font-mono break-all">SHA-256 · {sha256}</p>
      <p>
        Checks the last completed query and ordered result before display
        filters or sorting. Use ORDER BY for stable results. The link includes
        executed SQL. The JSON also includes column names. Remove sensitive
        literals before sharing. Neither includes result rows.
      </p>
      <div className="flex flex-wrap gap-2">
        <Button
          size="sm"
          variant="outline"
          disabled={tooLong}
          onClick={async () => {
            try {
              await navigator.clipboard.writeText(url);
              setMessage("Analysis link copied");
            } catch {
              setMessage(
                "Clipboard unavailable. Download the record to get the link.",
              );
            }
          }}
        >
          <LinkIcon />
          Copy analysis link
        </Button>
        <Button size="sm" variant="outline" onClick={download}>
          <DownloadIcon />
          Download analysis record
        </Button>
      </div>
      {tooLong && (
        <p>
          SQL is too long for a link. Download the record or shorten the query.
        </p>
      )}
      {message && <p role="status">{message}</p>}
    </section>
  );
}
