import { Button } from "@/components/ui/button";
import { Link } from "@/components/navigation/link";
import {
  endpoint,
  request,
  type Change,
  type Content,
  type Diff,
  type Repository,
} from "@/lib/api";
import type { FilePreview } from "@/lib/contracts";
import { formatBytes, short } from "@/lib/format";
import { repoHref } from "@/lib/repository-route";
import {
  FileTextIcon,
  ImageIcon,
  AudioLinesIcon,
  FilmIcon,
} from "lucide-react";
import {
  lazy,
  Suspense,
  useEffect,
  useLayoutEffect,
  useMemo,
  useState,
} from "react";
import { storedContent } from "../files/content";
import {
  MAX_PREVIEW_BYTES,
  previewDescriptor,
  type PreviewDescriptor,
} from "../files/previews/model";
import { previewBytes } from "../files/previews/bytes";
import { ImageComparison } from "./image-comparison";

const PdfPreview = lazy(() =>
  import("../files/previews/pdf").then((module) => ({
    default: module.PdfPreview,
  })),
);
const MediaComparison = lazy(() => import("./media-comparison"));
const icons = {
  image: ImageIcon,
  audio: AudioLinesIcon,
  video: FilmIcon,
  pdf: FileTextIcon,
};
type Repo = Pick<Repository, "owner" | "name">;

export function reviewAsset({ path, old, new: next }: Change) {
  if ([old, next].some((entry) => entry && !/^100(644|755)$/.test(entry.mode)))
    return;
  const descriptor = previewDescriptor(path);
  if (!descriptor) return;
  const { kind } = descriptor;
  if (
    kind === "image" ||
    kind === "audio" ||
    kind === "video" ||
    kind === "pdf"
  )
    return { ...descriptor, kind };
}

type Side = { label: "Before" | "After"; rev: string; content: Content };
export type LoadedAsset = {
  label: Side["label"];
  size: number;
  src: string;
  bytes: Uint8Array<ArrayBuffer>;
};

async function prepareSide(
  repo: Repo,
  path_hex: string,
  side: Side,
  signal: AbortSignal,
) {
  const { rev, content, label } = side;
  const params = { rev, path_hex };
  const stored = storedContent(content.classification);
  let size = content.size;
  // Diff sizes describe Git blobs. A pointer's payload must be checked at the
  // same commit before requesting the reconstructed content.
  if (stored) {
    const { data } = await request<FilePreview>(
      endpoint(repo, "file-preview", params),
      signal,
    );
    if (
      data.commit !== rev ||
      data.oid !== content.oid ||
      data.classification !== content.classification ||
      data.stored_size === undefined
    )
      throw new Error("Stored file metadata does not match this revision.");
    size = data.stored_size;
  }
  if (size > MAX_PREVIEW_BYTES)
    throw new Error(
      `Preview limit is ${formatBytes(MAX_PREVIEW_BYTES)} per revision. Open the file to inspect it separately.`,
    );
  const url = endpoint(repo, stored?.route ?? "blob", params);
  return { label, size, url, text: stored ? null : content.text };
}

export function AssetReview({
  file,
  repo,
  pathHex,
  descriptor,
}: {
  file: Diff;
  repo: Repo;
  pathHex: string;
  descriptor: NonNullable<ReturnType<typeof reviewAsset>>;
}) {
  const [open, setOpen] = useState(false);
  const sides = useMemo(() => {
    const sides: Side[] = [];
    if (file.old && file.base)
      sides.push({ label: "Before", rev: file.base, content: file.old });
    if (file.new)
      sides.push({ label: "After", rev: file.commit, content: file.new });
    return sides;
  }, [file]);
  if (!sides.length) return null;
  const Icon = icons[descriptor.kind];
  const paired = sides.length === 2;
  const stored = sides.some((side) =>
    storedContent(side.content.classification),
  );
  const delta =
    paired && !stored ? sides[1].content.size - sides[0].content.size : 0;
  const action = paired ? "Compare" : "Preview";
  const kind = descriptor.kind === "pdf" ? "PDF" : descriptor.kind;
  return (
    <div className="border-b text-sm last:border-b-0">
      <div className="flex flex-wrap items-center gap-x-4 gap-y-2 px-4 py-3">
        <Button
          className="max-sm:h-8"
          variant="outline"
          size="sm"
          aria-expanded={open}
          onClick={() => setOpen(!open)}
        >
          <Icon aria-hidden="true" />
          {open
            ? "Close preview"
            : `${action} ${kind}${paired && (kind === "image" || kind === "PDF") ? "s" : ""}`}
        </Button>
        {sides.map(({ rev, content, label }) => (
          <Link
            className="inline-flex max-sm:order-2 min-h-6 items-center gap-1.5 text-xs hover:underline"
            key={label}
            href={repoHref(repo, { rev, kind: "Blob", path: pathHex })}
          >
            <strong>{label}</strong>
            <code>{short(rev)}</code>
            <span className="text-muted-foreground">
              {storedContent(content.classification)?.label ??
                formatBytes(content.size)}
            </span>
          </Link>
        ))}
        {!!delta && (
          <span className="text-xs tabular-nums text-muted-foreground max-sm:order-1 max-sm:ml-auto">
            {delta > 0 ? "+" : "−"}
            {formatBytes(Math.abs(delta))}
          </span>
        )}
      </div>
      {open && (
        <Preview
          repo={repo}
          pathHex={pathHex}
          sides={sides}
          descriptor={descriptor}
          name={file.path}
        />
      )}
    </div>
  );
}

