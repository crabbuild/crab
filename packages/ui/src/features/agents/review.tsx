import { useEffect, useMemo, useState } from "react";
import { parseDiffFromFile } from "@pierre/diffs";
import { FileDiff } from "@pierre/diffs/react";
import { Link } from "@/components/navigation/link";
import { Button } from "@/components/ui/button";
import { endpoint, request, type Repository } from "@/lib/api";
import type {
  AgentChanges,
  AgentEvent,
  AgentFile,
  AgentText,
  AgentSessionView,
} from "@/lib/contracts";
import { repoHref } from "@/lib/repository-route";
import { useRequestLifetime } from "@/lib/request-lifetime";
import { CommandReview } from "./commands";
import { Preview } from "./preview";

type ReviewedFile = Omit<AgentFile, "before" | "after"> & {
  before: string | null;
  after: string | null;
};
export type ReviewChanges = Omit<AgentChanges, "files"> & {
  files: ReviewedFile[];
};

async function reviewedText(value: AgentText | null) {
  if (value === null || typeof value === "string") return value;
  const { zlib, bytes } = value;
  if (
    typeof zlib !== "string" ||
    zlib.length > 23 * 1024 ||
    !Number.isSafeInteger(bytes) ||
    bytes < 1 ||
    bytes > 64 * 1024
  )
    throw new Error("Invalid file size.");
  const compressed = Uint8Array.from(atob(zlib), (c) => c.charCodeAt(0));
  const reader = new Blob([compressed])
    .stream()
    .pipeThrough(new DecompressionStream("deflate"))
    .getReader();
  // Enforce the expansion limit while streaming, including the last
  // checksum read. Preserve a leading UTF-8 BOM in the exact contents.
  const buffer = new Uint8Array(bytes);
  let size = 0;
  for (;;) {
    const chunk = await reader.read();
    if (chunk.done) break;
    if (chunk.value.length > bytes - size) {
      await reader.cancel();
      throw new Error("File exceeds its declared size.");
    }
    buffer.set(chunk.value, size);
    size += chunk.value.length;
  }
  if (size !== bytes) throw new Error("Incomplete file.");
  return new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(
    buffer,
  );
}

// A partial diff must never reach approval or the app preview. Keep all
// reads bound to the same account, repository and request lifetime.
export async function loadChanges(
  ...[address, ...args]: Parameters<typeof request>
) {
  const url = new URL(address, window.location.origin);
  const result = await request<AgentChanges>(address, ...args);
  const first = result.data;
  const files: AgentFile[] = [];
  const count = first.file_count;
  if (
    String(first.revision) !== url.searchParams.get("revision") ||
    !Number.isSafeInteger(count) ||
    count < 0 ||
    count > 24
  )
    throw new Error("Invalid change summary.");
  let page = first;
  let original: AgentFile | undefined;
  for (;;) {
    // Never render a partial file as an addition or deletion. Only a
    // matching second response can advance the complete-file offset.
    const part = page.partial_file;
    if (part) {
      if (page.files.length || !part.expected_blob || files.length >= count)
        throw new Error("Invalid partial change.");
      if (original) {
        if (
          part.path !== original.path ||
          part.expected_blob !== original.expected_blob ||
          part.mode !== original.mode ||
          part.before !== null ||
          part.after == null
        )
          throw new Error("The file changed while loading.");
        files.push({ ...original, after: part.after });
        original = undefined;
      } else {
        if (part.before == null || part.after !== null)
          throw new Error("Missing original file.");
        original = part;
      }
    } else {
      if (original || (!page.files.length && count))
        throw new Error("Incomplete change list.");
      files.push(...page.files);
    }
    if (files.length >= count) break;
    url.searchParams.set("offset", String(files.length));
    if (original) url.searchParams.set("after", "true");
    else url.searchParams.delete("after");
    const { data } = await request<AgentChanges>(
      url.pathname + url.search,
      ...args,
    );
    if (
      data.file_count !== count ||
      data.revision !== first.revision ||
      data.workspace_revision !== first.workspace_revision ||
      data.digest !== first.digest ||
      data.current_head !== first.current_head ||
      data.branch_exists !== first.branch_exists ||
      data.request_id !== first.request_id ||
      data.commit !== first.commit ||
      data.pull !== first.pull
    )
      throw new Error("The review changed while loading.");
    page = data;
  }
  if (
    files.length !== count ||
    new Set(files.map((f) => f.path)).size !== count
  )
    throw new Error("Incomplete change list.");
  const reviewed: ReviewedFile[] = [];
  for (const file of files) {
    reviewed.push({
      ...file,
      before: await reviewedText(file.before),
      after: await reviewedText(file.after),
    });
  }
  return { ...result, data: { ...first, files: reviewed, partial_file: null } };
}

