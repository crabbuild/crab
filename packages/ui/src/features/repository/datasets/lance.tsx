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
import { useState } from "react";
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
  files: Record<string, string>;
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
  const body: Proposal = JSON.parse(await file.text());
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
  const entries = files.map(([path, encoded]) => {
    if (
      !/^(?:data|_versions|_transactions|_deletions)\/[\w.-]+\.(?:lance|manifest|txn|arrow|bin)$/.test(
        path,
      ) ||
      typeof encoded !== "string"
    )
      throw new Error("Unexpected Lance file. Generate a fresh update.");
    const size = atob(encoded).length;
    total += size;
    if (!size || size > 900 * 1024 || total > 4 * 1024 * 1024)
      throw new Error("Use at most 900 KiB per file and 4 MiB in total.");
    return { path, size };
  });
  return { body, entries, total };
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

function Review(props: Target & { branch: string }) {
  const { view, branch, table, csrf } = props;
  const { repo, rev } = view;
  const mutation = useMutation(csrf, repo);
  const [proposal, setProposal] =
    useState<Awaited<ReturnType<typeof preview>>>();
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
  async function publish(body: Proposal) {
    setError("");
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
    )
      setCommit(receipt.commit);
    else setError("No matching receipt. Keep the same file for recovery.");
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
          <p className="text-sm">
            Crab will validate the files and update{" "}
            <strong>{view.split}</strong> in <code>crab-datasets.json</code>{" "}
            together. Keep the JSON until publication is confirmed.
          </p>
          <div className="flex flex-wrap justify-end gap-2">
            <Button
              variant="ghost"
              disabled={mutation.pending}
              onClick={() => {
                setProposal(undefined);
                setError("");
                mutation.reset();
              }}
            >
              Change file
            </Button>
            <Button
              disabled={mutation.pending || mutation.status === 409}
              onClick={() => void publish(proposal.body)}
            >
              <GitCommitIcon />
              {mutation.pending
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

export function LanceTools(props: Target) {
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
        {writer && branch && (
          <Dialog>
            <DialogTrigger asChild>
              <Button size="sm">
                <GitCommitIcon /> Review update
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
