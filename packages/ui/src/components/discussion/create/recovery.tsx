import { RequestIdentity } from "@/lib/request-lifetime";
import { useContext, useEffect, useRef, useState } from "react";
import { endpoint } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
import { Button } from "@/components/ui/button";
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
}: {
  recordKey: string;
  account: string;
  csrf: string;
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
            rev: record.draft.pull?.heads[origin.id],
          })
        : repoHref(record.repo, {
            view: "pulls",
            pull: "new",
            repository_id: record.repo.id,
          }));
  return (
    <div className="mt-3 flex flex-wrap items-center gap-2 rounded-lg border p-3 text-sm">
      <p className="min-w-0 flex-1 break-words">
        {source
          ? `${source.repo.owner}/${source.repo.name}: ${source.draft.title || "Untitled draft"}`
          : "A saved discussion record could not be read. Its original bytes are retained."}
      </p>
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
          <Link href={resumeHref ?? undefined}>Open saved draft</Link>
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
                issue: "new",
                repository_id: record.repo.id,
                template: record.draft.issue.template?.file ?? "blank",
              })}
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
        >
          View confirmed {record.kind === "issues" ? "issue" : "pull request"} #
          {record.completed.number}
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
      <p role="alert" className="notice error">
        Browser storage is unavailable. Saved discussion recovery cannot be
        inspected until site storage is allowed.
      </p>
    );
  }
  if (!keys.length) return null;
  return (
    <details className="mx-auto my-4 w-full max-w-6xl px-4 sm:px-8">
      <summary className="cursor-pointer text-sm font-medium">
        Saved discussion drafts and submissions ({keys.length})
      </summary>
      <p className="mt-2 text-sm text-muted-foreground">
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
        />
      ))}
    </details>
  );
}
