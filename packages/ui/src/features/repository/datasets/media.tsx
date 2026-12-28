import { Disclosure } from "@/components/ui/collapsible";
import { lazy, Suspense, useState } from "react";
import { endpoint, useRequest } from "@/lib/api";
import { formatCount } from "@/lib/format";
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
  path_hex,
  inline,
}: {
  view: StudioView;
  name: string;
  descriptor: PreviewDescriptor;
  path_hex: string;
  inline: boolean;
}) {
  const { repo, rev } = view;
  const [open, setOpen] = useState(false);
  return (
    <Disclosure
      className="min-w-0 whitespace-normal"
      onOpenChange={setOpen}
      summaryClassName="max-w-full text-xs font-medium text-foreground"
      summary={
        <span className="truncate">
          {inline
            ? "Show " + descriptor.kind + " · " + name
            : "Preview " + descriptor.kind}
        </span>
      }
    >
      {open && (
        <Source
          repo={repo}
          rev={rev}
          path_hex={path_hex}
          name={name}
          descriptor={descriptor}
        />
      )}
    </Disclosure>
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
// Repository-relative media is loaded only by explicit activation, never
// when a row scrolls into view. Never pass dataset URLs to the browser.
function media(value: unknown) {
  const name = object(value) ? value.path : value;
  if (typeof name !== "string" || /[:\\\n\r]/.test(name)) return;
  const descriptor = previewDescriptor(name);
  if (
    !descriptor ||
    !["image", "audio", "video"].includes(descriptor.kind) ||
    descriptor.mime === "image/svg+xml"
  )
    return;
  try {
    return { name, descriptor, path_hex: pathHex(name) };
  } catch {
    return;
  }
}

function timeline(value: unknown) {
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
  )
    return events;
}

export function richCell(view: StudioView, value: unknown) {
  const asset = media(value);
  if (asset)
    return <Media key={asset.path_hex} view={view} inline {...asset} />;
  const events = timeline(value);
  if (events)
    return (
      <span className="text-xs font-medium text-muted-foreground">
        {formatCount(
          events.length,
          events.every((event) => typeof event.role === "string")
            ? "message"
            : "event",
        )}
        {" · "}
        {typeof events[0].content === "string"
          ? events[0].content
          : String(events[0].name ?? events[0].action ?? events[0].role)}
      </span>
    );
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
  const events = timeline(value);
  if (events) {
    return (
      <ol aria-label={field + " timeline"} className="space-y-1">
        {events.slice(0, 100).map((event, i) => {
          const { role, content, ...details } = event;
          return (
            <li
              key={i}
              className="rounded-lg border p-2 data-[role=user]:ml-5 data-[role=user]:bg-accent data-[role=assistant]:mr-5 data-[role=system]:bg-muted"
              data-role={typeof role === "string" ? role : undefined}
            >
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
  const asset = media(value);
  if (asset)
    return (
      <>
        {asset.name}
        <Media key={asset.path_hex} view={view} inline={false} {...asset} />
      </>
    );
  if (object(value) || Array.isArray(value)) {
    return (
      <Disclosure
        summaryClassName="text-xs"
        summary={
          Array.isArray(value)
            ? formatCount(value.length, "item")
            : formatCount(Object.keys(value).length, "field")
        }
      >
        <pre className="max-h-72 overflow-auto rounded bg-muted p-2 text-xs">
          {JSON.stringify(value, null, 2)}
        </pre>
      </Disclosure>
    );
  }
  return typeof value === "string" ? value : JSON.stringify(value);
}
