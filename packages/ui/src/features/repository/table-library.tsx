import { useEffect, useRef, useState } from "react";
import {
  FolderGit2Icon,
  LayoutDashboardIcon,
  FileCodeIcon,
  PlayIcon,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Disclosure } from "@/components/ui/collapsible";
import { FieldSelect } from "@/components/ui/field-select";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Result } from "@/components/request/result";
import { Link } from "@/components/navigation/link";
import { CopyButton } from "@/features/packages/copy-button";
import {
  endpoint,
  encodePath,
  useRequest,
  type Entry,
  type Page,
  type Repository,
} from "@/lib/api";
import type { FilePreview } from "@/lib/contracts";
import { repoHref } from "@/lib/repository-route";
import { useRequestLifetime } from "@/lib/request-lifetime";
import { useFileCommands } from "./files/commands";
import { runQuery, type Input as Source } from "./table-query";
import { QueryResults } from "./files/previews/data/results";
import type { TableData } from "./files/previews/model";

type Draft = { name: string; sql: string };
type Panel = Draft & { view: "table" | "chart" };
type Props = {
  repo: Repository;
  commit: string;
  csrf: string;
  branch: string;
  shared?: string;
  inputs: Source[];
  tabs: (Draft & { id: number })[];
  ready: boolean;
  onOpen: (draft: Draft) => void;
};

function link(
  repo: Repository,
  rev: string,
  [first, second]: Source[],
  shared: string,
) {
  const href = repoHref(repo, {
    view: "tables",
    rev,
    namespace: first.namespace.join("."),
    table: first.table,
    snapshot: first.snapshot ?? undefined,
    other: second ? [...second.namespace, second.table].join(".") : undefined,
    panel: "sql",
    shared,
  });
  return new URL(href, window.location.href).href;
}

export function CommitFile({
  repo,
  branch,
  commit,
  tab,
  inputs,
  dashboard = false,
  checks,
}: {
  repo: Repository;
  branch: string;
  commit: string;
  tab: Draft;
  inputs: Source[];
  dashboard?: boolean;
  checks?: { oid?: string };
}) {
  const commands = useFileCommands();
  const capture = useRequestLifetime({ route: true });
  const [saved, setSaved] = useState<{
    commit: string;
    sql: string;
    file: string;
  }>();
  const file = checks
    ? `queries/${tab.name}.checks.json`
    : dashboard
      ? `queries/${tab.name.trim()}.dashboard.json`
      : `queries/${tab.name.trim().replace(/\.sql$/i, "")}.sql`;
  if (saved && saved.sql === tab.sql && saved.file === file)
    return (
      <div className="flex items-center gap-2">
        <Link
          className="underline"
          href={repoHref(repo, { view: "commit", rev: saved.commit })}
        >
          Committed {saved.commit.slice(0, 8)}
        </Link>
        <CopyButton
          label="Copy shared link"
          size="icon-sm"
          value={
            checks
              ? new URL(
                  repoHref(repo, {
                    view: "code",
                    kind: "Blob",
                    rev: saved.commit,
                    path: encodePath(file),
                  }),
                  window.location.href,
                ).href
              : link(repo, saved.commit, inputs, file)
          }
        />
      </div>
    );
  return (
    <div className="flex flex-wrap items-center gap-2">
      <Button
        size="xs"
        variant="outline"
        disabled={
          commands.locked ||
          !tab.sql.trim() ||
          !/^[\w .-]{1,100}$/.test(tab.name.trim())
        }
        onClick={async () => {
          const lifetime = capture();
          const result = await commands.text(
            repo,
            checks?.oid ? "PATCH" : "POST",
            {
              branch,
              expected_head: commit,
              expected_blob: checks?.oid,
              path_hex: encodePath(file),
              content: tab.sql,
              message: `${checks?.oid ? "Update" : "Add"} ${file}`,
            },
            lifetime.current,
          );
          if (result && lifetime.current())
            setSaved({ commit: result.commit, sql: tab.sql, file });
        }}
      >
        {checks
          ? checks.oid
            ? "Commit updated rules"
            : "Commit new rules"
          : dashboard
            ? "Commit dashboard"
            : "Commit new SQL file"}
      </Button>
      <code className="wrap-anywhere text-muted-foreground">{file}</code>
      {commands.error && <span role="alert">{commands.error}</span>}
    </div>
  );
}

