import {
  ChevronRightIcon,
  DatabaseIcon,
  FolderIcon,
  GitCommitHorizontalIcon,
  KeyRoundIcon,
  PlugIcon,
  SearchIcon,
  Table2Icon,
} from "lucide-react";
import { useState, type ReactNode } from "react";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import {
  InputGroup,
  InputGroupAddon,
  InputGroupInput,
} from "@/components/ui/input-group";
import { CopyButton } from "@/features/packages/copy-button";
import {
  endpoint,
  navigate,
  useRequest,
  type Refs,
  type Repository,
} from "@/lib/api";
import type { IcebergBrowserView, IcebergConnection } from "@/lib/contracts";
import { short } from "@/lib/format";
import { repoHref, revisionAddress } from "@/lib/repository-route";
import { TableActions } from "./table-actions";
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
  const state = useRequest<IcebergBrowserView>(
    endpoint(repo, "tables", {
      rev: revision,
      namespace,
      table,
      cursor,
      snapshot,
    }),
    repo.id,
  );
  const commit = state.data?.commit;
  return (
    <section className="mx-auto w-full max-w-7xl min-w-0 space-y-4 px-[max(0px,1rem_-_var(--page-gutter))]">
      <header className="flex flex-wrap items-center gap-2 border-b pb-3">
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
        <div className="flex min-w-0 items-center gap-2 max-sm:w-full [&_.revision-picker-anchor]:shrink">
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
          {state.data?.connection && (
            <Connection
              connection={state.data.connection}
              origin={url.origin}
              account={account}
            />
          )}
        </div>
      </header>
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
              snapshots={detail?.snapshots.filter(
                (item) => item.id !== detail.current_snapshot,
              )}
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
                    repo.id,
                    commit,
                    namespace,
                    table,
                    snapshot,
                    url.searchParams.get("other"),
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
                    key={JSON.stringify([commit, namespace, cursor])}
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
            <select
              aria-label="Object type"
              className="h-8 rounded-md border border-input bg-background px-2 text-sm"
              value={kind}
              onChange={(e) => setKind(e.currentTarget.value)}
            >
              <option value="">All objects</option>
              <option value="Namespace">Namespaces</option>
              <option value="Table">Tables</option>
            </select>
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

function Connection({
  connection,
  origin,
  account,
}: {
  connection: IcebergConnection;
  origin: string;
  account: boolean;
}) {
  return (
    <Dialog>
      <DialogTrigger asChild>
        <Button variant="outline">
          <PlugIcon data-icon="inline-start" />
          Connect
        </Button>
      </DialogTrigger>
      <DialogContent className="max-h-[90dvh] grid-cols-1 gap-5 overflow-auto sm:max-w-xl sm:p-6">
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2 pr-6 text-lg font-semibold">
            <PlugIcon className="size-5 text-muted-foreground" />
            Connection settings
          </DialogTitle>
          <DialogDescription className="m-0">
            Use the Iceberg REST catalog with path-style S3 addressing.
          </DialogDescription>
        </DialogHeader>
        <dl className="divide-y rounded-lg border">
          {[
            ["REST catalog URI", origin + "/api/iceberg"],
            ["Warehouse", connection.warehouse],
            ["S3 endpoint", connection.s3_endpoint],
            ["Signing region", connection.region],
            ["Signing service", "execute-api"],
          ].map(([label, value]) => (
            <div key={label} className="min-w-0 px-3 py-2">
              <dt className="text-xs font-medium text-muted-foreground">
                {label}
              </dt>
              <dd className="flex items-center justify-between gap-2 wrap-anywhere">
                {value ? (
                  <>
                    <code>{value}</code>
                    <CopyButton
                      size="icon-sm"
                      variant="ghost"
                      label={"Copy " + label}
                      value={value}
                    />
                  </>
                ) : (
                  "Ask your server operator for the S3 endpoint."
                )}
              </dd>
            </div>
          ))}
        </dl>
        {account && (
          <Link
            className="inline-flex w-fit items-center gap-2 font-medium"
            href="/-/settings/s3-keys"
          >
            <KeyRoundIcon className="size-4" />
            Manage S3 access keys
          </Link>
        )}
      </DialogContent>
    </Dialog>
  );
}
