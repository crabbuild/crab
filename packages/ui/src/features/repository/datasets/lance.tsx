import { useMutation } from "@/components/discussion/mutations";
import { Link } from "@/components/navigation/link";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import { endpoint, useRequest } from "@/lib/api";
import { hashFile } from "@/lib/file-identity";
import { useRequestLifetime } from "@/lib/request-lifetime";
import { formatBytes, short } from "@/lib/format";
import {
  ArrowRightIcon,
  CheckCircleFillIcon,
  CopyIcon,
  DatabaseIcon,
  FileIcon,
  GitBranchIcon,
  GitCommitIcon,
  UploadIcon,
} from "@primer/octicons-react";
import { useState, type ReactNode } from "react";
import { Input } from "@/components/ui/input";
import {
  RowActions,
  RowDiff,
  RowForm,
  type Action,
  type Change,
  type Difference,
} from "./lance-rows";
import type { Index } from "./indexed-rows";
import type { DatasetSplit } from "./model";
import { PythonCode } from "./python-syntax";
import { pinned, type StudioView } from "./views";

type Table = NonNullable<DatasetSplit["lance"]>;
type Target = {
  parentRows?: number;
  view: StudioView;
  table: Table;
  branch?: string;
  csrf: string;
};
type Proposal = {
  scope: {
    repository: string;
    ownership_epoch: number;
    placement_generation: number;
  };
  parent: { rev: string; config: string; split: string };
  branch: string;
  table_version: string;
  request_id: string;
  files: Record<string, string | { sha256: string; size: number }>;
};
type Receipt = {
  repository_id: string;
  request_id: string;
  branch: string;
  commit: string;
};

function connection({ repo, rev, config, split }: StudioView, table: Table) {
  const url =
    location.origin +
    endpoint(repo, `datasets/lance/${repo.id}/${rev}`).split("?")[0];
  return `from base64 import b64encode
from getpass import getpass
import lance, lance_namespace

token = b64encode(("crab:" + getpass("Git read token: ")).encode()).decode()
catalog = lance_namespace.connect("rest", {
    "uri": ${JSON.stringify(url)},
    "header.Authorization": "Basic " + token,
})
ds = lance.dataset(
    namespace_client=catalog,
    table_id=${JSON.stringify([config, split])},
    version=${table.table_version},
    storage_options={
        "aws_endpoint": input("Crab S3 HTTPS endpoint: "),
        "aws_region": "us-east-1",
        "aws_virtual_hosted_style_request": "false",
        "aws_access_key_id": getpass("S3 read key ID: "),
        "aws_secret_access_key": getpass("S3 secret: "),
    },
)
print(ds.version, ds.count_rows())`;
}

function staging({ repo, rev, config, split }: StudioView, branch: string) {
  const url = location.origin + endpoint(repo, "").split("?")[0].slice(0, -1);
  return `from getpass import getpass
from pathlib import Path
import pyarrow.parquet as pq
from lance_commit import stage

stage(
    ${JSON.stringify(url)},
    getpass("Git write token: "),
    ${JSON.stringify(branch.slice(11))},
    "${rev}",
    ${JSON.stringify(config)}, ${JSON.stringify(split)},
    lambda table: table.add(pq.read_table("append.parquet")),
    Path.home() / "lance-update.json",
)`;
}

function Example({ code }: { code: string }) {
  const [label, setLabel] = useState("Copy Python");
  return (
    <div className="min-w-0 overflow-hidden rounded-lg border">
      <div className="flex items-center justify-between border-b bg-muted/50 px-3 py-1 text-xs">
        Python
        <Button
          variant="ghost"
          size="sm"
          onClick={async () => {
            try {
              await navigator.clipboard.writeText(code);
              setLabel("Copied");
            } catch {
              setLabel("Select code to copy");
            }
          }}
        >
          <CopyIcon />
          <span aria-live="polite">{label}</span>
        </Button>
      </div>
      <PythonCode code={code} />
    </div>
  );
}

