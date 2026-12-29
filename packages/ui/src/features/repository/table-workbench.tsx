import {
  useContext,
  useId,
  useMemo,
  useRef,
  useLayoutEffect,
  useState,
  useEffect,
} from "react";
import {
  ChevronDownIcon,
  Maximize2Icon,
  Minimize2Icon,
  CopyPlusIcon,
  TextSelectIcon,
  Columns3Icon,
  SaveIcon,
  SquareTerminalIcon,
} from "lucide-react";
import {
  PlayIcon,
  PlusIcon,
  StopIcon,
  XIcon,
  GitCommitIcon,
  LinkIcon,
} from "@primer/octicons-react";
import { Button } from "@/components/ui/button";
import { Disclosure } from "@/components/ui/collapsible";
import {
  DropdownMenu,
  DropdownMenuTrigger,
  DropdownMenuContent,
  DropdownMenuItem,
} from "@/components/ui/dropdown-menu";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { CopyButton } from "@/features/packages/copy-button";
import { useMediaQuery } from "@/lib/media-query";
import { cn } from "@/lib/utils";
import { Link } from "@/components/navigation/link";
import { repoHref } from "@/lib/repository-route";
import { RequestIdentity, useRequestLifetime } from "@/lib/request-lifetime";
import { useTableCatalog } from "./table-read";

import { SqlEditor, type SqlEditorHandle } from "./files/previews/data/editor";
import {
  defaultDataQuery,
  type QueryRelation,
} from "./files/previews/data/query";
import { QueryResults, useSqlResultView } from "./files/previews/data/results";
import { Schema } from "./files/previews/data/workbench";
import { dataInput, topLevelColumns, type TableSource } from "./table-rows";
import { Checkbox } from "@/components/ui/checkbox";
import { ColumnLineage } from "./table-lineage";
import { CommitFile, TeamLibrary } from "./table-library";
import { QueryHistory } from "./table-history";
import { QueryPlan } from "./table-plan";
import {
  explainQuery,
  runQuery,
  type Execution,
  type Input as Source,
} from "./table-query";

type Props = TableSource & {
  reference: string;
  other?: string;
  recovery?: string;
  shared?: string;
  projection?: string[];
  schema: ReturnType<typeof topLevelColumns>;
};
type Draft = { name: string; sql: string };
type Tab = Draft & {
  id: number;
  result?: Execution;
  error?: string;
  notice?: string;
};
const fresh = (id: number, projection?: string[]): Tab => ({
  id,
  name: `Query ${id}`,
  sql: defaultDataQuery("data", projection),
});

