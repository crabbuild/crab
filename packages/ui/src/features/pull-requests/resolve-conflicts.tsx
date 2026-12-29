import { tablePointer } from "../repository/table-read";
import { lazy, Suspense, useEffect, useState } from "react";
import type { EditorState } from "@codemirror/state";
import {
  CheckCircle2,
  Circle,
  FileCode2,
  GitMerge,
  RefreshCw,
  ShieldAlert,
} from "lucide-react";
import { useMutation } from "@/components/discussion/mutations";
import { Link } from "@/components/navigation/link";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { short } from "@/lib/format";
import { Result } from "@/components/request/result";
import { useRequest, type Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
import { AppendResolution } from "./append-resolution";
import type { UpdateInput } from "./branch-update";

const ConflictEditor = lazy(() => import("./conflict-editor"));

interface ConflictFile {
  path: string;
  path_hex: string;
  text: string;
}

interface Preview {
  update: UpdateInput | null;
  conflicts: ConflictFile[];
  merge_blocked: boolean;
  head_is_default: boolean;
}

interface Draft {
  text: string;
  resolved: boolean;
}

type Submission = UpdateInput & {
  resolutions: { path_hex: string; text: string }[];
  new_branch?: string;
};

interface Publication {
  commit: string;
  branch?: string;
  pull_updated?: boolean;
}

export function ResolveConflicts({
  url,
  previewUrl,
  head,
  headName,
  baseName,
  suggestedBranch,
  csrf,
  comparison,
  refresh,
}: {
  url: string;
  previewUrl: string;
  head: Pick<Repository, "id" | "owner" | "name">;
  headName: string;
  baseName: string;
  suggestedBranch: string;
  csrf: string;
  comparison: UpdateInput;
  refresh: () => void;
}) {
  const [open, setOpen] = useState(false);
  const [started, setStarted] = useState(false);
  const [selected, setSelected] = useState<string>();
  const [drafts, setDrafts] = useState<Partial<Record<string, Draft>>>({});
  const [attempt, setAttempt] = useState<Submission>();
  const [missingReply, setMissingReply] = useState(false);
  const [newBranchSelected, setNewBranchSelected] = useState<boolean>();
  const [newBranch, setNewBranch] = useState(suggestedBranch);
  const [publishedBranch, setPublishedBranch] = useState<string>();
  const [histories] = useState(() => new Map<string, EditorState>());
  const preview = useRequest<Preview>(started ? previewUrl : null, head.id);
  const mutation = useMutation(csrf, head);
  const update = preview.data?.update;
  const files = preview.data?.conflicts ?? [];
  const current = files.find((file) => file.path_hex === selected) ?? files[0];
  const draft =
    current &&
    (drafts[current.path_hex] ?? { text: current.text, resolved: false });
  const tableConflict =
    current && !url.includes("/upstream-pulls/") && tablePointer(current.path);
  const changed =
    preview.data &&
    (!update ||
      update.base_oid !== comparison.base_oid ||
      update.head_oid !== comparison.head_oid ||
      update.version !== comparison.version);
  const stale = Boolean(changed || mutation.code === "branch_update_changed");
  const retry =
    attempt && (mutation.status === undefined || mutation.status >= 500)
      ? attempt
      : undefined;
  const frozen = !!retry || !!publishedBranch || stale;
  const protectedHead = preview.data?.merge_blocked;
  const defaultHead = preview.data?.head_is_default;
  const createBranch = !!(protectedHead || (newBranchSelected ?? defaultHead));
  const resolved = files.filter(
    (file) => drafts[file.path_hex]?.resolved,
  ).length;
  const total = files.reduce(
    (size, file) =>
      size +
      new TextEncoder().encode(drafts[file.path_hex]?.text ?? file.text).length,
    0,
  );
  const tooLarge = total > 512 * 1024;
  const dirty = !publishedBranch && Object.values(drafts).some(Boolean);
  useEffect(() => {
    if (!dirty) return;
    const warn = (event: BeforeUnloadEvent) => event.preventDefault();
    window.addEventListener("beforeunload", warn);
    return () => window.removeEventListener("beforeunload", warn);
  }, [dirty]);
  const ready = files.length > 0 && resolved === files.length && !tooLarge;

  function resetError() {
    setAttempt(undefined);
    setMissingReply(false);
    mutation.reset();
  }

  async function apply() {
    if (
      mutation.pending ||
      stale ||
      !update ||
      !ready ||
      publishedBranch ||
      (createBranch && !newBranch.trim())
    )
      return;
    const input = retry ?? {
      ...update,
      resolutions: files.map(({ path_hex }) => ({
        path_hex,
        text: drafts[path_hex]?.text ?? "",
      })),
      ...(createBranch ? { new_branch: newBranch } : {}),
    };
    setAttempt(input);
    setMissingReply(false);
    const saved = await mutation.run<Publication | null>(url, "POST", input);
    setMissingReply(saved !== undefined && !saved?.commit);
    if (saved?.branch && saved.pull_updated === false) {
      setPublishedBranch(saved.branch);
      setAttempt(undefined);
    } else if (saved?.commit) {
      setOpen(false);
      setDrafts({});
      histories.clear();
      refresh();
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!mutation.pending) {
          setOpen(next);
          if (next) setStarted(true);
        }
      }}
    >
      <DialogTrigger asChild>
        <Button variant="outline" size="sm">
          Resolve conflicts
        </Button>
      </DialogTrigger>
      <DialogContent className="flex max-h-[96dvh] max-w-[96vw] flex-col gap-0 overflow-y-auto p-0 sm:max-w-[min(96vw,72rem)]">
        <DialogHeader className="shrink-0 gap-2 border-b px-4 py-3 pr-12 sm:px-5 sm:py-4 sm:pr-12">
          <DialogTitle className="flex items-center gap-2">
            <GitMerge aria-hidden className="size-5 text-warning" />
            Resolve conflicts
          </DialogTitle>
          <DialogDescription className="m-0! [overflow-wrap:anywhere]">
            Merge all changes from{" "}
            <code className="font-medium text-info">{baseName}</code>{" "}
            <code>{short(comparison.base_oid)}</code> into{" "}
            <code className="font-medium text-success">{headName}</code>{" "}
            <code>{short(comparison.head_oid)}</code>. The pull request stays
            open.
          </DialogDescription>
        </DialogHeader>
        <Result state={preview} timingLabel="conflicting files">
          {() =>
            current && draft && !changed ? (
              <div className="grid h-[min(64dvh,38rem)] min-h-80 min-w-0 grid-rows-[auto_minmax(0,1fr)] md:grid-cols-[15rem_minmax(0,1fr)] md:grid-rows-1">
                <div className="min-h-0 overflow-auto border-b px-3 py-3 md:border-r md:border-b-0">
                  <div className="mb-2 flex items-center justify-between gap-2 px-1 text-xs">
                    <strong>Conflicting files</strong>
                    <span className="text-muted-foreground" role="status">
                      {resolved} of {files.length} resolved
                    </span>
                  </div>
                  <ul
                    aria-label="Conflicting files"
                    className="flex gap-1 overflow-x-auto md:grid"
                  >
                    {files.map((file) => {
                      const active = file.path_hex === current.path_hex;
                      const done = drafts[file.path_hex]?.resolved;
                      return (
                        <li key={file.path_hex} className="min-w-0 shrink-0">
                          <Button
                            variant={active ? "secondary" : "ghost"}
                            size="sm"
                            aria-pressed={active}
                            className="h-auto w-full justify-start gap-2 py-2 text-left md:whitespace-normal"
                            onClick={() => setSelected(file.path_hex)}
                          >
                            {done ? (
                              <CheckCircle2
                                aria-hidden
                                className="text-success"
                              />
                            ) : (
                              <Circle aria-hidden className="text-warning" />
                            )}
                            <span className="break-all">{file.path}</span>
                            {done && <span className="sr-only">Resolved</span>}
                          </Button>
                        </li>
                      );
                    })}
                  </ul>
                  <p className="mt-4 hidden px-1 text-xs leading-5 text-muted-foreground md:block">
                    {tableConflict
                      ? "Review both appends, then stage the combined snapshot. For incompatible changes, resolve the table in your data engine."
                      : "Choose which lines to keep or edit the file directly. Remove all markers, then mark the file as resolved."}
                  </p>
                </div>
                <div className="flex min-h-0 min-w-0 flex-col">
                  <div className="flex items-center gap-2 border-b px-4 py-2 text-sm font-medium">
                    <FileCode2
                      aria-hidden
                      className="size-4 shrink-0 text-muted-foreground"
                    />
                    <span className="truncate" title={current.path}>
                      {current.path}
                    </span>
                    <div className="ml-auto flex shrink-0 items-center gap-3 text-xs">
                      <span className="text-success" title={headName}>
                        ● Head
                      </span>
                      <span className="text-info" title={baseName}>
                        ● Base
                      </span>
                    </div>
                  </div>
                  {tableConflict && update ? (
                    <AppendResolution
                      key={current.path_hex}
                      repo={head}
                      csrf={csrf}
                      url={url}
                      update={update}
                      file={current}
                      {...tableConflict}
                      disabled={frozen || mutation.pending}
                      resolved={draft.resolved}
                      onChange={(pointer) => {
                        resetError();
                        setDrafts((previous) => ({
                          ...previous,
                          [current.path_hex]: pointer
                            ? { text: pointer, resolved: true }
                            : undefined,
                        }));
                      }}
                    />
                  ) : (
                    <Suspense
                      fallback={
                        <p className="p-4" role="status">
                          Loading editor…
                        </p>
                      }
                    >
                      <ConflictEditor
                        key={current.path_hex}
                        fileId={current.path_hex}
                        path={current.path}
                        text={draft.text}
                        histories={histories}
                        frozen={frozen}
                        resolved={draft.resolved}
                        onEdit={(text) => {
                          if (frozen) return;
                          resetError();
                          setDrafts({
                            ...drafts,
                            [current.path_hex]: { text, resolved: false },
                          });
                        }}
                        onResolve={() => {
                          setDrafts({
                            ...drafts,
                            [current.path_hex]: { ...draft, resolved: true },
                          });
                          const next = files.find(
                            (file) =>
                              file.path_hex !== current.path_hex &&
                              !drafts[file.path_hex]?.resolved,
                          );
                          if (next) setSelected(next.path_hex);
                        }}
                      />
                    </Suspense>
                  )}
                </div>
              </div>
            ) : (
              <p className="p-5" role="alert">
                {changed
                  ? "The comparison changed. Refresh the pull request before resolving conflicts."
                  : "No conflicts were found. Refresh the comparison to update the branch."}
              </p>
            )
          }
        </Result>
        <div className="grid shrink-0 gap-2 border-t bg-muted/50 px-4 py-3 [&_p]:m-0">
          {preview.error && (
            <p>
              For binary, structural or oversized conflicts, merge the base into
              the head with Git and push the updated branch.
            </p>
          )}
          {tooLarge && (
            <p role="alert">
              Resolved files must total at most 512 KiB. Shorten the files or
              resolve them with Git.
            </p>
          )}
          {publishedBranch && (
            <p role="alert">
              Created{" "}
              <Link href={repoHref(head, { rev: publishedBranch })}>
                {publishedBranch.replace(/^refs\/heads\//, "")}
              </Link>
              . The pull request or branch tips changed before Crab could switch
              the head.
            </p>
          )}
          {(mutation.error || missingReply) && (
            <p role="alert" className="text-destructive">
              {mutation.error ??
                "The reply was lost. Retry the original merge to recover its result."}
            </p>
          )}
          {ready &&
            !stale &&
            !publishedBranch &&
            (protectedHead || defaultHead) && (
              <p className="m-0! flex items-start gap-2 [overflow-wrap:anywhere] text-warning">
                <ShieldAlert className="size-4 shrink-0" />
                {protectedHead
                  ? "Branch rules prevent a merge commit on this head. Create a new branch to update the pull request."
                  : `${headName} is the default branch. Creating a new branch keeps it unchanged.`}
              </p>
            )}
          <div className="flex flex-wrap items-center justify-between gap-3">
            {ready && !stale && !publishedBranch ? (
              <div className="flex flex-wrap items-center gap-3">
                <label className="flex items-center gap-2">
                  <Checkbox
                    checked={createBranch}
                    disabled={frozen || protectedHead}
                    onCheckedChange={(checked) => {
                      setNewBranchSelected(checked === true);
                      resetError();
                    }}
                  />
                  Create a branch and update this pull request
                </label>
                {createBranch && (
                  <Input
                    aria-label="Branch name"
                    className="w-52"
                    value={newBranch}
                    readOnly={frozen}
                    onChange={(event) => {
                      setNewBranch(event.target.value);
                      resetError();
                    }}
                  />
                )}
              </div>
            ) : (
              !publishedBranch &&
              !stale &&
              files.length > 0 && (
                <span className="hidden text-sm text-muted-foreground sm:inline">
                  Mark every file as resolved to commit the merge.
                </span>
              )
            )}
            <div className="ml-auto flex flex-wrap items-center gap-2">
              {(stale || preview.error || !files.length || publishedBranch) && (
                <Button
                  variant="outline"
                  disabled={mutation.pending || preview.loading}
                  onClick={() => {
                    if (
                      dirty &&
                      !window.confirm(
                        "Discard your edits and refresh the comparison?",
                      )
                    )
                      return;
                    setOpen(false);
                    setStarted(false);
                    setDrafts({});
                    histories.clear();
                    resetError();
                    refresh();
                  }}
                >
                  <RefreshCw /> Refresh comparison
                </Button>
              )}
              <Button
                className="bg-success text-white hover:bg-success/90 dark:text-background"
                disabled={
                  !ready ||
                  stale ||
                  mutation.pending ||
                  !!publishedBranch ||
                  (createBranch && !newBranch.trim())
                }
                onClick={() => void apply()}
              >
                <GitMerge />
                {mutation.pending
                  ? "Committing…"
                  : retry
                    ? "Retry commit"
                    : createBranch && ready
                      ? "Create branch and update PR"
                      : "Commit merge"}
              </Button>
            </div>
          </div>
        </div>
      </DialogContent>
    </Dialog>
  );
}
