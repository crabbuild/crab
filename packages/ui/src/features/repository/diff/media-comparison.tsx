import { Button } from "@/components/ui/button";
import { formatBytes } from "@/lib/format";
import { useEffect, useRef, useState } from "react";
import { Waveform } from "../files/previews/waveform";
import type { LoadedAsset } from "./asset-review";

export default function MediaComparison({
  assets,
  video,
}: {
  assets: LoadedAsset[];
  video: boolean;
}) {
  const players = useRef<(HTMLMediaElement | null)[]>([]);
  const Media = video ? "video" : "audio";
  const [durations, setDurations] = useState<number[]>([]);
  const [positions, setPositions] = useState<number[]>([]);
  // A blob can finish loading while React is still preparing the lazy player.
  // Read the current state at mount as well as subsequent duration changes.
  useEffect(() => {
    const elements = players.current.slice();
    const update = () =>
      setDurations(elements.map((el) => (el?.error ? -1 : el?.duration || 0)));
    update();
    for (const el of elements) {
      el?.addEventListener("durationchange", update);
      el?.addEventListener("error", update);
    }
    return () => {
      for (const el of elements) {
        el?.removeEventListener("durationchange", update);
        el?.removeEventListener("error", update);
      }
    };
  }, []);
  return (
    <div className="asset-pair">
      {assets.map(({ label, src, bytes, size }, i) => {
        const other = 1 - i;
        const duration = durations[i];
        return (
          <section
            key={label}
            aria-label={label}
            className="flex min-w-0 flex-col items-center gap-3 bg-background p-3"
          >
            <div className="text-xs">
              <strong>{label}</strong> · {formatBytes(size)}{" "}
              {Number.isFinite(duration) &&
                duration > 0 &&
                ` · ${duration.toFixed(2)} s`}
            </div>
            {!video &&
              duration > 0 &&
              duration <= 180 &&
              size <= 8 * 1024 * 1024 && (
                <Waveform
                  bytes={bytes}
                  position={positions[i] ?? 0}
                  duration={duration}
                  seek={(time) => {
                    const el = players.current[i];
                    if (el) el.currentTime = time;
                  }}
                />
              )}
            <Media
              className="w-full max-h-[55vh]"
              controls
              playsInline
              preload="metadata"
              src={src}
              aria-label={`${label} ${video ? "video" : "audio"}`}
              ref={(el) => {
                players.current[i] = el;
              }}
              onPlay={() => players.current[other]?.pause()}
              onTimeUpdate={({ currentTarget }) => {
                const time = currentTarget.currentTime;
                setPositions((prev) => {
                  const next = [...prev];
                  next[i] = time;
                  return next;
                });
              }}
            />
            {duration < 0 && (
              <p role="alert">
                This file could not be played. Check browser codec support.
              </p>
            )}
            {assets.length === 2 && (
              <Button
                size="sm"
                variant="outline"
                disabled={!(duration > 0 && durations[other] > 0)}
                onClick={() => {
                  const source = players.current[i],
                    target = players.current[other];
                  if (!source || !target) return;
                  source.pause();
                  target.pause();
                  target.currentTime = Math.min(
                    source.currentTime,
                    target.duration,
                  );
                }}
              >
                Sync {assets[other].label.toLowerCase()} to this time
              </Button>
            )}
          </section>
        );
      })}
    </div>
  );
}
