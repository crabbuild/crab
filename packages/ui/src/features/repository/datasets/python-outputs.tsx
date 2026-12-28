import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";
import { lazy, Suspense, useEffect, useState } from "react";
import { sanitizePythonMarkup } from "./python-markup";
import type { PythonOutput } from "./python-worker";

const Markdown = lazy(() =>
  import("@/components/discussion/markdown-renderer").then(
    ({ MarkdownRenderer }) => ({ default: MarkdownRenderer }),
  ),
);
const Visualization = lazy(() => import("./python-visualization"));
const raster = new Set(["image/png", "image/jpeg", "image/gif", "image/webp"]);
const media = new Set([
  "audio/wav",
  "audio/mpeg",
  "video/mp4",
  "video/webm",
  "application/pdf",
]);
const preClass =
  "whitespace-pre-wrap break-words p-3 font-mono text-xs leading-relaxed";

function InlineAsset({ mime, data }: { mime: string; data: string }) {
  const [url, setURL] = useState("");
  useEffect(() => {
    let objectURL: string | undefined;
    try {
      const content =
        mime === "image/svg+xml"
          ? data
          : Uint8Array.from(atob(data), (byte) => byte.charCodeAt(0));
      objectURL = URL.createObjectURL(new Blob([content], { type: mime }));
      setURL(objectURL);
    } catch {
      setURL("");
    }
    return () => {
      if (objectURL) URL.revokeObjectURL(objectURL);
    };
  }, [mime, data]);
  if (!url) return null;
  if (mime.startsWith("image/"))
    return (
      <img
        src={url}
        alt="Python figure"
        className="mx-auto max-h-[55vh] max-w-full object-contain"
      />
    );
  if (mime.startsWith("audio/"))
    return (
      <audio
        controls
        src={url}
        aria-label="Python audio output"
        className="w-full"
      />
    );
  if (mime.startsWith("video/"))
    return (
      <video
        controls
        src={url}
        aria-label="Python video output"
        className="max-h-[55vh] w-full"
      />
    );
  return (
    <a href={url} download="python-output.pdf" className="text-sm underline">
      Download PDF
    </a>
  );
}

function MIMEOutput({ mime, data }: { mime: string; data: string }) {
  if (mime === "image/svg+xml" || raster.has(mime) || media.has(mime))
    return (
      <div className="p-3">
        <InlineAsset mime={mime} data={data} />
      </div>
    );
  if (mime === "text/html")
    return (
      <div
        className="discussion-markdown overflow-auto p-3 text-sm"
        dangerouslySetInnerHTML={{ __html: sanitizePythonMarkup(data) }}
      />
    );
  if (mime === "text/markdown")
    return (
      <Suspense fallback={<p className="p-3 text-sm">Loading Markdown…</p>}>
        <Markdown className="p-3 text-sm" components={{ img: () => null }}>
          {data}
        </Markdown>
      </Suspense>
    );
  if (/^application\/vnd\.vega(?:lite)?\.v[456]\+json$/.test(mime))
    return (
      <div className="p-3">
        <Suspense fallback={<p className="text-sm">Loading chart…</p>}>
          <Visualization data={data} lite={mime.includes("vegalite")} />
        </Suspense>
      </div>
    );
  if (mime === "application/json") {
    try {
      return (
        <pre aria-label="Python JSON" className={preClass}>
          {JSON.stringify(JSON.parse(data), null, 2)}
        </pre>
      );
    } catch {
      return (
        <pre aria-label="Python JSON" className={preClass}>
          {data}
        </pre>
      );
    }
  }
  if (mime === "text/plain") return <pre className={preClass}>{data}</pre>;
  return (
    <p className="p-3 text-sm text-muted-foreground">
      This Python result uses an unsupported output format.
    </p>
  );
}

function OutputBlock({ item }: { item: PythonOutput }) {
  if (item.kind === "stdout" || item.kind === "stderr")
    return (
      <pre
        aria-label={
          item.kind === "stdout" ? "Python console" : "Python standard error"
        }
        className={
          preClass + (item.kind === "stderr" ? " text-destructive" : "")
        }
      >
        {item.text}
      </pre>
    );
  if (item.kind === "mime")
    return <MIMEOutput mime={item.mime} data={item.data} />;
  if (item.kind !== "table") return null;
  return (
    <div>
      {item.total > item.rows.length && (
        <p className="px-3 py-2 text-xs text-muted-foreground">
          Showing {item.rows.length} of {item.total.toLocaleString()} rows
        </p>
      )}
      <Table aria-label="Python result" className="text-left font-mono text-xs">
        <TableHeader className="bg-muted/40">
          <TableRow>
            {item.columns.map((column, index) => (
              <TableHead
                scope="col"
                key={index}
                className="h-8 px-3 text-xs whitespace-normal"
              >
                {column}
              </TableHead>
            ))}
          </TableRow>
        </TableHeader>
        <TableBody>
          {item.rows.map((row, index) => (
            <TableRow key={index}>
              {row.map((value, column) => (
                <TableCell
                  key={column}
                  className="max-w-64 whitespace-pre-wrap px-3 py-2 align-top [overflow-wrap:anywhere]"
                >
                  {value ?? <span className="text-muted-foreground">null</span>}
                </TableCell>
              ))}
            </TableRow>
          ))}
        </TableBody>
      </Table>
    </div>
  );
}

export function PythonOutputs({
  items,
  error,
}: {
  items: PythonOutput[];
  error?: string;
}) {
  return (
    <div
      className="min-h-0 min-w-0 flex-1 divide-y overflow-auto overscroll-contain"
      role="region"
      aria-label="Python results"
      tabIndex={0}
    >
      {items.map((item, index) => (
        <div key={index}>
          <OutputBlock item={item} />
        </div>
      ))}
      {error && (
        <pre role="alert" className={preClass + " text-destructive"}>
          {error}
        </pre>
      )}
      {!items.length && !error && (
        <p role="status" className="p-3 text-sm text-muted-foreground">
          Run complete.
        </p>
      )}
    </div>
  );
}
