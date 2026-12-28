import { Slider } from "@/components/ui/slider";
import { MediaPlayer } from "./media-player";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { lazy, useEffect, useRef, useState, type ReactNode } from "react";

import type { Repository } from "@/lib/api";
import { DataTable } from "./data/explorer";
import { RepositoryMarkdown } from "../markdown";
import {
  extension,
  MAX_PREVIEW_BYTES,
  parseSafetensors,
  type PreviewDescriptor,
} from "./model";
import { archiveInventory, parseOffice, type OfficePreview } from "./office";
import { loadGguf, loadNumpy } from "./loaders";
import { PdfPreview } from "./pdf";
import { GenericFilePreview, SAMPLE_BYTES } from "./generic";
import { TexturePreview } from "./texture-preview";
import AssetInspector from "./inspect";
import { photoshopInfo } from "./photoshop";
import { previewBytes } from "./bytes";
import type { CodeThemes } from "@/lib/code-theme";
import { queryFormat } from "./data/query";

const ScenePreview = lazy(() => import("./scene"));
const DataWorkbench = lazy(() =>
  import("./data/workbench").then((module) => ({
    default: module.DataWorkbench,
  })),
);

type Props = {
  descriptor: PreviewDescriptor;
  path: string;
  reviewCsrf?: string;
  repo: Repository;
  rev: string;
  revision: string;
  directory: string;
  name: string;
  text: string | null;
  size: number;
  blobUrl: string;
  stored?: string;
  theme: "light" | "dark";
  codeThemes: CodeThemes;
};

type BinaryState = {
  bytes?: Uint8Array;
  error?: string;
  loading: boolean;
};

function useBinary(url: string, size: number, length = size): BinaryState {
  const [state, setState] = useState<BinaryState>({ loading: true });
  useEffect(() => {
    const controller = new AbortController();
    if (length > MAX_PREVIEW_BYTES) {
      setState({
        loading: false,
        error: `Interactive previews are limited to ${formatBytes(MAX_PREVIEW_BYTES)}. Download this ${formatBytes(size)} file to inspect it locally.`,
      });
      return () => controller.abort();
    }
    setState({ loading: true });
    // A replayed effect must retire before a range request reaches the server.
    queueMicrotask(() => {
      if (controller.signal.aborted) return;
      previewBytes(url, size, 0, length, controller.signal)
        .then((bytes) => {
          if (!controller.signal.aborted) setState({ loading: false, bytes });
        })
        .catch((error: unknown) => {
          if (!controller.signal.aborted)
            setState({
              loading: false,
              error:
                error instanceof Error
                  ? error.message
                  : "File bytes could not be loaded",
            });
        });
    });
    return () => controller.abort();
  }, [size, url, length]);
  return state;
}

function formatBytes(bytes: number) {
  if (bytes < 1024) return `${bytes.toLocaleString()} bytes`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
}

function PreviewNotice({
  children,
  error = false,
}: {
  children: ReactNode;
  error?: boolean;
}) {
  return (
    <div
      className={`file-preview-notice${error ? " error" : ""}`}
      role={error ? "alert" : "status"}
    >
      {children}
    </div>
  );
}

type Notebook = {
  cells?: Array<{
    cell_type?: string;
    execution_count?: number | null;
    source?: string | string[];
    outputs?: Array<{
      output_type?: string;
      text?: string | string[];
      data?: Record<string, string | string[]>;
    }>;
  }>;
};

function sourceText(value?: string | string[]) {
  return Array.isArray(value) ? value.join("") : (value ?? "");
}