async function preview(file: File, { view, table, branch }: Target) {
  if (file.size > 6 * 1024 * 1024)
    throw new Error("Choose an update smaller than 6 MiB.");
  return inspect(JSON.parse(await file.text()), { view, table, branch });
}
function inspect(
  body: Proposal,
  { view, table, branch }: Pick<Target, "view" | "table" | "branch">,
) {
  if (
    body?.scope?.repository !== view.repo.id ||
    body.branch !== branch ||
    body.parent?.rev !== view.rev ||
    body.parent.config !== view.config ||
    body.parent.split !== view.split ||
    body.table_version !== table.table_version
  )
    throw new Error(
      "This update targets a different repository, branch, split or version. Open its original snapshot or stage a fresh edit.",
    );
  if (
    !body.request_id ||
    typeof body.request_id !== "string" ||
    !body.files ||
    typeof body.files !== "object"
  )
    throw new Error("Choose the JSON file saved by lance_commit.stage.");
  const files = Object.entries(body.files);
  if (files.length < 2 || files.length > 64)
    throw new Error("An update needs 2–64 immutable files.");
  let total = 0;
  let inline = 0;
  let staged = 0;
  const entries = files.map(([path, encoded]) => {
    if (
      !/^(?:data|_versions|_transactions|_deletions)\/[\w.-]+\.(?:lance|manifest|txn|arrow|bin)$/.test(
        path,
      )
    )
      throw new Error("Unexpected Lance file. Generate a fresh update.");
    const data = path.startsWith("data/") && path.endsWith(".lance");
    const reference = typeof encoded !== "string";
    if (
      reference &&
      (!data || !encoded || !/^[0-9a-f]{64}$/.test(encoded.sha256))
    )
      throw new Error("Invalid Git LFS fragment reference.");
    const size = reference ? encoded.size : atob(encoded).length;
    if (!Number.isSafeInteger(size) || size <= 0)
      throw new Error("Expected a nonempty Lance file.");
    const lfs = reference || (data && size > 900 * 1024);
    if (lfs) staged += size;
    else inline += size;
    total += size;
    if (
      (!lfs && size > 900 * 1024) ||
      inline > 4 * 1024 * 1024 ||
      staged > 1024 ** 3
    )
      throw new Error(
        "Use at most 4 MiB inline and 1 GiB of Git LFS fragments.",
      );
    return { path, size, lfs };
  });
  return { body, entries, total, staged };
}

function PublishedCount({
  view,
  commit,
  before,
}: {
  view: StudioView;
  commit: string;
  before: number;
}) {
  const { repo, config, split } = view;
  const { data, loading } = useRequest<Index>(
    endpoint(repo, "datasets/index", { rev: commit, config, split }),
    repo.id,
  );
  if (loading) return <p>Checking published row count…</p>;
  if (data?.state !== "ready" || data.commit !== commit)
    return <p>Row count unavailable. Open the published rows to check.</p>;
  const change = data.rows - before;
  return (
    <div className="mt-3 flex flex-wrap items-center gap-2 border-t border-success/20 pt-3 tabular-nums">
      {before.toLocaleString()} <ArrowRightIcon />{" "}
      <strong>{data.rows.toLocaleString()} rows</strong>
      <span className="ml-auto text-xs font-medium">
        {change > 0 ? "+" : ""}
        {change.toLocaleString()} net
      </span>
    </div>
  );
}

