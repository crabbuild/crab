import { ChevronDownIcon, FileIcon, SyncIcon } from "@primer/octicons-react";
import { useImperativeHandle, useReducer, useRef, useState } from "react";
import { useMutation } from "@/components/discussion/mutations";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import type { BranchRetarget } from "@/features/repository/refs";
import { short } from "@/lib/format";
import type { PullRequest } from "./model";
import { branch } from "./presentation";
import { ResolveConflicts } from "./resolve-conflicts";

export interface UpdateInput {
  request_id: string;
  version: number;
  base_oid: string;
  head_oid: string;
}

type Submission = UpdateInput & { method?: "rebase" };

type ConflictCheck = "checking" | "conflict" | "changed" | "unknown";

// Fork writers can resolve conflicts without permission to merge upstream.
// Only upstream mergers need the separate base-retarget check.
export function useBranchPreview(repo: Repository, pull?: PullRequest) {
  const head = pull?.head_repository ?? repo;
  const scope = pull?.head_repository ? "upstream-pulls" : "pulls";
  const action = `${scope}/${pull?.number}/update-branch`;
  const url = endpoint(head, action);
  const previewUrl = endpoint(head, action, { conflicts: "true" });
  const checkTarget =
    pull &&
    (pull.can_update_branch || !!pull.head_repository) &&
    !pull.merge_pending &&
    (pull.can_merge || !!pull.merge_requirements.bypass_options?.length);
  const check =
    pull?.can_update_branch && (!!pull.head_repository || checkTarget);
  const revision = pull && `${pull.version}:${pull.base_oid}:${pull.head_oid}`;
  const preview = useRequest<{
    update: UpdateInput | null;
    rebase_blocked?: boolean;
    conflicts?: { path: string; path_hex: string }[];
  }>(
    pull?.can_update_branch ? (check ? previewUrl : url) : null,
    head.id,
    undefined,
    { revision },
  );
  // useRequest retains the last response during a revision refresh, including
  // clean comparisons with no update object to identify the old tips.
  const current = preview.revision === revision;
  const update = current ? preview.data?.update : undefined;
  const changed =
    !!update &&
    (update.base_oid !== pull?.base_oid ||
      update.head_oid !== pull.head_oid ||
      update.version !== pull.version);
  let conflict: ConflictCheck | undefined;
  if (check) {
    if (!current || preview.loading) conflict = "checking";
    else if (changed) conflict = "changed";
    else if (
      preview.code === "branch_update_conflict" ||
      preview.data?.conflicts?.length
    )
      conflict = "conflict";
    else if (preview.error) conflict = "unknown";
  }

  // A parent can merge without changing either tip on its child. Recheck
  // the exact branch and commit when opening the confirmation form.
  const [attempt, checkBase] = useReducer((n: number) => n + 1, 0);
  const destination = useRequest<{ retarget: BranchRetarget | null }>(
    checkTarget
      ? endpoint(repo, "branches/deletion", {
          name: branch(pull.base_ref),
          expected_oid: pull.base_oid,
        })
      : null,
    repo.id,
    undefined,
    { revision: attempt },
  );
  const target = destination.data?.retarget;
  const parent =
    pull && target?.pulls.includes(pull.number) ? target : undefined;
  const reviewRebase =
    useRef<(trigger: HTMLButtonElement, dependents: number[]) => void>(null);
  return {
    reviewRebase,
    url,
    previewUrl,
    preview,
    update,
    changed,
    conflict,
    parent,
    checkBase,
    checkingBase: checkTarget && destination.revision !== attempt,
    baseError: destination.error,
  };
}

export type BranchPreview = ReturnType<typeof useBranchPreview> & {
  stackParent?: number;
};

