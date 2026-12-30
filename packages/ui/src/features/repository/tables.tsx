import {
  ChevronRightIcon,
  DatabaseIcon,
  FolderIcon,
  PanelLeftIcon,
  GitCommitHorizontalIcon,
  SearchIcon,
  Table2Icon,
} from "lucide-react";
import { useContext, useRef, useState, type ReactNode } from "react";
import { Button } from "@/components/ui/button";
import { FieldSelect } from "@/components/ui/field-select";
import {
  InputGroup,
  InputGroupAddon,
  InputGroupInput,
} from "@/components/ui/input-group";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { navigate, type Refs, type Repository } from "@/lib/api";
import type { IcebergBrowserView } from "@/lib/contracts";
import { short } from "@/lib/format";
import { repoHref, revisionAddress } from "@/lib/repository-route";
import { TableRecovery } from "./table-write";
import { TableActions } from "./table-actions";
import { TableConnection } from "./table-connection";
import { useTableCatalog } from "./table-read";
import { TableMonitors } from "./table-monitors";
import { useBrowserPreference } from "@/lib/browser-preference";
import { useMediaQuery } from "@/lib/media-query";
import { RequestIdentity } from "@/lib/request-lifetime";
import { TableFinder } from "./table-finder";
import { ComputeAccess } from "./table-compute";
import { TableDetails } from "./table-details";
import { TableMaintenance } from "./tables-maintenance";
import { RevisionPicker } from "./refs/picker";

type Props = {
  repo: Repository;
  refs: Refs;
  revision?: string;
  url: URL;
  account: boolean;
  csrf: string;
};

