import {
  useContext,
  useId,
  useMemo,
  useRef,
  useState,
  useEffect,
  type ComponentProps,
} from "react";
import {
  PlayIcon,
  PlusIcon,
  StopIcon,
  XIcon,
  GitCommitIcon,
  LinkIcon,
} from "@primer/octicons-react";
import { CopyButton } from "@/features/packages/copy-button";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Link } from "@/components/navigation/link";
import { endpoint, useRequest, encodePath, type Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
import { RequestIdentity, useRequestLifetime } from "@/lib/request-lifetime";
import type { IcebergBrowserView } from "@/lib/contracts";
import { useFileCommands } from "./files/commands";
import { SqlEditor, type SqlEditorHandle } from "./files/previews/data/editor";
import {
  defaultDataQuery,
  type QueryRelation,
} from "./files/previews/data/query";
import { QueryResults, Schema } from "./files/previews/data/workbench";
import { topLevelColumns, type TableRows } from "./table-rows";
import { QueryHistory } from "./table-history";
import { runQuery, type Execution, type Input as Source } from "./table-query";

type Props = ComponentProps<typeof TableRows>;
type Draft = { name: string; sql: string };
type Tab = Draft & {
  id: number;
  result?: Execution;
  error?: string;
  notice?: string;
};
const fresh = (id: number): Tab => ({
  id,
  name: `Query ${id}`,
  sql: defaultDataQuery(),
});

function savedQueries(key: string): Draft[] {
  const value: unknown = JSON.parse(localStorage.getItem(key) ?? "[]");
  if (
    !Array.isArray(value) ||
    !value.every(
      (d) => typeof d?.name === "string" && typeof d.sql === "string",
    )
  )
    throw new Error("Invalid saved SQL");
  return value;
}

function relation(name: string, columns: Props["schema"]): QueryRelation {
  return {
    name,
    type: "table",
    fields: columns.map(({ name, type, required }) => ({
      name,
      type,
      nullable: !required,
    })),
  };
}

function size(bytes: number) {
  return bytes < 1024
    ? `${bytes} B`
    : bytes < 1048576
      ? `${(bytes / 1024).toFixed(1)} KiB`
      : `${(bytes / 1048576).toFixed(2)} MiB`;
}

function Profile({ sql, bound }: Pick<Execution, "sql" | "bound">) {
  return (
    <details className="border-b px-3 py-2 text-xs">
      <summary className="cursor-pointer font-medium">
        Query profile ·{" "}
        {size(bound.reduce((sum, input) => sum + input.scan.read_bytes, 0))}{" "}
        read from data and delete files
      </summary>
      <pre className="my-2 whitespace-pre-wrap break-all rounded-md bg-muted p-2">
        {sql}
      </pre>
      {bound.map(({ alias, uuid, schema, snapshot, scan }) => (
        <div key={alias} className="mb-2 space-y-2">
          <p className="break-all font-mono">
            {alias} · {uuid} · schema {schema} · snapshot {snapshot ?? "none"}
          </p>
          <dl className="grid grid-cols-2 gap-3 sm:grid-cols-4">
            {[
              ["Files selected", `${scan.selected_files} of ${scan.files}`],
              ["Row groups", `${scan.selected_groups} of ${scan.groups}`],
              ["Physical rows", scan.selected_rows.toLocaleString()],
              [
                "Data reads",
                `${size(scan.read_bytes)} · ${scan.reads} requests`,
              ],
              ["Manifests", `${scan.selected_manifests} of ${scan.manifests}`],
              ["Manifest bytes", size(scan.manifest_bytes)],
              ["Remote tasks", scan.remote_tasks],
              ["Exchange", size(scan.exchange_bytes)],
            ].map(([label, value]) => (
              <div key={label}>
                <dt className="text-muted-foreground">{label}</dt>
                <dd className="font-mono">{value}</dd>
              </div>
            ))}
          </dl>
        </div>
      ))}
    </details>
  );
}

function CommitSql({
  repo,
  branch,
  commit,
  tab,
}: {
  repo: Repository;
  branch: string;
  commit: string;
  tab: Draft;
}) {
  const commands = useFileCommands();
  const capture = useRequestLifetime({ route: true });
  const [saved, setSaved] = useState<{
    commit: string;
    sql: string;
    file: string;
  }>();
  const file = `queries/${tab.name.trim().replace(/\.sql$/i, "")}.sql`;
  if (saved && saved.sql === tab.sql && saved.file === file)
    return (
      <Link
        className="underline"
        href={repoHref(repo, { view: "commit", rev: saved.commit })}
      >
        Committed {saved.commit.slice(0, 8)}
      </Link>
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
            "POST",
            {
              branch,
              expected_head: commit,
              path_hex: encodePath(file),
              content: tab.sql,
              message: `Add ${file}`,
            },
            lifetime.current,
          );
          if (result && lifetime.current())
            setSaved({ commit: result.commit, sql: tab.sql, file });
        }}
      >
        Commit new SQL file
      </Button>
      <code className="break-all">{file}</code>
      {commands.error && <span role="alert">{commands.error}</span>}
    </div>
  );
}