function Preview({
  repo,
  pathHex,
  sides,
  descriptor,
  name,
}: {
  repo: Repo;
  pathHex: string;
  sides: Side[];
  descriptor: PreviewDescriptor;
  name: string;
}) {
  const [loaded, setLoaded] = useState<LoadedAsset[]>();
  const [assets, setAssets] = useState<LoadedAsset[]>();
  const [error, setError] = useState<string>();
  const [attempt, setAttempt] = useState(0);
  const { owner, name: repository } = repo;
  const { mime } = descriptor;
  useEffect(() => {
    if (loaded) return;
    const controller = new AbortController();
    const { signal } = controller;
    queueMicrotask(async () => {
      if (signal.aborted) return;
      try {
        // Validate both revisions before downloading either potentially large payload.
        const prepared = await Promise.all(
          sides.map((side) =>
            prepareSide({ owner, name: repository }, pathHex, side, signal),
          ),
        );
        const result = await Promise.all(
          prepared.map(async ({ label, size, url, text }) => {
            const bytes =
              text == null
                ? await previewBytes(url, size, 0, size, signal)
                : new TextEncoder().encode(text);
            signal.throwIfAborted();
            let src = "";
            if (mime === "image/svg+xml") {
              // Keep SVG in an opaque origin even if opened outside the image element.
              src = await new Promise<string>((resolve, reject) => {
                const reader = new FileReader();
                reader.onload = () => resolve(String(reader.result));
                reader.onerror = () => reject(reader.error);
                reader.readAsDataURL(new Blob([bytes], { type: mime }));
              });
            }
            return { label, size, bytes, src };
          }),
        );
        if (!signal.aborted) setLoaded(result);
      } catch (reason) {
        if (signal.aborted) return;
        controller.abort();
        setError(
          reason instanceof Error ? reason.message : "Preview unavailable.",
        );
      }
    });
    return () => controller.abort();
  }, [attempt, owner, repository, pathHex, sides, mime, loaded]);

  // Repository tabs preserve the commit-pinned bytes while hidden. Only the
  // object URLs belong to the current visible lifetime of the preview.
  useLayoutEffect(() => {
    if (!loaded) return;
    const urls: string[] = [];
    setAssets(
      loaded.map((asset) => {
        if (asset.src || mime === "application/pdf") return asset;
        const src = URL.createObjectURL(
          new Blob([asset.bytes], { type: mime }),
        );
        urls.push(src);
        return { ...asset, src };
      }),
    );
    return () => urls.forEach((url) => URL.revokeObjectURL(url));
  }, [loaded, mime]);
  if (error)
    return (
      <div role="alert" className="flex flex-wrap items-center gap-2 px-4 pb-3">
        {error}
        <Button
          size="sm"
          variant="outline"
          onClick={() => {
            setError(undefined);
            setAttempt(attempt + 1);
          }}
        >
          Retry preview
        </Button>
      </div>
    );
  if (!assets)
    return (
      <p role="status" className="px-4 pb-3">
        Loading preview…
      </p>
    );
  if (descriptor.kind === "image")
    return <ImageComparison assets={assets} name={name} />;
  return (
    <Suspense fallback={<p role="status">Preparing preview…</p>}>
      {descriptor.kind === "pdf" ? (
        <div className="asset-pair">
          {assets.map((asset) => (
            <section key={asset.label} aria-label={asset.label}>
              <div className="p-2 text-center text-xs font-semibold">
                {asset.label} · {formatBytes(asset.size)}
              </div>
              <PdfPreview bytes={asset.bytes} name={name} />
            </section>
          ))}
        </div>
      ) : (
        <MediaComparison assets={assets} video={descriptor.kind === "video"} />
      )}
    </Suspense>
  );
}