type Draft = { proposal: ReturnType<typeof inspect>; diff: Difference[] };
function Review(
  props: Target & {
    branch: string;
    draft?: Draft;
    back?: () => void;
    published?: () => void;
  },
) {
  const { view, branch, table, csrf } = props;
  const { repo, rev } = view;
  const mutation = useMutation(csrf, repo);
  const capture = useRequestLifetime({ scope: repo.id });
  const [uploading, setUploading] = useState(false);
  const [fileProposal, setProposal] = useState<ReturnType<typeof inspect>>();
  const proposal = props.draft?.proposal ?? fileProposal;
  const [reading, setReading] = useState(false);
  const [error, setError] = useState("");
  const [commit, setCommit] = useState("");
  const next = (BigInt(table.table_version) + 1n).toString();
  async function select(file: File) {
    setReading(true);
    setError("");
    mutation.reset();
    try {
      setProposal(await preview(file, props));
    } catch (e) {
      setError(
        e instanceof Error &&
          !(e instanceof SyntaxError || e instanceof DOMException)
          ? e.message
          : "Choose a valid JSON update saved by lance_commit.stage.",
      );
    } finally {
      setReading(false);
    }
  }
  async function publish(proposal: ReturnType<typeof inspect>) {
    setError("");
    mutation.reset();
    const body = { ...proposal.body, files: { ...proposal.body.files } };
    const lifetime = capture();
    // Keep the recovery file intact. A retry hashes the same reviewed bytes
    // and sends the same content identity even after a lost response.
    try {
      for (const { path, size, lfs } of proposal.entries) {
        const encoded = body.files[path];
        if (!lfs || typeof encoded !== "string") continue;
        setUploading(true);
        const signal = AbortSignal.timeout(120_000);
        const bytes = Uint8Array.from(atob(encoded), (c) => c.charCodeAt(0));
        const file = new File([bytes], path);
        const sha256 = await hashFile(file, signal);
        const response = await lifetime.fetch(
          endpoint(repo, "uploads/lfs", { sha256, size: String(size) }),
          {
            method: "PUT",
            headers: {
              "Content-Type": "application/octet-stream",
              "X-CSRF-Token": csrf,
              "X-Crab-Repository-Id": repo.id,
            },
            body: file,
            signal,
            redirect: "error",
          },
        );
        if (!response.ok) throw new Error();
        body.files[path] = { sha256, size };
      }
    } catch {
      if (lifetime.current())
        setError(
          "Git LFS staging failed. No commit was requested. Retry this update.",
        );
      return;
    } finally {
      if (lifetime.current()) setUploading(false);
    }
    if (!lifetime.current()) return;
    const receipt = await mutation.run<Receipt>(
      endpoint(repo, "datasets/lance/commit"),
      "POST",
      body,
    );
    if (
      receipt &&
      receipt.request_id === body.request_id &&
      receipt.repository_id === repo.id &&
      receipt.branch === branch &&
      /^[0-9a-f]{40}$/.test(receipt.commit)
    ) {
      setCommit(receipt.commit);
      props.published?.();
    } else
      setError(
        "No matching receipt. Retry the same update to check the result.",
      );
  }
  if (commit)
    return (
      <div className="space-y-4">
        <div
          role="status"
          className="rounded-lg border border-success/30 bg-success/5 p-4"
        >
          <div className="flex items-center gap-2 font-semibold text-success">
            <CheckCircleFillIcon /> Lance v{next} published
          </div>
          <p className="mt-1">
            One commit on {branch.slice(11)} · <code>{short(commit)}</code>
          </p>
          {props.parentRows !== undefined && (
            <PublishedCount
              view={view}
              commit={commit}
              before={props.parentRows}
            />
          )}
        </div>
        <div className="flex flex-wrap justify-end gap-2">
          <Button asChild variant="outline">
            <Link href={pinned(view, {})}>View parent</Link>
          </Button>
          <Button asChild>
            <Link href={pinned({ ...view, rev: commit }, {})}>
              Open published rows <ArrowRightIcon />
            </Link>
          </Button>
        </div>
      </div>
    );
  return (
    <>
      {!proposal ? (
        <>
          <label className="relative grid cursor-pointer justify-items-center gap-1 rounded-lg border border-dashed border-primary/40 bg-primary/5 px-3 py-6 text-center hover:bg-primary/10 focus-within:ring-2 focus-within:ring-ring">
            <UploadIcon size={24} />
            <span className="font-medium">
              {reading ? "Reading file…" : "Choose a staged update"}
            </span>
            <span className="text-xs text-muted-foreground">
              JSON up to 6 MiB · Reviewed locally before upload
            </span>
            <input
              aria-label="Choose a staged update"
              className="absolute inset-0 w-full cursor-pointer opacity-0"
              type="file"
              accept=".json,application/json"
              disabled={reading}
              onChange={(e) => {
                const file = e.target.files?.[0];
                e.target.value = "";
                if (file) void select(file);
              }}
            />
          </label>
          <details className="min-w-0 space-y-3">
            <summary className="cursor-pointer font-medium">
              Stage an append in Python
            </summary>
            <p>
              Run from a checkout containing this commit with{" "}
              <code>crab/scripts</code> on PYTHONPATH. Install lancedb 0.38.0
              and requests. Use a matching Parquet schema and keep the saved
              file private.
            </p>
            <Example code={staging(view, branch)} />
          </details>
        </>
      ) : (
        <>
          <div className="flex flex-wrap items-center gap-2 rounded-lg bg-muted/50 p-3 text-sm">
            <GitBranchIcon />
            <strong className="break-all">{branch.slice(11)}</strong>
            <code className="text-xs text-muted-foreground">{short(rev)}</code>
            <div className="ml-auto flex items-center gap-2 font-medium">
              v{table.table_version}
              <ArrowRightIcon />
              <span className="rounded-md bg-success/10 px-2 py-1 text-success">
                v{next}
              </span>
            </div>
          </div>
          {proposal.staged > 0 && (
            <p className="text-sm text-muted-foreground">
              {formatBytes(proposal.staged)} in Git LFS · Crab verifies the
              fragments before publishing the commit.
            </p>
          )}
          {props.draft ? (
            <RowDiff diff={props.draft.diff} />
          ) : (
            <div className="min-w-0 overflow-hidden rounded-lg border">
              <div className="flex justify-between bg-muted/40 px-3 py-2 text-xs font-medium">
                <span>{proposal.entries.length} new files</span>
                <span>{formatBytes(proposal.total)}</span>
              </div>
              <ul className="max-h-48 divide-y overflow-auto border-t text-xs">
                {proposal.entries.map(({ path, size }) => (
                  <li key={path} className="flex items-center gap-2 px-3 py-2">
                    <FileIcon className="shrink-0 text-muted-foreground" />
                    <details className="min-w-0">
                      <summary className="cursor-pointer font-medium">
                        {path.startsWith("data/")
                          ? "Data fragment"
                          : path.startsWith("_transactions/")
                            ? "Transaction record"
                            : path.startsWith("_deletions/")
                              ? "Deleted rows"
                              : "Version manifest"}
                      </summary>
                      <code className="break-all text-muted-foreground">
                        {path}
                      </code>
                    </details>
                    <span className="ml-auto shrink-0 tabular-nums text-muted-foreground">
                      {formatBytes(size)}
                    </span>
                  </li>
                ))}
              </ul>
            </div>
          )}
          {props.draft ? (
            <p className="text-sm">
              One commit will update this split. Updated rows move to the end
              with appended rows.{" "}
              <button
                type="button"
                className="underline"
                onClick={() => {
                  const url = URL.createObjectURL(
                    new Blob([JSON.stringify(proposal.body)], {
                      type: "application/json",
                    }),
                  );
                  const link = document.createElement("a");
                  link.href = url;
                  link.download = "lance-" + proposal.body.request_id + ".json";
                  link.click();
                  setTimeout(() => URL.revokeObjectURL(url), 1000);
                }}
              >
                Save private recovery file
              </button>
            </p>
          ) : (
            <p className="text-sm">
              Crab will validate the files and update{" "}
              <strong>{view.split}</strong> in <code>crab-datasets.json</code>{" "}
              together. Keep the JSON until publication is confirmed.
            </p>
          )}
          <div className="sticky bottom-0 flex flex-wrap justify-end gap-2 bg-popover py-1">
            <Button
              variant="ghost"
              disabled={uploading || mutation.pending}
              onClick={() => {
                props.back?.();
                setProposal(undefined);
                setError("");
                mutation.reset();
              }}
            >
              {props.draft ? "Back to draft" : "Change file"}
            </Button>
            <Button
              disabled={
                uploading || mutation.pending || mutation.status === 409
              }
              onClick={() => void publish(proposal)}
            >
              <GitCommitIcon />
              {uploading
                ? "Staging in Git LFS…"
                : mutation.pending
                  ? "Publishing…"
                  : mutation.error || error
                    ? "Retry same update"
                    : "Publish one commit"}
            </Button>
          </div>
        </>
      )}
      {(mutation.error || error) && (
        <div role="alert" className="notice break-words">
          {mutation.error || error}
          {mutation.status === 409 && (
            <p>
              Check the branch and original request before staging another
              update.{" "}
              <a href={location.href} className="underline">
                Reload branch
              </a>
            </p>
          )}
        </div>
      )}
    </>
  );
}

