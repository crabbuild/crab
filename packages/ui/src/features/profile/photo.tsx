import { useRef, useState, useEffect } from "react";
import { Camera, Trash2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { useMutation } from "@/components/discussion/mutations";
import { useRequest } from "@/lib/api";
import { useRequestLifetime } from "@/lib/request-lifetime";

const size = 40;
type Photo = { rgb: string | null };

export function ProfilePhoto({ rgb, name }: { rgb: string; name: string }) {
  const canvas = useRef<HTMLCanvasElement>(null);
  useEffect(() => {
    const ctx = canvas.current?.getContext("2d");
    if (!ctx) return;
    const bytes = atob(rgb);
    const image = ctx.createImageData(size, size);
    for (let i = 0; i < size * size; i++) {
      const j = i * 3;
      image.data.set(
        [
          bytes.charCodeAt(j),
          bytes.charCodeAt(j + 1),
          bytes.charCodeAt(j + 2),
          255,
        ],
        i * 4,
      );
    }
    ctx.putImageData(image, 0, 0);
  }, [rgb]);
  return (
    <canvas
      className="size-full rounded-full"
      width={size}
      height={size}
      ref={canvas}
      role="img"
      aria-label={name + " profile photo"}
    />
  );
}

async function pixels(file: File) {
  if (
    !["image/png", "image/jpeg", "image/webp"].includes(file.type) ||
    file.size > 5 * 1024 * 1024
  )
    throw new Error();
  const image = await createImageBitmap(file);
  try {
    const canvas = document.createElement("canvas");
    canvas.width = canvas.height = size;
    const ctx = canvas.getContext("2d");
    if (!ctx) throw new Error();
    const side = Math.min(image.width, image.height);
    ctx.fillStyle = "white";
    ctx.fillRect(0, 0, size, size);
    ctx.imageSmoothingQuality = "high";
    ctx.drawImage(
      image,
      (image.width - side) / 2,
      (image.height - side) / 2,
      side,
      side,
      0,
      0,
      size,
      size,
    );
    const rgb = ctx
      .getImageData(0, 0, size, size)
      .data.filter((_, i) => i % 4 !== 3);
    return btoa(String.fromCharCode(...rgb));
  } finally {
    image.close();
  }
}

export function ActionsPhotoEditor({ csrf }: { csrf: string }) {
  const url = "/api/profile/photo";
  const current = useRequest<Photo>(url);
  const upload = useRef<HTMLInputElement>(null);
  const [draft, setDraft] = useState<string>();
  const [message, setMessage] = useState("");
  const [reading, setReading] = useState(false);
  const [error, setError] = useState("");
  const mutation = useMutation(csrf, null);
  const capture = useRequestLifetime({ scope: url, route: true });
  const rgb = draft ?? current.data?.rgb;
  async function choose(file: File) {
    const lifetime = capture();
    setReading(true);
    setMessage("");
    setError("");
    mutation.reset();
    try {
      const result = await pixels(file);
      if (lifetime.current()) setDraft(result);
    } catch {
      if (lifetime.current())
        setError("Choose a PNG, JPEG or WebP up to 5 MB.");
    } finally {
      if (lifetime.current()) setReading(false);
    }
  }
  async function save(value: string | null) {
    const lifetime = capture();
    setMessage("");
    setError("");
    const result = await mutation.run<Photo>(url, "PUT", { rgb: value });
    if (result && lifetime.current()) {
      setDraft(undefined);
      setMessage(value ? "Photo saved." : "Photo removed.");
      current.retry();
    }
  }
  const busy = reading || mutation.pending || current.loading;
  return (
    <section
      className="grid gap-2 border-t pt-4"
      aria-label="Actions profile photo"
    >
      <p className="text-xs text-muted-foreground">
        Choose a PNG, JPEG or WebP up to 5 MB. Crab crops it to a square.
      </p>
      <Input
        ref={upload}
        hidden
        className="hidden"
        type="file"
        accept="image/png,image/jpeg,image/webp"
        aria-label="Choose Actions photo"
        onChange={(e) => {
          const file = e.target.files?.[0];
          e.target.value = "";
          if (file) void choose(file);
        }}
      />
      <div className="flex items-center gap-2">
        {rgb && (
          <div className="size-10">
            <ProfilePhoto rgb={rgb} name="Your" />
          </div>
        )}
        <Button
          disabled={busy}
          size="sm"
          variant="outline"
          onClick={() => upload.current?.click()}
        >
          <Camera data-icon="inline-start" />
          {rgb ? "Change photo" : "Choose photo"}
        </Button>
        {!draft && rgb && (
          <Button
            size="icon-sm"
            variant="ghost"
            disabled={busy}
            aria-label="Remove photo"
            onClick={() => save(null)}
          >
            <Trash2 />
          </Button>
        )}
      </div>
      {draft && (
        <div className="flex gap-2">
          <Button disabled={busy} size="sm" onClick={() => save(draft)}>
            Save photo
          </Button>
          <Button
            size="sm"
            variant="ghost"
            disabled={busy}
            onClick={() => {
              setDraft(undefined);
              setError("");
              mutation.reset();
            }}
          >
            Cancel
          </Button>
        </div>
      )}
      {message && (
        <p role="status" className="text-sm">
          {message}
        </p>
      )}
      {current.error && (
        <Button variant="outline" onClick={current.retry}>
          Retry loading photo
        </Button>
      )}
      {(error || mutation.error) && (
        <p role="alert" className="text-xs text-destructive">
          {error || mutation.error}
        </p>
      )}
    </section>
  );
}
