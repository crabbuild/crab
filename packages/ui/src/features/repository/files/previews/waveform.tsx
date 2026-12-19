import { useEffect, useRef, useState } from "react";

// Only short buffered clips get a second, decoded copy. For streamed files
// use the playback signal so waveform inspection never requests more bytes.
export function Waveform({
  bytes,
  analyser,
  position,
  duration,
  seek,
}: {
  bytes?: Uint8Array;
  analyser?: AnalyserNode;
  position: number;
  duration: number;
  seek: (time: number) => void;
}) {
  const [peaks, setPeaks] = useState<number[]>();
  const canvas = useRef<HTMLCanvasElement>(null);
  useEffect(() => {
    if (!bytes || !duration || !window.OfflineAudioContext) return;
    let active = true;
    const context = new OfflineAudioContext(1, 1, 16000);
    void context
      .decodeAudioData(bytes.slice().buffer)
      .then((buffer) => {
        if (!active) return;
        const values = new Array<number>(240).fill(0);
        for (let c = 0; c < buffer.numberOfChannels; c++) {
          const samples = buffer.getChannelData(c);
          for (let i = 0; i < samples.length; i++) {
            const bin = Math.floor((i * values.length) / samples.length);
            values[bin] = Math.max(values[bin], Math.abs(samples[i]));
          }
        }
        setPeaks(values);
      })
      .catch(() => {
        if (active) setPeaks(undefined);
      });
    return () => {
      active = false;
    };
  }, [bytes, duration]);

  useEffect(() => {
    const target = canvas.current;
    const context = target?.getContext("2d");
    if (!target || !context || !analyser) return;
    const data = new Uint8Array(analyser.fftSize);
    let raf = 0;
    function draw() {
      if (!context || !target || !analyser) return;
      analyser.getByteTimeDomainData(data);
      context.clearRect(0, 0, 640, 100);
      context.beginPath();
      context.strokeStyle = getComputedStyle(target).color;
      context.lineWidth = 2;
      for (let i = 0; i < data.length; i++)
        context.lineTo((i * 640) / data.length, (data[i] * 100) / 256);
      context.stroke();
      raf = requestAnimationFrame(draw);
    }
    draw();
    return () => cancelAnimationFrame(raf);
  }, [analyser]);
  if (!bytes)
    return (
      <div className="w-full max-w-2xl text-center text-xs text-muted-foreground">
        <canvas
          className="h-24 w-full text-[var(--info)]"
          width={640}
          height={100}
          ref={canvas}
          aria-label="Live waveform"
        />
        {analyser ? "Live waveform" : "Play to see the live waveform"}
      </div>
    );
  if (!peaks) return null;
  return (
    <div className="relative flex h-24 w-full max-w-2xl items-center gap-px rounded-sm focus-within:ring-2 focus-within:ring-ring">
      {peaks.map((peak, i) => (
        <span
          key={i}
          className="flex-1 rounded-full"
          style={{
            height: Math.max(2, Math.min(96, peak * 96)),
            background:
              i < (position / duration) * peaks.length
                ? "var(--info)"
                : "var(--muted-foreground)",
          }}
        />
      ))}
      <input
        type="range"
        min={0}
        max={duration}
        step={0.01}
        value={Math.min(position, duration)}
        aria-label="Seek on waveform"
        aria-valuetext={position.toFixed(2) + " seconds"}
        className="absolute inset-0 h-full w-full cursor-crosshair opacity-0"
        onChange={(event) => seek(event.currentTarget.valueAsNumber)}
      />
    </div>
  );
}