export default function RepositoryTables({
  repo,
  refs,
  revision,
  url,
  account,
  csrf,
}: Props) {
  const namespace = url.searchParams.get("namespace") ?? undefined;
  const table = url.searchParams.get("table") ?? undefined;
  const snapshot = table
    ? (url.searchParams.get("snapshot") ?? undefined)
    : undefined;
  const cursor = table
    ? undefined
    : url.searchParams.get("cursor") || undefined;
  const params = { view: "tables", rev: revision };
  const firstPage = repoHref(repo, { ...params, namespace });
  const state = useTableCatalog(repo, {
    rev: revision,
    namespace,
    table,
    cursor,
    snapshot,
  });
  const commit = state.data?.commit;
  const identity = useContext(RequestIdentity);
  const wide = useMediaQuery("(min-width: 1280px)");
  const [layout, setLayout] = useBrowserPreference("crab:tables:explorer", [
    "open",
    "closed",
  ]);
  const [dialog, setDialog] = useState(false);
  if (dialog && wide) setDialog(false);
  const finderButton = useRef<HTMLButtonElement>(null);
  const search = useRef<HTMLInputElement>(null);
  const available = !!state.data?.connection && !!commit;
  const docked = available && wide && layout === "open";
  function find() {
    if (!wide) return setDialog(true);
    setLayout("open");
    requestAnimationFrame(() => search.current?.focus());
  }
  return (
    <section className="mx-auto w-full max-w-[96rem] min-w-0 space-y-4 px-[max(0px,1rem_-_var(--page-gutter))]">
      <header className="flex flex-wrap items-center gap-2 border-b pb-3">
        {available && wide && (
          <Button
            variant="ghost"
            size="icon-sm"
            aria-expanded={docked}
            title="Toggle table explorer"
            aria-label="Toggle table explorer"
            onClick={() => setLayout(docked ? "closed" : "open")}
          >
            <PanelLeftIcon />
          </Button>
        )}
        <nav
          aria-label="Table namespace"
          className="mr-auto flex min-w-0 flex-wrap items-center gap-2 text-sm"
        >
          <h1 className="flex items-center gap-2 text-base font-semibold">
            <DatabaseIcon className="size-4" />
            <Link
              className="text-foreground hover:underline"
              href={repoHref(repo, params)}
            >
              Tables
            </Link>
          </h1>
          {namespace?.split(".").map((level, index, levels) => {
            const path = levels.slice(0, index + 1).join(".");
            return (
              <span key={path} className="flex min-w-0 items-center gap-2">
                <ChevronRightIcon className="size-3.5 shrink-0 text-muted-foreground" />
                <Link
                  className="break-all font-medium hover:underline"
                  href={repoHref(repo, { ...params, namespace: path })}
                >
                  {level}
                </Link>
              </span>
            );
          })}
        </nav>
        {account && (
          <TableRecovery
            key={JSON.stringify(["recovery", identity, repo.id])}
            repo={repo}
            csrf={csrf}
            refresh={state.retry}
          />
        )}
        {account && (state.loading || state.data?.connection) && (
          <TableMonitors
            key={JSON.stringify(["monitors", identity, repo.id])}
            repo={repo}
          />
        )}
        <div className="flex min-w-0 items-center gap-2 max-sm:w-full sm:flex-wrap [&_.revision-picker-anchor]:shrink">
          {revision && (
            <RevisionPicker
              refs={refs}
              revision={revision}
              onSelect={(name) =>
                navigate(
                  repoHref(repo, {
                    view: "tables",
                    rev: revisionAddress(refs, name),
                  }),
                )
              }
            />
          )}
          {commit && (
            <Link
              className="flex shrink-0 items-center gap-1 font-mono text-xs text-muted-foreground hover:underline max-sm:mr-auto"
              title={commit}
              href={repoHref(repo, { view: "commit", rev: commit })}
            >
              <GitCommitHorizontalIcon className="size-4" />
              {short(commit)}
            </Link>
          )}
          {state.data?.connection && commit && (
            <Button
              ref={finderButton}
              aria-label="Find tables"
              variant="outline"
              title="Find tables"
              onClick={find}
            >
              <SearchIcon />
              <span className="max-sm:hidden">Find tables</span>
            </Button>
          )}
          {state.data?.connection && (
            <TableConnection
              key={JSON.stringify([
                state.data.connection.warehouse,
                commit,
                snapshot,
                table,
              ])}
              commit={commit}
              table={state.data.table?.name}
              snapshot={snapshot}
              connection={state.data.connection}
              origin={url.origin}
              account={account}
            />
          )}
        </div>
      </header>
      <div
        className={
          docked
            ? "grid grid-cols-[16rem_minmax(0,1fr)] items-start gap-5"
            : undefined
        }
      >
        {available && commit && state.data && (docked || (!wide && dialog)) && (
          <TableFinder
            key={JSON.stringify([identity, repo.id, commit])}
            repo={repo}
            commit={commit}
            view={state.data}
            namespace={namespace}
            cursor={cursor}
            docked={docked}
            input={search}
            trigger={finderButton}
            close={() => setDialog(false)}
          />
        )}
        <div className="min-w-0 space-y-4">
          <Result state={state} timingLabel="Iceberg tables">
            {(view) => {
              const { connection, commit, table: detail } = view;
              if (!connection)
                return (
                  <p className="rounded-md border px-4 py-6 text-sm text-muted-foreground">
                    Iceberg is unavailable for this repository.
                  </p>
                );
              const writable =
                account &&
                !cursor &&
                snapshot === undefined &&
                repo.access === "write" &&
                !repo.archived &&
                connection.reference.startsWith("refs/heads/");
              const actions = writable && commit && (
                <TableActions
                  key={JSON.stringify([
                    connection.reference,
                    commit,
                    namespace,
                    table,
                  ])}
                  repo={repo}
                  csrf={csrf}
                  reference={connection.reference}
                  expectedHead={commit}
                  refs={refs}
                  detail={detail ?? undefined}
                  namespace={namespace}
                  table={table}
                  onRefresh={state.retry}
                  onComplete={(namespace, table) => {
                    navigate(repoHref(repo, { ...params, namespace, table }));
                    state.retry();
                  }}
                />
              );
              return (
                <>
                  {detail && commit && namespace && table ? (
                    <TableDetails
                      refs={refs}
                      key={JSON.stringify([
                        identity,
                        repo.id,
                        commit,
                        namespace,
                        table,
                        snapshot,
                        url.searchParams.get("other"),
                        url.searchParams.get("recover"),
                        url.searchParams.get("shared"),
                      ])}
                      repo={repo}
                      csrf={csrf}
                      commit={commit}
                      namespace={namespace}
                      table={table}
                      snapshot={snapshot}
                      detail={detail}
                      current={detail.current_snapshot}
                      actions={actions}
                      canCompute={view.can_compute}
                      reference={connection.reference}
                      url={url}
                    />
                  ) : (
                    <>
                      <Catalog
                        key={JSON.stringify([
                          identity,
                          repo.id,
                          commit,
                          namespace,
                          cursor,
                        ])}
                        view={view}
                        actions={actions}
                        repo={repo}
                        revision={revision}
                        namespace={namespace}
                        cursor={cursor}
                      />
                      <div className="grid min-w-0 grid-cols-1 items-start gap-3 wrap-anywhere">
                        <TableMaintenance repo={repo} csrf={csrf} refs={refs} />
                        {account && repo.can_admin && (
                          <ComputeAccess repo={repo} csrf={csrf} />
                        )}
                      </div>
                    </>
                  )}
                </>
              );
            }}
          </Result>
          {state.error && (table || cursor) && (
            <Button asChild variant="outline" size="sm">
              <Link
                href={
                  snapshot !== undefined
                    ? repoHref(repo, { ...params, namespace, table })
                    : firstPage
                }
              >
                {snapshot !== undefined
                  ? "Back to current table"
                  : cursor
                    ? "Back to first page"
                    : "Back to namespace"}
              </Link>
            </Button>
          )}
        </div>
      </div>
    </section>
  );
}

