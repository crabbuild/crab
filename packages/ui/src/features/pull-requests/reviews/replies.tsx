import { useState, type ReactNode } from "react";
import { Author, sameAuthor } from "@/components/discussion/author";
import { CommentActions } from "@/components/discussion/conversation/comment-actions";
import { CommentVisibility } from "@/components/discussion/conversation/comment-visibility";
import { EditHistory } from "@/components/discussion/conversation/edit-history";
import { useConversationLock } from "@/components/discussion/conversation/lock";
import { Editor } from "@/components/discussion/editor";
import { Failure } from "@/components/discussion/failure";
import { useReturnFocus, useSubmission } from "@/components/discussion/hooks";
import { DiscussionMarkdown } from "@/components/discussion/markdown";
import { useMutation } from "@/components/discussion/mutations";
import { useContributionFocus } from "@/components/discussion/permalink";
import { Reactions } from "@/components/discussion/reactions";
import { RelativeTime } from "@/components/discussion/time";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";

import type { PullRequest, PullReviewReply, PullReviewThread } from "../model";
import { usePagedRequest } from "../pagination";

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

export function ReviewReplies({
  repo,
  pull,
  thread,
  csrf,
  selected,
  footerActions,
}: {
  repo: Repository;
  pull: PullRequest;
  thread: PullReviewThread;
  csrf: string;
  selected?: number;
  footerActions?: ReactNode;
}) {
  const repliesPath = (before?: number) =>
    endpoint(repo, `pulls/${pull.number}/threads/${thread.number}/replies`, {
      before: before?.toString(),
    });
  const canPost = useConversationLock()?.lock?.can_post !== false;
  const replies = usePagedRequest<PullReviewReply>(repliesPath);
  const linkedReply = useRequest<PullReviewReply>(
    selected
      ? endpoint(
          repo,
          `pulls/${pull.number}/threads/${thread.number}/replies/${selected}`,
        )
      : null,
  );
  const linkedReplyId = selected
    ? `linked-review-reply-${selected}`
    : undefined;
  useContributionFocus(linkedReplyId, Boolean(linkedReply.data));
  const [body, setBody] = useState("");
  const [replyOpen, setReplyOpen] = useState(false);
  const replyExpanded = replyOpen || body.length > 0;
  const mutation = useMutation(csrf, repo);
  const showReplyControls =
    replyExpanded || mutation.pending || Boolean(mutation.error);
  const submission = useSubmission();
  async function submit(event: React.FormEvent) {
    event.preventDefault();
    if (!canPost) return;
    const input = { body };
    const created = await mutation.run<PullReviewReply>(repliesPath(), "POST", {
      ...input,
      request_id: submission(input),
    });
    if (created) {
      setBody("");
      setReplyOpen(false);
      replies.retry();
    }
  }
  const visibleReplies = replies.items.filter(
    (reply) => reply.number !== selected,
  );
  const showComposer =
    thread.can_reply && !repo.archived && (canPost || Boolean(body));
  return (
    <div className="review-replies">
      {(selected ||
        visibleReplies.length > 0 ||
        replies.loading ||
        replies.error) && (
        <div className="review-replies-list">
          {selected && (
            <div
              aria-label="Linked reply"
              role="region"
              id={linkedReplyId}
              tabIndex={-1}
            >
              <Result state={linkedReply} timingLabel="Linked reply">
                {(reply) => (
                  <ReviewReplyItem
                    repo={repo}
                    pull={pull}
                    thread={thread}
                    reply={reply}
                    csrf={csrf}
                    refresh={linkedReply.retry}
                  />
                )}
              </Result>
            </div>
          )}
          <Result state={replies} timingLabel="Thread replies">
            {() =>
              visibleReplies.map((reply) => (
                <ReviewReplyItem
                  key={reply.number}
                  repo={repo}
                  pull={pull}
                  thread={thread}
                  reply={reply}
                  csrf={csrf}
                  refresh={replies.retry}
                />
              ))
            }
          </Result>
        </div>
      )}
      {replies.next !== null && (
        <div className="review-replies-more">
          <Button variant="outline" size="sm" onClick={replies.loadMore}>
            Load more replies
          </Button>
        </div>
      )}
      {(showComposer || footerActions) && (
        <div className="review-thread-footer">
          {showComposer ? (
            <form className="review-reply-form" onSubmit={submit}>
              <Editor
                id={`reply-${thread.number}`}
                label="Reply"
                placeholder="Write a reply"
                compact
                collapsed={!showReplyControls}
                rows={showReplyControls ? 4 : 1}
                onExpand={() => setReplyOpen(true)}
                value={body}
                onChange={setBody}
                disabled={mutation.pending}
                required
              />
              <Failure message={mutation.error} />
              {(showReplyControls || footerActions) && (
                <div className="review-reply-actions">
                  {footerActions}
                  {showReplyControls && (
                    <div className="review-reply-submit-group">
                      <Button
                        variant="outline"
                        size="sm"
                        type="button"
                        disabled={mutation.pending}
                        onClick={() => {
                          setBody("");
                          setReplyOpen(false);
                        }}
                      >
                        Cancel
                      </Button>
                      <Button
                        size="sm"
                        type="submit"
                        className="pull-review-cta"
                        disabled={!canPost || mutation.pending || !body.trim()}
                      >
                        {mutation.pending ? "Replying…" : "Reply"}
                      </Button>
                    </div>
                  )}
                </div>
              )}
            </form>
          ) : (
            footerActions && (
              <div className="review-reply-actions">{footerActions}</div>
            )
          )}
        </div>
      )}
    </div>
  );
}

