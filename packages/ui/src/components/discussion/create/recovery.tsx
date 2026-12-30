import { RequestIdentity } from "@/lib/request-lifetime";
import { useContext, useEffect, useRef, useState } from "react";
import { AlertIcon, FileIcon, XIcon } from "@primer/octicons-react";
import { endpoint } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
import { Button } from "@/components/ui/button";
import {
  Popover,
  PopoverContent,
  PopoverHeader,
  PopoverTitle,
  PopoverTrigger,
} from "@/components/ui/popover";
import { Link } from "@/components/navigation/link";
import { useMutation } from "../mutations";
import {
  changed,
  listRecords,
  readRecord,
  removeRecord,
  writeRecord,
} from "./storage";

function SavedCreation({
  recordKey,
  account,
  csrf,
  onNavigate,
}: {
  recordKey: string;
  account: string;
  csrf: string;
  onNavigate?: () => void;
}) {
  const activeAccount = useContext(RequestIdentity);
  const liveAccount = useRef(activeAccount);
  liveAccount.current = activeAccount;
  const mutation = useMutation(csrf, null);
  const [error, setError] = useState<string>();
  let raw: string | null = null;
  let record: ReturnType<typeof readRecord> = null;
  try {
    raw = sessionStorage.getItem(recordKey);
    record = readRecord(recordKey, account);
  } catch {
    /* Retain and export unreadable records without applying them. */
  }
  async function recover() {
    if (liveAccount.current !== account) return;
    try {
      let captured = readRecord(recordKey, account);
      let content = sessionStorage.getItem(recordKey);
      if (!captured?.attempt || content === null || captured.completed) return;
      const saved = await mutation.run<{
        number: number;
        issue_type_version?: number;
        transferred?: boolean;
      }>(
        endpoint(captured.repo, captured.kind),
        "POST",
        captured.attempt,
        captured.repo,
        {
          prepared: captured.prepared,
          current: () => liveAccount.current === account,
          save: (prepared) => {
            if (!captured) return;
            const next = { ...captured, prepared };
            content = writeRecord(next, content);
            captured = next;
          },
        },
      );
      if (!saved || liveAccount.current !== account) return;
      if (!Number.isSafeInteger(saved.number) || saved.number < 1)
        throw new Error(
          "The result did not identify the created discussion. The original submission is retained.",
        );
      // Keep the confirmed result visible after route/access changes. Clearing
      // this exact record is an explicit action, never an uncertain-write reset.
      writeRecord(
        {
          ...captured,
          completed: {
            number: saved.number,
            issue_type_version: saved.issue_type_version,
            transferred: saved.transferred === true,
          },
        },
        content,
      );
    } catch (cause) {
      setError(
        cause instanceof Error
          ? cause.message
          : "Discussion recovery storage is unavailable.",
      );
    }
  }
  if (raw === null) return null;
  const source = record;
  const origin = record?.draft.pull?.origin;
  const link = record?.draft.pull?.link;
  const resumeHref =
    record &&
    (record.kind === "issues"
      ? repoHref(record.repo, {
          view: "issues",
          issue: "new",
          repository_id: record.repo.id,
          template: record.draft.issue?.template?.file ?? "blank",
        })
      : origin
        ? repoHref(origin, {
            view: "fork-compare",
            repository_id: origin.id,
            rev: link?.head,
          })
        : repoHref(record.repo, {
            view: "pulls",
            pull: "new",
            base: link?.base,
            head: link?.head,
            stack_base: link?.head ? undefined : link?.base,
            repository_id: record.repo.id,
          }));
  return (
    <div className="mt-3 flex flex-col gap-2 rounded-md border p-2.5 text-sm">
      <p className="min-w-0 break-words">
        {source
          ? `${source.repo.owner}/${source.repo.name}: ${source.draft.title || (link?.head ? `Untitled draft for ${link.head}` : "Untitled draft")}`
          : "A saved discussion record could not be read. Its original bytes are retained."}
      </p>
      <div className="flex flex-wrap items-center gap-1.5">
        {raw !== null && (
          <Button variant="ghost" size="sm" asChild>
            <a
              download="crab-discussion-recovery.json"
              href={`data:application/json;charset=utf-8,${encodeURIComponent(raw)}`}
            >
              Export saved discussion
            </a>
          </Button>
        )}
        {record && !record.completed && (
          <Button variant="outline" size="sm" asChild>
            <Link href={resumeHref ?? undefined} onClick={onNavigate}>
              Open saved draft
            </Link>
          </Button>
        )}
        {record?.attempt && record.prepared && !record.completed && (
          <Button
            size="sm"
            disabled={mutation.pending}
            onClick={() => void recover()}
          >
            {mutation.pending
              ? "Recovering…"
              : record.kind === "issues"
                ? "Recover saved issue"
                : "Recover saved pull request"}
          </Button>
        )}
        {record?.completed &&
          record.kind === "issues" &&
          record.draft.issue &&
          (record.draft.issue.settings.type ||
            record.draft.issue.settings.projects.length > 0) && (
            <Button variant="outline" size="sm" asChild>
              <Link
                href={repoHref(record.repo, {
                  view: "issues",
                  issue: String(record.completed.number),
                  repository_id: record.repo.id,
                  template: record.draft.issue.template?.file ?? "blank",
                })}
                onClick={onNavigate}
              >
                Finish issue settings
              </Link>
            </Button>
          )}
        {record?.completed && (
          <Link
            href={repoHref(
              record.repo,
              record.kind === "issues"
                ? {
                    view: "issues",
                    issue: String(record.completed.number),
                    repository_id: record.repo.id,
                  }
                : {
                    view: "pulls",
                    pull: String(record.completed.number),
                    repository_id: record.repo.id,
                  },
            )}
            onClick={onNavigate}
          >
            View confirmed {record.kind === "issues" ? "issue" : "pull request"}{" "}
            #{record.completed.number}
          </Link>
        )}
        {record && (!record.attempt || record.completed) && (
          <Button
            variant="ghost"
            size="sm"
            onClick={() => {
              try {
                if (raw !== null) removeRecord(recordKey, raw);
              } catch (cause) {
                setError(
                  cause instanceof Error
                    ? cause.message
                    : "The draft could not be discarded.",
                );
              }
            }}
          >
            {record.completed
              ? record.draft.issue &&
                (record.draft.issue.settings.type ||
                  record.draft.issue.settings.projects.length > 0)
                ? "Discard remaining issue settings"
                : "Clear confirmed submission"
              : "Discard saved discussion"}
          </Button>
        )}
      </div>
      {(error || mutation.error) && (
        <p className="w-full text-destructive" role="alert">
          {error ?? mutation.error} The original submission is retained until
          its outcome can be confirmed.
        </p>
      )}
    </div>
  );
}
export function DiscussionRecovery({ csrf }: { csrf: string }) {
  const account = useContext(RequestIdentity);
  const [, refresh] = useState(0);
  const [open, setOpen] = useState(false);
  useEffect(() => {
    const update = () => refresh((value) => value + 1);
    window.addEventListener(changed, update);
    return () => window.removeEventListener(changed, update);
  }, []);
  if (!account) return null;
  let keys: string[];
  try {
    keys = listRecords(account);
  } catch {
    return (
      <>
        <span role="alert" className="sr-only">
          Browser storage is unavailable. Saved discussion recovery cannot be
          inspected until site storage is allowed.
        </span>
        <Popover open={open} onOpenChange={setOpen}>
          <PopoverTrigger asChild>
            <Button
              variant="outline"
              size="sm"
              className="h-7 gap-1.5 border-destructive/40 bg-background/60 px-2 text-xs text-destructive"
              aria-label="Browser storage is unavailable"
            >
              <AlertIcon size={14} aria-hidden="true" />
              <span>Storage error</span>
            </Button>
          </PopoverTrigger>
          <PopoverContent
            align="end"
            sideOffset={8}
            collisionPadding={16}
            aria-label="Saved discussion recovery storage error"
            className="w-80 max-w-[calc(100vw-2rem)] p-3.5 text-sm"
          >
            <p className="text-destructive">
              Browser storage is unavailable. Saved discussion recovery cannot
              be inspected until site storage is allowed.
            </p>
          </PopoverContent>
        </Popover>
      </>
    );
  }
  if (!keys.length) return null;
  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        <Button
          variant="outline"
          size="sm"
          className="h-7 gap-1.5 bg-background/60 px-2 text-xs text-muted-foreground hover:text-foreground"
          aria-label={`Saved discussion drafts and submissions (${keys.length})`}
        >
          <FileIcon size={14} aria-hidden="true" />
          <span className="hidden sm:inline">Drafts</span>
          <span className="rounded-full bg-muted px-1.5 text-[11px] font-medium text-foreground">
            {keys.length}
          </span>
        </Button>
      </PopoverTrigger>
      <PopoverContent
        align="end"
        sideOffset={8}
        collisionPadding={16}
        aria-label="Saved discussion drafts and submissions"
        className="max-h-[70vh] w-[min(30rem,calc(100vw-2rem))] overflow-y-auto p-0"
      >
        <PopoverHeader className="flex-row items-center justify-between border-b px-3.5 py-2.5">
          <PopoverTitle>
            Saved discussion drafts and submissions ({keys.length})
          </PopoverTitle>
          <Button
            variant="ghost"
            size="icon-xs"
            aria-label="Close saved discussions"
            onClick={() => setOpen(false)}
          >
            <XIcon />
          </Button>
        </PopoverHeader>
        <div className="p-3.5">
          <p className="text-xs text-muted-foreground">
            Saved in this tab for your account. A missing reply or access denial
            does not prove a write failed. Recovery always uses the original
            repository identity and command.
          </p>
          {keys.map((key) => (
            <SavedCreation
              key={key}
              recordKey={key}
              account={account}
              csrf={csrf}
              onNavigate={() => setOpen(false)}
            />
          ))}
        </div>
      </PopoverContent>
    </Popover>
  );
}
