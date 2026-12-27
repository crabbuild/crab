import { Button } from "@/components/ui/button";
import { Slider } from "@/components/ui/slider";
import { formatBytes } from "@/lib/format";
import {
  Columns2Icon,
  ContrastIcon,
  LayersIcon,
  MoveHorizontalIcon,
} from "lucide-react";
import { useState } from "react";
import type { LoadedAsset } from "./asset-review";

const modes = [
  ["Side by side", Columns2Icon],
  ["Swipe", MoveHorizontalIcon],
  ["Overlay", LayersIcon],
  ["Difference", ContrastIcon],
] as const;

export function ImageComparison({
  assets,
  name,
}: {
  assets: LoadedAsset[];
  name: string;
}) {
  const [mode, setMode] = useState<(typeof modes)[number][0]>("Side by side");
  const [position, setPosition] = useState(50);
  const [actual, setActual] = useState(false);
  const [dimensions, setDimensions] = useState<Record<string, string>>({});
  const [failed, setFailed] = useState<string>();
  const split = mode === "Side by side";
  if (failed)
    return (
      <p className="px-4 pb-3" role="alert">
        {failed} image could not be decoded. Open the revision above to inspect
        the original file.
      </p>
    );
  return (
    <div className="border-t">
      <div className="flex flex-wrap items-center gap-2 px-3 py-2">
        {assets.length === 2 && (
          <div
            className="grid w-full grid-cols-2 gap-0.5 rounded-lg sm:flex sm:w-auto sm:flex-wrap bg-muted p-0.5"
            role="group"
            aria-label="Image comparison"
          >
            {modes.map(([label, Icon]) => (
              <Button
                size="sm"
                variant="ghost"
                className="text-xs aria-pressed:bg-background aria-pressed:shadow-xs"
                key={label}
                aria-pressed={mode === label}
                onClick={() => setMode(label)}
              >
                <Icon aria-hidden="true" />
                {label}
              </Button>
            ))}
          </div>
        )}
        {mode === "Overlay" && (
          <div className="flex items-center gap-2 text-xs">
            <Slider
              label="After opacity"
              className="w-32"
              value={position}
              onValueChange={setPosition}
            />
            <span className="tabular-nums">{position}% after</span>
          </div>
        )}
        {mode === "Difference" && (
          <span className="text-xs text-muted-foreground">
            Matching colors appear black. Transparency uses a white background.
          </span>
        )}
        {split && (
          <Button
            className="ml-auto text-xs"
            size="sm"
            variant="outline"
            onClick={() => setActual(!actual)}
          >
            {actual ? "Fit to view" : "Actual size"}
          </Button>
        )}
      </div>
      <div className={split ? "asset-pair" : "asset-stack"}>
        {assets.map(({ label, src, size }, i) => (
          <div className="asset-layer" key={label}>
            <div className="asset-caption">
              <strong>{label}</strong> {dimensions[label]} · {formatBytes(size)}
            </div>
            <div
              className="asset-surface"
              data-actual={split && actual}
              tabIndex={split && actual ? 0 : undefined}
              style={
                i === 0
                  ? undefined
                  : {
                      clipPath:
                        mode === "Swipe"
                          ? `inset(0 0 0 ${position}%)`
                          : undefined,
                      opacity: mode === "Overlay" ? position / 100 : undefined,
                      mixBlendMode:
                        mode === "Difference" ? "difference" : undefined,
                    }
              }
            >
              <img
                alt={`${label} · ${name}`}
                src={src}
                onLoad={({ currentTarget: image }) => {
                  const text = `${image.naturalWidth} × ${image.naturalHeight}`;
                  setDimensions((current) => ({ ...current, [label]: text }));
                }}
                onError={() => setFailed(label)}
              />
            </div>
          </div>
        ))}
        {mode === "Swipe" && (
          <div className="asset-divider">
            <span style={{ left: position + "%" }}>
              <MoveHorizontalIcon aria-hidden="true" size={18} />
            </span>
            <input
              type="range"
              min={0}
              max={100}
              value={position}
              aria-label="Reveal before image"
              aria-valuetext={`${position}% before`}
              onChange={(e) => setPosition(e.currentTarget.valueAsNumber)}
            />
          </div>
        )}
      </div>
    </div>
  );
}