function ReviewReplyItem({
  repo,
  pull,
  thread,
  reply,
  csrf,
  refresh,
}: {
  repo: Repository;
  pull: PullRequest;
  thread: PullReviewThread;
  reply: PullReviewReply;
  csrf: string;
  refresh: () => void;
}) {
  const mutation = useMutation(csrf, repo);
  const [editing, setEditing] = useState(false);
  const editTrigger = useReturnFocus<HTMLButtonElement>(editing);
  const [body, setBody] = useState(reply.body);
  const canPost = useConversationLock()?.lock?.can_post !== false;
  async function save(event: React.FormEvent) {
    event.preventDefault();
    if (!canPost) return;
    const updated = await mutation.run<PullReviewReply>(
      endpoint(
        repo,
        `pulls/${pull.number}/threads/${thread.number}/replies/${reply.number}`,
      ),
      "PATCH",
      { version: reply.version, body },
    );
    if (updated) {
      setBody(updated.body);
      setEditing(false);
      refresh();
    }
  }
  return (
    <div className="review-reply">
      <CommentVisibility
        repo={repo}
        csrf={csrf}
        target={`pulls/${pull.number}/threads/${thread.number}/replies/${reply.number}`}
        minimization={reply.minimization}
        onChanged={refresh}
        actionRef={editTrigger}
        header={(moderation, visible) => (
          <div className="review-comment-header">
            <div className="comment-header-meta">
              <span className="review-comment-avatar" aria-hidden="true">
                {initials(reply.author.profile?.name ?? reply.author.name)}
              </span>
              <strong>
                <Author author={reply.author} />
              </strong>
              <RelativeTime value={reply.created_at} />
              {reply.has_edit_history && (
                <EditHistory
                  repo={repo}
                  csrf={csrf}
                  target={`pulls/${pull.number}/threads/${thread.number}/replies/${reply.number}`}
                />
              )}
            </div>
            <div className="ml-auto flex shrink-0 items-center gap-1.5">
              {sameAuthor(reply.author, pull.author) && (
                <span className="review-author-badge">Author</span>
              )}
              <CommentActions
                href={repoHref(repo, {
                  view: "pulls",
                  pull: String(pull.number),
                  pull_tab: "files",
                  thread: String(thread.number),
                  reply: String(reply.number),
                })}
                body={visible ? reply.body : undefined}
                label={`Reply #${reply.number} actions`}
                triggerRef={editTrigger}
                disabled={mutation.pending}
                moderation={moderation}
                edit={
                  visible &&
                  reply.can_edit &&
                  canPost &&
                  !repo.archived &&
                  !editing
                    ? { label: "Edit reply", run: () => setEditing(true) }
                    : undefined
                }
              />
            </div>
          </div>
        )}
      >
        {editing ? (
          <form className="review-reply-edit" onSubmit={save}>
            <Editor
              id={`reply-${thread.number}-${reply.number}-edit`}
              label="Edit reply"
              compact
              rows={4}
              value={body}
              onChange={setBody}
              disabled={mutation.pending}
              required
              autoFocus
            />
            <div className="discussion-actions">
              <Button
                size="sm"
                variant="default"
                type="submit"
                disabled={!canPost || mutation.pending || !body.trim()}
              >
                {mutation.pending ? "Saving…" : "Save"}
              </Button>
              <Button
                variant="outline"
                size="sm"
                type="button"
                disabled={mutation.pending}
                onClick={() => {
                  setBody(reply.body);
                  setEditing(false);
                }}
              >
                Cancel
              </Button>
            </div>
          </form>
        ) : (
          <DiscussionMarkdown>{body}</DiscussionMarkdown>
        )}
        <Reactions
          repo={repo}
          csrf={csrf}
          target={`pulls/${pull.number}/threads/${thread.number}/replies/${reply.number}`}
          summary={reply.reactions}
        />
        <Failure message={mutation.error} />
      </CommentVisibility>
    </div>
  );
}