function Change({ file }: { file: ReviewedFile }) {
  const diff = useMemo(
    () =>
      parseDiffFromFile(
        { name: file.path, contents: file.before ?? "" },
        { name: file.path, contents: file.after ?? "" },
      ),
    [file],
  );
  return (
    <div className="min-w-0 overflow-hidden rounded-lg border">
      <h3 className="border-b bg-muted px-3 py-2 font-mono text-xs [overflow-wrap:anywhere]">
        {file.before === null ? "Add" : file.after === null ? "Delete" : "Edit"}{" "}
        {file.path} · {file.mode.toString(8)}
      </h3>
      {file.before !== file.after && (
        <FileDiff
          fileDiff={diff}
          options={{ diffStyle: "unified", disableFileHeader: true }}
        />
      )}
      <details className="px-3 py-2 text-xs">
        <summary>Exact contents</summary>
        {[file.before, file.after].map((text, i) => (
          <div key={i}>
            <strong>{i ? "After" : "Before"}</strong>
            <pre className="overflow-x-auto">
              {text === null ? "File absent" : JSON.stringify(text)}
            </pre>
          </div>
        ))}
      </details>
    </div>
  );
}

export function Review({
  account,
  repo,
  csrf,
  detail,
  changes,
  events,
  commandsAvailable,
  showResult,
  issueBlocked,
  reload,
  reconnect,
}: {
  account: string;
  repo: Repository;
  csrf: string;
  detail: AgentSessionView;
  changes: ReviewChanges;
  events: AgentEvent[];
  commandsAvailable: boolean;
  showResult: (seq: number) => void;
  issueBlocked: boolean;
  reload: () => void;
  reconnect: () => void;
}) {
  const capture = useRequestLifetime({ scope: repo.id, route: true });
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [approved, setApproved] = useState(false);
  const [preview, showPreview] = useState(false);
  const pages = changes.files.filter(
    (file) => file.after !== null && /\.html?$/i.test(file.path),
  );
  const { proposal, request_id, commit, pull, revision, digest } = changes;
  const stale = changes.current_head !== detail.source.commit;
  const occupied = changes.branch_exists && !commit;
  // A reply can disappear before the approval is even visible in /changes.
  // Retain just the request ID. The server owns the frozen proposal and the
  // two external identities once it accepts an approval from any tab.
  const key = JSON.stringify([
    "crab.agent.publication",
    account,
    repo.id,
    detail.session_id,
    revision,
  ]);
  const [saved, setSaved] = useState(() => {
    try {
      return sessionStorage.getItem(key);
    } catch {
      return null;
    }
  });
  const pending = request_id ?? saved;
  const [checked, setChecked] = useState<{
    id: string;
    commit: string | null;
  }>();
  const [rejected, setRejected] = useState(false);
  const verified =
    checked && checked.id === pending && checked.commit === commit;
  const canApprove = !stale && !occupied && !rejected && (!pending || verified);
  useEffect(() => {
    if (!request_id || !saved) return;
    try {
      if (sessionStorage.getItem(key) === saved) sessionStorage.removeItem(key);
    } catch {
      setError("Could not clear the local publication ID.");
    }
  }, [key, request_id, saved]);

  async function publish(action: "check" | "publish") {
    const lifetime = capture();
    const checking = action === "check";
    if (checking ? !pending : issueBlocked || !approved || !canApprove) return;
    const id = pending ?? crypto.randomUUID();
    if (!pending) {
      try {
        sessionStorage.setItem(key, id);
        setSaved(id);
      } catch {
        setError(
          "Allow browser session storage to save a recovery ID before publishing.",
        );
        return;
      }
    }
    setBusy(true);
    setApproved(false);
    setChecked(undefined);
    setError("");
    try {
      const path = "agents/sessions/" + detail.session_id + "/publish";
      const response = await lifetime.fetch(
        endpoint(repo, checking ? path + "/check" : path),
        {
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            "X-CSRF-Token": csrf,
            "X-Crab-Repository-Id": repo.id,
          },
          body: JSON.stringify({ request_id: id, revision, digest }),
        },
      );
      if (response.status === 409) {
        const body = await lifetime.read<{ error?: { code?: string } }>(() =>
          response.json(),
        );
        const code = body.error?.code;
        if (code === "comparison_changed" || code === "open_pull_exists") {
          setRejected(true);
          setError(
            code === "comparison_changed"
              ? "A branch moved or was deleted. Review the current comparison before opening another PR."
              : "A pull request already exists for these branches.",
          );
        } else {
          setError(
            "The comparison or approval changed. Check the saved result before retrying.",
          );
        }
      } else if (!response.ok) {
        setError(
          "Could not confirm publication. Check the saved result before retrying.",
        );
      } else if (checking) {
        const receipt = await lifetime.read<
          Pick<AgentChanges, "commit" | "pull">
        >(() => response.json());
        if (receipt.pull === null) setChecked({ id, commit: receipt.commit });
      }
    } catch {
      if (lifetime.current())
        setError("Reply lost. Check the saved result before retrying.");
    } finally {
      if (lifetime.current()) {
        setBusy(false);
        reload();
      }
    }
  }
  const canPreview =
    detail.status === "completed" &&
    (pages.length > 0 || (changes.browser_preview && changes.files.length > 0));
  return (
    <section
      className="grid min-w-0 gap-3 text-sm [overflow-wrap:anywhere]"
      aria-label="Review changes"
    >
      <div className="sticky top-0 z-10 flex flex-wrap items-center justify-between gap-2 border-b bg-background py-2">
        <h2 className="font-semibold">
          Changes · revision {changes.workspace_revision}
        </h2>
        {canPreview && (
          <Button
            size="sm"
            variant="outline"
            disabled={busy}
            aria-pressed={preview}
            onClick={() => {
              setApproved(false);
              showPreview(!preview);
            }}
          >
            {preview ? "Back to changes" : "Preview app"}
          </Button>
        )}
      </div>
      {preview && canPreview ? (
        <Preview
          repo={repo}
          detail={detail}
          files={pages}
          csrf={csrf}
          liveWorkspace={
            changes.browser_preview ? changes.workspace_revision : undefined
          }
          reconnect={reconnect}
        />
      ) : (
        <>
          <p>
            {repo.owner}/{repo.name} · {detail.source.branch} at{" "}
            {detail.source.commit}
          </p>
          <p>Current tip {changes.current_head ?? "unavailable"}</p>
          {changes.files.map((file) => (
            <Change file={file} key={file.path} />
          ))}
          <CommandReview
            events={events}
            revision={changes.workspace_revision}
            available={commandsAvailable}
            showResult={showResult}
          />
          {proposal && (
            <div className="grid gap-2 rounded-lg border p-4">
              <h3 className="font-semibold">Draft pull request</h3>
              <p>
                New branch <code>{changes.branch}</code>
              </p>
              <p>Commit message · {proposal.message}</p>
              <strong>{proposal.title}</strong>
              <p className="whitespace-pre-wrap">{proposal.body}</p>
              <p>Run independent checks before merging.</p>
              {commit && (
                <Link
                  className="underline"
                  href={repoHref(repo, { view: "commit", rev: commit })}
                >
                  Published commit {commit}
                </Link>
              )}
              {pull ? (
                <div className="flex flex-wrap gap-x-4 gap-y-2">
                  <Link
                    className="underline"
                    href={repoHref(repo, { view: "pulls", pull: String(pull) })}
                  >
                    Open pull request #{pull}
                  </Link>
                  <Link
                    className="underline"
                    href={repoHref(repo, {
                      view: "pulls",
                      pull: String(pull),
                      pull_tab: "checks",
                    })}
                  >
                    View pull request checks
                  </Link>
                </div>
              ) : (
                <>
                  {pending && (
                    <>
                      <p role="status">
                        {rejected
                          ? "The branch was published. Crab declined the draft request."
                          : commit
                            ? stale
                              ? "The branch was published and the base changed. Check for the original draft before reviewing a new comparison."
                              : "The branch was published. Draft creation is unconfirmed."
                            : stale
                              ? "The base changed. Check whether the branch was published before starting a new conversation."
                              : "Publication is unconfirmed. Checking cannot create a branch or open a pull request."}
                      </p>
                      <Button
                        variant="outline"
                        disabled={busy}
                        onClick={() => publish("check")}
                      >
                        Check publication
                      </Button>
                      {commit && (stale || rejected) && (
                        <Link
                          className="underline"
                          href={repoHref(repo, {
                            view: "pulls",
                            pull: "new",
                            base: detail.source.branch,
                            head: "refs/heads/" + changes.branch,
                          })}
                        >
                          Review current branch comparison
                        </Link>
                      )}
                    </>
                  )}
                  {!commit && (stale || occupied) && (!pending || verified) && (
                    <div className="grid gap-2">
                      <p role="alert">
                        {stale
                          ? changes.current_head
                            ? "The base changed. Review the current tip before starting over."
                            : "The base branch is unavailable. Choose another branch to start over."
                          : "The proposed branch already exists. Crab cannot replace it."}
                        {pending &&
                          " The original request may still finish. Keep checking for its receipt."}
                      </p>
                      <p>
                        The new request starts without the old prompt,
                        attachments or edits.
                      </p>
                      {/* A full navigation refreshes the branch list, including
                          refs that moved while this review was open. */}
                      <a
                        className="w-fit underline"
                        href={repoHref(repo, {
                          view: "agents",
                          mode: "develop",
                          from_branch: detail.source.branch,
                        })}
                      >
                        Start a new Develop conversation
                      </a>
                    </div>
                  )}
                  {canApprove && (
                    <>
                      <label className="flex items-start gap-2">
                        <input
                          type="checkbox"
                          disabled={issueBlocked}
                          checked={approved}
                          onChange={(e) => setApproved(e.target.checked)}
                        />
                        I reviewed these files and PR text. Publishing shares
                        them with repository readers and can trigger workflows
                        and notifications.
                      </label>
                      <Button
                        className="h-auto whitespace-normal"
                        disabled={
                          busy ||
                          issueBlocked ||
                          !approved ||
                          revision !== detail.revision
                        }
                        onClick={() => publish("publish")}
                      >
                        {pending
                          ? commit
                            ? "Retry draft PR"
                            : "Retry approved publication"
                          : "Publish branch and open draft PR"}
                      </Button>
                    </>
                  )}
                </>
              )}
            </div>
          )}
          {error && !pull && <p role="alert">{error}</p>}
        </>
      )}
    </section>
  );
}