function NotebookPreview({
  repo,
  rev,
  revision,
  directory,
  text,
  theme,
  codeThemes,
}: Pick<
  Props,
  "repo" | "rev" | "revision" | "directory" | "text" | "theme" | "codeThemes"
>) {
  let notebook: Notebook;
  try {
    notebook = JSON.parse(text ?? "") as Notebook;
  } catch (error) {
    return (
      <PreviewNotice error>
        {error instanceof Error ? error.message : "Notebook JSON is invalid"}
      </PreviewNotice>
    );
  }
  return (
    <div className="notebook-preview">
      {(notebook.cells ?? []).slice(0, 200).map((cell, index) => (
        <section
          className={`notebook-cell ${cell.cell_type ?? "raw"}`}
          key={index}
        >
          <div className="notebook-gutter">
            {cell.cell_type === "code"
              ? `In [${cell.execution_count ?? " "}]`
              : "Text"}
          </div>
          <div className="notebook-content">
            {cell.cell_type === "markdown" ? (
              <RepositoryMarkdown
                repo={repo}
                rev={rev}
                revision={revision}
                directory={directory}
                theme={theme}
                codeThemes={codeThemes}
              >
                {sourceText(cell.source)}
              </RepositoryMarkdown>
            ) : (
              <pre>{sourceText(cell.source)}</pre>
            )}
            {cell.outputs?.map((output, outputIndex) => {
              const plain = sourceText(
                output.data?.["text/plain"] ?? output.text,
              );
              const image = sourceText(output.data?.["image/png"]);
              return (
                <div className="notebook-output" key={outputIndex}>
                  {image ? (
                    <img
                      src={`data:image/png;base64,${image.replaceAll(/\s/g, "")}`}
                      alt="Notebook output"
                    />
                  ) : (
                    <pre>{plain || `[${output.output_type ?? "output"}]`}</pre>
                  )}
                </div>
              );
            })}
          </div>
        </section>
      ))}
      {(notebook.cells?.length ?? 0) > 200 && (
        <PreviewNotice>Showing the first 200 notebook cells.</PreviewNotice>
      )}
    </div>
  );
}

function useObjectUrl(bytes: Uint8Array, mime: string) {
  const [source, setSource] = useState<{
    bytes: Uint8Array;
    mime: string;
    url: string;
  }>();
  useEffect(() => {
    // Each effect setup owns its URL, including when React replays the effect.
    const data = bytes.buffer.slice(
      bytes.byteOffset,
      bytes.byteOffset + bytes.byteLength,
    ) as ArrayBuffer;
    const url = URL.createObjectURL(new Blob([data], { type: mime }));
    setSource({ bytes, mime, url });
    return () => URL.revokeObjectURL(url);
  }, [bytes, mime]);
  return source?.bytes === bytes && source.mime === mime
    ? source.url
    : undefined;
}

export function InlineMedia({
  zoom,
  url,
  size,
  descriptor,
  name,
}: {
  url: string;
  size: number;
  descriptor: PreviewDescriptor;
  name: string;
  zoom?: boolean;
}) {
  const { bytes, error } = useBinary(url, size);
  const src = useObjectUrl(
    bytes ?? EMPTY_BYTES,
    descriptor.mime ?? "application/octet-stream",
  );
  if (error) return <p role="alert">{error}</p>;
  if (!bytes || !src) return <p role="status">Loading preview…</p>;
  if (zoom && descriptor.kind === "image")
    return <ImagePreview descriptor={descriptor} bytes={bytes} name={name} />;
  return descriptor.kind === "image" ? (
    <img
      src={src}
      className="max-h-48 max-w-full rounded object-contain"
      alt={name}
    />
  ) : (
    <MediaPlayer
      key={src}
      bytes={bytes}
      name={name}
      src={src}
      video={descriptor.kind === "video"}
    />
  );
}
const EMPTY_BYTES = new Uint8Array();

function ImagePreview({
  descriptor,
  bytes,
  name,
}: {
  descriptor: PreviewDescriptor;
  bytes: Uint8Array;
  name: string;
}) {
  const url = useObjectUrl(
    bytes,
    descriptor.mime ?? "application/octet-stream",
  );
  const [zoom, setZoom] = useState(100);
  if (!url) return null;
  return (
    <div className="media-preview">
      <div className="media-preview-toolbar">
        <label>
          Zoom
          <Slider
            label="Image zoom"
            min={25}
            max={300}
            step={25}
            value={zoom}
            onValueChange={setZoom}
          />
          <output>{zoom}%</output>
        </label>
      </div>
      <div className="image-stage" tabIndex={0}>
        <img
          src={url}
          alt={`Preview of ${name}`}
          style={{ width: `${zoom}%` }}
        />
      </div>
    </div>
  );
}

