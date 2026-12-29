import { useContext, useEffect, useState } from "react";
import { HistoryIcon } from "lucide-react";
import { useMutation } from "@/components/discussion/mutations";
import {
  RecoveryDetails,
  RecoveryPanel,
} from "@/components/request/recovery-panel";
import { Button } from "@/components/ui/button";
import { endpoint, type Repository } from "@/lib/api";
import { RequestIdentity } from "@/lib/request-lifetime";
import { submissionJournal } from "@/lib/submission-journal";

type Saved = { account: string; body: string };
type Result = { committed: true } | { committed: false; schema_id: number };
const journal = submissionJournal<Saved>("table", (saved, account) => {
  if (saved.account === account && typeof saved.body === "string") {
    const input = JSON.parse(saved.body);
    if (
      typeof input?.reference === "string" &&
      input.reference.startsWith("refs/heads/") &&
      /^[a-f0-9]{40}$/.test(input.expected_head) &&
      typeof input.request_id === "string" &&
      typeof input.change?.kind === "string" &&
      typeof input.change.namespace === "string" &&
      (input.change.name === undefined ||
        typeof input.change.name === "string") &&
      !input.preview
    )
      return { account, body: saved.body };
  }
  throw new Error(
    "Cannot read the saved table request. Review the branch before clearing it.",
  );
});

const changed = new EventTarget();

export function useTableWrite(repo: Repository, csrf: string) {
  const identity = useContext(RequestIdentity);
  const scope = JSON.stringify([identity, repo.id]);
  const mutation = useMutation(csrf, repo);
  const [sent, setSent] = useState<Saved>();
  const [issue, setIssue] = useState<string>();
  function forget(saved: Saved | string) {
    try {
      if (typeof saved === "string") journal.discardRaw(scope, saved);
      else journal.remove(saved);
      setSent(undefined);
      setIssue(undefined);
      changed.dispatchEvent(new Event("change"));
      return true;
    } catch (error) {
      setIssue(String(error));
      return false;
    }
  }
  useEffect(() => {
    // A changed head or validation refusal settles the attempt. A lost
    // response, expired session or proxy error leaves the exact bytes intact.
    if (
      sent?.account === scope &&
      !mutation.pending &&
      [400, 409, 422].includes(mutation.status ?? 0)
    ) {
      forget(sent);
    }
  }, [sent, mutation.pending, mutation.status, scope]);
  async function submit(input: object, prepared?: string) {
    setIssue(undefined);
    let checkpoint: Saved | undefined;
    const result = await mutation.run<Result>(
      endpoint(repo, "tables"),
      "POST",
      input,
      repo,
      {
        prepared,
        current: () => true,
        save(body) {
          if (!identity) throw new Error("Sign in before changing a table.");
          const saved = { account: scope, body };
          journal.save(saved);
          checkpoint = saved;
          setSent(saved);
          changed.dispatchEvent(new Event("change"));
        },
      },
    );
    if (result?.committed && checkpoint && !forget(checkpoint)) return;
    if (result === null && checkpoint)
      setIssue(
        "The server response could not be read. Check the branch before retrying.",
      );
    return result;
  }
  const error = issue ?? mutation.error;
  return {
    ...mutation,
    scope,
    submit,
    forget,
    error,
    uncertain: !!error && sent?.account === scope,
  };
}

export function TableRecovery({
  repo,
  csrf,
  refresh,
}: {
  repo: Repository;
  csrf: string;
  refresh: () => void;
}) {
  const mutation = useTableWrite(repo, csrf);
  const [discard, setDiscard] = useState<string>();
  const [, reload] = useState(0);
  useEffect(() => {
    const refresh = () => {
      setDiscard(undefined);
      reload((n) => n + 1);
    };
    changed.addEventListener("change", refresh);
    return () => changed.removeEventListener("change", refresh);
  }, []);
  let saved: Saved | null = null;
  let raw: string | null | undefined;
  try {
    raw = journal.raw(mutation.scope);
    saved = journal.read(mutation.scope);
  } catch {
    if (raw == null)
      return (
        <p role="alert" className="text-sm text-destructive">
          Enable browser session storage to recover or submit table writes.
        </p>
      );
  }
  if (raw == null)
    return mutation.error ? (
      <p role="alert" className="text-sm text-destructive">
        {mutation.error}
      </p>
    ) : null;
  const record = raw;
  const confirm = discard === record;
  const request = saved && JSON.parse(saved.body);
  const change = request?.change;
  return (
    <RecoveryPanel
      title={request ? "Unconfirmed table write" : "Unreadable table write"}
      icon={<HistoryIcon />}
      label="Recover write"
      count={1}
      alert
    >
      <div className="space-y-3 p-4 wrap-anywhere">
        {request ? (
          <>
            <p className="font-medium">
              <span className="capitalize">
                {change.kind.replaceAll("_", " ")}
              </span>{" "}
              · {[change.namespace, change.name].filter(Boolean).join(".")}
            </p>
            <p>
              Retry sends the original request to{" "}
              <strong>{request.reference.slice(11)}</strong>. It may commit the
              change if the first attempt never arrived.
            </p>
            <RecoveryDetails
              label="Review request"
              values={[
                ["Commit", request.expected_head],
                ["Request ID", request.request_id],
                ["Changes", JSON.stringify(change)],
              ]}
            />
          </>
        ) : (
          <>
            <p role="alert">
              This tab’s saved request is unreadable. Check the branch history
              before discarding it. No retry was sent.
            </p>
            <RecoveryDetails
              label="Inspect saved record"
              values={[["Record", record]]}
            />
          </>
        )}
        {mutation.error && (
          <p role="alert" className="text-destructive">
            {mutation.error}
          </p>
        )}
        {confirm && (
          <p>
            Check the branch first. Clearing this tab’s copy cannot undo a
            commit.
          </p>
        )}
        <div className="flex flex-wrap gap-2">
          {saved && (
            <Button
              disabled={mutation.pending}
              onClick={async () => {
                const result = await mutation.submit({}, saved.body);
                if (result?.committed) refresh();
              }}
            >
              Retry original write
            </Button>
          )}
          <Button
            variant={confirm ? "destructive" : "outline"}
            disabled={mutation.pending}
            onClick={() => {
              if (!confirm) return setDiscard(record);
              if (mutation.forget(record)) mutation.reset();
            }}
          >
            {confirm ? "Confirm discard" : "Discard"}
          </Button>
        </div>
      </div>
    </RecoveryPanel>
  );
}
