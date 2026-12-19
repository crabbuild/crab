import { useEffect, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { formatBytes } from "@/lib/format";
import { GenericFilePreview } from "../generic";
import { LayerControls } from "../layer-controls";
import { extension } from "../model";
import type { Report } from "./report";
import type { LayerRow } from "./composite";

type Props = { name: string; size: number; url: string; prefix?: Uint8Array };
type Result =
  | { error: string }
  | { generic: Uint8Array }
  | { report: Report }
  | { bitmap: ImageBitmap; rows?: LayerRow[]; approximate?: boolean };

export default function AssetInspector({ name, size, url, prefix }: Props) {
  const [result, setResult] =
    useState<Exclude<Result, { bitmap: ImageBitmap }>>();
  const [layers, setLayers] = useState<LayerRow[]>();
  const [approximate, setApproximate] = useState(false);
  const [visible, setVisible] = useState<boolean[]>([]);
  const worker = useRef<Worker | null>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  useEffect(() => {
    const task = new Worker(new URL("./inspect.worker.ts", import.meta.url), {
      type: "module",
    });
    worker.current = task;
    const stop = () => {
      task.terminate();
      worker.current = null;
      clearTimeout(timer);
    };
    const fail = () => {
      stop();
      setResult({
        error: "Could not inspect this asset within the browser limits.",
      });
    };
    const timer = setTimeout(fail, 60000);
    task.onerror = fail;
    task.onmessage = ({ data }: MessageEvent<Result>) => {
      clearTimeout(timer);
      if ("bitmap" in data) {
        const target = canvas.current;
        if (target) {
          target.width = data.bitmap.width;
          target.height = data.bitmap.height;
          target.getContext("2d")?.drawImage(data.bitmap, 0, 0);
        }
        data.bitmap.close();
        if (data.rows) {
          setLayers(data.rows);
          setApproximate(!!data.approximate);
          setVisible(data.rows.map((row) => row.visible));
        }
      } else {
        stop();
        setResult(data);
      }
    };
    task.postMessage({ format: extension(name), size, url, prefix });
    return stop;
  }, [name, size, url, prefix]);
  function update(next: boolean[]) {
    setVisible(next);
    worker.current?.postMessage({ visible: next });
  }
  if (result) {
    if ("error" in result)
      return (
        <div role="alert" className="file-preview-notice error">
          {result.error}
        </div>
      );
    if ("generic" in result)
      return (
        <GenericFilePreview bytes={result.generic} name={name} size={size} />
      );
    return <Inventory report={result.report} size={size} />;
  }
  return (
    <>
      {!layers && (
        <div className="file-preview-notice" role="status">
          <Spinner /> Inspecting {name}…
        </div>
      )}
      {prefix && (
        <div className="asset-composite">
          <canvas
            ref={canvas}
            hidden={!layers}
            aria-label={"Composite of " + name}
          />
          {layers && (
            <LayerControls
              rows={layers.map((row, i) => ({ ...row, visible: visible[i] }))}
              onChange={(index, value) =>
                update(visible.map((v, i) => (i === index ? value : v)))
              }
              onReset={() => update(layers.map((row) => row.visible))}
            />
          )}
        </div>
      )}
      {approximate && (
        <p className="p-3 text-xs text-muted-foreground">
          Approximate composite. Masks, effects, adjustments, clipping and some
          blend modes may differ from Photoshop.
        </p>
      )}
    </>
  );
}

function Inventory({ report, size }: { report: Report; size: number }) {
  const [query, setQuery] = useState("");
  const [section, setSection] = useState("");
  const [limit, setLimit] = useState(100);
  const [image, setImage] = useState("");
  useEffect(() => {
    if (!report.thumbnail) return;
    const url = URL.createObjectURL(
      new Blob([report.thumbnail], {
        type: report.thumbnail[0] === 137 ? "image/png" : "image/jpeg",
      }),
    );
    setImage(url);
    return () => URL.revokeObjectURL(url);
  }, [report]);
  const sections = new Map<string, number>();
  for (const row of report.rows)
    sections.set(row.section, (sections.get(row.section) ?? 0) + 1);
  const needle = query.trim().toLowerCase();
  const filtered = report.rows.filter(
    (row) =>
      (!section || row.section === section) &&
      (!needle || (row.name + " " + row.detail).toLowerCase().includes(needle)),
  );
  return (
    <section aria-label="Asset inspector" className="asset-inspector">
      <header className="flex flex-wrap items-center gap-3 border-b p-3">
        {image && (
          <img
            src={image}
            className="size-20 rounded border object-contain"
            alt="Embedded asset thumbnail"
          />
        )}
        <div className="min-w-36 flex-1">
          <strong>{report.format}</strong>
          <p className="text-xs text-muted-foreground">
            {formatBytes(size)} · {report.rows.length.toLocaleString()} entries
          </p>
        </div>
        <input
          type="search"
          placeholder="Filter entries"
          aria-label="Filter entries"
          value={query}
          onChange={(e) => {
            setQuery(e.target.value);
            setLimit(100);
          }}
          className="min-w-0 max-sm:basis-full rounded-md border bg-background px-3 py-1.5"
        />
      </header>
      <div
        className="flex flex-wrap gap-1 border-b bg-muted p-2"
        role="group"
        aria-label="Asset sections"
      >
        {["", ...sections.keys()].map((key) => (
          <Button
            key={key}
            size="xs"
            variant={section === key ? "outline" : "ghost"}
            aria-pressed={section === key}
            onClick={() => {
              setSection(key);
              setLimit(100);
            }}
          >
            {key ? key + " " + sections.get(key) : "All"}
          </Button>
        ))}
      </div>
      {report.note && (
        <p role="status" className="border-b px-3 py-2 text-xs">
          {report.note}
        </p>
      )}
      <div className="max-h-[58vh] overflow-auto">
        {filtered.slice(0, limit).map(({ name, section, detail }, i) => (
          <div className="asset-entry" key={i}>
            <span>{section}</span>
            <strong>{name}</strong>
            <span>{detail}</span>
          </div>
        ))}
        {!filtered.length && <p className="p-4">No matching entries.</p>}
        {filtered.length > limit && (
          <Button
            className="m-2"
            variant="outline"
            size="sm"
            onClick={() => setLimit(limit + 100)}
          >
            Show more
          </Button>
        )}
      </div>
    </section>
  );
}
