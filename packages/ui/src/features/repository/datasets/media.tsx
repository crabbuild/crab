import { exactJson } from "@/lib/exact-json";
import { Disclosure } from "@/components/ui/collapsible";
import { lazy, Suspense, useRef, useState } from "react";
import { endpoint, useRequest } from "@/lib/api";
import { formatCount } from "@/lib/format";
import type { FilePreview } from "@/lib/contracts";
import { storedContent } from "../files/content";
import {
  previewDescriptor,
  type PreviewDescriptor,
} from "../files/previews/model";
import { pathHex } from "./model";
import { CopyLink, pinned, type StudioView } from "./views";
import { Button } from "@/components/ui/button";
import { Card } from "@/components/ui/card";
import {
  Dialog,
  DialogContent,
  DialogTitle,
  DialogDescription,
} from "@/components/ui/dialog";
import { FileMediaIcon } from "@primer/octicons-react";
import type { DatasetRow } from "./chart-data";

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
  mode,
  repo,
  rev,
  path_hex,
  name,
  descriptor,
}: Pick<StudioView, "repo" | "rev"> & {
  mode?: "thumbnail" | "zoom";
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
  if (mode === "thumbnail" && size > 2 * 1024 * 1024)
    return <span>Open large image</span>;
  const url = endpoint(repo, stored?.route ?? "blob", params);
  return (
    <Suspense fallback="Loading preview…">
      <Preview
        zoom={mode === "zoom"}
        url={url}
        name={name}
        size={size}
        descriptor={descriptor}
      />
    </Suspense>
  );
}

function object(value: unknown): value is Record<string, unknown> {
  return !!value && typeof value === "object" && !Array.isArray(value);
}
// Repository-relative media is loaded only by explicit activation, never
// when a row scrolls into view. Never pass dataset URLs to the browser.
export function media(value: unknown) {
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
                  {Array.isArray(content)
                    ? content.slice(0, 100).map((block, i) => {
                        if (
                          object(block) &&
                          block.type === "text" &&
                          typeof block.text === "string"
                        )
                          return <p key={i}>{block.text}</p>;
                        const asset = media(block);
                        return asset ? (
                          <Media key={i} {...asset} view={view} inline />
                        ) : (
                          <pre
                            key={i}
                            className="whitespace-pre-wrap break-all text-xs"
                          >
                            {exactJson(block, 2)}
                          </pre>
                        );
                      })
                    : typeof content === "string"
                      ? content
                      : exactJson(content)}
                  {Array.isArray(content) && content.length > 100 && (
                    <p>First 100 blocks shown. See Row JSON for the rest.</p>
                  )}
                </div>
              )}
              {Object.keys(details).length > 0 && (
                <pre className="whitespace-pre-wrap break-all text-xs">
                  {exactJson(details, 2)}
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
        <StructuredValue value={value} />
      </Disclosure>
    );
  }
  return typeof value === "string" ? value : exactJson(value);
}

function StructuredValue({ value }: { value: unknown }) {
  const [path, setPath] = useState<string[]>([]);
  let current = value;
  for (const key of path) {
    if (Array.isArray(current)) current = current[Number(key)];
    else if (object(current)) current = current[key];
  }
  const entries =
    object(current) || Array.isArray(current) ? Object.entries(current) : [];
  const nested = entries.filter(
    ([, child]) => object(child) || Array.isArray(child),
  );
  return (
    <div className="space-y-1">
      {path.length > 0 && (
        <div className="flex flex-wrap items-center gap-1">
          <Button
            size="xs"
            variant="outline"
            onClick={() => setPath(path.slice(0, -1))}
          >
            Up one level
          </Button>
          <span className="break-all font-mono text-xs">
            {path
              .map(
                (key) => "/" + key.replaceAll("~", "~0").replaceAll("/", "~1"),
              )
              .join("")}
          </span>
        </div>
      )}
      {nested.length > 0 && (
        <div className="flex flex-wrap gap-1">
          {nested.slice(0, 32).map(([key]) => (
            <Button
              key={key}
              className="max-w-full"
              size="xs"
              variant="secondary"
              onClick={() => setPath([...path, key])}
            >
              <span className="truncate">Explore {key}</span>
            </Button>
          ))}
          {nested.length > 32 && (
            <span>First 32 links shown. All values are below.</span>
          )}
        </div>
      )}
      <pre className="max-h-72 overflow-auto rounded bg-muted p-2 text-xs">
        {exactJson(current, 2)}
      </pre>
    </div>
  );
}