function BufferedAudio({
  bytes,
  mime,
  review,
  name,
}: {
  bytes: Uint8Array;
  mime: string;
  review: Pick<
    Props,
    "repo" | "rev" | "theme" | "codeThemes" | "path" | "reviewCsrf"
  >;
  name: string;
}) {
  const src = useObjectUrl(bytes, mime);
  return src ? (
    <MediaPlayer
      src={src}
      video={false}
      name={name}
      review={review}
      bytes={bytes}
    />
  ) : null;
}

function AsyncValue<T>({
  cacheKey,
  load,
  children,
}: {
  cacheKey: string;
  load: () => Promise<T>;
  children: (value: T) => ReactNode;
}) {
  const loader = useRef(load);
  loader.current = load;
  const [state, setState] = useState<{ value?: T; error?: string }>({});
  useEffect(() => {
    let active = true;
    setState({});
    loader
      .current()
      .then((value) => active && setState({ value }))
      .catch(
        (error: unknown) =>
          active &&
          setState({
            error:
              error instanceof Error ? error.message : "Preview parsing failed",
          }),
      );
    return () => {
      active = false;
    };
  }, [cacheKey]);
  if (state.error)
    return (
      <PreviewNotice error>
        <strong>This preview could not be rendered.</strong>
        <p>{state.error}</p>
      </PreviewNotice>
    );
  if (state.value === undefined)
    return (
      <PreviewNotice>
        <Spinner /> Parsing this file in your browser…
      </PreviewNotice>
    );
  return children(state.value);
}

function OfficeFilePreview({
  bytes,
  name,
}: {
  bytes: Uint8Array;
  name: string;
}) {
  const [section, setSection] = useState(0);
  return (
    <AsyncValue
      cacheKey={name}
      load={() => parseOffice(bytes, extension(name))}
    >
      {(value: OfficePreview) => {
        if (value.kind === "workbook") {
          const selected =
            value.sheets[Math.min(section, value.sheets.length - 1)];
          return (
            <div className="office-preview">
              <nav className="preview-tabs" aria-label="Workbook sheets">
                {value.sheets.map((sheet, index) => (
                  <Button
                    variant="ghost"
                    key={sheet.name}
                    className={index === section ? "active" : ""}
                    aria-current={index === section ? "page" : undefined}
                    onClick={() => setSection(index)}
                  >
                    {sheet.name}
                  </Button>
                ))}
              </nav>
              {selected ? (
                <DataTable data={selected.table} name={selected.name} />
              ) : (
                <PreviewNotice>No worksheets were found.</PreviewNotice>
              )}
            </div>
          );
        }
        if (value.kind === "presentation")
          return (
            <div className="slide-deck-preview">
              {value.slides.map((slide, index) => (
                <section
                  className="slide-preview"
                  key={index}
                  aria-label={`Slide ${index + 1}`}
                >
                  <span>{index + 1}</span>
                  <h2>{slide.title}</h2>
                  {slide.lines.map((line, lineIndex) => (
                    <p key={lineIndex}>{line}</p>
                  ))}
                </section>
              ))}
            </div>
          );
        return (
          <article className="document-preview">
            {value.sections.map((item, index) =>
              item.table ? (
                <DataTable
                  key={index}
                  data={item.table}
                  name={`Table ${index + 1}`}
                />
              ) : (
                item.paragraphs.map((paragraph, paragraphIndex) => (
                  <p key={`${index}:${paragraphIndex}`}>{paragraph}</p>
                ))
              ),
            )}
          </article>
        );
      }}
    </AsyncValue>
  );
}

