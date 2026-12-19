import { useEffect, useState } from "react";
import { Box, Ruler } from "lucide-react";
import { Button } from "@/components/ui/button";
import type { openScene } from "./viewer";
import { Input } from "@/components/ui/input";
import {
  Popover,
  PopoverTrigger,
  PopoverContent,
} from "@/components/ui/popover";

type Viewer = Awaited<ReturnType<typeof openScene>>;
type Cad = NonNullable<Viewer["cad"]>;

export function CadTools({
  cad,
  canvas,
  panel,
}: {
  cad: Cad;
  canvas: HTMLCanvasElement;
  panel: HTMLDivElement;
}) {
  const [axis, setAxis] = useState("");
  const [position, setPosition] = useState(50);
  const [ruler, setRuler] = useState("");
  const measuring = !!ruler;
  function toggleRuler(enabled: boolean) {
    cad.resetRuler();
    setRuler(enabled ? "Pick start point" : "");
  }
  const [part, setPart] = useState(-1);
  const [query, setQuery] = useState("");
  const [open, setOpen] = useState(false);
  const [dimensions, setDimensions] = useState(cad.dimensions);
  const parts = cad.parts;
  const selected = parts[part];
  function isolate(index: number) {
    const next = cad.isolate(index);
    if (!next) return;
    toggleRuler(false);
    setPart(index);
    setDimensions(next);
    setOpen(false);
    setQuery("");
    setAxis("");
    setPosition(50);
  }
  useEffect(() => {
    if (!measuring && (selected || parts.length < 2)) return;
    canvas.style.cursor = measuring ? "crosshair" : "";
    let start: PointerEvent | undefined;
    const controller = new AbortController();
    const { signal } = controller;
    canvas.addEventListener(
      "pointerdown",
      (event) => {
        start = event.isPrimary && event.button === 0 ? event : undefined;
      },
      { signal },
    );
    canvas.addEventListener(
      "pointerup",
      (event) => {
        if (
          !start ||
          start.pointerId !== event.pointerId ||
          Math.hypot(
            event.clientX - start.clientX,
            event.clientY - start.clientY,
          ) > 4
        )
          return;
        const rect = canvas.getBoundingClientRect();
        const hit = cad.pick(
          ((event.clientX - rect.left) * 2) / rect.width - 1,
          1 - ((event.clientY - rect.top) * 2) / rect.height,
        );
        if (!hit) return;
        if (measuring) setRuler(cad.measure(hit.point));
        else if (hit.index >= 0) isolate(hit.index);
      },
      { signal },
    );
    return () => {
      canvas.style.cursor = "";
      controller.abort();
    };
  }, [cad, canvas, selected, parts, measuring]);
  const matches = [];
  if (open) {
    const term = query.trim().toLowerCase();
    for (let i = 0; i < parts.length && matches.length < 60; i++) {
      if (parts[i].name.toLowerCase().includes(term)) matches.push(i);
    }
  }
  return (
    <div className="flex flex-wrap items-center gap-2 border-b px-3 py-2 text-xs">
      {parts.length > 1 && (
        <>
          <Popover open={open} onOpenChange={setOpen}>
            <PopoverTrigger asChild>
              <Button
                size="sm"
                variant="outline"
                aria-label={
                  selected
                    ? `Isolate part · ${selected.name}`
                    : `Isolate part · ${parts.length.toLocaleString()} parts`
                }
                title="Select here or click a part on the model"
              >
                <Box />
                <span className="max-w-44 truncate">
                  {selected?.name ?? parts.length.toLocaleString() + " parts"}
                </span>
              </Button>
            </PopoverTrigger>
            <PopoverContent align="start" container={panel}>
              <Input
                type="search"
                aria-label="Find a part"
                placeholder="Find a part by name or number"
                value={query}
                onChange={(e) => setQuery(e.target.value)}
              />
              <div className="max-h-52 overflow-auto">
                {matches.map((index) => (
                  <Button
                    key={index}
                    variant="ghost"
                    size="sm"
                    className="w-full justify-start"
                    onClick={() => isolate(index)}
                  >
                    <span className="truncate">{parts[index].name}</span>
                  </Button>
                ))}
                {!matches.length && "No matching parts."}
                {matches.length === 60 && (
                  <p className="p-2 text-xs text-muted-foreground">
                    Showing the first 60. Refine your search to see more.
                  </p>
                )}
              </div>
            </PopoverContent>
          </Popover>
          {selected && (
            <Button size="xs" variant="ghost" onClick={() => isolate(-1)}>
              Show all
            </Button>
          )}
        </>
      )}
      <div className="flex items-center gap-1">
        <span className="mr-1 text-muted-foreground">Section</span>
        {["X", "Y", "Z"].map((value) => (
          <Button
            key={value}
            size="xs"
            aria-label={`Section ${value}`}
            aria-pressed={axis === value}
            variant={axis === value ? "default" : "outline"}
            onClick={() => {
              const next = value === axis ? "" : value;
              toggleRuler(false);
              setAxis(next);
              setPosition(50);
              cad.section(next, 50);
            }}
          >
            {value}
          </Button>
        ))}
      </div>
      {axis && (
        <label className="flex items-center gap-2 font-mono">
          <input
            type="range"
            aria-label="Section position"
            className="w-32 accent-primary"
            value={position}
            onChange={(e) => {
              toggleRuler(false);
              setPosition(e.target.valueAsNumber);
              cad.section(axis, e.target.valueAsNumber);
            }}
          />
          {position}%
        </label>
      )}
      <Button
        aria-pressed={measuring}
        variant={measuring ? "default" : "outline"}
        size="xs"
        title="Approximate straight-line distance between two mesh points"
        onClick={() => toggleRuler(!measuring)}
      >
        <Ruler /> Measure
      </Button>
      {measuring && (
        <span role="status" className="font-mono">
          {ruler}
        </span>
      )}
      <span
        className="ml-auto font-mono"
        role="status"
        title="Approximate extents of the uncut mesh"
      >
        XYZ ≈ {dimensions}
      </span>
    </div>
  );
}
