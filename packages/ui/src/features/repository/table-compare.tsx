import {
  ArrowLeftRightIcon,
  CheckIcon,
  ChevronDownIcon,
  Columns3Icon,
  GitBranchIcon,
  GitCommitHorizontalIcon,
  HistoryIcon,
  Rows3Icon,
  TagIcon,
} from "lucide-react";
import { useMemo, useState } from "react";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogTitle,
  DialogHeader,
  DialogDescription,
  DialogTrigger,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { CopyButton } from "@/features/packages/copy-button";
import {
  endpoint,
  navigate,
  useRequest,
  type Refs,
  type Commit,
  type Page,
} from "@/lib/api";
import type { IcebergBrowserView, IcebergTableView } from "@/lib/contracts";
import { short } from "@/lib/format";
import { repoHref } from "@/lib/repository-route";
import { cn } from "@/lib/utils";
import { Quality } from "./table-quality";
import { Review } from "./table-review";
import { compareSchema } from "./table-diff";
import { SchemaDiff, RowDiff } from "./table-diff-view";
import type { TableSource } from "./table-rows";

type Props = TableSource & {
  reference: string;
  detail: IcebergTableView;
  refs: Refs;
  url: URL;
  canCompute: boolean;
};
export type Version = { commit: string; snapshot?: string };
const commitId = /^[0-9a-f]{40}$/;
const snapshotId = /^-?\d{1,19}$/;

function useVersion(
  { repo, namespace, table, detail, commit, snapshot }: Props,
  version: Version,
) {
  const reuse = commit === version.commit && snapshot === version.snapshot;
  const valid =
    commitId.test(version.commit) &&
    (version.snapshot === undefined || snapshotId.test(version.snapshot));
  const state = useRequest<IcebergBrowserView>(
    reuse || !valid
      ? null
      : endpoint(repo, "tables", {
          rev: version.commit,
          namespace,
          table,
          snapshot: version.snapshot,
        }),
    repo.id,
  );
  if (reuse) return { detail };
  if (!valid) return { error: "Invalid commit or snapshot ID." };
  if (state.error) return { error: state.error, retry: state.retry };
  if (state.loading) return {};
  const data = state.data;
  const selected = data?.table;
  if (
    data?.commit !== version.commit ||
    selected?.name !== detail.name ||
    (version.snapshot &&
      !selected.snapshots
        .concat(selected.snapshot_context)
        .some((s) => s.id === version.snapshot))
  )
    return {
      error:
        "This table version is unavailable. Choose another revision or snapshot.",
    };
  return { detail: selected };
}