function LanceTools(props: Target & { editor?: ReactNode }) {
  const { view, table, branch } = props;
  const writer = view.repo.access === "write" && !view.repo.archived;
  return (
    <section
      aria-label="LanceDB table"
      className="flex min-w-0 flex-wrap items-center gap-3 rounded-lg border px-3 py-2.5"
    >
      <span className="grid size-9 place-items-center rounded-lg bg-info/10 text-info">
        <DatabaseIcon size={20} />
      </span>
      <div className="min-w-0 flex-1">
        <div className="flex flex-wrap items-center gap-2">
          <strong className="text-sm">LanceDB</strong>
          <span className="rounded-md bg-info/10 px-1.5 py-0.5 font-mono text-xs text-info">
            Lance v{table.table_version}
          </span>
        </div>
        <div
          className="truncate text-xs text-muted-foreground"
          title={table.path}
        >
          {table.path}
        </div>
      </div>
      <div className="flex flex-wrap items-center gap-2 max-sm:w-full max-sm:[&>button]:min-h-11 max-sm:[&>button]:flex-1">
        <Dialog>
          <DialogTrigger asChild>
            <Button variant="outline" size="sm">
              Connect in Python
            </Button>
          </DialogTrigger>
          <DialogContent className="max-h-[90dvh] min-w-0 grid-cols-[minmax(0,1fr)] overflow-y-auto sm:max-w-xl">
            <DialogHeader>
              <DialogTitle>Connect to Lance v{table.table_version}</DialogTitle>
              <DialogDescription>
                Read {view.config} / {view.split} at {short(view.rev)}. Install
                pylance 11.0.0 and lance-namespace 0.8.6. Use a trusted HTTPS
                catalog and a separate Crab S3 read key.
              </DialogDescription>
            </DialogHeader>
            <Example code={connection(view, table)} />
          </DialogContent>
        </Dialog>
        {props.editor}
        {writer && branch && (
          <Dialog>
            <DialogTrigger asChild>
              <Button size="sm" variant="outline">
                <UploadIcon /> Review update
              </Button>
            </DialogTrigger>
            <DialogContent className="max-h-[90dvh] min-w-0 grid-cols-[minmax(0,1fr)] overflow-y-auto sm:max-w-lg sm:p-6">
              <DialogHeader>
                <DialogTitle>Review LanceDB update</DialogTitle>
                <DialogDescription className="break-words">
                  {table.path} · {view.config} / {view.split} ·{" "}
                  {branch.slice(11)}
                </DialogDescription>
              </DialogHeader>
              <Review {...props} branch={branch} />
            </DialogContent>
          </Dialog>
        )}
      </div>
    </section>
  );
}