// A gallery window caps automatic image reads at six 2 MiB originals.
// Audio, video and larger images wait for individual selection.
const WINDOW = 6;
export function MediaGallery({
  view,
  rows,
  columns,
  projection,
}: {
  view: StudioView;
  rows: DatasetRow[];
  columns: string[];
  projection?: string;
}) {
  const opener = useRef<HTMLButtonElement>(null);
  const [start, setStart] = useState(0);
  const [position, setPosition] = useState<number>();
  const items = rows.flatMap(({ row, row_idx }) =>
    columns.flatMap((field) => {
      const asset = media(row[field]);
      return asset ? [{ ...asset, field, row_idx }] : [];
    }),
  );
  const current = position === undefined ? undefined : items[position];
  if (!items.length)
    return (
      <p role="status" className="p-4 text-sm">
        No repository media in this page of rows.
      </p>
    );
  return (
    <section aria-label="Media gallery" className="space-y-3 p-3">
      <header className="flex flex-wrap items-center gap-2 text-xs">
        <span className="mr-auto">
          {start + 1}–{Math.min(items.length, start + WINDOW)} of {items.length}{" "}
          on this page
        </span>
        {items.length > WINDOW && (
          <>
            <Button
              variant="outline"
              size="sm"
              disabled={!start}
              onClick={() => setStart(start - WINDOW)}
            >
              Previous media
            </Button>
            <Button
              variant="outline"
              size="sm"
              disabled={start + WINDOW >= items.length}
              onClick={() => setStart(start + WINDOW)}
            >
              Next media
            </Button>
          </>
        )}
      </header>
      <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-3">
        {items.slice(start, start + WINDOW).map((item, i) => (
          <Card
            key={JSON.stringify([item.row_idx, item.field, item.path_hex])}
            className="min-w-0 gap-2 p-2"
          >
            <div className="relative flex h-40 items-center justify-center overflow-hidden rounded-md bg-muted text-xs text-muted-foreground [&_img]:max-h-40">
              {item.descriptor.kind === "image" ? (
                <Source {...view} {...item} mode="thumbnail" />
              ) : (
                <FileMediaIcon size={32} />
              )}
              <Button
                className="absolute inset-0 h-full w-full hover:bg-foreground/5 focus-visible:ring-inset"
                variant="ghost"
                aria-label={`Open ${item.descriptor.kind} ${item.name} from row ${item.row_idx + 1}`}
                onClick={(event) => {
                  opener.current = event.currentTarget;
                  setPosition(start + i);
                }}
              />
            </div>
            <div className="truncate text-xs text-muted-foreground">
              Row {item.row_idx + 1} · {item.field} · {item.descriptor.kind}
            </div>
            <span className="truncate text-sm font-medium" title={item.name}>
              {item.name}
            </span>
          </Card>
        ))}
      </div>
      <Dialog
        open={!!current}
        onOpenChange={(open) => {
          if (!open) setPosition(undefined);
        }}
      >
        {current && position !== undefined && (
          <DialogContent
            onCloseAutoFocus={(event) => {
              event.preventDefault();
              opener.current?.focus();
            }}
            className="h-dvh max-h-dvh grid-rows-[auto_minmax(0,1fr)_auto] rounded-none max-w-full sm:max-w-full"
          >
            <div className="min-w-0 pr-8">
              <DialogTitle className="truncate">{current.name}</DialogTitle>
              <DialogDescription className="truncate">
                Row {current.row_idx + 1} · {current.field} · {position + 1} of{" "}
                {items.length}
              </DialogDescription>
            </div>
            <div className="min-w-0 overflow-auto">
              <Source
                key={current.path_hex}
                {...view}
                {...current}
                mode="zoom"
              />
            </div>
            <div className="flex flex-wrap justify-center gap-2">
              <Button
                size="sm"
                variant="outline"
                disabled={!position}
                onClick={() => setPosition(position - 1)}
              >
                Previous
              </Button>
              <CopyLink
                key={current.row_idx}
                href={pinned(view, {
                  row: String(current.row_idx + 1),
                  columns: projection,
                })}
                label="Copy row link"
              />
              <Button
                size="sm"
                variant="outline"
                disabled={position === items.length - 1}
                onClick={() => setPosition(position + 1)}
              >
                Next
              </Button>
            </div>
          </DialogContent>
        )}
      </Dialog>
    </section>
  );
}
