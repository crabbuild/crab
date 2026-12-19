import { useEffect, useRef, useState } from "react";
import {
  Box,
  Focus,
  Grid3X3,
  Maximize,
  Minus,
  Plus,
  Play,
  Pause,
} from "lucide-react";
import { surfaceLimitMiB } from "./draft";
import { CadTools } from "./cad-tools";
import { Button } from "@/components/ui/button";
import { FieldSelect } from "@/components/ui/field-select";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { Spinner } from "@/components/ui/spinner";
import type { MeshData, Scan } from "./mesh";
import { decodeMesh, openScene } from "./viewer";
import type { ModelSource } from "./gltf";

type Props = ModelSource & { name: string };

export default function ScenePreview(props: Props) {
  const [mesh, setMesh] = useState<MeshData>();
  const [scanned, setScanned] = useState<MeshData>();
  const [draft, setDraft] = useState<MeshData>();
  const [error, setError] = useState("");
  const [status, setStatus] = useState("Loading geometry…");
  const [attempt, retry] = useState(0);
  const active = useRef<AbortController | null>(null);
  const [pointsRequested, setPointsRequested] = useState(false);
  const limit = surfaceLimitMiB(props.format);
  const offerPoints =
    !!limit && props.size > limit * 1024 ** 2 && !pointsRequested;
  const gltf = props.format === "glb" || props.format === "gltf";
  useEffect(() => {
    if (gltf || mesh || error || offerPoints) return;
    const controller = new AbortController();
    active.current = controller;
    const { signal } = controller;
    queueMicrotask(() => {
      if (signal.aborted) return;
      decodeMesh(props, signal, { status: setStatus, preview: setDraft })
        .then((mesh) => {
          if (signal.aborted) return;
          setDraft(undefined);
          setMesh(mesh);
        })
        .catch((reason: unknown) => {
          if (!signal.aborted)
            setError(
              reason instanceof Error
                ? reason.message
                : "Cannot display this model.",
            );
        });
    });
    return () => controller.abort();
  }, [
    attempt,
    gltf,
    mesh,
    error,
    offerPoints,
    props.url,
    props.size,
    props.format,
    props.native,
  ]);
  if (offerPoints)
    return (
      <div className="flex flex-col items-center gap-2 p-4 text-center text-sm">
        <span role="alert">
          Surface previews support files up to {limit} MiB. Sample source points
          without assembly placement or measurements.
        </span>
        <Button
          variant="outline"
          size="sm"
          onClick={() => setPointsRequested(true)}
        >
          Preview points · read 4 MiB
        </Button>
      </div>
    );
  const ready = gltf || !!mesh;
  return (
    <>
      {!ready && (
        <div className="flex flex-wrap items-center justify-center gap-2 border-b px-3 py-3 text-sm">
          {error ? (
            <>
              <span role="alert" className="file-preview-notice error">
                {error}
              </span>
              <Button
                variant="outline"
                size="sm"
                onClick={() => {
                  setError("");
                  setStatus("Loading geometry…");
                  retry(attempt + 1);
                }}
              >
                Retry
              </Button>
            </>
          ) : (
            <>
              <Spinner />
              <span role="status">{status}</span>
              <Button
                variant="outline"
                size="sm"
                onClick={() => {
                  active.current?.abort();
                  setError("Conversion canceled.");
                }}
              >
                Cancel
              </Button>
            </>
          )}
          {draft && (
            <span className="text-xs text-muted-foreground">
              Source points only · Assembly placements not applied
            </span>
          )}
        </div>
      )}
      {(ready || draft) && (
        <ModelPanel
          key={scanned ? "overview" : ready ? "model" : "draft"}
          {...props}
          scanned={scanned ?? mesh ?? draft}
          onScan={setScanned}
        />
      )}
    </>
  );
}

function ScanButton({
  scan,
  onScan,
}: {
  scan: Scan;
  onScan: (mesh: MeshData) => void;
}) {
  const active = useRef<AbortController | null>(null);
  const [percent, setPercent] = useState<number>();
  const [error, setError] = useState("");
  useEffect(() => {
    return () => {
      active.current?.abort();
      active.current = null;
      setPercent(undefined);
    };
  }, []);
  function start() {
    if (active.current) {
      active.current.abort();
      active.current = null;
      setPercent(undefined);
      return;
    }
    const controller = new AbortController();
    active.current = controller;
    setPercent(0);
    setError("");
    decodeMesh(scan, controller.signal, { progress: setPercent })
      .then((mesh) => {
        if (!controller.signal.aborted) onScan(mesh);
      })
      .catch((reason: unknown) => {
        if (controller.signal.aborted) return;
        setError(
          reason instanceof Error
            ? reason.message
            : "Could not scan this model.",
        );
        setPercent(undefined);
        active.current = null;
      });
  }
  const size =
    scan.length >= 1024 ** 3
      ? (scan.length / 1024 ** 3).toFixed(2) + " GiB"
      : Math.ceil(scan.length / 1024 ** 2) + " MiB";
  return (
    <>
      <Button
        variant="outline"
        size="xs"
        onClick={start}
        title="Stream positions to see a point cloud across the full mesh"
      >
        {percent === undefined
          ? `Scan shape · read ${size}`
          : `Cancel scan · ${percent}%`}
      </Button>
      {error && <span role="alert">{error}</span>}
    </>
  );
}