function bindings(inputs: Source[]) {
  return inputs.map((s) => ({
    alias: s.alias,
    table: [...s.namespace, s.table].join("."),
    snapshot: s.snapshot,
  }));
}

function valid(panel: Panel) {
  return (
    typeof panel?.name === "string" &&
    panel.name.trim() &&
    panel.name.length <= 100 &&
    typeof panel.sql === "string" &&
    panel.sql.trim() &&
    new TextEncoder().encode(panel.sql).length <= 8192 &&
    (panel.view === "table" || panel.view === "chart")
  );
}

function readDashboard(text: string, inputs: Source[]): Panel[] | string {
  try {
    const file = JSON.parse(text);
    if (
      file?.version !== 1 ||
      !Array.isArray(file.panels) ||
      !file.panels.length ||
      file.panels.length > 8 ||
      !file.panels.every(valid)
    )
      return "Invalid dashboard definition.";
    const expected = bindings(inputs);
    if (
      !Array.isArray(file.inputs) ||
      file.inputs.length !== expected.length ||
      !expected.every(({ alias, table, snapshot }, i) => {
        const original = file.inputs[i];
        return (
          original?.alias === alias &&
          original.table === table &&
          original.snapshot === snapshot
        );
      })
    )
      return "This dashboard uses different tables or snapshots. Open its shared link or check the definition in Git.";
    return file.panels;
  } catch {
    return "Could not read dashboard JSON.";
  }
}

function CreateDashboard(props: Props) {
  const [name, setName] = useState("");
  const [views, setViews] = useState<Record<number, Panel["view"] | undefined>>(
    {},
  );
  const panels = props.tabs.flatMap(({ id, name, sql }) => {
    const view = views[id];
    return view ? [{ name, sql, view }] : [];
  });
  const sql =
    JSON.stringify(
      { version: 1, inputs: bindings(props.inputs), panels },
      null,
      2,
    ) + "\n";
  return (
    <div className="space-y-3 rounded-md border p-3">
      <Input
        className="max-w-sm"
        aria-label="Dashboard name"
        placeholder="Dashboard name"
        maxLength={100}
        value={name}
        onChange={(e) => setName(e.target.value)}
      />
      <p>
        Select tabs to share. SQL and input names will be visible to repository
        readers. Results stay private.
      </p>
      {props.tabs.map((t) => (
        <div key={t.id} className="flex items-center gap-2">
          <Label className="flex min-w-0 flex-1 items-center gap-2">
            <Checkbox
              checked={!!views[t.id]}
              onCheckedChange={(v) =>
                setViews({ ...views, [t.id]: v ? "table" : undefined })
              }
            />
            <span className="truncate">{t.name || "Untitled"}</span>
          </Label>
          {views[t.id] && (
            <FieldSelect
              label={"Display " + t.name}
              value={views[t.id]}
              onValueChange={(value) =>
                setViews({
                  ...views,
                  [t.id]: value === "chart" ? "chart" : "table",
                })
              }
              options={{ table: "Table", chart: "Chart" }}
            />
          )}
        </div>
      ))}
      {!panels.length ? (
        <p className="text-muted-foreground">Choose at least one query.</p>
      ) : !panels.every(valid) ? (
        <p role="alert">Each panel needs a name and SQL up to 8 KiB.</p>
      ) : (
        <CommitFile dashboard {...props} tab={{ name, sql }} />
      )}
    </div>
  );
}

