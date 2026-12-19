import { useEffect, useRef, useState } from "react";
import type { PDFDocumentLoadingTask, PDFDocumentProxy, RenderTask } from "pdfjs-dist";
import workerUrl from "pdfjs-dist/legacy/build/pdf.worker.min.mjs?url";
import { Loader2 } from "lucide-react";
import { rpc } from "../../ipc";
import { base64ToBytes } from "../../lib/binary";
import { formatBytes } from "../../lib/format";

interface Props {
  repoId: string;
  path: string;
  rev: string | null;
}

// Render a single bounded canvas. System WebViews need neither a PDF plugin
// nor permission to navigate a privileged frame to repository content.
export function PdfView({ repoId, path, rev }: Props) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const [pdf, setPdf] = useState<PDFDocumentProxy>();
  const [page, setPage] = useState(1);
  const [size, setSize] = useState(0);
  const [error, setError] = useState("");

  useEffect(() => {
    let cancelled = false;
    let task: PDFDocumentLoadingTask | undefined;
    setError("");
    setPdf(undefined);
    setPage(1);
    void Promise.all([
      rpc.readBytes(repoId, path, { rev: rev ?? undefined, max_bytes: 50 * 1024 * 1024 }),
      import("pdfjs-dist/legacy/build/pdf.mjs"),
    ]).then(async ([result, engine]) => {
      if (cancelled) return;
      if (result.truncated || !result.bytes_b64) throw new Error(result.reason ?? "PDF too large to preview");
      engine.GlobalWorkerOptions.workerSrc = workerUrl;
      task = engine.getDocument({
        data: base64ToBytes(result.bytes_b64),
        useWasm: false,
      });
      const document = await task.promise;
      if (!cancelled) {
        setSize(result.size);
        setPdf(document);
      }
    }).catch(error => { if (!cancelled) setError(String(error)); });
    return () => {
      cancelled = true;
      void task?.destroy();
    };
  }, [repoId, path, rev]);

  useEffect(() => {
    if (!pdf) return;
    let cancelled = false;
    let render: RenderTask | undefined;
    void pdf.getPage(page).then(async sheet => {
      if (cancelled || !canvas.current) return;
      const { width, height } = sheet.getViewport({ scale: 1 });
      const viewport = sheet.getViewport({ scale: Math.min(1800 / width, 3000 / height) });
      canvas.current.width = Math.ceil(viewport.width);
      canvas.current.height = Math.ceil(viewport.height);
      render = sheet.render({ canvas: canvas.current, viewport });
      await render.promise;
      sheet.cleanup();
    }).catch(error => { if (!cancelled) setError(String(error)); });
    return () => { cancelled = true; render?.cancel(); };
  }, [pdf, page]);

  if (error) return <div role="alert" className="m-4 p-3 text-xs text-destructive">{error}</div>;
  if (!pdf) return <div className="flex h-full items-center justify-center gap-2 text-sm"><Loader2 size={14} className="animate-spin" /> Loading PDF…</div>;
  return (
    <div className="flex h-full flex-col">
      <div className="flex shrink-0 items-center gap-3 border-b border-border bg-card px-3 py-1.5 text-xs">
        <span className="mr-auto text-muted-foreground">PDF · {formatBytes(size)}</span>
        <button disabled={page === 1} onClick={() => setPage(page - 1)}>Previous</button>
        <span>{page} / {pdf.numPages}</span>
        <button disabled={page === pdf.numPages} onClick={() => setPage(page + 1)}>Next</button>
      </div>
      <div key={page} className="min-h-0 flex-1 overflow-auto p-3">
        <canvas ref={canvas} aria-label={path + " page " + page} className="mx-auto w-full max-w-5xl" />
      </div>
    </div>
  );
}
