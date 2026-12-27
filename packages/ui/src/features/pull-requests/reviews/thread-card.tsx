import { CheckCircleFillIcon, FileDiffIcon } from "@primer/octicons-react";
import { useState, type ReactNode } from "react";
import { Author, sameAuthor } from "@/components/discussion/author";
import { CommentActions } from "@/components/discussion/conversation/comment-actions";
import {
  CommentVisibility,
  useCommentVisibility,
} from "@/components/discussion/conversation/comment-visibility";
import { EditHistory } from "@/components/discussion/conversation/edit-history";
import { useConversationLock } from "@/components/discussion/conversation/lock";
import { Editor } from "@/components/discussion/editor";
import { Failure } from "@/components/discussion/failure";
import { useReturnFocus } from "@/components/discussion/hooks";
import { DiscussionMarkdown } from "@/components/discussion/markdown";
import { useMutation } from "@/components/discussion/mutations";
import { Reactions } from "@/components/discussion/reactions";
import { RelativeTime } from "@/components/discussion/time";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Disclosure } from "@/components/ui/collapsible";
import { usePullComparison } from "@/features/repository/diff";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";

import type { PullRequest, PullReviewThread } from "../model";
import { branch } from "../presentation";
import { ReviewReplies } from "./replies";
import { ReviewThreadSnippet } from "./snippet";
import {
  canApplySuggestion,
  SuggestionCommit,
  type SuggestionBatch,
} from "./suggestion";

function initials(value: string) {
  const parts = value.trim().split(/\s+/).filter(Boolean);
  const last = parts[parts.length - 1];
  return (
    (parts.length > 1
      ? `${parts[0][0]}${last?.[0]}`
      : parts[0]?.slice(0, 2)
    )?.toUpperCase() || "?"
  );
}

export function LinkedReviewThread({
  repo,
  pull,
  csrf,
  number,
  reply,
  refresh,
  suggestions,
}: {
  repo: Repository;
  pull: PullRequest;
  csrf: string;
  number: number;
  reply?: number;
  refresh: () => void;
  suggestions: SuggestionBatch;
}) {
  const thread = useRequest<PullReviewThread>(
    endpoint(repo, `pulls/${pull.number}/threads/${number}`),
  );
  const savedComparison = pull.merge
    ? `pulls/${pull.number}/merged-comparison`
    : undefined;
  const comparisonRepo = pull.merge ? repo : (pull.head_repository ?? repo);
  const needsMergeBase =
    Boolean(thread.data) &&
    !pull.merge &&
    pull.branches_available &&
    thread.data?.base_oid === pull.base_oid;
  const comparison = usePullComparison(
    comparisonRepo,
    needsMergeBase ? pull.base_oid : "",
    needsMergeBase ? pull.head_oid : "",
    pull.head_repository ? repo.id : undefined,
  );
  const snippetReady =
    !needsMergeBase ||
    Boolean(comparison.data?.base) ||
    Boolean(comparison.error);
  return (
    <section
      className="inline-review-list"
      aria-label="Linked review conversation"
    >
      <Button asChild variant="outline" size="sm" className="w-fit">
        <Link
          href={repoHref(repo, {
            view: "pulls",
            pull: String(pull.number),
            pull_tab: "files",
          })}
        >
          Back to files changed
        </Link>
      </Button>
      <SuggestionCommit
        suggestions={suggestions}
        branch={branch(pull.head_ref)}
        onSaved={() => {
          thread.retry();
          refresh();
        }}
      />
      <Result state={thread} timingLabel="Review conversation">
        {(data) => (
          <ReviewThreadCard
            repo={repo}
            pull={pull}
            thread={data}
            csrf={csrf}
            refresh={thread.retry}
            linked
            suggestions={suggestions}
            reply={reply}
            snippet={
              data.path_hex && snippetReady ? (
                <ReviewThreadSnippet
                  repo={comparisonRepo}
                  baseOid={
                    data.base_oid === pull.base_oid && comparison.data?.base
                      ? comparison.data.base
                      : data.base_oid
                  }
                  headOid={data.head_oid}
                  path={data.path}
                  pathHex={data.path_hex}
                  side={data.side}
                  startLine={data.start_line}
                  endLine={data.end_line}
                  fileAction={
                    savedComparison ? `${savedComparison}/file` : undefined
                  }
                />
              ) : undefined
            }
            diffHref={
              !data.outdated && !data.vanished
                ? `${repoHref(repo, {
                    view: "pulls",
                    pull: String(pull.number),
                    pull_tab: "files",
                  })}#review-diff-${data.number}`
                : undefined
            }
          />
        )}
      </Result>
    </section>
  );
}