export function LanceWorkspace({
  children,
  index,
  table,
  ...target
}: Omit<Target, "table"> & {
  table?: Table;
  index?: Index;
  children: ReactNode;
}) {
  if (!table) return <>{children}</>;
  const ready =
    index?.state === "ready" && index.commit === target.view.rev
      ? index
      : undefined;
  const {
    branch,
    view: { repo },
  } = target;
  if (
    !branch ||
    repo.archived ||
    repo.access !== "write" ||
    !ready?.columns?.length
  )
    return (
      <>
        <LanceTools {...target} table={table} />
        {children}
      </>
    );
  return (
    <NativeEditor
      {...target}
      table={table}
      branch={branch}
      parentRows={ready.rows}
      columns={ready.columns}
    >
      {children}
    </NativeEditor>
  );
}

function NativeEditor(
  props: Target & {
    branch: string;
    parentRows: number;
    columns: { name: string; type?: string }[];
    children: ReactNode;
  },
) {
  const { view, branch, table, columns, csrf, children, parentRows } = props;
  const { repo, rev, config, split } = view;
  const [open, setOpen] = useState(false);
  const [action, setAction] = useState<Action>();
  const [number, setNumber] = useState("1");
  const [changes, setChanges] = useState<Change[]>([]);
  const [draft, setDraft] = useState<Draft>();
  const [error, setError] = useState("");
  const [published, setPublished] = useState(false);
  const mutation = useMutation(csrf, repo);
  function start(next?: Action) {
    setOpen(true);
    setError("");
    mutation.reset();
    if (
      next &&
      next.op !== "append" &&
      changes.some((c) => c.op !== "append" && c.row_idx === next.row_idx)
    ) {
      setError(
        "This row already has a change. Remove that change before editing it again.",
      );
      return;
    }
    setAction(next);
  }
  async function prepare() {
    setError("");
    const result = await mutation.run<{
      proposal: Proposal;
      diff: Difference[];
    }>(endpoint(repo, "datasets/lance/preview"), "POST", {
      branch,
      parent: { rev, config, split },
      table_version: table.table_version,
      changes,
    });
    if (!result) return;
    try {
      if (result.diff.length !== changes.length) throw new Error();
      setDraft({
        proposal: inspect(result.proposal, props),
        diff: result.diff,
      });
    } catch {
      setError(
        "The preview did not match this draft. Review the changes and try again.",
      );
    }
  }
  const idx = Number(number) - 1;
  const invalid = !Number.isSafeInteger(idx) || idx < 0 || idx >= parentRows;
  const editor = (
    <Dialog
      open={open}
      onOpenChange={(value) => {
        if (!value) setAction(undefined);
        if (!value && published) {
          setDraft(undefined);
          setChanges([]);
          setPublished(false);
        }
        setOpen(value);
      }}
    >
      <DialogTrigger asChild>
        <Button size="sm">
          {changes.length ? `Draft · ${changes.length}` : "Edit rows"}
        </Button>
      </DialogTrigger>
      <DialogContent className="max-h-[90dvh] grid-cols-[minmax(0,1fr)] overflow-y-auto sm:max-w-2xl sm:p-6">
        <DialogHeader>
          <DialogTitle>
            {published
              ? "Published changes"
              : draft
                ? "Review row changes"
                : action?.op === "append"
                  ? "Append row"
                  : action
                    ? (action.op === "update" ? "Update" : "Delete") +
                      " row " +
                      (action.row_idx + 1)
                    : "Edit LanceDB rows"}
          </DialogTitle>
          <DialogDescription className="break-all">
            {table.path} · {config} / {split}
            {!draft && (
              <>
                {" "}
                · {branch.slice(11)} · Lance v{table.table_version}
              </>
            )}
          </DialogDescription>
        </DialogHeader>
        {draft ? (
          <Review
            {...props}
            draft={draft}
            back={() => setDraft(undefined)}
            published={() => setPublished(true)}
          />
        ) : action ? (
          <>
            <Button
              size="sm"
              variant="outline"
              className="justify-self-start"
              onClick={() => start()}
            >
              Back to draft
            </Button>
            <RowForm
              columns={columns}
              action={action}
              view={view}
              onSave={(change) => {
                setChanges([...changes, change]);
                start();
              }}
            />
          </>
        ) : (
          <>
            <fieldset
              disabled={mutation.pending || changes.length >= 100}
              className="flex min-w-0 flex-wrap items-end gap-2"
            >
              <Button variant="outline" onClick={() => start({ op: "append" })}>
                Append row
              </Button>
              {parentRows > 0 && (
                <>
                  <label className="grid flex-1 gap-1 text-xs">
                    Row number
                    <Input
                      className="min-w-20"
                      type="number"
                      min={1}
                      max={parentRows}
                      value={number}
                      onChange={(e) => setNumber(e.target.value)}
                    />
                  </label>
                  <Button
                    variant="outline"
                    disabled={invalid}
                    onClick={() => start({ op: "update", row_idx: idx })}
                  >
                    Update row
                  </Button>
                  <Button
                    variant="outline"
                    disabled={invalid}
                    onClick={() => start({ op: "delete", row_idx: idx })}
                  >
                    Delete row
                  </Button>
                </>
              )}
            </fieldset>
            <div className="min-w-0 overflow-hidden rounded-lg border">
              <div className="bg-muted/40 p-3 text-xs font-medium">
                Draft · {changes.length} / 100 changes
              </div>
              {!changes.length && (
                <p className="p-4 text-sm text-muted-foreground">
                  Add a row or enter its number in this version. Your draft
                  stays in this tab until you leave the snapshot or reload.
                </p>
              )}
              {changes.map((change, i) => (
                <div className="flex items-center gap-2 border-t p-2" key={i}>
                  <strong className="shrink-0 text-xs">
                    {change.op === "append"
                      ? "Append"
                      : (change.op === "delete" ? "Delete" : "Update") +
                        " row " +
                        (change.row_idx + 1)}
                  </strong>
                  {change.op !== "delete" && (
                    <code
                      className="truncate text-xs text-muted-foreground"
                      title={change.values}
                    >
                      {change.values}
                    </code>
                  )}
                  <Button
                    className="ml-auto"
                    variant="ghost"
                    size="sm"
                    disabled={mutation.pending}
                    onClick={() => {
                      setChanges(changes.filter((_, j) => i !== j));
                      start();
                    }}
                  >
                    Remove
                  </Button>
                </div>
              ))}
            </div>
            {(mutation.error || error) && (
              <p role="alert" className="notice">
                {mutation.error || error}
              </p>
            )}
            <div className="flex items-center justify-between gap-3">
              <p className="text-xs text-muted-foreground">
                Preview checks the data without moving the branch.
              </p>
              <Button
                disabled={!changes.length || mutation.pending}
                onClick={prepare}
              >
                {mutation.pending ? "Preparing…" : "Preview changes"}
              </Button>
            </div>
          </>
        )}
      </DialogContent>
    </Dialog>
  );
  return (
    <RowActions.Provider
      value={draft || changes.length >= 100 || mutation.pending ? null : start}
    >
      <LanceTools {...props} editor={editor} />
      {children}
    </RowActions.Provider>
  );
}