function PhotoshopPreview({
  info,
  name,
  size,
  url: blobUrl,
  prefix,
}: {
  size: number;
  url: string;
  prefix: Uint8Array;
  info: ReturnType<typeof photoshopInfo>;
  name: string;
}) {
  const url = useObjectUrl(info.thumbnail ?? EMPTY_BYTES, "image/jpeg");
  const [failed, setFailed] = useState(false);
  const [inspect, setInspect] = useState(false);
  const supported =
    info.layerEnd <= 32 * 1024 ** 2 &&
    info.depth === 8 &&
    ["RGB", "Grayscale"].includes(info.color) &&
    info.width * info.height <= 8388608 &&
    Math.max(info.width, info.height) <= 16384;
  return (
    <div className="generic-file-preview">
      <dl className="file-facts">
        <div>
          <dt>Format</dt>
          <dd>{info.format}</dd>
        </div>
        <div>
          <dt>Canvas</dt>
          <dd>
            {info.width} × {info.height} px
          </dd>
        </div>
        <div>
          <dt>Color</dt>
          <dd>
            {info.color} · {info.depth}-bit
          </dd>
        </div>
        <div>
          <dt>Channels</dt>
          <dd>{info.channels}</dd>
        </div>
      </dl>
      {supported ? (
        <Button
          variant="outline"
          size="sm"
          className="mb-3"
          aria-expanded={inspect}
          onClick={() => setInspect(!inspect)}
        >
          {inspect
            ? "Close layers"
            : "Inspect layers" +
              (info.layerEnd > prefix.length
                ? " · read " + formatBytes(info.layerEnd - prefix.length)
                : "")}
        </Button>
      ) : (
        <p className="mb-3 text-xs">
          Layer inspection supports 8-bit RGB or grayscale with up to 32 MiB
          through the layer section, 8 megapixels and 16,384 pixels per side.
        </p>
      )}
      {inspect ? (
        <AssetInspector name={name} size={size} url={blobUrl} prefix={prefix} />
      ) : info.thumbnail && !failed ? (
        <figure className="text-center">
          {url && (
            <img
              className="mx-auto max-h-96 max-w-full"
              src={url}
              alt={`Thumbnail of ${name}`}
              onError={() => setFailed(true)}
            />
          )}
          <figcaption className="mt-2 text-xs text-muted-foreground">
            Embedded Photoshop thumbnail
          </figcaption>
        </figure>
      ) : (
        <p>No embedded thumbnail in the preview bytes.</p>
      )}
    </div>
  );
}

function StructuredBinaryPreview({
  descriptor,
  bytes,
  name,
}: {
  descriptor: PreviewDescriptor;
  bytes: Uint8Array;
  name: string;
}) {
  if (descriptor.kind === "office")
    return <OfficeFilePreview bytes={bytes} name={name} />;
  if (descriptor.kind === "safetensors")
    try {
      return <DataTable data={parseSafetensors(bytes)} name="Model tensors" />;
    } catch (error) {
      return (
        <PreviewNotice error>
          {error instanceof Error ? error.message : "Invalid Safetensors file"}
        </PreviewNotice>
      );
    }
  if (descriptor.kind === "gguf")
    return (
      <AsyncValue cacheKey={name} load={() => loadGguf(bytes)}>
        {(value) => (
          <div className="stacked-data-preview">
            <DataTable data={value.metadata} name="Model metadata" />
            <DataTable data={value.tensors} name="Model tensors" />
          </div>
        )}
      </AsyncValue>
    );
  const loader =
    descriptor.kind === "numpy"
      ? () => loadNumpy(bytes, name)
      : () => archiveInventory(bytes, extension(name));
  return (
    <AsyncValue cacheKey={`${descriptor.kind}:${name}`} load={loader}>
      {(value) => <DataTable data={value} name={descriptor.label} />}
    </AsyncValue>
  );
}