export default function ServerSQL(props: Props) {
  const {
    repo,
    commit,
    namespace,
    table,
    snapshot,
    reference,
    schema,
    current,
    csrf,
  } = props;
  const [other, setOther] = useState(props.other ?? "");
  const parts = other.split(".");
  const secondName = parts.pop();
  const second = useRequest<IcebergBrowserView>(
    other
      ? endpoint(repo, "tables", {
          rev: commit,
          namespace: parts.join("."),
          table: secondName,
        })
      : null,
    repo.id,
  );
  const joined =
    second.data?.commit === commit &&
    second.data.can_compute &&
    second.data.table?.name === other
      ? second.data.table
      : null;
  const ready = !other || !!joined;
  const pin = repoHref(repo, {
    view: "tables",
    rev: commit,
    namespace,
    table,
    snapshot,
    other,
  });
  const relations = useMemo(
    () => [
      relation("data", schema),
      ...(joined ? [relation("other", topLevelColumns(joined.schema))] : []),
    ],
    [schema, joined],
  );
  const [selected, setSelected] = useState("data");
  const account = useContext(RequestIdentity);
  const key = JSON.stringify([
    "crab:table-sql",
    account,
    repo.id,
    namespace,
    table,
  ]);
  const [saved, setSaved] = useState<Draft[] | null>(() => {
    try {
      return savedQueries(key);
    } catch {
      return null;
    }
  });
  const [tabs, setTabs] = useState<Tab[]>(() => [fresh(1)]);
  const [active, setActive] = useState(1);
  const next = useRef(2);
  const tab = tabs.find((t) => t.id === active)!;
  const [view, setView] = useState<"table" | "chart">("table");
  const [submitted, setSubmitted] = useState<string>();
  const [submitting, setSubmitting] = useState(false);
  const [running, setRunning] = useState<number>();
  const controller = useRef<AbortController | null>(null);
  const editor = useRef<SqlEditorHandle>(null);
  const help = useId();
  const capture = useRequestLifetime({ scope: pin });
  useEffect(() => () => controller.current?.abort(), []);
  function change(values: Partial<Tab>) {
    setTabs((items) =>
      items.map((t) => (t.id === active ? { ...t, ...values } : t)),
    );
  }
  function add(draft?: Draft) {
    const added = { ...fresh(next.current++), ...draft };
    setTabs((items) => [...items, added]);
    setActive(added.id);
    setView("table");
  }
  function bind(name: string) {
    setOther(name);
    setSelected("data");
    setTabs((items) => items.map(({ id, sql, name }) => ({ id, sql, name })));
  }
  function save(remove = false) {
    const name = tab.name.trim();
    try {
      const drafts = savedQueries(key).filter((item) => item.name !== name);
      if (!remove) drafts.unshift({ name, sql: tab.sql });
      localStorage.setItem(key, JSON.stringify(drafts));
      setSaved(drafts);
      change({
        notice: remove ? "Removed saved SQL." : "Saved in this browser.",
        error: undefined,
      });
    } catch {
      change({
        error: "Could not save SQL. Check browser storage or copy the query.",
      });
    }
  }
  function stop() {
    controller.current?.abort();
    controller.current = null;
    setRunning(undefined);
    change({ notice: "Query cancelled." });
  }
  async function execute(background = false) {
    if (!ready || controller.current || !tab.sql.trim()) return;
    const request = new AbortController();
    controller.current = request;
    const lifetime = capture(() => !request.signal.aborted);
    const inputs: Source[] = [
      {
        alias: "data",
        namespace: namespace.split("."),
        table,
        snapshot: snapshot ?? null,
        current,
      },
    ];
    if (joined && secondName)
      inputs.push({
        alias: "other",
        namespace: parts,
        table: secondName,
        snapshot: null,
        current: joined.current_snapshot,
      });
    setSubmitting(background);
    setRunning(active);
    setView("table");
    change({ result: undefined, error: undefined, notice: undefined });
    try {
      const result = await runQuery(
        repo,
        csrf,
        commit,
        inputs,
        tab.sql,
        request.signal,
        lifetime,
        background,
      );
      if (!lifetime.current()) return;
      if (result.id) {
        setSubmitted(result.id);
        change({
          notice: "Submitted. Check query history for the background result.",
        });
      } else if (result.sql !== undefined) change({ result });
    } catch (reason) {
      if (lifetime.current())
        change({
          error:
            reason instanceof Error
              ? reason.message
              : "Could not reach the SQL server. Retry the query.",
        });
    } finally {
      if (controller.current === request) {
        controller.current = null;
        setRunning(undefined);
      }
    }
  }
  const existing = saved?.find((d) => d.name === tab.name.trim());
  const busy = running === active;
  return (
    <section
      aria-label="SQL workbench"
      className="data-workbench overflow-hidden rounded-md border"
    >
      <header className="space-y-2 border-b p-3 text-xs">
        <div className="flex flex-wrap items-center gap-3">
          <h2 className="mr-auto text-sm font-semibold">SQL workbench</h2>
          <span>Crab SQL · DataFusion</span>
          <Link
            className="inline-flex items-center gap-1 font-mono hover:underline"
            href={repoHref(repo, { view: "commit", rev: commit })}
            title={commit}
          >
            <GitCommitIcon />
            {commit.slice(0, 10)}
          </Link>
          {ready && (
            <>
              <a
                href={pin}
                className="inline-flex items-center gap-1 underline"
                title="Open or copy this pinned revision"
              >
                <LinkIcon />
                Pinned revision
              </a>
              <CopyButton
                size="icon-xs"
                label="Copy pinned revision"
                value={new URL(pin, window.location.href).href}
              />
            </>
          )}
        </div>
        <p className="break-all">
          <code>data</code> = {namespace}.{table} ·{" "}
          {snapshot ? "Historical snapshot" : "Current snapshot"}{" "}
          <code>{snapshot ?? current ?? "none"}</code>
        </p>
        {other ? (
          <div className="flex flex-wrap items-center gap-2">
            <span className="break-all">
              <code>other</code> = {other}{" "}
              {joined && <>· Snapshot {joined.current_snapshot ?? "none"}</>}
            </span>
            <Button
              size="xs"
              variant="outline"
              disabled={!!running}
              onClick={() => bind("")}
            >
              Remove input
            </Button>
            {!joined &&
              (second.loading ? (
                <span role="status">Checking table…</span>
              ) : (
                <span role="alert">
                  {second.error ?? "Table unavailable at this commit."}
                </span>
              ))}
          </div>
        ) : (
          <details>
            <summary className="cursor-pointer text-muted-foreground">
              Add a second table at this commit
            </summary>
            <form
              className="mt-2 flex flex-wrap items-center gap-2"
              onSubmit={(event) => {
                event.preventDefault();
                bind(
                  String(new FormData(event.currentTarget).get("input")).trim(),
                );
              }}
            >
              <Input
                className="max-w-xs"
                aria-label="Second table"
                required
                name="input"
                pattern="[a-z0-9_]+(\.[a-z0-9_]+)+"
                placeholder="namespace.table"
              />
              <Button
                type="submit"
                size="sm"
                variant="outline"
                disabled={!!running}
              >
                Add as other
              </Button>
            </form>
          </details>
        )}
      </header>
      <div className="data-workbench-editor">
        <div
          className="mb-2 flex flex-wrap items-center gap-1"
          role="group"
          aria-label="Query tabs"
        >
          {tabs.map((item) => (
            <div className="flex max-w-full items-center" key={item.id}>
              <Button
                size="sm"
                variant={active === item.id ? "outline" : "ghost"}
                aria-pressed={active === item.id}
                onClick={() => {
                  setActive(item.id);
                  setView("table");
                }}
              >
                <span className="max-w-36 truncate">
                  {item.name || "Untitled"}
                  {running === item.id ? " …" : ""}
                </span>
              </Button>
              {tabs.length > 1 && (
                <Button
                  size="icon-xs"
                  variant="ghost"
                  aria-label={`Close ${item.name}`}
                  disabled={running === item.id}
                  onClick={() => {
                    const rest = tabs.filter((t) => t !== item);
                    setTabs(rest);
                    if (active === item.id) setActive(rest[0].id);
                  }}
                >
                  <XIcon />
                </Button>
              )}
            </div>
          ))}
          <Button
            size="icon-sm"
            variant="ghost"
            aria-label="New query"
            disabled={tabs.length >= 8}
            onClick={() => add()}
          >
            <PlusIcon />
          </Button>
          <select
            className="ml-auto h-7 max-w-full rounded-md border bg-background px-2 text-xs"
            aria-label="Saved SQL"
            value=""
            disabled={!saved?.length || tabs.length >= 8}
            onChange={(e) => add(saved?.[Number(e.target.value)])}
          >
            <option value="" disabled>
              Saved SQL ({saved?.length ?? 0})
            </option>
            {saved?.map((d, i) => (
              <option value={i} key={d.name}>
                {d.name}
              </option>
            ))}
          </select>
        </div>
        <SqlEditor
          key={active}
          ref={editor}
          format="iceberg"
          describedBy={help}
          relations={relations}
          defaultRelation={selected}
          value={tab.sql}
          onChange={(sql) => change({ sql, notice: undefined })}
          onRun={() => void execute()}
        />
        <div className="data-query-actions flex-wrap">
          <div className="data-query-presets">
            <Button
              size="xs"
              variant="ghost"
              onClick={() => change({ sql: defaultDataQuery(selected) })}
            >
              Sample rows
            </Button>
            <Button
              size="xs"
              variant="ghost"
              onClick={() =>
                change({ sql: `SELECT count(*) AS rows FROM ${selected}` })
              }
            >
              Count rows
            </Button>
          </div>
          {!busy && (
            <Button
              variant="outline"
              title="Run after leaving this page. Results up to 64 KiB are retained."
              disabled={!ready || !!running || !tab.sql.trim()}
              onClick={() => void execute(true)}
            >
              Run in background
            </Button>
          )}
          {busy ? (
            <Button variant="destructive" disabled={submitting} onClick={stop}>
              <StopIcon />
              {submitting ? "Submitting…" : "Stop query"}
            </Button>
          ) : (
            <Button
              disabled={!ready || !!running || !tab.sql.trim()}
              onClick={() => void execute()}
            >
              <PlayIcon />
              Run on server
            </Button>
          )}
        </div>
        <div className="mt-2 flex flex-wrap items-center gap-2 text-xs">
          <Input
            aria-label="Query name"
            className="h-7 w-40 bg-background"
            value={tab.name}
            maxLength={100}
            onChange={(e) =>
              change({ name: e.target.value, notice: undefined })
            }
          />
          <Button
            size="xs"
            variant="outline"
            disabled={!tab.name.trim() || !tab.sql.trim()}
            onClick={() => save()}
          >
            {existing ? "Update saved SQL" : "Save SQL"}
          </Button>
          {existing && (
            <Button variant="ghost" size="xs" onClick={() => save(true)}>
              Forget saved SQL
            </Button>
          )}
          {reference.startsWith("refs/heads/") &&
            repo.access === "write" &&
            !repo.archived && (
              <CommitSql
                key={active}
                repo={repo}
                branch={reference}
                commit={commit}
                tab={{ name: tab.name, sql: tab.sql }}
              />
            )}
        </div>
        <p id={help} className="mt-2 text-xs text-muted-foreground">
          Read-only SELECT · Ctrl+Space completes · ⌘/Ctrl+Enter runs · Saved
          SQL stays in this browser.
        </p>
      </div>
      <QueryHistory repo={repo} submitted={submitted} />
      {tab.error && (
        <div className="data-query-error" role="alert">
          {tab.error}
        </div>
      )}
      {tab.notice && (
        <div className="data-query-notice" role="status">
          {tab.notice}
        </div>
      )}
      {tab.result && <Profile sql={tab.result.sql} bound={tab.result.bound} />}
      <div className="data-workbench-body">
        <Schema
          relations={relations}
          selected={selected}
          onSelect={setSelected}
          onInsert={(field) => editor.current?.insertIdentifier(field)}
        />
        <QueryResults
          data={tab.result?.data}
          shortName={tab.name}
          view={view}
          setView={setView}
          stats={
            <span className="data-query-stats" role="status">
              {busy
                ? "Running on server…"
                : tab.result
                  ? `${tab.result.data.rows.length.toLocaleString()} ${tab.result.data.rows.length === 1 ? "row" : "rows"} · ${tab.result.elapsed.toFixed(0)} ms${tab.result.sql !== tab.sql ? " · SQL edited" : ""}`
                  : "Ready"}
            </span>
          }
        />
      </div>
    </section>
  );
}