function Catalog({
  actions,
  view,
  repo,
  revision,
  namespace,
  cursor,
}: {
  actions: ReactNode;
  view: IcebergBrowserView;
  repo: Repository;
  revision?: string;
  namespace?: string;
  cursor?: string;
}) {
  const [query, setQuery] = useState("");
  const [kind, setKind] = useState("");
  const { namespaces, tables, next_cursor, commit } = view;
  const page = { view: "tables", rev: revision, namespace };
  const target = { ...page, rev: cursor && commit ? commit : revision };
  const entries = [
    ...namespaces.map((name) => ({
      label: name.split(".").at(-1) ?? name,
      kind: "Namespace",
      Icon: FolderIcon,
      href: repoHref(repo, { ...target, namespace: name }),
    })),
    ...tables.map((name) => ({
      label: name,
      kind: "Table",
      Icon: Table2Icon,
      href: repoHref(repo, { ...target, table: name }),
    })),
  ];
  const term = query.trim().toLowerCase();
  const matches = entries.filter(
    (entry) => (!kind || kind === entry.kind) && entry.label.includes(term),
  );
  return (
    <section aria-label="Catalog entries" className="space-y-3 text-sm">
      <div className="rounded-lg border">
        <div className="flex flex-wrap items-center gap-2 rounded-t-lg border-b bg-muted p-3">
          <InputGroup className="sm:max-w-sm sm:flex-[1_1_15rem]">
            <InputGroupAddon>
              <SearchIcon />
            </InputGroupAddon>
            <InputGroupInput
              type="search"
              aria-label="Filter catalog entries"
              placeholder="Filter names on this page"
              value={query}
              onChange={(e) => setQuery(e.currentTarget.value)}
            />
          </InputGroup>
          {namespace && (
            <FieldSelect
              label="Object type"
              value={kind}
              onValueChange={setKind}
              options={{
                "": "All objects",
                Namespace: "Namespaces",
                Table: "Tables",
              }}
            />
          )}
          <span
            role="status"
            className="ml-auto text-xs tabular-nums text-muted-foreground"
          >
            {matches.length} of {entries.length} on this page
          </span>
          {actions}
        </div>
        {matches.length ? (
          <ul className="divide-y">
            {matches.map(({ href, label, kind, Icon }) => (
              <li key={href}>
                <Link
                  className="group flex min-w-0 items-center gap-3 px-4 py-3 text-foreground hover:bg-muted focus-visible:bg-muted"
                  href={href}
                >
                  <Icon
                    className={
                      kind === "Table"
                        ? "size-4 shrink-0 text-info"
                        : "size-4 shrink-0 text-muted-foreground"
                    }
                  />
                  <span className="min-w-0 grow wrap-anywhere font-medium group-hover:text-info">
                    {label}
                  </span>
                  <span className="text-xs text-muted-foreground">{kind}</span>
                  <ChevronRightIcon className="size-4 shrink-0 text-muted-foreground" />
                </Link>
              </li>
            ))}
          </ul>
        ) : (
          <div className="space-y-2 px-4 py-10 text-center text-muted-foreground">
            {entries.length ? (
              <>
                <p>No matching objects on this page.</p>
                <Button
                  size="sm"
                  variant="outline"
                  onClick={() => {
                    setQuery("");
                    setKind("");
                  }}
                >
                  Clear filters
                </Button>
              </>
            ) : cursor || next_cursor ? (
              "No catalog entries on this page."
            ) : namespace ? (
              "This namespace is empty."
            ) : (
              "This revision has no Iceberg namespaces."
            )}
          </div>
        )}
      </div>
      {(cursor || next_cursor) && (
        <nav
          aria-label="Catalog pages"
          className="flex flex-wrap items-center justify-end gap-2"
        >
          {commit && (
            <span className="mr-auto text-xs text-muted-foreground">
              Pinned to <code>{short(commit)}</code>
            </span>
          )}
          {cursor && (
            <Button asChild variant="ghost" size="sm">
              <Link href={repoHref(repo, page)}>Back to first page</Link>
            </Button>
          )}
          {next_cursor && (
            <Button asChild variant="outline" size="sm">
              <Link href={repoHref(repo, { ...page, cursor: next_cursor })}>
                Next page
                <ChevronRightIcon />
              </Link>
            </Button>
          )}
        </nav>
      )}
    </section>
  );
}