function ModelPanel({
  name,
  scanned,
  onScan,
  ...input
}: Props & { scanned?: MeshData; onScan: (mesh: MeshData) => void }) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const panel = useRef<HTMLDivElement>(null);
  const [viewer, setViewer] = useState<Awaited<ReturnType<typeof openScene>>>();
  const [error, setError] = useState("");
  const [mode, setMode] = useState("materials");
  const [fullscreenError, setFullscreenError] = useState(false);
  const [grid, setGrid] = useState(true);
  const [clip, setClip] = useState("0");
  const [playing, setPlaying] = useState(false);
  const { url, size, format, repo, rev, directory, native } = input;
  const geometryOnly = format === "obj" || format === "stl";
  // The file view keys this panel by pinned URL and preview stage. A tab
  // resume may reconnect effects without changing either decoded input.
  useEffect(() => {
    if (viewer || error) return;
    const controller = new AbortController();
    const { signal } = controller;
    queueMicrotask(() => {
      if (signal.aborted) return;
      openScene(
        { url, size, format, repo, rev, directory, native },
        signal,
        scanned,
      )
        .then((scene) => {
          if (!signal.aborted) setViewer(scene);
        })
        .catch((reason: unknown) => {
          if (!signal.aborted)
            setError(
              reason instanceof Error
                ? reason.message
                : "Could not display this model.",
            );
        });
    });
    return () => controller.abort();
  }, [
    url,
    size,
    format,
    repo.id,
    rev,
    directory,
    native,
    scanned,
    viewer,
    error,
  ]);
  useEffect(() => {
    const target = canvas.current;
    if (!target || !viewer || error) return;
    const lost = () =>
      setError("Graphics context lost. Reopen Preview to retry.");
    try {
      const detach = viewer.attach(target);
      target.addEventListener("webglcontextlost", lost);
      return () => {
        target.removeEventListener("webglcontextlost", lost);
        detach();
      };
    } catch (reason) {
      setError(
        reason instanceof Error
          ? reason.message
          : "Could not start the model viewer.",
      );
    }
  }, [viewer, error]);
  if (error)
    return (
      <div role="alert" className="file-preview-notice error">
        {error}
      </div>
    );
  return (
    <div
      ref={panel}
      className="model-viewer"
      role="region"
      aria-label={`3D preview of ${name}`}
    >
      {viewer && (
        <div className="media-preview-toolbar flex-wrap">
          <div className="flex items-center gap-2">
            <Box className="size-4 text-muted-foreground" aria-hidden />
            <strong className="font-mono text-xs">
              {format.toUpperCase()}
            </strong>
            {viewer.triangles > 0 && (
              <ToggleGroup
                type="single"
                variant="outline"
                size="sm"
                spacing={0}
                value={mode}
                aria-label="Shading"
                onValueChange={(next) => {
                  if (next) {
                    viewer.shade(next);
                    setMode(next);
                  }
                }}
              >
                {Object.entries(
                  geometryOnly
                    ? { materials: "Solid", wire: "Wireframe" }
                    : {
                        materials: "Materials",
                        clay: "Solid",
                        wire: "Wireframe",
                      },
                ).map(([value, label]) => (
                  <ToggleGroupItem
                    key={value}
                    value={value}
                    className="data-[state=on]:bg-primary data-[state=on]:text-primary-foreground"
                  >
                    {label}
                  </ToggleGroupItem>
                ))}
              </ToggleGroup>
            )}
          </div>
          <div className="flex items-center gap-1">
            <Button
              size="icon-sm"
              variant="ghost"
              aria-label="Toggle floor grid"
              title="Floor grid"
              aria-pressed={grid}
              onClick={() => {
                viewer.grid(!grid);
                setGrid(!grid);
              }}
            >
              <Grid3X3 />
            </Button>
            <Button
              size="icon-sm"
              variant="ghost"
              aria-label="Zoom out"
              title="Zoom out"
              onClick={() => viewer.zoom(false)}
            >
              <Minus />
            </Button>
            <Button
              size="icon-sm"
              variant="ghost"
              aria-label="Zoom in"
              title="Zoom in"
              onClick={() => viewer.zoom(true)}
            >
              <Plus />
            </Button>
            <Button size="sm" variant="outline" onClick={() => viewer.view()}>
              <Focus /> Fit
            </Button>
            {document.fullscreenEnabled && (
              <Button
                size="icon-sm"
                variant="ghost"
                title="Fullscreen"
                aria-label="Toggle fullscreen"
                onClick={() => {
                  if (document.fullscreenElement)
                    void document.exitFullscreen();
                  else
                    void panel.current
                      ?.requestFullscreen()
                      .catch(() => setFullscreenError(true));
                }}
              >
                <Maximize />
              </Button>
            )}
          </div>
        </div>
      )}
      {viewer?.cad && (
        <CadTools cad={viewer.cad} panel={panel} canvasRef={canvas} />
      )}
      {fullscreenError && (
        <span role="status" className="px-3 text-xs">
          Fullscreen is unavailable.
        </span>
      )}
      {viewer?.sample && (
        <div className="flex flex-wrap items-center justify-between gap-2 border-b bg-muted px-3 py-2 text-xs">
          <span role="status">{viewer.sample}. Download for full detail.</span>
          {viewer.scan && <ScanButton scan={viewer.scan} onScan={onScan} />}
        </div>
      )}
      <div className="model-stage">
        {!viewer && (
          <div
            className="absolute inset-0 flex items-center justify-center gap-2 text-sm"
            role="status"
          >
            <Spinner /> Loading geometry…
          </div>
        )}
        <canvas
          ref={canvas}
          tabIndex={0}
          role="img"
          aria-label={`Model of ${name}. Arrow keys orbit, plus and minus zoom, Home fits.`}
          onKeyDown={(event) => {
            if (!viewer) return;
            const step = Math.PI / 12;
            switch (event.key) {
              case "ArrowLeft":
                viewer.rotate(step, 0);
                break;
              case "ArrowRight":
                viewer.rotate(-step, 0);
                break;
              case "ArrowUp":
                viewer.rotate(0, step);
                break;
              case "ArrowDown":
                viewer.rotate(0, -step);
                break;
              case "+":
              case "=":
                viewer.zoom(true);
                break;
              case "-":
                viewer.zoom(false);
                break;
              case "Home":
                viewer.view();
                break;
              default:
                return;
            }
            event.preventDefault();
          }}
        />
        {viewer && (
          <div className="absolute top-3 left-3 flex gap-1 rounded-md border bg-background/95 p-1">
            {["Front", "Top", "Right"].map((label) => (
              <Button
                key={label}
                variant="ghost"
                size="xs"
                onClick={() => viewer.view(label.toLowerCase())}
              >
                {label}
              </Button>
            ))}
          </div>
        )}
      </div>
      {viewer && (
        <div className="flex flex-wrap items-center justify-between gap-2 border-t px-3 py-2.5 text-xs text-muted-foreground">
          <span className="font-mono">
            {viewer.triangles > 0
              ? `${viewer.triangles.toLocaleString()} triangle${viewer.triangles === 1 ? "" : "s"}`
              : `${viewer.points.toLocaleString()} points`}
            {geometryOnly
              ? " · Geometry only"
              : viewer.cad
                ? viewer.cad.parts.length > 1
                  ? " · Click a part to isolate"
                  : " · Surface mesh"
                : viewer.triangles > 0 &&
                  ` · ${viewer.materialCount} material${viewer.materialCount === 1 ? "" : "s"}`}
          </span>
          {viewer.clips.length > 0 ? (
            <div className="flex min-w-0 items-center gap-2">
              <Button
                size="icon-sm"
                variant="outline"
                aria-label={playing ? "Pause animation" : "Play animation"}
                onClick={() => {
                  viewer.play(Number(clip), !playing);
                  setPlaying(!playing);
                }}
              >
                {playing ? <Pause /> : <Play />}
              </Button>
              <FieldSelect
                label="Animation clip"
                value={clip}
                className="max-w-48"
                options={viewer.clips.map((item, i) => ({
                  value: String(i),
                  label: item.name || `Clip ${i + 1}`,
                }))}
                onValueChange={(value) => {
                  setClip(value);
                  viewer.play(Number(value), playing);
                }}
              />
            </div>
          ) : (
            <>
              <span className="pointer-coarse:hidden">
                Drag to orbit · Shift-drag to pan · Scroll to zoom
              </span>
              <span className="hidden pointer-coarse:inline">
                Drag to orbit · Pinch to zoom · Two fingers to pan
              </span>
            </>
          )}
        </div>
      )}
    </div>
  );
}
