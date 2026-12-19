import { LayerControls } from "./layer-controls";
import { extension } from "./model";
import { Slider } from "@/components/ui/slider";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";

import { useEffect, useRef, useState } from "react";
import type {
  PDFDocumentLoadingTask,
  PDFDocumentProxy,
  RenderTask,
} from "pdfjs-dist";
import pdfWorkerUrl from "pdfjs-dist/build/pdf.worker.min.mjs?url";

export function PdfPreview({
  bytes,
  name,
}: {
  bytes: Uint8Array;
  name: string;
}) {
  const illustrator = extension(name) === "ai";
  type Config = Awaited<
    ReturnType<PDFDocumentProxy["getOptionalContentConfig"]>
  >;
  const [layers, setLayers] = useState<{
    config: Config;
    initial: { id: string; visible: boolean; name: string }[];
  }>();
  const canvas = useRef<HTMLCanvasElement>(null);
  const [document, setDocument] = useState<PDFDocumentProxy>();
  const [page, setPage] = useState(1);
  const [zoom, setZoom] = useState(125);
  const [pageText, setPageText] = useState("");
  const [error, setError] = useState<string>();

  useEffect(() => {
    if (
      illustrator &&
      !new TextDecoder().decode(bytes.subarray(0, 1024)).includes("%PDF-")
    ) {
      setError(
        "Save the Illustrator document with Create PDF Compatible File enabled.",
      );
      return;
    }
    let active = true;
    let loading: PDFDocumentLoadingTask | undefined;
    void import("pdfjs-dist")
      .then(async ({ getDocument, GlobalWorkerOptions }) => {
        // The query distinguishes the executable worker response from any
        // previously cached binary-media response for the same content hash.
        GlobalWorkerOptions.workerSrc = `${pdfWorkerUrl}?module=1`;
        loading = getDocument({ data: bytes.slice() });
        const loaded = await loading.promise;
        if (illustrator && active) {
          const config = await loaded.getOptionalContentConfig();
          const initial = Array.from(config, ([id, group]) => ({
            id: String(id),
            visible: Boolean(group.visible),
            name: String(group.name || id),
          }));
          if (active) setLayers({ config, initial });
        }
        if (active) setDocument(loaded);
        else await loading.destroy();
      })
      .catch((reason: unknown) => {
        if (active)
          setError(
            reason instanceof Error ? reason.message : "PDF loading failed",
          );
      });
    return () => {
      active = false;
      if (loading) void loading.destroy();
    };
  }, [bytes, illustrator]);

  useEffect(() => {
    if (!document || !canvas.current) return;
    let active = true;
    let rendering: RenderTask | undefined;
    setPageText("");
    void document
      .getPage(page)
      .then(async (pdfPage) => {
        if (!active || !canvas.current) return;
        const viewport = pdfPage.getViewport({ scale: zoom / 100 });
        const context = canvas.current.getContext("2d");
        if (!context) throw new Error("Canvas rendering is unavailable");
        // Keep large Illustrator artboards zoomable without allocating an
        // unbounded canvas. CSS still retains the requested zoom.
        const ratio = Math.min(
          window.devicePixelRatio || 1,
          2,
          16384 / Math.max(viewport.width, viewport.height),
          Math.sqrt(16777216 / (viewport.width * viewport.height)),
        );
        canvas.current.width = Math.floor(viewport.width * ratio);
        canvas.current.height = Math.floor(viewport.height * ratio);
        canvas.current.style.width = `${Math.floor(viewport.width)}px`;
        canvas.current.style.height = `${Math.floor(viewport.height)}px`;
        rendering = pdfPage.render({
          optionalContentConfigPromise: layers
            ? Promise.resolve(layers.config)
            : undefined,
          canvas: canvas.current,
          canvasContext: context,
          transform: ratio === 1 ? undefined : [ratio, 0, 0, ratio, 0, 0],
          viewport,
        });
        const text = await pdfPage.getTextContent();
        if (active)
          setPageText(
            text.items.map((item) => ("str" in item ? item.str : "")).join(" "),
          );
        await rendering.promise;
      })
      .catch((reason: unknown) => {
        if (
          active &&
          !(
            reason instanceof Error &&
            reason.name === "RenderingCancelledException"
          )
        )
          setError(
            reason instanceof Error ? reason.message : "PDF rendering failed",
          );
      });
    return () => {
      active = false;
      rendering?.cancel();
    };
  }, [document, page, zoom, layers]);

  if (error)
    return (
      <div className="file-preview-notice error" role="alert">
        <div>
          <strong>
            {illustrator
              ? "This Illustrator preview is unavailable."
              : "This PDF could not be rendered."}
          </strong>
          <p>{error}</p>
        </div>
      </div>
    );
  if (!document)
    return (
      <div className="file-preview-notice" role="status">
        <Spinner /> Preparing this PDF in your browser…
      </div>
    );
  return (
    <div className="pdf-preview">
      <div className="pdf-preview-toolbar">
        <div className="pdf-page-controls">
          <Button
            variant="ghost"
            className="button-link"
            disabled={page === 1}
            onClick={() => setPage((value) => Math.max(1, value - 1))}
          >
            Previous
          </Button>
          <span>
            Page {page} of {document.numPages}
          </span>
          <Button
            variant="ghost"
            className="button-link"
            disabled={page === document.numPages}
            onClick={() =>
              setPage((value) => Math.min(document.numPages, value + 1))
            }
          >
            Next
          </Button>
        </div>
        <label>
          Zoom
          <Slider
            label="PDF zoom"
            min={50}
            max={200}
            step={25}
            value={zoom}
            onValueChange={setZoom}
          />
          <output>{zoom}%</output>
        </label>
      </div>
      {layers &&
        (layers.initial.length ? (
          <LayerControls
            rows={layers.initial.map(({ id, name }) => ({
              name,
              depth: 0,
              detail: "",
              visible: Boolean(layers.config.getGroup(id).visible),
            }))}
            onChange={(i, value) => {
              layers.config.setVisibility(layers.initial[i].id, value);
              setLayers({ ...layers });
            }}
            onReset={() => {
              for (const row of layers.initial)
                layers.config.setVisibility(row.id, row.visible, false);
              setLayers({ ...layers });
            }}
          />
        ) : (
          <p className="border-b p-3 text-xs">
            The saved PDF has no optional layers. Showing the saved composite.
          </p>
        ))}
      <div className="pdf-page-stage" tabIndex={0}>
        <canvas
          ref={canvas}
          role="img"
          aria-label={`Page ${page} of ${name}`}
        />
        <span className="sr-only">{pageText}</span>
      </div>
    </div>
  );
}
