import { lazy, Suspense, useState } from "react";
import { endpoint, useRequest } from "@/lib/api";
import type { FilePreview } from "@/lib/contracts";
import { storedContent } from "../files/content";
import {
  previewDescriptor,
  type PreviewDescriptor,
} from "../files/previews/model";
import { pathHex } from "./model";
import type { StudioView } from "./views";

const Preview = lazy(() =>
  import("../files/previews").then((module) => ({
    default: module.InlineMedia,
  })),
);

function Media({
  view,
  name,
  descriptor,
}: {
  view: StudioView;
  name: string;
  descriptor: PreviewDescriptor;
}) {
  const { repo, rev } = view;
  const [open, setOpen] = useState(false);
  let path_hex: string;
  try {
    path_hex = pathHex(name);
  } catch {
    return null;
  }
  return (
    <details onToggle={(e) => setOpen(e.currentTarget.open)}>
      <summary className="cursor-pointer text-xs font-medium">
        Preview {descriptor.kind}
      </summary>
      {open && (
        <Source
          repo={repo}
          rev={rev}
          path_hex={path_hex}
          name={name}
          descriptor={descriptor}
        />
      )}
    </details>
  );
}

function Source({
  repo,
  rev,
  path_hex,
  name,
  descriptor,
}: Pick<StudioView, "repo" | "rev"> & {
  path_hex: string;
  name: string;
  descriptor: PreviewDescriptor;
}) {
  const params = { rev, path_hex };
  const { data, loading } = useRequest<FilePreview>(
    endpoint(repo, "file-preview", params),
    repo.id,
  );
  if (loading) return <p>Checking file…</p>;
  if (!data || data.commit !== rev || !/^100(644|755)$/.test(data.mode))
    return <p>File unavailable at this commit.</p>;
  const stored = storedContent(data.classification);
  const size = stored ? data.stored_size : data.size;
  if (size === undefined || !Number.isSafeInteger(size) || size < 0)
    return <p>Size unavailable.</p>;
  const url = endpoint(repo, stored?.route ?? "blob", params);
  return (
    <Suspense fallback="Loading preview…">
      <Preview url={url} name={name} size={size} descriptor={descriptor} />
    </Suspense>
  );
}

function object(value: unknown): value is Record<string, unknown> {
  return !!value && typeof value === "object" && !Array.isArray(value);
}
export function DatasetValue({
  view,
  field,
  value,
}: {
  view: StudioView;
  field: string;
  value: unknown;
}) {
  const path = object(value) ? value.path : value;
  const descriptor =
    typeof path === "string" && !/[:\\\n\r]/.test(path)
      ? previewDescriptor(path)
      : null;
  const events = object(value) ? (value.spans ?? value.messages) : value;
  if (
    Array.isArray(events) &&
    events.length &&
    events.every(object) &&
    events.every(
      (e) =>
        typeof e.role === "string" ||
        typeof e.name === "string" ||
        typeof e.action === "string",
    )
  ) {
    return (
      <ol aria-label={field + " timeline"} className="space-y-1">
        {events.slice(0, 100).map((event, i) => {
          const { role, content, ...details } = event;
          return (
            <li key={i} className="rounded-md border p-2">
              <strong>{String(role ?? event.name ?? event.action)}</strong>
              {content !== undefined && (
                <div>
                  {typeof content === "string"
                    ? content
                    : JSON.stringify(content)}
                </div>
              )}
              {Object.keys(details).length > 0 && (
                <pre className="whitespace-pre-wrap break-all text-xs">
                  {JSON.stringify(details, null, 2)}
                </pre>
              )}
            </li>
          );
        })}
        {events.length > 100 && (
          <li>First 100 events shown. See Row JSON for all events.</li>
        )}
      </ol>
    );
  }
  return (
    <>
      {typeof value === "string" ? value : JSON.stringify(value)}
      {typeof path === "string" &&
        descriptor &&
        ["image", "audio", "video"].includes(descriptor.kind) &&
        descriptor.mime !== "image/svg+xml" && (
          <Media key={path} view={view} name={path} descriptor={descriptor} />
        )}
    </>
  );
}