function BinaryPreview({ descriptor, blobUrl, name, size, ...props }: Props) {
  const limit =
    descriptor.kind === "generic"
      ? SAMPLE_BYTES
      : descriptor.kind === "photoshop"
        ? 1024 * 1024
        : size;
  const length = Math.min(size, limit);
  const state = useBinary(blobUrl, size, length);
  if (state.error)
    return (
      <PreviewNotice error>
        <strong>Interactive preview unavailable.</strong>
        <p>{state.error}</p>
      </PreviewNotice>
    );
  if (state.loading || !state.bytes)
    return (
      <PreviewNotice>
        <Spinner /> Loading {formatBytes(length)} for a private in-browser
        preview…
      </PreviewNotice>
    );
  if (descriptor.kind === "generic")
    return <GenericFilePreview bytes={state.bytes} name={name} size={size} />;
  if (descriptor.kind === "photoshop") {
    try {
      return (
        <PhotoshopPreview
          info={photoshopInfo(state.bytes, size)}
          name={name}
          size={size}
          url={blobUrl}
          prefix={state.bytes}
        />
      );
    } catch (error) {
      return (
        <PreviewNotice error>
          {error instanceof Error ? error.message : "Invalid Photoshop file."}
        </PreviewNotice>
      );
    }
  }
  if (["markdown", "delimited", "json", "notebook"].includes(descriptor.kind)) {
    try {
      const text = new TextDecoder("utf-8", { fatal: true }).decode(
        state.bytes,
      );
      return (
        <FilePreview
          {...props}
          descriptor={descriptor}
          blobUrl={blobUrl}
          name={name}
          size={size}
          text={text}
        />
      );
    } catch {
      return (
        <PreviewNotice error>
          This file is not valid UTF-8 and cannot use the {descriptor.label}{" "}
          preview.
        </PreviewNotice>
      );
    }
  }
  if (descriptor.kind === "audio")
    return (
      <BufferedAudio
        bytes={state.bytes}
        mime={descriptor.mime!}
        review={props}
        name={name}
      />
    );
  if (descriptor.kind === "pdf")
    return <PdfPreview bytes={state.bytes} name={name} />;
  if (descriptor.kind === "image")
    return (
      <ImagePreview descriptor={descriptor} bytes={state.bytes} name={name} />
    );
  if (descriptor.kind === "sqlite" || descriptor.kind === "arrow")
    return (
      <DataWorkbench
        key={blobUrl}
        bytes={state.bytes}
        format={descriptor.kind}
        name={name}
        size={size}
        url={blobUrl}
      />
    );
  return (
    <StructuredBinaryPreview
      descriptor={descriptor}
      bytes={state.bytes}
      name={name}
    />
  );
}

export function FilePreview(props: Props) {
  const { kind } = props.descriptor;
  if (kind === "video" || (kind === "audio" && props.size > 8 * 1024 * 1024))
    return (
      <MediaPlayer
        src={props.blobUrl}
        name={props.name}
        video={kind === "video"}
        review={props}
      />
    );
  if (kind === "inspect")
    return (
      <AssetInspector name={props.name} size={props.size} url={props.blobUrl} />
    );
  if (kind === "scene")
    return (
      <ScenePreview
        native={props.stored === "CrabPointer"}
        url={props.blobUrl}
        size={props.size}
        format={extension(props.name)}
        name={props.name}
        rev={props.rev}
        repo={props.repo}
        directory={props.directory}
      />
    );
  if (
    kind === "tga" ||
    kind === "dds" ||
    kind === "tiff" ||
    kind === "hdr" ||
    kind === "exr" ||
    kind === "ktx2"
  )
    return (
      <TexturePreview
        kind={kind}
        url={props.blobUrl}
        size={props.size}
        name={props.name}
      />
    );
  if (kind === "photoshop" || kind === "generic")
    return <BinaryPreview {...props} />;
  const textPreview = ["markdown", "notebook"].includes(props.descriptor.kind);
  if (props.stored && props.descriptor.kind !== "parquet") {
    const limit = textPreview ? 1024 * 1024 : MAX_PREVIEW_BYTES;
    if (props.size > limit)
      return (
        <PreviewNotice>
          Preview is limited to {formatBytes(limit)} for this format. Download
          this {formatBytes(props.size)} file to inspect it locally.
        </PreviewNotice>
      );
  }
  if (props.text === null && textPreview) {
    if (props.stored) return <BinaryPreview {...props} />;
    return (
      <PreviewNotice>
        Inline text is unavailable for this preview. Download the exact stored
        bytes to inspect this file.
      </PreviewNotice>
    );
  }
  if (props.descriptor.kind === "markdown")
    return (
      <RepositoryMarkdown
        repo={props.repo}
        rev={props.rev}
        revision={props.revision}
        directory={props.directory}
        className="file-markdown-preview"
        theme={props.theme}
        codeThemes={props.codeThemes}
      >
        {props.text ?? ""}
      </RepositoryMarkdown>
    );
  if (props.descriptor.kind === "notebook")
    return (
      <NotebookPreview
        repo={props.repo}
        rev={props.rev}
        revision={props.revision}
        directory={props.directory}
        text={props.text}
        theme={props.theme}
        codeThemes={props.codeThemes}
      />
    );
  const format = queryFormat(props.name);
  if (format && format !== "sqlite" && format !== "arrow") {
    return (
      <DataWorkbench
        key={props.blobUrl}
        format={format}
        name={props.name}
        size={props.size}
        url={props.blobUrl}
      />
    );
  }
  return <BinaryPreview {...props} />;
}