export function BranchUpdate({
  repo,
  pull,
  csrf,
  comparison,
  refresh,
}: {
  repo: Repository;
  pull: PullRequest;
  csrf: string;
  comparison: BranchPreview;
  refresh: () => void;
}) {
  const head = pull.head_repository ?? repo;
  const baseName = pull.head_repository
    ? `${repo.owner}/${repo.name}:${branch(pull.base_ref)}`
    : branch(pull.base_ref);
  const headName = pull.head_repository
    ? `${head.owner}/${head.name}:${branch(pull.head_ref)}`
    : branch(pull.head_ref);
  const { url, previewUrl, preview, update, changed, conflict } = comparison;
  const mutation = useMutation(csrf, head);
  const [missingReply, setMissingReply] = useState(false);
  const [attempt, setAttempt] = useState<Submission>();
  const [confirmation, setConfirmation] = useState<UpdateInput>();
  const [dependents, setDependents] = useState<number[]>([]);
  const returnFocus = useRef<HTMLButtonElement | null>(null);
  const panel = useRef<HTMLElement>(null);
  const options = useRef<HTMLButtonElement>(null);
  const retry =
    attempt && (mutation.status === undefined || mutation.status >= 500)
      ? attempt
      : undefined;
  const failure =
    mutation.error ??
    (missingReply
      ? "The response was lost. Retry this update to recover a possible completed write."
      : conflict === "conflict"
        ? undefined
        : preview.error);
  const rebaseBlocked = preview.data?.rebase_blocked === true;
  // Both entry points must share the same write, recovery and confirmation state.
  useImperativeHandle(comparison.reviewRebase, () => (trigger, children) => {
    if (
      !update ||
      changed ||
      conflict ||
      rebaseBlocked ||
      failure ||
      retry ||
      mutation.pending ||
      mutation.code === "branch_update_conflict"
    ) {
      panel.current?.focus();
      return;
    }
    returnFocus.current = trigger;
    setDependents(children);
    setConfirmation(update);
  });
  const resolving =
    conflict === "conflict" || mutation.code === "branch_update_conflict";
  if (!update && !failure && !retry) return null;

  function refreshed() {
    mutation.reset();
    setMissingReply(false);
    setAttempt(undefined);
    setConfirmation(undefined);
    preview.retry();
    refresh();
  }

  async function apply(input: Submission) {
    setAttempt(input);
    setMissingReply(false);
    const saved = await mutation.run<{ commit: string } | null>(
      url,
      "POST",
      input,
    );
    setMissingReply(saved !== undefined && !saved?.commit);
    if (saved?.commit) refreshed();
    else if (input.method === "rebase") panel.current?.focus();
  }

  if (update && !changed && resolving) {
    const files = preview.data?.conflicts;
    return (
      <section
        ref={panel}
        tabIndex={-1}
        aria-label="Resolve branch conflicts"
        className="flex flex-wrap items-start justify-between gap-3 border-t p-4"
      >
        {files?.length ? (
          <ul
            className="grid min-w-0 gap-1 text-sm"
            aria-label="Conflicting files"
          >
            {files.map((file) => (
              <li
                key={file.path_hex}
                className="flex items-start gap-2 break-all"
              >
                <FileIcon className="mt-0.5 shrink-0 text-muted-foreground" />
                {file.path}
              </li>
            ))}
          </ul>
        ) : (
          <span className="break-words">
            Changes from <code>{baseName}</code> conflict with{" "}
            <code>{headName}</code>.
          </span>
        )}
        <ResolveConflicts
          url={url}
          previewUrl={previewUrl}
          head={head}
          baseName={baseName}
          headName={headName}
          suggestedBranch={`resolve-pr-${pull.number}`}
          csrf={csrf}
          comparison={update}
          refresh={refreshed}
        />
      </section>
    );
  }

  return (
    <section
      ref={panel}
      aria-label="Update pull request branch"
      tabIndex={-1}
      className="grid gap-2 border-t p-4 sm:grid-cols-[1fr_auto] sm:items-center"
    >
      <div className="min-w-0 text-sm">
        {update && (
          <p className="[overflow-wrap:anywhere]">
            Bring changes from <code>{baseName}</code> at{" "}
            <code>{short(update.base_oid)}</code> into <code>{headName}</code>.
          </p>
        )}
        {changed && (
          <p role="alert">The comparison changed. Refresh before updating.</p>
        )}
        {update &&
          !conflict &&
          !changed &&
          !rebaseBlocked &&
          !failure &&
          !retry && (
            <p className="mt-1 text-muted-foreground">
              For linear history, select Update with rebase from Branch update
              options.
            </p>
          )}
        {update && !conflict && rebaseBlocked && (
          <p>A branch rule blocks rebasing here.</p>
        )}
        {failure && (
          <p role="alert" className="text-destructive">
            {failure}
          </p>
        )}
      </div>
      <div className="flex flex-wrap gap-2">
        {retry ? (
          <Button
            variant="outline"
            size="sm"
            disabled={mutation.pending}
            onClick={() => void apply(retry)}
          >
            <SyncIcon />
            {retry.method === "rebase"
              ? mutation.pending
                ? "Rebasing…"
                : "Retry rebase"
              : mutation.pending
                ? "Updating…"
                : "Update branch"}
          </Button>
        ) : update && !changed ? (
          <div className="inline-flex">
            <Button
              variant="outline"
              size="sm"
              className={rebaseBlocked ? undefined : "rounded-r-none"}
              onClick={() => void apply(update)}
            >
              <SyncIcon /> Update branch
            </Button>
            {!rebaseBlocked && (
              <DropdownMenu>
                <DropdownMenuTrigger asChild>
                  <Button
                    ref={options}
                    variant="outline"
                    size="sm"
                    className="rounded-l-none border-l-0 px-2"
                    aria-label="Branch update options"
                  >
                    <ChevronDownIcon />
                  </Button>
                </DropdownMenuTrigger>
                <DropdownMenuContent
                  align="end"
                  onCloseAutoFocus={(event) => {
                    if (confirmation) event.preventDefault();
                  }}
                >
                  <DropdownMenuItem onSelect={() => setConfirmation(update)}>
                    Update with rebase
                  </DropdownMenuItem>
                </DropdownMenuContent>
              </DropdownMenu>
            )}
          </div>
        ) : null}
        {(changed || failure) && (
          <Button
            variant="ghost"
            size="sm"
            disabled={mutation.pending}
            onClick={refreshed}
          >
            Refresh comparison
          </Button>
        )}
      </div>
      <Dialog
        open={!!confirmation}
        onOpenChange={(next) => {
          if (!next) setConfirmation(undefined);
        }}
      >
        <DialogContent
          onCloseAutoFocus={(event) => {
            event.preventDefault();
            const trigger = returnFocus.current;
            (trigger?.isConnected
              ? trigger
              : (options.current ?? panel.current)
            )?.focus();
            returnFocus.current = null;
            setDependents([]);
          }}
        >
          <DialogHeader>
            <DialogTitle>Rebase branch</DialogTitle>
            <DialogDescription>
              Replay <code>{headName}</code> at{" "}
              <code>{short(confirmation?.head_oid ?? "")}</code> onto{" "}
              <code>{baseName}</code> at{" "}
              <code>{short(confirmation?.base_oid ?? "")}</code>. This rewrites
              the head branch history and changes its commit IDs.
            </DialogDescription>
          </DialogHeader>
          <ol className="list-decimal space-y-1 pl-5 text-sm">
            <li>
              Confirm the target branch above. If a parent PR merged, check
              whether this PR still targets its branch.
            </li>
            <li>
              After rebasing, review the new diff and checks. Update dependent
              branches in stack order.
              {dependents.length > 0 && (
                <> Start with {dependents.map((n) => "#" + n).join(", ")}.</>
              )}
            </li>
          </ol>
          <DialogFooter>
            <Button
              variant="outline"
              onClick={() => setConfirmation(undefined)}
            >
              Cancel
            </Button>
            <Button
              disabled={changed || rebaseBlocked || mutation.pending}
              onClick={() => {
                if (!confirmation) return;
                setConfirmation(undefined);
                void apply({ ...confirmation, method: "rebase" });
              }}
            >
              Rebase branch
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </section>
  );
}