const supported = /^queries\/[^/]+(?:\.sql|\.dashboard\.json)$/i;
export function TeamLibrary(props: Props) {
  const { repo, commit, branch, shared } = props;
  const [open, setOpen] = useState(!!shared);
  const [create, setCreate] = useState(false);
  const [path, setPath] = useState(
    shared && supported.test(shared) ? shared : "",
  );
  const [cursors, setCursors] = useState<string[]>([]);
  const tree = useRequest<Page<Entry>>(
    open
      ? endpoint(repo, "tree", {
          rev: commit,
          path_hex: encodePath("queries"),
          limit: "100",
          cursor: cursors.at(-1),
        })
      : null,
    repo.id,
  );
  const file = useRequest<FilePreview>(
    open && path
      ? endpoint(repo, "file-preview", {
          rev: commit,
          path_hex: encodePath(path),
        })
      : null,
    repo.id,
  );
  const write =
    branch.startsWith("refs/heads/") &&
    repo.access === "write" &&
    !repo.archived;
  const entries = tree.data?.items.filter(
    (e) =>
      e.kind === "Blob" &&
      supported.test(e.path) &&
      encodePath(e.path) === e.path_hex,
  );
  return (
    <Disclosure
      className="min-w-0 border-b px-4 py-3 text-xs max-sm:px-2"
      expanded={open}
      onOpenChange={setOpen}
      summaryClassName="font-medium"
      summary={
        <>
          <FolderGit2Icon className="size-4 text-info" /> Team library
          <span className="max-sm:hidden"> · Queries and dashboards</span>
        </>
      }
    >
      {open && (
        <div className="mt-3 space-y-3">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <p className="text-muted-foreground">
              From <code>queries/</code> at {commit.slice(0, 10)} · Review
              shared SQL before running it.
            </p>
            {write && (
              <Button
                size="sm"
                variant="outline"
                disabled={!props.ready}
                onClick={() => setCreate(!create)}
              >
                <LayoutDashboardIcon data-icon="inline-start" />
                {create ? "Close builder" : "New dashboard"}
              </Button>
            )}
          </div>
          {create && props.ready && <CreateDashboard {...props} />}
          {tree.status === 404 ? (
            <p>Commit a SQL file or dashboard to start this library.</p>
          ) : (
            <Result state={tree}>
              {(page) =>
                page.commit !== commit ? (
                  <p role="alert">
                    Library revision changed. Reload this table.
                  </p>
                ) : (
                  <>
                    <div className="flex flex-wrap items-center gap-2">
                      {entries?.map((e) => {
                        const dashboard = e.path
                          .toLowerCase()
                          .endsWith(".json");
                        const Icon = dashboard
                          ? LayoutDashboardIcon
                          : FileCodeIcon;
                        return (
                          <Button
                            className="max-w-full"
                            size="sm"
                            variant={path === e.path ? "default" : "outline"}
                            key={e.path_hex}
                            aria-pressed={path === e.path}
                            onClick={() => {
                              setPath(e.path);
                              setCreate(false);
                            }}
                          >
                            <Icon data-icon="inline-start" />
                            <span className="truncate">
                              {e.path
                                .slice(8)
                                .replace(/\.dashboard\.json$/i, "")}
                            </span>
                          </Button>
                        );
                      })}
                      {!entries?.length && (
                        <p>No SQL or dashboards on this page.</p>
                      )}
                      {cursors.length > 0 && (
                        <Button
                          size="sm"
                          variant="ghost"
                          onClick={() => setCursors(cursors.slice(0, -1))}
                        >
                          Previous files
                        </Button>
                      )}
                      {page.next && (
                        <Button
                          size="sm"
                          variant="ghost"
                          onClick={() => setCursors([...cursors, page.next!])}
                        >
                          More files
                        </Button>
                      )}
                    </div>
                  </>
                )
              }
            </Result>
          )}
          {path && !create && (
            <Result state={file}>
              {(value) => {
                if (
                  value.commit !== commit ||
                  value.preview.state !== "inline" ||
                  value.classification !== "OrdinaryGit"
                )
                  return (
                    <p role="alert">Choose a small text file at this commit.</p>
                  );
                const sql = value.preview.text;
                const panels = /\.sql$/i.test(path)
                  ? null
                  : readDashboard(sql, props.inputs);
                return (
                  <div className="space-y-3" key={path}>
                    <div className="flex flex-wrap items-center gap-2">
                      <Link
                        className="mr-auto font-mono underline wrap-anywhere"
                        href={repoHref(repo, {
                          rev: commit,
                          path: encodePath(path),
                          kind: "Blob",
                        })}
                      >
                        {path}
                      </Link>
                      <CopyButton
                        label="Copy shared link"
                        size="sm"
                        value={link(repo, commit, props.inputs, path)}
                      />
                    </div>
                    {typeof panels === "string" ? (
                      <p role="alert">{panels}</p>
                    ) : panels ? (
                      <Dashboard {...props} panels={panels} />
                    ) : (
                      <>
                        <pre className="max-h-56 overflow-auto rounded-md bg-muted p-3 whitespace-pre-wrap wrap-anywhere">
                          {sql}
                        </pre>
                        <Button
                          size="sm"
                          disabled={props.tabs.length >= 8 || !props.ready}
                          onClick={() => {
                            props.onOpen({ name: path.slice(8, -4), sql });
                            setOpen(false);
                          }}
                        >
                          Open in new tab
                        </Button>
                      </>
                    )}
                  </div>
                );
              }}
            </Result>
          )}
        </div>
      )}
    </Disclosure>
  );
}