function VersionPicker({
  repo,
  side,
  version,
  refs,
  state,
  choose,
}: {
  repo: Props["repo"];
  side: string;
  version: Version;
  refs: Refs;
  state: ReturnType<typeof useVersion>;
  choose: (v: Version) => void;
}) {
  const [open, setOpen] = useState(false);
  const [mode, setMode] = useState("Snapshots");
  const git = mode !== "Snapshots";
  const [search, setSearch] = useState("");
  const { detail, error, retry } = state;
  const { commit, snapshot } = version;
  const history = useRequest<Page<Commit>>(
    open && mode === "Commits" && commitId.test(commit)
      ? endpoint(repo, "commits", { rev: commit, limit: "20" })
      : null,
    repo.id,
  );
  const id = snapshot ?? detail?.current_snapshot;
  const branches = refs.refs.filter((ref) =>
    /^refs\/(heads|tags)\//.test(ref.name),
  );
  const current = branches.find((r) => (r.peeled ?? r.oid) === commit);
  const Icon = !current
    ? GitCommitHorizontalIcon
    : current.name.startsWith("refs/tags/")
      ? TagIcon
      : GitBranchIcon;
  const name = current?.name.replace(/^refs\/(heads|tags)\//, "") ?? "Commit";
  const needle = search.trim().toLowerCase();
  const options =
    mode === "Commits"
      ? (history.data?.items ?? []).map((c) => ({
          name: c.message.split("\n", 1)[0].trim() || "Untitled commit",
          description: short(c.oid),
          icon: GitCommitHorizontalIcon,
          value: { commit: c.oid, snapshot: undefined },
        }))
      : git
        ? branches.map((r) => ({
            name: r.name.replace(/^refs\/(heads|tags)\//, ""),
            icon: r.name.startsWith("refs/tags/") ? TagIcon : GitBranchIcon,
            description: short(r.peeled ?? r.oid),
            value: { commit: r.peeled ?? r.oid, snapshot: undefined },
          }))
        : [
            {
              name: "Current table",
              icon: GitCommitHorizontalIcon,
              description: "At " + short(commit),
              value: { commit, snapshot: undefined },
            },
            ...(detail?.snapshots.concat(detail.snapshot_context) ?? []).map(
              (s) => ({
                name: s.id,
                icon: HistoryIcon,
                description:
                  s.operation +
                  " · " +
                  new Date(s.timestamp_ms).toLocaleDateString(),
                value: { commit, snapshot: s.id },
              }),
            ),
          ];
  const matches = options.filter(
    (o) =>
      o.name.toLowerCase().includes(needle) ||
      (o.value.commit.startsWith(needle) && git),
  );
  if (git && commitId.test(needle))
    matches.unshift({
      name: "Use commit",
      description: short(needle),
      icon: GitCommitHorizontalIcon,
      value: { commit: needle, snapshot: undefined },
    });
  if (
    !git &&
    snapshotId.test(needle) &&
    !matches.some((o) => o.value.snapshot === needle)
  )
    matches.unshift({
      name: needle,
      description: "Use snapshot ID",
      icon: HistoryIcon,
      value: { commit, snapshot: needle },
    });
  return (
    <div className="min-w-0">
      <Dialog
        open={open}
        onOpenChange={(v) => {
          setOpen(v);
          setSearch("");
          setMode(detail ? "Snapshots" : "Git refs");
        }}
      >
        <DialogTrigger asChild>
          <button
            type="button"
            aria-label={
              "Choose " +
              side +
              " version, " +
              name +
              " " +
              short(commit) +
              (id ? " snapshot " + id : "")
            }
            className="flex w-full items-center gap-3 rounded-lg border bg-background px-3 py-2.5 text-left shadow-xs hover:border-info/60 hover:bg-muted/40 focus-visible:ring-2 focus-visible:ring-ring"
          >
            <span className="w-7 text-xs font-medium text-muted-foreground">
              {side}
            </span>
            <span className="grid min-w-0 flex-1 gap-1">
              <span className="flex min-w-0 items-center gap-1.5">
                <Icon className="size-4 shrink-0 text-info" />
                <span className="min-w-0 truncate font-semibold">{name}</span>
                <code title={commit} className="text-xs text-muted-foreground">
                  {short(commit)}
                </code>
              </span>
              <span className="text-xs text-muted-foreground wrap-anywhere">
                {error ? (
                  "Unavailable"
                ) : !detail ? (
                  "Loading…"
                ) : id ? (
                  <>
                    {snapshot ? "Snapshot" : "Current"}{" "}
                    <span className="font-mono">{id}</span>
                  </>
                ) : (
                  "No snapshot"
                )}
              </span>
            </span>
            <ChevronDownIcon className="size-4 shrink-0 text-muted-foreground" />
          </button>
        </DialogTrigger>
        <DialogContent className="max-h-[90dvh] grid-cols-1 overflow-auto sm:max-w-md sm:p-5">
          <DialogHeader>
            <DialogTitle>
              {side === "From"
                ? "Choose base version"
                : "Choose target version"}
            </DialogTitle>
            <DialogDescription>
              {mode === "Commits"
                ? "Recent commits at " +
                  short(commit) +
                  ". Paste a full SHA to look further back."
                : "Pick a snapshot at " +
                  short(commit) +
                  " or switch Git revisions."}
            </DialogDescription>
          </DialogHeader>
          <div className="flex rounded-lg bg-muted p-1">
            {(["Snapshots", "Git refs", "Commits"] as const).map((v) => (
              <Button
                key={String(v)}
                size="sm"
                variant={v === mode ? "outline" : "ghost"}
                className="flex-1 max-sm:h-9 max-sm:px-1 max-sm:text-xs"
                aria-pressed={v === mode}
                onClick={() => {
                  setMode(v);
                  setSearch("");
                }}
              >
                {v === "Commits" ? (
                  <GitCommitHorizontalIcon className="max-sm:hidden" />
                ) : v === "Git refs" ? (
                  <GitBranchIcon className="max-sm:hidden" />
                ) : (
                  <HistoryIcon className="max-sm:hidden" />
                )}
                {v}
              </Button>
            ))}
          </div>
          <Input
            type="search"
            aria-label="Find version"
            placeholder={
              mode === "Commits"
                ? "Search or paste a full SHA"
                : git
                  ? "Search branches and tags"
                  : "Find snapshot by ID"
            }
            value={search}
            onChange={(e) => setSearch(e.target.value)}
          />
          <div className="min-h-24 max-h-[45dvh] space-y-1 overflow-auto">
            {matches.map(({ name, icon: Item, description, value }) => {
              const active =
                value.commit === commit && value.snapshot === snapshot;
              return (
                <button
                  type="button"
                  key={name + value.commit + String(Item === TagIcon)}
                  className={cn(
                    "flex w-full items-center gap-2 rounded-md p-2 text-left hover:bg-muted",
                    active && "bg-info/5",
                  )}
                  onClick={() => {
                    setOpen(false);
                    choose(value);
                  }}
                >
                  <Item className="size-4 shrink-0 text-muted-foreground" />
                  <span className="flex min-w-0 flex-1 flex-wrap items-center justify-between gap-x-2">
                    <span className="font-medium wrap-anywhere">{name}</span>
                    <span className="text-xs text-muted-foreground">
                      {description}
                    </span>
                  </span>
                  {active && <CheckIcon className="size-4 text-info" />}
                </button>
              );
            })}
            {mode === "Commits" && history.error && (
              <p role="alert" className="text-destructive wrap-anywhere">
                {history.error}
              </p>
            )}
            {!matches.length && !history.error && (
              <p className="p-3 text-center text-muted-foreground">
                {mode === "Commits" && history.loading
                  ? "Loading commits…"
                  : "No matching versions"}
              </p>
            )}
          </div>
          {!git &&
            detail &&
            detail.snapshot_count > detail.snapshots.length && (
              <p className="text-xs text-muted-foreground">
                Paste an older snapshot ID or find it in History.
              </p>
            )}
        </DialogContent>
      </Dialog>
      {error && (
        <div
          role="alert"
          className="pt-2 text-sm text-destructive wrap-anywhere"
        >
          {error}{" "}
          {retry && (
            <Button variant="outline" size="sm" onClick={retry}>
              Retry
            </Button>
          )}
        </div>
      )}
    </div>
  );
}

export default function Compare(props: Props) {
  const { repo, namespace, table, detail, commit, snapshot, refs, url } = props;
  const params = url.searchParams;
  const previous =
    snapshot ??
    detail.snapshots.find((s) => s.id !== detail.current_snapshot)?.id;
  const from = {
    commit: params.get("from_commit") ?? commit,
    snapshot:
      params.get("from_snapshot") ??
      (params.has("from_commit") ? undefined : previous),
  };
  const to = {
    commit: params.get("to_commit") ?? commit,
    snapshot: params.get("to_snapshot") ?? undefined,
  };
  const left = useVersion(props, from),
    right = useVersion(props, to);
  const [rows, setRows] = useState(
    params.has("comparison") || params.has("rows"),
  );
  const schema = useMemo(
    () => compareSchema(left.detail?.schema, right.detail?.schema),
    [left.detail, right.detail],
  );
  function versions(a: Version, b: Version) {
    return {
      from_commit: a.commit,
      from_snapshot: a.snapshot,
      to_commit: b.commit,
      to_snapshot: b.snapshot,
    };
  }
  function select(a: Version, b: Version) {
    const next = new URL(url);
    next.searchParams.delete("comparison");
    for (const [name, value] of Object.entries(versions(a, b))) {
      if (value === undefined) next.searchParams.delete(name);
      else next.searchParams.set(name, value);
    }
    navigate(next.pathname + next.search);
  }
  const same = from.commit === to.commit && from.snapshot === to.snapshot;
  const href = repoHref(repo, {
    view: "tables",
    rev: commit,
    namespace,
    table,
    snapshot,
    panel: "compare",
    ...versions(from, to),
  });
  return (
    <section
      className="min-w-0 space-y-4 text-sm"
      aria-label="Compare versions"
    >
      <div className="flex items-center justify-between gap-2">
        <h3 className="m-0 text-base font-semibold">Compare versions</h3>
        <CopyButton value={new URL(href, url.origin).href} label="Copy link" />
      </div>
      <div className="relative grid items-start gap-2 sm:grid-cols-[1fr_auto_1fr] sm:gap-3">
        <VersionPicker
          repo={repo}
          side="From"
          version={from}
          refs={refs}
          state={left}
          choose={(v) => select(v, to)}
        />
        <Button
          size="icon-sm"
          variant="outline"
          className="rounded-full max-sm:absolute max-sm:top-1/2 max-sm:right-2 max-sm:-translate-y-1/2 max-sm:rotate-90 sm:mt-4"
          disabled={same}
          aria-label="Swap versions"
          title="Swap versions"
          onClick={() => select(to, from)}
        >
          <ArrowLeftRightIcon />
        </Button>
        <VersionPicker
          repo={repo}
          side="To"
          version={to}
          refs={refs}
          state={right}
          choose={(v) => select(from, v)}
        />
      </div>
      {same ? (
        <p className="rounded-lg border p-5 text-muted-foreground">
          Choose a different Git revision or snapshot to see changes.
        </p>
      ) : !left.detail || !right.detail ? (
        !left.error && !right.error && <p role="status">Loading versions…</p>
      ) : left.detail.location !== right.detail.location ? (
        <p role="alert">
          These versions use different storage locations. Choose versions of the
          same Iceberg table.
        </p>
      ) : !schema ? (
        <p role="alert">
          Both schemas need unique Iceberg field IDs to compare versions.
        </p>
      ) : (
        <div className="min-w-0 space-y-3" key={href}>
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex rounded-lg bg-muted p-1">
              {[false, true].map((v) => (
                <Button
                  key={String(v)}
                  size="sm"
                  variant={rows === v ? "outline" : "ghost"}
                  aria-pressed={rows === v}
                  onClick={() => setRows(v)}
                >
                  {v ? (
                    <>
                      <Rows3Icon />
                      Rows
                    </>
                  ) : (
                    <>
                      <Columns3Icon />
                      Schema
                    </>
                  )}
                </Button>
              ))}
            </div>
            {!rows && (
              <span className="text-xs text-muted-foreground">
                Matched by field ID
              </span>
            )}
          </div>
          <div hidden={rows} className="space-y-3">
            <Review
              repo={repo}
              commit={to.commit}
              snapshot={to.snapshot}
              table={namespace + "." + table}
              fields={schema.fields}
            />
            <SchemaDiff {...schema} />
            {props.canCompute && (
              <Quality
                source={props}
                branch={props.reference}
                fields={schema.fields}
                from={from}
                to={to}
                left={left.detail.current_snapshot}
                right={right.detail.current_snapshot}
              />
            )}
          </div>
          <div hidden={!rows}>
            <RowDiff
              key={String(props.canCompute)}
              recovery={params.get("comparison") ?? undefined}
              canCompute={props.canCompute}
              source={props}
              from={from}
              to={to}
              fields={schema.fields}
            />
          </div>
        </div>
      )}
    </section>
  );
}
