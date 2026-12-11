import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import {
  displayHex,
  endpoint,
  navigate,
  parentHex,
  request,
  RequestFailure,
  useRequest,
  type Entry,
  type Page,
  type Refs,
  type Repository,
} from "@/lib/api";
import type { FilePreview } from "@/lib/contracts";
import { formatBytes, short } from "@/lib/format";
import {
  repoHref,
  repositoryRef,
  revisionAddress,
} from "@/lib/repository-route";
import {
  ArrowLeftIcon,
  BookIcon,
  ChevronDownIcon,
  CodeIcon,
  FileIcon,
  FileDirectoryIcon,
  GitCommitIcon,
  GraphIcon,
  TableIcon,
  TerminalIcon,
} from "@primer/octicons-react";
import {
  lazy,
  Suspense,
  useCallback,
  useId,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { storedContent } from "../files/content";
import { MAX_PREVIEW_BYTES } from "../files/previews/model";
import { queryFormat } from "../files/previews/data/query";
import { RevisionPicker } from "../refs/picker";
import { IndexedRows } from "./indexed-rows";
import { SplitProfile } from "./profile";
import type { ProjectFile } from "./python-project";
import { UseDatasetWith } from "./use-with";
import {
  type DatasetManifest,
  type FilterSeed,
  MANIFEST_PATH,
  datasetPath,
  pathHex,
} from "./model";

const DataWorkbench = lazy(() =>
  import("../files/previews/data/workbench").then((module) => ({
    default: module.DataWorkbench,
  })),
);
const PythonWorkbench = lazy(() => import("./python-workbench"));
const MANIFEST_HEX = pathHex(MANIFEST_PATH);

type Address = { repo: Repository; rev: string };
type StudioLink = (selection?: Record<string, string | undefined>) => string;

async function loadManifest(
  ...args: Parameters<typeof request<DatasetManifest>>
) {
  const start = performance.now();
  try {
    const { data, timing } = await request<DatasetManifest>(...args);
    const revision = new URLSearchParams(args[0].split("?")[1]).get("rev");
    if (data.commit !== revision)
      throw new Error(
        "The split list changed revisions. Try loading it again.",
      );
    return { data, timing };
  } catch (error) {
    if (error instanceof RequestFailure && error.status === 404)
      return {
        data: null,
        timing: {
          url: args[0],
          roundtrip: performance.now() - start,
          server: null,
        },
      };
    throw error;
  }
}

function DatasetWorkbench({
  repo,
  rev,
  files,
  name,
  historyId,
}: Address & { files: string[]; name: string; historyId: string }) {
  const urls = useMemo(
    () =>
      files.map((path_hex) =>
        endpoint(repo, "file-preview", { rev, path_hex }),
      ),
    [files, repo, rev],
  );
  const load = useCallback(
    async (
      ...[address, ...requestOptions]: Parameters<typeof request<FilePreview>>
    ) => {
      const start = performance.now();
      const entries = [];
      // Keep per-split metadata fan-out bounded before the engine opens ranges.
      for (let offset = 0; offset < urls.length; offset += 8) {
        entries.push(
          ...(await Promise.all(
            urls
              .slice(offset, offset + 8)
              .map((url) => request<FilePreview>(url, ...requestOptions)),
          )),
        );
      }
      return {
        data: entries.map(({ data }, index) => {
          const path = files[index];
          const file = displayHex(path);
          if (data.commit !== rev || !/^100(644|755)$/.test(data.mode))
            throw new Error(`${file} must be a regular file at this commit.`);
          const stored = storedContent(data.classification);
          const size = stored ? data.stored_size : data.size;
          if (!Number.isSafeInteger(size) || size === undefined || size < 0)
            throw new Error(`The stored size of ${file} is unavailable.`);
          return {
            size,
            url: endpoint(repo, stored?.route ?? "blob", {
              rev,
              path_hex: path,
            }),
          };
        }),
        timing: {
          url: address,
          roundtrip: performance.now() - start,
          server: null,
        },
      };
    },
    [files, repo, rev, urls],
  );
  const format = queryFormat(displayHex(files[0]));
  const state = useRequest(format ? urls[0] : null, repo.id, load);
  const source = useMemo(() => {
    if (!state.data) return;
    return {
      url: state.data[0].url,
      size: state.data.reduce((total, file) => total + file.size, 0),
      shardUrls:
        state.data.length > 1 ? state.data.map((file) => file.url) : undefined,
    };
  }, [state.data]);
  if (!format) return <p className="notice">Choose a supported data file.</p>;
  return (
    <Result state={state} timingLabel="Dataset files">
      {() =>
        source &&
        (["sqlite", "arrow"].includes(format) &&
        source.size > MAX_PREVIEW_BYTES ? (
          <div className="notice" role="status">
            <p>
              Interactive {format === "sqlite" ? "SQLite" : "Arrow"} previews
              are limited to {formatBytes(MAX_PREVIEW_BYTES)}. This file is{" "}
              {formatBytes(source.size)}.
            </p>
            <a className="underline" href={source.url}>
              Download file
            </a>
          </div>
        ) : (
          <div className="overflow-hidden rounded-lg border">
            <Suspense
              fallback={
                <div className="notice" role="status">
                  <Spinner /> Loading workbench…
                </div>
              }
            >
              <DataWorkbench
                {...source}
                format={format}
                name={name}
                historyId={historyId}
              />
            </Suspense>
          </div>
        ))
      }
    </Result>
  );
}

function DatasetFiles({
  repo,
  rev,
  folder,
  file,
  href,
}: Address & { folder: string; file?: string; href: StudioLink }) {
  const [cursors, setCursors] = useState<(string | undefined)[]>([undefined]);
  const tree = useRequest<Page<Entry>>(
    endpoint(repo, "tree", {
      rev,
      path_hex: folder,
      cursor: cursors.at(-1),
      limit: "100",
    }),
    repo.id,
  );
  const selectedFiles = useMemo(() => (file ? [file] : []), [file]);
  return (
    <>
      <details open={!file} key={file ?? folder} className="rounded-lg border">
        <summary className="cursor-pointer px-4 py-3 font-medium">
          {folder ? displayHex(folder) : "Repository data files"}
        </summary>
        <Result state={tree} timingLabel="Repository files">
          {(page) => {
            const entries = page.items.filter(
              (entry) =>
                entry.kind === "Tree" ||
                (entry.kind === "Blob" && queryFormat(entry.path)),
            );
            return (
              <>
                {folder && (
                  <Link
                    className="block border-t px-4 py-2 text-sm underline"
                    href={href({ mode: "files", folder: parentHex(folder) })}
                  >
                    Parent folder
                  </Link>
                )}
                {!entries.length && (
                  <p className="border-t px-4 py-3 text-sm text-muted-foreground">
                    {folder
                      ? "No queryable files on this page."
                      : "No queryable files or folders on this page. Add a Parquet, CSV, TSV, JSON, Arrow, or SQLite file to explore it here."}
                  </p>
                )}
                <ul className="divide-y border-t">
                  {entries.map((entry) => {
                    const directory = entry.kind === "Tree";
                    const Icon = directory ? FileDirectoryIcon : FileIcon;
                    return (
                      <li key={entry.path_hex}>
                        <Link
                          className="flex items-center gap-3 px-4 py-2 text-sm hover:bg-muted focus-visible:outline-inset"
                          href={href(
                            directory
                              ? { mode: "files", folder: entry.path_hex }
                              : { mode: "files", folder, file: entry.path_hex },
                          )}
                          aria-current={
                            file === entry.path_hex ? "page" : undefined
                          }
                        >
                          <Icon className="shrink-0 text-muted-foreground" />
                          <span className="min-w-0 flex-1 break-all">
                            {entry.path.split("/").at(-1)}
                          </span>
                          {typeof entry.size === "number" && (
                            <span className="shrink-0 text-xs text-muted-foreground">
                              {formatBytes(entry.size)}
                            </span>
                          )}
                        </Link>
                      </li>
                    );
                  })}
                </ul>
                {(page.next || cursors.length > 1) && (
                  <div className="flex gap-2 border-t px-4 py-2">
                    <Button
                      variant="outline"
                      size="sm"
                      disabled={cursors.length === 1}
                      onClick={() => setCursors(cursors.slice(0, -1))}
                    >
                      Previous page
                    </Button>
                    <Button
                      variant="outline"
                      size="sm"
                      disabled={!page.next}
                      onClick={() =>
                        setCursors([...cursors, page.next ?? undefined])
                      }
                    >
                      Next page
                    </Button>
                  </div>
                )}
              </>
            );
          }}
        </Result>
      </details>
      {file && (
        <section className="min-w-0 space-y-3" aria-label="Selected data file">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <h2 className="break-all font-mono text-sm font-medium">
              {displayHex(file)}
            </h2>
            <Button variant="outline" size="sm" asChild>
              <Link href={repoHref(repo, { rev, path: file, kind: "Blob" })}>
                View file
              </Link>
            </Button>
          </div>
          <DatasetWorkbench
            key={file}
            repo={repo}
            rev={rev}
            files={selectedFiles}
            name={displayHex(file)}
            historyId={JSON.stringify([repo.id, rev, file])}
          />
        </section>
      )}
    </>
  );
}

function DatasetSplits({
  repo,
  rev,
  manifest,
  params,
  href,
  csrf,
  revisionControls,
  branch,
}: Address & {
  manifest: DatasetManifest;
  params: URLSearchParams;
  href: StudioLink;
  csrf: string;
  revisionControls: ReactNode;
  branch?: string;
}) {
  const controlId = useId();
  const controlsTrigger = useRef<HTMLButtonElement>(null);
  const [controlsOpen, setControlsOpen] = useState(false);
  type PendingExample = {
    selection: string;
    file: ProjectFile;
    consume: () => void;
  };
  const [example, setExample] = useState<PendingExample>();
  const configurations = [
    ...new Set(manifest.splits.map(({ config }) => config)),
  ];
  const config = params.get("config") ?? configurations[0];
  const splits = manifest.splits.filter((entry) => entry.config === config);
  const requestedSplit = params.get("split") ?? splits[0]?.split;
  const split = splits.find((entry) => entry.split === requestedSplit);
  const files = useMemo(() => split?.files.map(pathHex) ?? [], [split]);
  const requestedPanel = params.get("panel");
  const panel =
    requestedPanel === "python" && split?.viewer
      ? "python"
      : !split?.sharded &&
          (requestedPanel === "sql" || requestedPanel === "profile")
        ? requestedPanel
        : undefined;
  const showingSql = panel === "sql" || !split?.viewer;
  const showingProfile = panel === "profile" && !showingSql;
  const filterColumn = params.get("filter_column");
  const filterType = params.get("filter_type");
  const seed: FilterSeed | undefined =
    filterColumn &&
    (filterType === "text" ||
      filterType === "number" ||
      filterType === "boolean" ||
      filterType === "null")
      ? { column: filterColumn, kind: filterType }
      : undefined;
  const key = JSON.stringify([repo.id, rev, config, split?.split]);
  function closeControls() {
    if (controlsOpen) controlsTrigger.current?.focus();
    setControlsOpen(false);
  }
  const selectionControls = (
    <>
      <div className="flex items-center gap-1.5">
        <label
          htmlFor={`${controlId}-config`}
          className="text-xs font-medium text-muted-foreground"
        >
          Configuration
        </label>
        <Select
          value={splits.length ? config : ""}
          onValueChange={(value) => {
            if (!value) return;
            closeControls();
            navigate(href({ config: value, panel }));
          }}
        >
          <SelectTrigger
            id={`${controlId}-config`}
            size="sm"
            className="min-w-24 max-w-48"
          >
            <SelectValue placeholder="Select configuration" />
          </SelectTrigger>
          <SelectContent
            position="popper"
            align="start"
            className="border border-border"
          >
            <SelectGroup>
              {configurations.map((name) => (
                <SelectItem key={name} value={name}>
                  {name}
                </SelectItem>
              ))}
            </SelectGroup>
          </SelectContent>
        </Select>
      </div>
      <div className="flex items-center gap-1.5">
        <label
          htmlFor={`${controlId}-split`}
          className="text-xs font-medium text-muted-foreground"
        >
          Split
        </label>
        <Select
          disabled={!splits.length}
          value={split?.split ?? ""}
          onValueChange={(value) => {
            if (!value) return;
            closeControls();
            navigate(href({ config, split: value, panel }));
          }}
        >
          <SelectTrigger
            id={`${controlId}-split`}
            size="sm"
            className="min-w-20 max-w-48"
          >
            <SelectValue placeholder="Select split" />
          </SelectTrigger>
          <SelectContent
            position="popper"
            align="start"
            className="border border-border"
          >
            <SelectGroup>
              {splits.map(({ split: name }) => (
                <SelectItem key={name} value={name}>
                  {name}
                </SelectItem>
              ))}
            </SelectGroup>
          </SelectContent>
        </Select>
      </div>
    </>
  );
  return (
    <>
      {panel === "python" && split ? (
        <header className="min-w-0 border-b">
          <h1 className="sr-only">Data Studio</h1>
          <div className="flex min-h-9 min-w-0 items-center gap-2 max-sm:min-h-11">
            <Button
              asChild
              size="sm"
              variant="ghost"
              className="px-1.5 max-sm:min-h-11"
            >
              <Link
                href={href({ config, split: split.split })}
                onClick={() => setControlsOpen(false)}
              >
                <ArrowLeftIcon /> Rows
              </Link>
            </Button>
            <span
              className="min-w-0 truncate border-l pl-2 text-xs text-muted-foreground"
              title={`${config} / ${split.split}`}
            >
              {config} / {split.split}
            </span>
            <Button
              ref={controlsTrigger}
              variant="ghost"
              size="sm"
              className="ml-auto px-1.5 max-sm:min-h-11"
              aria-expanded={controlsOpen}
              aria-controls={`${controlId}-dataset-controls`}
              onClick={() => setControlsOpen((open) => !open)}
            >
              Dataset controls{" "}
              <ChevronDownIcon
                className={controlsOpen ? "rotate-180" : undefined}
              />
            </Button>
          </div>
          <div
            id={`${controlId}-dataset-controls`}
            hidden={!controlsOpen}
            className="border-t bg-muted/20 px-2 py-2"
          >
            {controlsOpen && (
              <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
                {selectionControls}
                {revisionControls}
              </div>
            )}
          </div>
        </header>
      ) : (
        <div className="flex flex-wrap items-center gap-x-3 gap-y-2 rounded-lg border bg-muted/30 px-3 py-2">
          {selectionControls}
          {split && (
            <span className="font-mono text-xs text-muted-foreground">
              {split.sharded
                ? "Sharded Parquet"
                : `${split.files.length.toLocaleString()} ${split.files.length === 1 ? "file" : "files"}`}
            </span>
          )}
          {split?.viewer && (
            <nav
              aria-label="Split views"
              className="flex flex-wrap items-center gap-1.5 sm:border-l sm:pl-3"
            >
              <Button
                asChild
                size="sm"
                variant={panel ? "outline" : "secondary"}
              >
                <Link
                  href={href({ config, split: split.split })}
                  aria-current={panel ? undefined : "page"}
                >
                  <TableIcon /> Rows
                </Link>
              </Button>
              {!split.sharded && (
                <>
                  <Button
                    asChild
                    size="sm"
                    variant={showingProfile ? "secondary" : "outline"}
                  >
                    <Link
                      href={href({
                        config,
                        split: split.split,
                        panel: "profile",
                      })}
                      aria-current={showingProfile ? "page" : undefined}
                    >
                      <GraphIcon /> Profile
                    </Link>
                  </Button>
                  <Button
                    asChild
                    size="sm"
                    variant={showingSql ? "secondary" : "outline"}
                  >
                    <Link
                      href={href({ config, split: split.split, panel: "sql" })}
                      aria-current={showingSql ? "page" : undefined}
                    >
                      <CodeIcon /> SQL workbench
                    </Link>
                  </Button>
                </>
              )}
              <Button asChild size="sm" variant="outline">
                <Link
                  href={href({ config, split: split.split, panel: "python" })}
                >
                  <TerminalIcon /> Python workbench
                </Link>
              </Button>
            </nav>
          )}
          <div className="ml-auto flex flex-wrap items-center gap-1.5">
            {manifest.card && (
              <Button asChild variant="ghost" size="sm">
                <Link
                  href={repoHref(repo, {
                    rev,
                    path: pathHex(manifest.card),
                    kind: "Blob",
                  })}
                >
                  <BookIcon /> Dataset card
                </Link>
              </Button>
            )}
            <Button asChild variant="ghost" size="sm">
              <Link
                href={repoHref(repo, { rev, path: MANIFEST_HEX, kind: "Blob" })}
              >
                Manifest
              </Link>
            </Button>
            {split?.viewer && (
              <UseDatasetWith
                key={key}
                repo={repo}
                rev={rev}
                config={config}
                split={split.split}
                onOpenExample={(file) => {
                  const request: PendingExample = {
                    selection: key,
                    file,
                    consume: () =>
                      setExample((current) =>
                        current === request ? undefined : current,
                      ),
                  };
                  setExample(request);
                  navigate(
                    href({ config, split: split.split, panel: "python" }),
                  );
                }}
              />
            )}
          </div>
        </div>
      )}
      {split ? (
        <>
          {panel === "python" ? (
            <Suspense
              fallback={
                <div className="notice" role="status">
                  <Spinner /> Loading Python workbench…
                </div>
              }
            >
              <PythonWorkbench
                key={key}
                repo={repo}
                rev={rev}
                config={config}
                split={split.split}
                csrf={csrf}
                branch={branch}
                example={example?.selection === key ? example : undefined}
              />
            </Suspense>
          ) : showingSql ? (
            <DatasetWorkbench
              key={key}
              repo={repo}
              rev={rev}
              files={files}
              name={`${config} / ${split.split}`}
              historyId={key}
            />
          ) : showingProfile ? (
            <SplitProfile
              key={key}
              repo={repo}
              rev={rev}
              config={config}
              split={split.split}
              selected={params.get("column")}
              csrf={csrf}
              columnHref={(column) =>
                href({
                  config,
                  split: split.split,
                  panel: "profile",
                  column: String(column),
                })
              }
              filterHref={(name, kind) =>
                href({
                  config,
                  split: split.split,
                  filter_column: name,
                  filter_type: kind,
                })
              }
            />
          ) : (
            <IndexedRows
              key={key}
              repo={repo}
              rev={rev}
              config={config}
              split={split.split}
              csrf={csrf}
              seed={seed}
            />
          )}
        </>
      ) : (
        <p className="notice" role="alert">
          The requested configuration or split is absent from this revision.
        </p>
      )}
    </>
  );
}

export default function RepositoryDatasets({
  repo,
  refs,
  revision,
  rev,
  url,
  csrf,
}: {
  repo: Repository;
  refs: Refs;
  revision?: string;
  rev?: string;
  url: URL;
  csrf: string;
}) {
  const commit =
    rev && /^[a-f\d]{40}$/i.test(rev) ? rev.toLowerCase() : undefined;
  const selectedRef = repositoryRef(refs, revision ?? refs.head?.name);
  const branch =
    selectedRef?.name.startsWith("refs/heads/") && selectedRef.oid === commit
      ? selectedRef.name
      : undefined;
  const manifest = useRequest<DatasetManifest | null>(
    commit ? endpoint(repo, "datasets/splits", { rev: commit }) : null,
    repo.id,
    loadManifest,
  );
  const params = url.searchParams;
  const folder = datasetPath(params.get("folder")) ?? "";
  const requestedFile = datasetPath(params.get("file"));
  const file =
    requestedFile && queryFormat(displayHex(requestedFile))
      ? requestedFile
      : undefined;
  const browsing = params.get("mode") === "files" || manifest.data === null;
  const selectedConfig =
    params.get("config") ?? manifest.data?.splits[0]?.config;
  const selectedSplit =
    params.get("split") ??
    manifest.data?.splits.find(({ config }) => config === selectedConfig)
      ?.split;
  const compactPython =
    !browsing &&
    params.get("panel") === "python" &&
    manifest.data?.splits.some(
      ({ config, split, viewer }) =>
        viewer && config === selectedConfig && split === selectedSplit,
    );
  const href: StudioLink = (selection = {}) =>
    repoHref(repo, {
      view: "datasets",
      rev: revision ? revisionAddress(refs, revision) : undefined,
      ...selection,
      repository_id: params.get("repository_id") ?? undefined,
    });
  const commitLink =
    commit &&
    revision?.toLowerCase() !== commit &&
    repoHref(repo, {
      view: "datasets",
      rev: commit,
      ...Object.fromEntries(
        [
          "mode",
          "folder",
          "file",
          "config",
          "split",
          "panel",
          "column",
          "filter_column",
          "filter_type",
        ].map((key) => [key, params.get(key) ?? undefined]),
      ),
      repository_id: repo.id,
    });

  const revisionControls = (
    <div className="flex min-w-0 flex-wrap items-center gap-2">
      {revision && (
        <RevisionPicker
          refs={refs}
          revision={revision}
          onSelect={(name) =>
            navigate(
              repoHref(repo, {
                view: "datasets",
                rev: revisionAddress(refs, name),
                panel: compactPython ? "python" : undefined,
                repository_id: params.get("repository_id") ?? undefined,
              }),
            )
          }
        />
      )}
      {commitLink && (
        <Button asChild variant="outline" size="sm">
          <Link
            href={commitLink}
            aria-label="Open commit-pinned Data Studio"
            title="Open this view at the exact Git commit"
          >
            <GitCommitIcon /> <code>{short(commit)}</code>
          </Link>
        </Button>
      )}
    </div>
  );

  return (
    <section
      className={compactPython ? "min-w-0 space-y-1.5" : "min-w-0 space-y-2.5"}
      aria-label="Data Studio"
    >
      {!compactPython && (
        <header className="flex flex-wrap items-center justify-between gap-2 border-b py-2">
          <div className="flex flex-wrap items-center gap-3">
            <h1 className="text-lg font-semibold tracking-tight">
              Data Studio
            </h1>
            {(manifest.data || manifest.error) && (
              <nav
                aria-label="Dataset views"
                className="flex items-center gap-1.5"
              >
                <Button
                  asChild
                  size="sm"
                  variant={browsing ? "outline" : "secondary"}
                >
                  <Link
                    href={href()}
                    aria-current={browsing ? undefined : "page"}
                  >
                    Splits
                  </Link>
                </Button>
                <Button
                  asChild
                  size="sm"
                  variant={browsing ? "secondary" : "outline"}
                >
                  <Link
                    href={href({ mode: "files" })}
                    aria-current={browsing ? "page" : undefined}
                  >
                    Browse files
                  </Link>
                </Button>
              </nav>
            )}
          </div>
          {revisionControls}
        </header>
      )}
      {!commit ? (
        <p className="notice" role="status">
          {rev
            ? "Choose a branch, tag, or full commit ID."
            : "Add data files to get started."}
        </p>
      ) : (
        <>
          {browsing ? (
            <DatasetFiles
              key={folder}
              repo={repo}
              rev={commit}
              folder={folder}
              file={file}
              href={href}
            />
          ) : (
            <Result state={manifest} timingLabel="Dataset manifest">
              {(data) =>
                data && (
                  <DatasetSplits
                    repo={repo}
                    rev={commit}
                    manifest={data}
                    params={params}
                    href={href}
                    csrf={csrf}
                    branch={branch}
                    revisionControls={revisionControls}
                  />
                )
              }
            </Result>
          )}
        </>
      )}
    </section>
  );
}
