import { Disclosure } from "@/components/ui/collapsible";
import { Label } from "@/components/ui/label";
import { ReportIssue } from "@/features/issues/source";
import type { CodeThemes } from "@/lib/code-theme";
import { RepositoryMarkdown } from "../files/markdown";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import {
  displayHex,
  endpoint,
  navigate,
  parentHex,
  useRequest,
  type Entry,
  type Page,
  type Refs,
  type Repository,
} from "@/lib/api";
import type { FilePreview } from "@/lib/contracts";
import { formatBytes, formatCount, short } from "@/lib/format";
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
  useId,
  useLayoutEffect,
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
import { queryFormat } from "../files/previews/data/query";
import { RevisionPicker } from "../refs/picker";
import { PublishDataset } from "./publish";
import { DatasetOverview } from "./overview";
import { LanceTools } from "./lance";
import { Lineage } from "./lineage";
import { loadManifest } from "./manifest";
import { IndexedRows, useSplitIndex } from "./indexed-rows";
import { DatasetWorkbench, SplitSql } from "./sql";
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

const PythonWorkbench = lazy(() => import("./python-workbench"));
const MANIFEST_HEX = pathHex(MANIFEST_PATH);

type Address = { repo: Repository; rev: string };
type StudioLink = (selection?: Record<string, string | undefined>) => string;

function DatasetFiles({
  account,
  repo,
  rev,
  folder,
  file,
  href,
}: Address & {
  account: string | null;
  folder: string;
  file?: string;
  href: StudioLink;
}) {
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
  const historyId = JSON.stringify([repo.id, rev, file, account]);
  const selectedFiles = useMemo(() => (file ? [file] : []), [file]);
  return (
    <>
      <Disclosure
        expanded={!file}
        key={file ?? folder}
        className="rounded-lg border"
        summaryClassName="px-4 py-3 font-medium wrap-anywhere"
        summary={folder ? displayHex(folder) : "Repository data files"}
      >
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
      </Disclosure>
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
            key={historyId}
            repo={repo}
            rev={rev}
            files={selectedFiles}
            name={displayHex(file)}
            historyId={historyId}
          />
        </section>
      )}
    </>
  );
}

function DatasetCard({
  repo,
  rev,
  path,
  theme,
  codeThemes,
}: Address & {
  path: string;
  theme: "light" | "dark";
  codeThemes: CodeThemes;
}) {
  const path_hex = pathHex(path);
  const state = useRequest<FilePreview>(
    endpoint(repo, "file-preview", { rev, path_hex }),
    repo.id,
  );
  return (
    <section className="min-w-0 rounded-lg border" aria-label="Dataset card">
      <Result state={state} timingLabel="Dataset card">
        {(file) =>
          file.commit === rev && file.preview.state === "inline" ? (
            <RepositoryMarkdown
              repo={repo}
              revision={rev}
              rev={rev}
              directory={parentHex(path_hex)}
              theme={theme}
              codeThemes={codeThemes}
            >
              {file.preview.text
                .replace(
                  /^\uFEFF?---[ \t]*\r?\n[\s\S]*?\n---[ \t]*(?:\r?\n|$)/,
                  "",
                )
                .trim() || "No description in this dataset card."}
            </RepositoryMarkdown>
          ) : (
            <p className="m-0 p-4">This card has no inline text preview.</p>
          )
        }
      </Result>
      <Link
        className="block border-t px-4 py-2 text-xs underline"
        href={repoHref(repo, { rev, path: path_hex, kind: "Blob" })}
      >
        Open card source
      </Link>
    </section>
  );
}

