import { useEffect, useRef, useState } from "react";
import { FlipHorizontal2, RotateCw, Undo2, Download } from "lucide-react";
import { Button } from "@/components/ui/button";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { FieldSelect } from "@/components/ui/field-select";
import type { TextureSource } from "./texture.worker";
import { MAX_PREVIEW_BYTES, type TextureKind } from "./model";

const original = { channel: "RGBA", rotation: 0, flipped: false, exposure: 0 };
const channels = {
  RGBA: "All channels",
  RGB: "Ignore alpha",
  R: "Red",
  G: "Green",
  B: "Blue",
  A: "Alpha",
};

export function TexturePreview({
  url,
  size,
  kind,
  name,
}: {
  url: string;
  size: number;
  kind: TextureKind;
  name: string;
}) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const worker = useRef<Worker | null>(null);
  const source = useRef<TextureSource | undefined>(undefined);
  const [edit, setEdit] = useState(original);
  const [zoom, setZoom] = useState("fit");
  const [mip, setMip] = useState<number>();
  const [busy, setBusy] = useState(true);
  const [info, setInfo] = useState<{
    label: string;
    width: number;
    height: number;
    mip?: number;
    firstMip?: number;
    levels?: number;
  }>();
  const [error, setError] = useState("");
  const [exportError, setExportError] = useState(false);

  useEffect(() => {
    if (kind !== "dds" && kind !== "ktx2" && size > MAX_PREVIEW_BYTES) {
      setError(
        "This texture exceeds the 50 MiB preview limit. Download the original to inspect it.",
      );
      return;
    }
    const decoder = new Worker(
      new URL("./texture.worker.ts", import.meta.url),
      { type: "module" },
    );
    worker.current = decoder;
    decoder.onerror = () => setError("The texture preview could not start.");
    decoder.onmessage = ({
      data,
    }: MessageEvent<
      { error: string } | { frame: ImageData; source: TextureSource }
    >) => {
      if ("error" in data) return setError(data.error);
      const target = canvas.current;
      const context = target?.getContext("2d");
      if (!target || !context)
        return setError("Canvas rendering is unavailable.");
      const { frame } = data;
      source.current = data.source;
      const { label, mip, levels, firstMip } = data.source;
      target.width = frame.width;
      target.height = frame.height;
      context.putImageData(frame, 0, 0);
      setInfo({
        label,
        width: frame.width,
        height: frame.height,
        mip,
        levels,
        firstMip,
      });
      setBusy(false);
    };
    return () => {
      worker.current = null;
      decoder.onmessage = null;
      decoder.onerror = null;
      decoder.terminate();
    };
  }, [url, size, kind, mip]);

  useEffect(() => {
    const decoder = worker.current;
    if (!busy || !decoder) return;
    // The tab owns the source pixels between edits. Transfer ownership
    // during rendering so worker teardown never leaves a second copy.
    const cached = source.current;
    source.current = undefined;
    decoder.postMessage(
      { input: cached ?? { url, size, kind, mip }, edit },
      cached ? [cached.pixels.buffer] : [],
    );
    const timeout = setTimeout(() => {
      decoder.terminate();
      setError(
        "Texture preview timed out. Download the original to inspect it.",
      );
    }, 60000);
    return () => clearTimeout(timeout);
  }, [url, size, kind, mip, edit, busy]);

  function apply(next: typeof original) {
    if (busy) return;
    setBusy(true);
    setEdit(next);
  }

  function rotate() {
    // Mirroring happens after rotation, so a mirrored view reverses the turn.
    const rotation = (edit.rotation + (edit.flipped ? 3 : 1)) % 4;
    apply({ ...edit, rotation });
  }

  function exportPng() {
    setExportError(false);
    canvas.current?.toBlob((blob) => {
      if (!blob) return setExportError(true);
      const link = document.createElement("a");
      link.href = URL.createObjectURL(blob);
      const base = name
        .split("/")
        .pop()
        ?.replace(/\.[^.]+$/, "");
      link.download = `${base}-${edit.channel.toLowerCase()}.png`;
      link.click();
      setTimeout(() => URL.revokeObjectURL(link.href), 1000);
    }, "image/png");
  }

  if (error)
    return (
      <div className="file-preview-notice error" role="alert">
        {error}
      </div>
    );
  return (
    <div className="media-preview" aria-busy={busy}>
      {!info && (
        <div role="status" className="file-preview-notice">
          Loading texture…
        </div>
      )}
      <div hidden={!info}>
        <div className="media-preview-toolbar flex-wrap">
          <ToggleGroup
            type="single"
            size="sm"
            variant="outline"
            spacing={0}
            aria-label="Texture channels"
            value={edit.channel}
            aria-disabled={busy}
            onValueChange={(channel) => channel && apply({ ...edit, channel })}
          >
            {Object.entries(channels).map(([channel, title]) => (
              <ToggleGroupItem
                key={channel}
                value={channel}
                title={title}
                aria-label={title}
                className="font-mono data-[state=on]:bg-primary data-[state=on]:text-primary-foreground"
              >
                {channel}
              </ToggleGroupItem>
            ))}
          </ToggleGroup>
          {(kind === "hdr" || kind === "exr") && (
            <div className="flex items-center gap-1">
              <Button
                size="xs"
                variant="outline"
                aria-label="Decrease exposure"
                disabled={busy || edit.exposure <= -8}
                onClick={() => apply({ ...edit, exposure: edit.exposure - 1 })}
              >
                −
              </Button>
              <output className="w-16 text-center">
                {edit.exposure > 0 ? "+" : ""}
                {edit.exposure} EV
              </output>
              <Button
                size="xs"
                variant="outline"
                aria-label="Increase exposure"
                disabled={busy || edit.exposure >= 8}
                onClick={() => apply({ ...edit, exposure: edit.exposure + 1 })}
              >
                +
              </Button>
            </div>
          )}
          {info?.levels && info.levels > 1 && (
            <FieldSelect
              label="Mip level"
              value={String(info.mip)}
              disabled={busy}
              options={Array.from({ length: info.levels }, (_, i) => {
                return {
                  value: String(i),
                  label: `Mip ${i}`,
                  disabled: i < (info.firstMip ?? 0),
                };
              })}
              onValueChange={(value) => {
                source.current = undefined;
                setBusy(true);
                setEdit(original);
                setZoom("fit");
                setMip(Number(value));
              }}
            />
          )}
          <div className="flex items-center gap-1">
            <Button
              variant="ghost"
              size="icon-sm"
              title="Rotate clockwise"
              aria-label="Rotate clockwise"
              aria-disabled={busy}
              onClick={rotate}
            >
              <RotateCw />
            </Button>
            <Button
              variant="ghost"
              size="icon-sm"
              title="Flip horizontally"
              aria-label="Flip horizontally"
              aria-disabled={busy}
              aria-pressed={edit.flipped}
              onClick={() => apply({ ...edit, flipped: !edit.flipped })}
            >
              <FlipHorizontal2 />
            </Button>
            <Button
              variant="ghost"
              size="sm"
              aria-disabled={busy}
              onClick={() => {
                setZoom("fit");
                apply(original);
              }}
            >
              <Undo2 /> Reset
            </Button>
            <Button
              variant="outline"
              size="sm"
              disabled={busy}
              onClick={exportPng}
            >
              <Download /> Export PNG
            </Button>
          </div>
        </div>
        {exportError && <p role="alert">Could not export this image.</p>}
        <div className="image-stage" tabIndex={0}>
          <canvas
            ref={canvas}
            role="img"
            aria-label={`${edit.channel} preview of ${name}`}
            style={
              info && {
                width:
                  zoom === "fit"
                    ? `min(100%, calc((75vh - 4rem) * ${info.width / info.height}))`
                    : info.width * Number(zoom),
              }
            }
          />
        </div>
        <div className="media-preview-toolbar flex-wrap">
          <span className="font-mono text-xs text-muted-foreground">
            {info && `${info.label} · ${info.width} × ${info.height} px`}
          </span>
          <ToggleGroup
            type="single"
            variant="outline"
            size="sm"
            spacing={0}
            aria-label="Texture zoom"
            value={zoom}
            onValueChange={(value) => value && setZoom(value)}
          >
            {["fit", "1", "2", "4"].map((value) => (
              <ToggleGroupItem
                key={value}
                value={value}
                className="data-[state=on]:bg-primary data-[state=on]:text-primary-foreground"
              >
                {value === "fit" ? "Fit" : value === "1" ? "1:1" : `${value}×`}
              </ToggleGroupItem>
            ))}
          </ToggleGroup>
        </div>
      </div>
    </div>
  );
}