function Dashboard({
  repo,
  commit,
  inputs,
  csrf,
  panels,
  ready,
  tabs,
  onOpen,
}: Props & { panels: Panel[] }) {
  const [results, setResults] = useState<(TableData | string)[]>([]);
  const [running, setRunning] = useState(false);
  const [cancelled, setCancelled] = useState(false);
  const controller = useRef<AbortController | null>(null);
  const capture = useRequestLifetime();
  useEffect(() => () => controller.current?.abort(), []);
  async function refresh() {
    if (controller.current) return;
    const abort = new AbortController();
    controller.current = abort;
    const lifetime = capture(() => !abort.signal.aborted);
    setResults([]);
    setCancelled(false);
    setRunning(true);
    try {
      for (const { sql } of panels) {
        try {
          const result = await runQuery(
            repo,
            csrf,
            commit,
            inputs,
            sql,
            abort.signal,
            lifetime,
            false,
          );
          if (!lifetime.current()) return;
          setResults((prev) => [...prev, result.data ?? "No result returned."]);
        } catch (e) {
          if (!lifetime.current()) return;
          setResults((prev) => [
            ...prev,
            e instanceof Error ? e.message : "Unable to run panel.",
          ]);
        }
      }
    } finally {
      controller.current = null;
      setRunning(false);
    }
  }
  return (
    <>
      <div className="flex flex-wrap items-center gap-2">
        <span className="mr-auto text-muted-foreground" role="status">
          {running
            ? `Running ${results.length + 1} of ${panels.length}…`
            : cancelled
              ? "Refresh cancelled"
              : panels.length +
                (panels.length === 1 ? " query" : " queries") +
                " · Run on server"}
        </span>
        {running ? (
          <Button
            variant="outline"
            size="sm"
            onClick={() => {
              controller.current?.abort();
              setCancelled(true);
            }}
          >
            Stop refresh
          </Button>
        ) : (
          <Button size="sm" disabled={!ready} onClick={refresh}>
            <PlayIcon data-icon="inline-start" />
            Refresh dashboard
          </Button>
        )}
      </div>
      <div className="grid min-w-0 gap-3 xl:grid-cols-2">
        {panels.map((panel, i) => (
          <section
            key={i}
            className="min-w-0 overflow-hidden rounded-md border"
            aria-label={panel.name}
          >
            <div className="flex items-center gap-2 bg-muted/50 p-3">
              <strong className="min-w-0 flex-1 truncate">{panel.name}</strong>
              <Button
                size="xs"
                variant="outline"
                disabled={tabs.length >= 8}
                onClick={() => onOpen({ name: panel.name, sql: panel.sql })}
              >
                Edit in tab
              </Button>
            </div>
            <Disclosure
              className="border-y p-3"
              summaryClassName="text-muted-foreground"
              summary="View SQL"
            >
              <pre className="mt-2 whitespace-pre-wrap wrap-anywhere">
                {panel.sql}
              </pre>
            </Disclosure>
            {results[i] && <PanelResult panel={panel} result={results[i]} />}
          </section>
        ))}
      </div>
    </>
  );
}

function PanelResult({
  panel,
  result,
}: {
  panel: Panel;
  result: TableData | string;
}) {
  const [view, setView] = useState(panel.view);
  if (typeof result === "string")
    return (
      <p className="p-3 text-destructive" role="alert">
        {result}
      </p>
    );
  return (
    <QueryResults
      tableTools
      data={result}
      view={view}
      setView={setView}
      shortName={panel.name}
      stats={<span>{result.rows.length} rows</span>}
    />
  );
}