function restoreTabs(key: string) {
  try {
    const record = JSON.parse(sessionStorage.getItem(key) ?? "null");
    if (
      !Array.isArray(record?.tabs) ||
      record.tabs.length < 1 ||
      record.tabs.length > 8 ||
      typeof record.other !== "string" ||
      (record.other && !/^[a-z0-9_]+(?:\.[a-z0-9_]+)+$/.test(record.other)) ||
      !Number.isSafeInteger(record.active) ||
      record.active < 0 ||
      record.active >= record.tabs.length
    )
      return;
    const tabs: Tab[] = [];
    for (const item of record.tabs) {
      if (typeof item?.name !== "string" || typeof item.sql !== "string")
        return;
      tabs.push({ id: tabs.length + 1, name: item.name, sql: item.sql });
    }
    return {
      tabs,
      active: tabs[record.active].id,
      other: record.other as string,
    };
  } catch {
    return;
  }
}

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
    <Disclosure
      className="border-b px-3 py-2 text-xs"
      summaryClassName="font-medium"
      summary={
        <span>
          Query profile ·{" "}
          {size(bound.reduce((sum, input) => sum + input.scan.read_bytes, 0))}{" "}
          read from data and delete files
        </span>
      }
    >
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
    </Disclosure>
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
  const account = useContext(RequestIdentity);
  // A pinned link, recovery or new projection must never inherit another
  // input binding. Restoring a session never submits its statements.
  const sessionKey = JSON.stringify([
    "crab:table-tabs",
    account,
    repo.id,
    commit,
    namespace,
    table,
    snapshot,
    props.other,
    props.shared,
    props.recovery,
  ]);
  const [restored] = useState(() =>
    account && !props.shared && !props.recovery && !props.projection
      ? restoreTabs(sessionKey)
      : undefined,
  );
  const [remember, setRemember] = useState(!!restored);
  const [storageIssue, setStorageIssue] = useState(false);
  const [large, setLarge] = useState(false);
  const [other, setOther] = useState(restored?.other ?? props.other ?? "");
  const parts = other.split(".");
  const secondName = parts.pop();
  const second = useTableCatalog(
    repo,
    other
      ? {
          rev: commit,
          namespace: parts.join("."),
          table: secondName,
        }
      : null,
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
    panel: "sql",
  });
  const relations = useMemo(
    () => [
      relation("data", schema),
      ...(joined ? [relation("other", topLevelColumns(joined.schema))] : []),
    ],
    [schema, joined],
  );
  const [selected, setSelected] = useState("data");
  const wide = useMediaQuery("(min-width: 1024px)");
  const [showSchema, setShowSchema] = useState<boolean>();
  const expanded = showSchema ?? wide;
  const schemaId = useId();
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
  const [opened, setOpened] = useState(props.projection);
  const [tabs, setTabs] = useState<Tab[]>(
    () => restored?.tabs ?? [fresh(1, opened)],
  );
  const [active, setActive] = useState(restored?.active ?? 1);
  const [next, setNext] = useState(tabs.length + 1);
  useLayoutEffect(() => {
    if (!remember) return;
    try {
      sessionStorage.setItem(
        sessionKey,
        JSON.stringify({
          active: tabs.findIndex((t) => t.id === active),
          other,
          tabs: tabs.map(({ name, sql }) => ({ name, sql })),
        }),
      );
      setStorageIssue(false);
    } catch {
      setStorageIssue(true);
    }
  }, [tabs, active, other, remember, sessionKey]);
  const tab = tabs.find((t) => t.id === active)!;
  const [view, setView] = useSqlResultView();
  const recoveryKey = JSON.stringify([
    "crab:statement-recovery",
    account,
    repo.id,
  ]);
  const [recover, setRecover] = useState(() => {
    try {
      return localStorage.getItem(recoveryKey) !== "off";
    } catch {
      return false;
    }
  });
  const [revision, setRevision] = useState(0);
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
  function add(draft?: Draft, projection?: string[]) {
    const added = { ...fresh(next, projection), ...draft };
    setNext(next + 1);
    setTabs((items) => [...items, added]);
    setActive(added.id);
  }
  // Overview can send another selection while an edited or running tab is
  // mounted. Consume each selection once and never replace an existing draft.
  if (props.projection !== opened) {
    setOpened(props.projection);
    if (tabs.length === 8)
      change({
        error:
          "Close a query tab, then open the selected columns from Overview again.",
      });
    else add(undefined, props.projection);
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
    setRevision((n) => n + 1);
    change({ notice: "Query cancelled." });
  }
  const inputs: Source[] = [dataInput(props)];
  if (joined && secondName)
    inputs.push({
      alias: "other",
      namespace: parts,
      table: secondName,
      snapshot: null,
      current: joined.current_snapshot,
    });
  function reopen(draft: Draft) {
    add(draft);
    requestAnimationFrame(() => editor.current?.focus());
  }
  async function execute(background = false, sql = tab.sql) {
    if (!ready || controller.current || !sql.trim()) return;
    const request = new AbortController();
    controller.current = request;
    const lifetime = capture(() => !request.signal.aborted);
    setSubmitting(background);
    setRunning(active);
    change({ result: undefined, error: undefined, notice: undefined });
    try {
      const result = await runQuery(
        repo,
        csrf,
        commit,
        inputs,
        sql,
        request.signal,
        lifetime,
        background,
        recover,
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
      if (lifetime.current()) setRevision((n) => n + 1);
      if (controller.current === request) {
        controller.current = null;
        setRunning(undefined);
      }
    }
  }
  function runSelection() {
    const sql = editor.current?.selection().trim();
    if (!sql) {
      change({ notice: "Select SQL in the editor first." });
      editor.current?.focus();
      return;
    }
    void execute(false, sql);
  }
  const existing = saved?.find((d) => d.name === tab.name.trim());
  const busy = running === active;
  return (
    <section
      aria-label="SQL workbench"
      className="data-workbench overflow-hidden rounded-lg border"
    >
      <header className="flex flex-col gap-2 border-b px-4 py-3 text-xs max-sm:gap-1 max-sm:p-3">
        <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
          <h3 className="m-0 flex items-center gap-2 text-sm font-semibold">
            <SquareTerminalIcon className="size-4" />
            SQL workbench
          </h3>
          <span className="mr-auto text-muted-foreground max-sm:hidden">
            DataFusion · Read-only
          </span>
          <Link
            className="inline-flex items-center gap-1 font-mono hover:underline"
            href={repoHref(repo, { view: "commit", rev: commit })}
            title={commit}
          >
            <GitCommitIcon />
            {commit.slice(0, 10)}
          </Link>
          {ready && (
            <div className="flex items-center gap-1">
              <a
                href={pin}
                className="inline-flex items-center gap-1"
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
            </div>
          )}
        </div>
        <div className="flex flex-wrap items-center gap-x-3 gap-y-1 wrap-anywhere">
          <span>
            <code className="rounded bg-secondary px-1.5 py-0.5">data</code> ={" "}
            {namespace}.{table}
          </span>
          <span className="text-muted-foreground">
            {snapshot ? "Historical snapshot" : "Current snapshot"}{" "}
            <code>{snapshot ?? current ?? "none"}</code>
          </span>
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
            <Disclosure
              className="ml-auto max-sm:w-full data-[state=open]:w-full"
              summaryClassName="w-fit py-1 font-medium hover:underline"
              summary="Add a second table at this commit"
            >
              <form
                className="mt-2 flex flex-wrap items-center gap-2"
                onSubmit={(event) => {
                  event.preventDefault();
                  bind(
                    String(
                      new FormData(event.currentTarget).get("input"),
                    ).trim(),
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
            </Disclosure>
          )}
        </div>
      </header>
      <div className="grid grid-cols-2 has-[details[open]]:grid-cols-1">
        <QueryHistory
          csrf={csrf}
          repo={repo}
          commit={commit}
          inputs={inputs}
          submitted={submitted}
          revision={revision}
          recovery={props.recovery}
          full={tabs.length >= 8 || !ready}
          onOpen={(sql) => reopen({ name: "Recovered " + next, sql })}
        />
        <TeamLibrary
          key={pin}
          repo={repo}
          commit={commit}
          csrf={csrf}
          branch={reference}
          shared={props.shared}
          inputs={inputs}
          tabs={tabs}
          ready={ready && !running}
          onOpen={reopen}
        />
      </div>
      <div className="grid grid-cols-1 border-b bg-muted lg:grid-cols-[auto_minmax(0,1fr)]">
        <div className="flex flex-wrap items-center gap-2 p-3 max-sm:gap-1 lg:col-start-2 lg:pb-0">
          <Button
            size="sm"
            variant="outline"
            aria-expanded={expanded}
            aria-controls={schemaId}
            onClick={() => setShowSchema(!expanded)}
          >
            <Columns3Icon data-icon="inline-start" />
            Schema
          </Button>
          <div
            className={cn(
              "flex min-w-0 flex-wrap items-center gap-1",
              tabs.length > 1 && "max-sm:order-last max-sm:basis-full",
            )}
            role="group"
            aria-label="Query tabs"
          >
            {tabs.map((item) => (
              <div className="flex max-w-full items-center" key={item.id}>
                <Button
                  size="sm"
                  variant={active === item.id ? "outline" : "ghost"}
                  aria-pressed={active === item.id}
                  title={item.name || "Untitled"}
                  onClick={() => setActive(item.id)}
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
          </div>
          <Button
            variant="ghost"
            size="icon-sm"
            disabled={tabs.length >= 8}
            aria-label="Duplicate query"
            title="Duplicate query"
            onClick={() =>
              add({ name: (tab.name + " copy").slice(0, 100), sql: tab.sql })
            }
          >
            <CopyPlusIcon />
          </Button>
          <Button
            variant="ghost"
            size="icon-sm"
            aria-pressed={large}
            aria-label={large ? "Compact SQL editor" : "Expand SQL editor"}
            title={large ? "Compact SQL editor" : "Expand SQL editor"}
            onClick={() => setLarge(!large)}
          >
            {large ? <Minimize2Icon /> : <Maximize2Icon />}
          </Button>
          {!!saved?.length && (
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <Button
                  variant="outline"
                  size="sm"
                  className="ml-auto"
                  disabled={tabs.length >= 8}
                >
                  Saved SQL ({saved.length}){" "}
                  <ChevronDownIcon data-icon="inline-end" />
                </Button>
              </DropdownMenuTrigger>
              <DropdownMenuContent
                align="end"
                className="max-w-[min(24rem,90vw)]"
              >
                {saved.map((d) => (
                  <DropdownMenuItem
                    key={d.name}
                    onSelect={() => add(d)}
                    className="wrap-anywhere"
                  >
                    {d.name}
                  </DropdownMenuItem>
                ))}
              </DropdownMenuContent>
            </DropdownMenu>
          )}
        </div>
        <div
          id={schemaId}
          hidden={!expanded}
          className="relative lg:col-start-1 lg:row-span-2 lg:row-start-1 lg:w-64"
        >
          <div className="max-h-52 overflow-auto lg:absolute lg:inset-0 lg:max-h-none">
            <Schema
              embedded
              relations={relations}
              selected={selected}
              onSelect={setSelected}
              onInsert={(field) => editor.current?.insertIdentifier(field)}
            />
          </div>
        </div>
        <div className="min-w-0 px-3 pb-3 lg:col-start-2 lg:pt-3">
          <div
            className={
              large ? "[&_.cm-editor]:min-h-[min(38dvh,360px)]" : undefined
            }
          >
            <SqlEditor
              key={active}
              ref={editor}
              format="iceberg"
              describedBy={help}
              relations={relations}
              defaultRelation={selected}
              value={tab.sql}
              onChange={(sql) => change({ sql, notice: undefined })}
              onRun={(selection) =>
                selection ? runSelection() : void execute()
              }
            />
          </div>
          <div className="data-query-actions flex-wrap">
            <div className="data-query-presets" data-table-tools>
              <Button
                size="xs"
                variant="ghost"
                title="Run selected SQL (Ctrl/⌘+Shift+Enter)"
                disabled={!ready || !!running}
                onClick={runSelection}
              >
                <TextSelectIcon />
                Run selection
              </Button>
              <QueryPlan
                disabled={!ready || !!running || !tab.sql.trim()}
                sql={tab.sql}
                inputs={inputs}
                load={(signal) =>
                  explainQuery(
                    repo,
                    csrf,
                    commit,
                    inputs,
                    tab.sql,
                    signal,
                    capture(() => !signal.aborted),
                  )
                }
                run={() => void execute()}
                actual={
                  tab.result?.sql === tab.sql
                    ? tab.result.bound.reduce(
                        (n, b) => n + b.scan.read_bytes,
                        0,
                      )
                    : undefined
                }
              />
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
            <div className="data-query-primary-actions flex-wrap max-sm:order-first max-sm:[&>button]:px-1.5 max-sm:[&>button]:text-xs">
              {!busy && (
                <Button
                  variant="outline"
                  title="Run after leaving this page. Page through results or download Arrow for up to 24 hours."
                  disabled={!ready || !!running || !tab.sql.trim()}
                  onClick={() => void execute(true)}
                >
                  Run in background
                </Button>
              )}
              {busy ? (
                <Button
                  variant="destructive"
                  disabled={submitting}
                  onClick={stop}
                >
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
          </div>
          <div className="mt-3 flex flex-wrap items-center gap-2 border-t pt-3 text-xs">
            <Input
              aria-label="Query name"
              placeholder="Query name"
              className="h-8 w-40 bg-background max-sm:flex-[1_1_8rem]"
              value={tab.name}
              maxLength={100}
              onChange={(e) =>
                change({ name: e.target.value, notice: undefined })
              }
            />
            <Button
              size="sm"
              variant="outline"
              disabled={!tab.name.trim() || !tab.sql.trim()}
              onClick={() => save()}
            >
              <SaveIcon data-icon="inline-start" />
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
                <CommitFile
                  inputs={inputs}
                  key={active}
                  repo={repo}
                  branch={reference}
                  commit={commit}
                  tab={{ name: tab.name, sql: tab.sql }}
                />
              )}
          </div>
          <p id={help} className="mt-2 mb-0 text-xs text-muted-foreground">
            <span className="hidden sm:inline">
              Ctrl+Space to complete · ⌘/Ctrl+Enter to run · Add Shift for
              selection ·{" "}
            </span>
            Saved queries stay in this browser.
          </p>
          {account && !props.shared && !props.recovery && (
            <>
              <Label className="mt-2 flex w-fit cursor-pointer items-center gap-2 text-xs">
                <Checkbox
                  checked={remember}
                  onCheckedChange={(v) => {
                    if (v !== true)
                      try {
                        sessionStorage.removeItem(sessionKey);
                        setStorageIssue(false);
                      } catch {
                        setStorageIssue(true);
                        return;
                      }
                    setRemember(v === true);
                  }}
                />
                Keep SQL tabs on reload in this browser tab
              </Label>
              {storageIssue ? (
                <p role="alert" className="text-xs text-destructive">
                  Could not update this tab’s saved SQL. Review browser storage.
                </p>
              ) : restored && remember ? (
                <p role="status" className="mt-1 text-xs text-muted-foreground">
                  Drafts restored. Review SQL before running.
                </p>
              ) : null}
            </>
          )}
          <Label className="mt-2 flex w-fit cursor-pointer items-center gap-2 text-xs">
            <Checkbox
              checked={recover}
              disabled={!!running}
              onCheckedChange={(v) => {
                setRecover(v === true);
                try {
                  localStorage.setItem(recoveryKey, v === true ? "on" : "off");
                } catch {
                  change({
                    error:
                      "Recovery preference applies to this page only. Browser storage is unavailable.",
                  });
                }
              }}
            />{" "}
            Keep SQL in my private server history
          </Label>
          <p className="mt-1 text-xs text-muted-foreground">
            {recover
              ? "Includes literal values until this run leaves history."
              : "New runs keep receipts without recoverable SQL."}
          </p>
        </div>
      </div>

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
      {tab.result && tab.result.sql !== tab.sql && (
        <div className="flex flex-wrap items-center justify-between gap-2 border-y bg-muted px-3 py-2 text-xs">
          <span>Results show a different statement.</span>
          <Button
            size="xs"
            variant="outline"
            disabled={!!running || tabs.length >= 8}
            onClick={() => add({ name: "Executed SQL", sql: tab.result!.sql })}
          >
            Open executed SQL
          </Button>
        </div>
      )}
      {tab.result && <Profile sql={tab.result.sql} bound={tab.result.bound} />}
      {tab.result?.lineage && (
        <ColumnLineage
          repo={repo}
          commit={commit}
          key={tab.result.elapsed}
          columns={tab.result.data.columns}
          lineage={tab.result.lineage}
          sources={inputs}
          bound={tab.result.bound}
        />
      )}
      {tab.result ? (
        <QueryResults
          layoutKey={
            account
              ? JSON.stringify([
                  "crab:grid:sql",
                  account,
                  repo.id,
                  commit,
                  namespace,
                  table,
                  snapshot,
                  other,
                ])
              : undefined
          }
          tableTools
          stale={tab.result.sql !== tab.sql}
          data={tab.result.data}
          shortName={tab.name}
          view={view}
          setView={setView}
          stats={
            <span className="data-query-stats" role="status">
              {`${tab.result.data.rows.length.toLocaleString()} ${tab.result.data.rows.length === 1 ? "row" : "rows"} · ${tab.result.elapsed.toFixed(0)} ms${tab.result.sql !== tab.sql ? " · SQL edited" : ""}`}
            </span>
          }
        />
      ) : (
        <div
          className="grid min-h-24 place-items-center p-4 text-center text-sm text-muted-foreground"
          role="status"
        >
          {busy
            ? submitting
              ? "Submitting query…"
              : "Running on server…"
            : "Run a query on the server to see results here."}
        </div>
      )}
    </section>
  );
}
