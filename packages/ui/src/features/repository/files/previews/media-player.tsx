import type { Repository } from "@/lib/api";
import type { CodeThemes } from "@/lib/code-theme";
import { repoHref } from "@/lib/repository-route";
import { CreateIssueModal } from "@/features/issues/create-modal";
import { Waveform } from "./waveform";
import { useEffect, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { FieldSelect } from "@/components/ui/field-select";
import { Slider } from "@/components/ui/slider";
import {
  MaximizeIcon,
  StepBack,
  StepForward,
  Link2,
  MessageSquarePlus,
  PauseIcon,
  PlayIcon,
  Volume2Icon,
  VolumeXIcon,
} from "lucide-react";

const speeds = ["0.5", "1", "1.25", "1.5", "2"].map((value) => ({
  value,
  label: `${value}×`,
}));

function timestamp(seconds: number) {
  const minutes = Math.floor(seconds / 60);
  return `${minutes}:${String(Math.floor(seconds) % 60).padStart(2, "0")}`;
}

export function MediaPlayer({
  src,
  name,
  video,
  review,
  bytes,
}: {
  review?: {
    repo: Repository;
    rev: string;
    path: string;
    reviewCsrf?: string;
    theme: "light" | "dark";
    codeThemes: CodeThemes;
  };
  bytes?: Uint8Array;
  src: string;
  name: string;
  video: boolean;
}) {
  const media = useRef<HTMLMediaElement | null>(null);
  const container = useRef<HTMLDivElement>(null);
  const [playing, setPlaying] = useState(false);
  const [duration, setDuration] = useState(0);
  const [position, setPosition] = useState(0);
  const [volume, setVolume] = useState(100);
  const [muted, setMuted] = useState(false);
  const [feedback, setFeedback] = useState("");
  const [fps, setFps] = useState("30");
  const [note, setNote] = useState("");
  const bufferedWaveform = bytes && duration <= 180 ? bytes : undefined;
  const audio = useRef<{ context: AudioContext; analyser: AnalyserNode }>(null);
  useEffect(() => {
    const player = media.current;
    if (!player) return;
    function syncDuration() {
      if (player && Number.isFinite(player.duration))
        setDuration(player.duration);
    }
    function followTimestamp() {
      const match = window.location.hash.match(/^#t=(\d+(?:\.\d+)?)$/);
      if (!review || !match || !player || !Number.isFinite(player.duration))
        return;
      player.currentTime = Math.min(player.duration, Number(match[1]));
    }
    player.addEventListener("loadedmetadata", syncDuration);
    player.addEventListener("durationchange", syncDuration);
    syncDuration();
    player.addEventListener("loadedmetadata", followTimestamp);
    window.addEventListener("hashchange", followTimestamp);
    followTimestamp();
    return () => {
      player.removeEventListener("loadedmetadata", syncDuration);
      player.removeEventListener("durationchange", syncDuration);
      player.removeEventListener("loadedmetadata", followTimestamp);
      window.removeEventListener("hashchange", followTimestamp);
      void audio.current?.context.close();
      audio.current = null;
    };
  }, [src, review?.rev]);
  function enableWaveform(player: HTMLMediaElement) {
    if (!review || bufferedWaveform || video || audio.current) return;
    let context: AudioContext | undefined;
    try {
      context = new AudioContext();
      const analyser = context.createAnalyser();
      analyser.connect(context.destination);
      context.createMediaElementSource(player).connect(analyser);
      audio.current = { context, analyser };
    } catch {
      void context?.close();
      setFeedback("Live waveform unavailable.");
    }
  }
  function step(delta: number) {
    const player = media.current;
    if (!player) return;
    player.pause();
    player.currentTime = Math.min(
      duration,
      Math.max(0, player.currentTime + delta / Number(fps)),
    );
  }
  function timestampLink() {
    if (!review) return "";
    const path = repoHref(review.repo, {
      rev: review.rev,
      path: review.path,
      kind: "Blob",
    });
    return (
      window.location.origin +
      path +
      "#t=" +
      (media.current?.currentTime ?? 0).toFixed(3)
    );
  }
  const Media = video ? "video" : "audio";
  const label = `${video ? "Video" : "Audio"} preview of ${name}`;

  return (
    <div
      ref={container}
      className="media-player"
      role="region"
      aria-label={label}
    >
      <Media
        ref={(element: HTMLMediaElement | null) => {
          media.current = element;
        }}
        src={src}
        preload="metadata"
        playsInline={video}
        onPlay={() => setPlaying(true)}
        onPause={() => setPlaying(false)}
        onTimeUpdate={({ currentTarget }) =>
          setPosition(currentTarget.currentTime)
        }
        onVolumeChange={({ currentTarget }) => {
          setMuted(currentTarget.muted);
          setVolume(Math.round(currentTarget.volume * 100));
        }}
        onError={() => setFeedback("This file could not be played.")}
      />
      {review && !video && (
        <Waveform
          bytes={bufferedWaveform}
          duration={duration}
          position={position}
          analyser={playing ? audio.current?.analyser : undefined}
          seek={(time) => {
            if (media.current) media.current.currentTime = time;
          }}
        />
      )}
      <div className="flex w-full max-w-2xl flex-wrap items-center gap-3">
        <Button
          variant="outline"
          size="icon"
          aria-label={playing ? "Pause" : "Play"}
          onClick={() => {
            const player = media.current;
            if (!player) return;
            setFeedback("");
            if (player.paused) {
              enableWaveform(player);
              void audio.current?.context.resume();
              void player
                .play()
                .catch(() => setFeedback("This file could not be played."));
            } else player.pause();
          }}
        >
          {playing ? <PauseIcon /> : <PlayIcon />}
        </Button>
        <Slider
          className="min-w-24 flex-1"
          label="Playback position"
          min={0}
          max={duration || 1}
          step={0.1}
          disabled={!duration}
          value={Math.min(position, duration)}
          onValueChange={(value) => {
            if (media.current) media.current.currentTime = value;
          }}
        />
        <span className="font-mono text-xs tabular-nums">
          {timestamp(position)} / {timestamp(duration)}
        </span>
        <Button
          variant="outline"
          size="icon"
          aria-label={muted ? "Unmute" : "Mute"}
          onClick={() => {
            if (media.current) media.current.muted = !muted;
          }}
        >
          {muted ? <VolumeXIcon /> : <Volume2Icon />}
        </Button>
        <Slider
          className="w-16"
          label="Volume"
          min={0}
          max={100}
          value={muted ? 0 : volume}
          onValueChange={(value) => {
            if (!media.current) return;
            media.current.volume = value / 100;
            media.current.muted = false;
          }}
        />
        <FieldSelect
          label="Playback speed"
          defaultValue="1"
          options={speeds}
          onValueChange={(value) => {
            if (media.current) media.current.playbackRate = Number(value);
          }}
        />
        {video && document.fullscreenEnabled && (
          <Button
            variant="outline"
            size="icon"
            aria-label="Toggle fullscreen"
            onClick={() => {
              const change = document.fullscreenElement
                ? document.exitFullscreen()
                : container.current?.requestFullscreen();
              void change?.catch(() =>
                setFeedback("Fullscreen is unavailable."),
              );
            }}
          >
            <MaximizeIcon />
          </Button>
        )}
      </div>
      {review && (
        <div className="flex w-full max-w-2xl flex-wrap items-center gap-2 border-t pt-3">
          {video && (
            <>
              <Button
                size="icon-sm"
                variant="outline"
                disabled={!duration}
                title="Previous frame"
                aria-label="Previous frame"
                onClick={() => step(-1)}
              >
                <StepBack />
              </Button>
              <Button
                size="icon-sm"
                variant="outline"
                disabled={!duration}
                title="Next frame"
                aria-label="Next frame"
                onClick={() => step(1)}
              >
                <StepForward />
              </Button>
              <FieldSelect
                label="Frame step rate"
                value={fps}
                onValueChange={setFps}
                options={[
                  "23.976",
                  "24",
                  "25",
                  "29.97",
                  "30",
                  "50",
                  "59.94",
                  "60",
                ].map((value) => ({ value, label: value + " fps" }))}
              />
              <span className="font-mono text-xs">{position.toFixed(3)} s</span>
            </>
          )}
          <Button
            size="sm"
            variant="outline"
            disabled={!duration}
            onClick={async () => {
              try {
                await navigator.clipboard.writeText(timestampLink());
                setFeedback("Timestamp link copied.");
              } catch {
                setFeedback("Could not copy the timestamp link.");
              }
            }}
          >
            <Link2 />
            Copy timestamp
          </Button>
          {review.reviewCsrf !== undefined && (
            <Button
              size="sm"
              variant="outline"
              disabled={!duration}
              onClick={() => {
                media.current?.pause();
                setNote(
                  `[Review at ${timestamp(media.current?.currentTime ?? 0)}](${timestampLink()})\n\n`,
                );
              }}
            >
              <MessageSquarePlus />
              New issue at time
            </Button>
          )}
          {note && review.reviewCsrf !== undefined && (
            <CreateIssueModal
              repo={review.repo}
              csrf={review.reviewCsrf}
              codeTheme={{ theme: review.theme, codeThemes: review.codeThemes }}
              initialBody={note}
              onClose={() => setNote("")}
            />
          )}
        </div>
      )}
      {feedback && (
        <p role="status" className="text-sm">
          {feedback}
        </p>
      )}
    </div>
  );
}