export function ReviewThreadCard({
  repo,
  pull,
  thread,
  csrf,
  onJumpToDiff,
  diffHref,
  snippet,
  inline = false,
  refresh,
  suggestions,
  allowBatch,
  linked,
  reply,
}: {
  repo: Repository;
  pull: PullRequest;
  thread: PullReviewThread;
  csrf: string;
  onJumpToDiff?: (thread: PullReviewThread) => void;
  diffHref?: string;
  snippet?: ReactNode;
  inline?: boolean;
  refresh: () => void;
  suggestions?: SuggestionBatch;
  allowBatch?: boolean;
  linked?: boolean;
  reply?: number;
}) {
  const mutation = useMutation(csrf, repo);
  const [editing, setEditing] = useState(false);
  const editTrigger = useReturnFocus<HTMLButtonElement>(editing);
  const [editBody, setEditBody] = useState(thread.body);
  const lineLocation =
    thread.start_line === thread.end_line
      ? `Line ${thread.start_line}`
      : `Lines ${thread.start_line}–${thread.end_line}`;
  const selected = suggestions?.selected.includes(thread.number);
  const target = `pulls/${pull.number}/threads/${thread.number}`;
  const minimized = useCommentVisibility().current(
    target,
    thread.minimization,
  )?.reason;
  const canPost = useConversationLock()?.lock?.can_post !== false;
  async function saveEdit(event: React.FormEvent) {
    event.preventDefault();
    if (!canPost) return;
    const updated = await mutation.run<PullReviewThread>(
      endpoint(repo, `pulls/${pull.number}/threads/${thread.number}`),
      "PATCH",
      { version: thread.version, body: editBody },
    );
    if (updated) {
      setEditing(false);
      refresh();
    }
  }
  async function toggleResolved() {
    const updated = await mutation.run<PullReviewThread>(
      endpoint(repo, `pulls/${pull.number}/threads/${thread.number}`),
      "PATCH",
      { version: thread.version, resolved: !thread.resolved },
    );
    if (updated) refresh();
  }
  const showJump = Boolean(
    !inline && onJumpToDiff && !thread.outdated && !thread.vanished,
  );
  const showDiffLink = Boolean(
    !inline && !showJump && diffHref && !thread.outdated && !thread.vanished,
  );
  const showResolve = Boolean(
    thread.can_resolve &&
    !repo.archived &&
    !(thread.resolved && pull.merge_pending),
  );
  const footerActions =
    showJump || showDiffLink || showResolve ? (
      <div className="review-thread-footer-actions">
        {showJump && onJumpToDiff && (
          <Button
            variant="outline"
            size="sm"
            onClick={() => onJumpToDiff(thread)}
            disabled={mutation.pending}
          >
            Jump to diff
          </Button>
        )}
        {showDiffLink && diffHref && (
          <Button asChild variant="outline" size="sm">
            <Link href={diffHref}>
              <FileDiffIcon size={14} aria-hidden="true" />
              View file
            </Link>
          </Button>
        )}
        {showResolve && (
          <Button
            variant="outline"
            size="sm"
            disabled={mutation.pending}
            onClick={toggleResolved}
          >
            {thread.resolved ? "Reopen" : "Resolve"}
          </Button>
        )}
      </div>
    ) : undefined;

  const authorHandle = thread.author.profile?.handle ?? thread.author.name;
  const resolverName =
    thread.resolved_by?.profile?.handle ?? thread.resolved_by?.name;
  const sidePrefix = thread.side === "old" ? "L" : "R";
  const authorIsPullAuthor = sameAuthor(thread.author, pull.author);
  const statusBadges = (
    <span className="review-thread-statuses">
      {!minimized && thread.suggested_text !== null && !thread.outdated && (
        <span className="review-thread-badge suggestion">Suggestion</span>
      )}
      {thread.outdated && <span className="review-thread-badge">Outdated</span>}
      {thread.resolved && (
        <span className="review-thread-badge resolved">
          <CheckCircleFillIcon size={12} aria-hidden="true" />
          Resolved
        </span>
      )}
    </span>
  );

  const threadContent = (
    <div className="review-thread-content">
      {!inline && snippet}
      {thread.resolved && (
        <div className="review-thread-resolved-bar">
          <span>
            {resolverName ? (
              <>
                <strong>{resolverName}</strong> marked this conversation as
                resolved.
              </>
            ) : (
              "This conversation was marked as resolved."
            )}
          </span>
        </div>
      )}
      {thread.outdated && (
        <p className="muted review-thread-warning">
          This comment is attached to an earlier version of the file. The path
          or anchored lines may no longer exist.
        </p>
      )}
      <div className="review-comment-row">
        <CommentVisibility
          repo={repo}
          csrf={csrf}
          target={target}
          minimization={thread.minimization}
          onChanged={refresh}
          actionRef={editTrigger}
          header={(moderation, visible) => (
            <div className="review-comment-header">
              <div className="comment-header-meta">
                <span className="review-comment-avatar" aria-hidden="true">
                  {initials(thread.author.profile?.name ?? thread.author.name)}
                </span>
                <Author author={thread.author} />
                {inline && (
                  <span className="review-thread-author-line sr-only">
                    {authorHandle} left a review comment
                  </span>
                )}
                <RelativeTime value={thread.created_at} />
                {thread.has_edit_history && (
                  <EditHistory repo={repo} csrf={csrf} target={target} />
                )}
              </div>
              <div className="ml-auto flex shrink-0 items-center gap-1.5">
                {authorIsPullAuthor && (
                  <span className="review-author-badge">Author</span>
                )}
                <CommentActions
                  href={repoHref(repo, {
                    view: "pulls",
                    pull: String(pull.number),
                    pull_tab: "files",
                    thread: String(thread.number),
                  })}
                  body={visible ? thread.body : undefined}
                  label={`Review comment #${thread.number} actions`}
                  triggerRef={editTrigger}
                  disabled={mutation.pending}
                  moderation={moderation}
                  edit={
                    visible &&
                    thread.can_edit &&
                    canPost &&
                    !repo.archived &&
                    !editing
                      ? {
                          label: "Edit review comment",
                          run: () => {
                            setEditBody(thread.body);
                            setEditing(true);
                          },
                        }
                      : undefined
                  }
                />
              </div>
            </div>
          )}
        >
          <div className="review-thread-body">
            {editing ? (
              <form className="review-thread-edit" onSubmit={saveEdit}>
                <Editor
                  id={`thread-${thread.number}-edit`}
                  label="Edit comment"
                  compact
                  rows={4}
                  value={editBody}
                  onChange={setEditBody}
                  disabled={mutation.pending}
                  required
                  autoFocus
                />
                <div className="discussion-actions">
                  <Button
                    size="sm"
                    variant="default"
                    type="submit"
                    disabled={!canPost || mutation.pending || !editBody.trim()}
                  >
                    {mutation.pending ? "Saving…" : "Save"}
                  </Button>
                  <Button
                    variant="outline"
                    size="sm"
                    type="button"
                    disabled={mutation.pending}
                    onClick={() => {
                      setEditBody(thread.body);
                      setEditing(false);
                    }}
                  >
                    Cancel
                  </Button>
                </div>
              </form>
            ) : (
              <DiscussionMarkdown>{thread.body}</DiscussionMarkdown>
            )}
          </div>
          {repo.agent_review_context &&
            !minimized &&
            !editing &&
            !thread.outdated &&
            !thread.resolved &&
            !pull.head_repository &&
            pull.state === "open" &&
            thread.head_oid === pull.head_oid &&
            thread.base_oid === pull.base_oid && (
              <Button asChild size="sm" variant="outline">
                <Link
                  href={repoHref(repo, {
                    view: "agents",
                    from_pull: String(pull.number),
                    from_branch: pull.head_ref,
                    at: thread.head_oid,
                    review_base: thread.base_oid,
                    thread: String(thread.number),
                    version: String(thread.version),
                  })}
                >
                  Ask about review
                </Link>
              </Button>
            )}
          <Reactions
            repo={repo}
            csrf={csrf}
            target={`pulls/${pull.number}/threads/${thread.number}`}
            summary={thread.reactions}
          />
          {thread.suggested_text !== null && (
            <div className="review-suggestion">
              <pre>{thread.suggested_text || "Remove selected lines"}</pre>
              {suggestions?.enabled && canApplySuggestion(thread) && (
                <div className="discussion-actions">
                  <Button
                    size="sm"
                    disabled={suggestions.pending}
                    onClick={() => suggestions.review(thread)}
                  >
                    Apply suggestion
                  </Button>
                  {allowBatch && (
                    <label className="inline-flex items-center gap-2 text-sm">
                      <Checkbox
                        checked={selected}
                        aria-label={`Select suggestion from thread #${thread.number}`}
                        disabled={
                          suggestions.pending ||
                          !!suggestions.retry ||
                          (suggestions.atLimit && !selected)
                        }
                        onCheckedChange={() => suggestions.toggle(thread)}
                      />
                      Include in batch
                    </label>
                  )}
                </div>
              )}
            </div>
          )}
        </CommentVisibility>
      </div>
      <ReviewReplies
        repo={repo}
        pull={pull}
        thread={thread}
        csrf={csrf}
        selected={reply}
        footerActions={footerActions}
      />
      <Failure message={mutation.error} />
    </div>
  );

  return (
    <article
      id={`review-thread-${thread.number}`}
      data-thread-number={thread.number}
      tabIndex={-1}
      aria-label={inline ? `Review thread #${thread.number}` : undefined}
      className={`panel review-thread-card${inline ? " review-thread-inline" : ""}${thread.outdated ? " outdated" : ""}${thread.resolved ? " resolved" : ""}`}
    >
      <Disclosure
        className="review-thread-details"
        expanded={linked || !thread.resolved || undefined}
        summaryClassName="review-thread-summary"
        summary={
          <>
            <span className="review-thread-summary-main">
              {inline ? (
                <span className="review-thread-widget-title">
                  {thread.start_line === thread.end_line ? (
                    <>
                      Comment on line{" "}
                      <strong>
                        {sidePrefix}
                        {thread.start_line}
                      </strong>
                    </>
                  ) : (
                    <>
                      Comment on lines{" "}
                      <strong>
                        {sidePrefix}
                        {thread.start_line}
                      </strong>{" "}
                      to{" "}
                      <strong>
                        {sidePrefix}
                        {thread.end_line}
                      </strong>
                    </>
                  )}
                  {thread.resolved && resolverName
                    ? ` · resolved by ${resolverName}`
                    : null}
                </span>
              ) : (
                <>
                  <span className="review-thread-location">
                    <code>{thread.path}</code>
                    <span>{lineLocation}</span>
                    {thread.side === "old" && (
                      <span className="review-thread-side">Old</span>
                    )}
                  </span>
                  <span className="review-thread-author-line">
                    <strong>{authorHandle}</strong>{" "}
                    <span className="muted">left a review comment</span>
                  </span>
                </>
              )}
            </span>
            {statusBadges}
          </>
        }
      >
        {threadContent}
      </Disclosure>
    </article>
  );
}