function DatasetSplits({
  theme,
  codeThemes,
  account,
  repo,
  rev,
  manifest,
  params,
  href,
  csrf,
  revisionControls,
  refs,
  branch,
}: Address & {
  manifest: DatasetManifest;
  theme: "light" | "dark";
  codeThemes: CodeThemes;
  account: string | null;
  params: URLSearchParams;
  href: StudioLink;
  csrf: string;
  revisionControls: ReactNode;
  refs: Refs;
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
    requestedPanel === "python" && split?.viewer && !split.lance
      ? "python"
      : requestedPanel === "sql" ||
          requestedPanel === "profile" ||
          (requestedPanel === "card" && manifest.card)
        ? requestedPanel
        : undefined;
  const indexState = useSplitIndex(
    repo,
    rev,
    !panel && split?.viewer ? split : undefined,
  );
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
  const key = JSON.stringify([repo.id, rev, config, split?.split, account]);
  function closeControls() {
    if (controlsOpen) controlsTrigger.current?.focus();
    setControlsOpen(false);
  }
  const selectionControls = (
    <>
      <div className="flex min-w-0 items-center gap-1.5 max-sm:flex-[1_0_6rem] max-sm:flex-col max-sm:items-start">
        <Label
          htmlFor={`${controlId}-config`}
          className="text-xs font-medium text-muted-foreground"
        >
          Configuration
        </Label>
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
            className="w-full min-w-0 sm:w-fit sm:min-w-24 sm:max-w-48"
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
                  <span
                    className="wrap-anywhere in-data-[slot=select-trigger]:truncate"
                    title={name}
                  >
                    {name}
                  </span>
                </SelectItem>
              ))}
            </SelectGroup>
          </SelectContent>
        </Select>
      </div>
      <div className="flex min-w-0 items-center gap-1.5 max-sm:flex-[1_0_6rem] max-sm:flex-col max-sm:items-start">
        <Label
          htmlFor={`${controlId}-split`}
          className="text-xs font-medium text-muted-foreground"
        >
          Split
        </Label>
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
            className="w-full min-w-0 sm:w-fit sm:min-w-20 sm:max-w-48"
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
                  <span
                    className="wrap-anywhere in-data-[slot=select-trigger]:truncate"
                    title={name}
                  >
                    {name}
                  </span>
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
      {split && (!panel || panel === "card") && (
        <DatasetOverview
          key={key}
          indexState={indexState}
          repo={repo}
          manifest={manifest}
          selected={split}
        />
      )}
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
        <div className="studio-controls flex flex-wrap items-center gap-x-3 gap-y-2 rounded-lg border bg-muted/30 px-3 py-2">
          <div
            className="studio-selectors contents"
            data-single={manifest.splits.length === 1 && !!split}
          >
            {selectionControls}
          </div>
          {split && manifest.splits.length === 1 && (
            <span className="studio-selection hidden truncate text-xs font-medium">
              {config} / {split.split}
            </span>
          )}
          {split && !split.lance && (
            <span className="font-mono text-xs text-muted-foreground max-sm:max-w-16 max-sm:self-end max-sm:py-1.5">
              {split.sharded
                ? "Sharded Parquet"
                : formatCount(split.files.length, "file")}
            </span>
          )}
          {split?.viewer && (
            <nav
              aria-label="Split views"
              className="grid w-full grid-cols-[1fr_1.2fr] items-center gap-1.5 max-sm:[&>a]:px-1 sm:flex sm:w-auto sm:flex-wrap"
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
                  aria-label="SQL workbench"
                  href={href({ config, split: split.split, panel: "sql" })}
                  aria-current={showingSql ? "page" : undefined}
                >
                  <CodeIcon /> SQL
                  <span className="studio-long-name"> workbench</span>
                </Link>
              </Button>
              {!split.lance && (
                <Button asChild size="sm" variant="outline">
                  <Link
                    aria-label="Python workbench"
                    href={href({ config, split: split.split, panel: "python" })}
                  >
                    <TerminalIcon /> Python
                    <span className="studio-long-name"> workbench</span>
                  </Link>
                </Button>
              )}
            </nav>
          )}
          <div className="studio-more flex flex-wrap items-center gap-1.5 sm:ml-auto">
            {manifest.card && (
              <Button
                asChild
                variant={panel === "card" ? "secondary" : "ghost"}
                size="sm"
              >
                <Link
                  href={href({ config, split: split?.split, panel: "card" })}
                  aria-current={panel === "card" ? "page" : undefined}
                >
                  <BookIcon /> Dataset card
                </Link>
              </Button>
            )}
            {manifest.imported && (
              <Button asChild variant="ghost" size="sm">
                <Link
                  href={repoHref(repo, {
                    rev,
                    path: pathHex("huggingface-source.json"),
                    kind: "Blob",
                  })}
                >
                  Import provenance
                </Link>
              </Button>
            )}
            {manifest.definition === "manifest" ? (
              <Button asChild variant="ghost" size="sm">
                <Link
                  href={repoHref(repo, {
                    rev,
                    path: MANIFEST_HEX,
                    kind: "Blob",
                  })}
                >
                  Manifest
                </Link>
              </Button>
            ) : (
              <span className="text-xs text-muted-foreground">
                {manifest.definition === "readme"
                  ? "From README"
                  : "Detected from files"}
              </span>
            )}
            {split?.viewer && !split.lance && (
              <UseDatasetWith
                hub={repo.huggingface_endpoint}
                sharded={split.sharded}
                readme={manifest.definition === "readme"}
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
          {split.viewer && split.lance && (
            <LanceTools
              key={key + branch}
              view={{ account, repo, rev, config, split: split.split }}
              table={split.lance}
              parentRows={
                indexState.state.data?.state === "ready" &&
                indexState.state.data.commit === rev
                  ? indexState.state.data.rows
                  : undefined
              }
              branch={branch}
              csrf={csrf}
            />
          )}
          {panel !== "python" && split.viewer && (
            <Lineage
              key={"lineage:" + key}
              repo={repo}
              refs={refs}
              branch={branch}
              manifest={manifest}
              split={split}
            />
          )}
          {panel === "card" && manifest.card ? (
            <DatasetCard
              repo={repo}
              rev={rev}
              path={manifest.card}
              theme={theme}
              codeThemes={codeThemes}
            />
          ) : panel === "python" ? (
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
            <SplitSql
              key={key + params.toString()}
              view={{ repo, rev, config, split: split.split, account }}
              files={files}
              sharded={split.sharded}
              lance={!!split.lance}
              viewer={split.viewer}
              params={params}
              csrf={csrf}
              historyId={key}
            />
          ) : showingProfile ? (
            <SplitProfile
              definition={manifest.definition}
              files={split.files}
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
              indexState={indexState}
              edit={
                branch &&
                repo.access === "write" &&
                !repo.archived &&
                split.files.length === 1 &&
                /\.(jsonl|ndjson)$/i.test(split.files[0])
                  ? { branch, path_hex: files[0] }
                  : undefined
              }
              key={key + params.toString()}
              params={params}
              account={account}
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
  resolveSplit,
  theme,
  codeThemes,
  account,
  repo,
  refs,
  revision,
  rev,
  url,
  csrf,
}: {
  repo: Repository;
  refs: Refs;
  theme: "light" | "dark";
  codeThemes: CodeThemes;
  account: string | null;
  resolveSplit: (url: URL, config: string, split: string) => void;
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
  const creationBranch =
    !refs.head &&
    !refs.refs.length &&
    !commit &&
    (!revision ||
      revision === refs.unborn_head ||
      revision === refs.unborn_head?.slice(11))
      ? refs.unborn_head
      : branch;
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
  useLayoutEffect(() => {
    if (
      !browsing &&
      selectedConfig &&
      selectedSplit &&
      (!params.has("config") || !params.has("split"))
    )
      resolveSplit(url, selectedConfig, selectedSplit);
  }, [browsing, params, resolveSplit, selectedConfig, selectedSplit, url]);
  const [expanded, setExpanded] = useState(false);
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
          "criteria",
          "sort",
          "desc",
          "columns",
          "search",
          "row",
          "offset",
          "sql",
          "chart",
          "x",
          "y",
          "group",
          "aggregate",
          "engine",
          "scan",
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
      {commit && (browsing ? file : selectedConfig && selectedSplit) && (
        <ReportIssue
          commit={commit}
          file={browsing ? file : undefined}
          config={browsing ? undefined : selectedConfig}
          split={browsing ? undefined : selectedSplit}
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
      className={
        compactPython
          ? "min-w-0 space-y-1.5"
          : "min-w-0 space-y-2.5 max-sm:space-y-1.5"
      }
      data-compact={
        !expanded &&
        !browsing &&
        !compactPython &&
        !!manifest.data &&
        !!selectedSplit
          ? "studio"
          : undefined
      }
      aria-label="Data Studio"
    >
      {!compactPython && (
        <header className="flex flex-wrap items-center justify-between gap-2 border-b py-2">
          <div className="flex flex-wrap items-center gap-3 max-sm:w-full max-sm:justify-between">
            <h1 className="text-lg font-semibold tracking-tight">
              Data Studio
            </h1>
            {!browsing && manifest.data && (
              <Button
                variant="outline"
                size="sm"
                className="sm:hidden"
                aria-expanded={expanded}
                onClick={() => setExpanded((v) => !v)}
              >
                Dataset controls{" "}
                <ChevronDownIcon
                  className={expanded ? "rotate-180" : undefined}
                />
              </Button>
            )}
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
          {account &&
            repo.access === "write" &&
            !repo.archived &&
            creationBranch &&
            (!commit || manifest.data === null) && (
              <PublishDataset
                key={creationBranch + commit}
                repo={repo}
                branch={creationBranch}
                rev={commit}
              />
            )}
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
              account={account}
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
                    theme={theme}
                    codeThemes={codeThemes}
                    account={account}
                    repo={repo}
                    rev={commit}
                    manifest={data}
                    params={params}
                    href={href}
                    csrf={csrf}
                    branch={branch}
                    refs={refs}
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
