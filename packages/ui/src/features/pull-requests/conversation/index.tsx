import { EditHistory } from "@/components/discussion/conversation/edit-history";
import { Author } from "@/components/discussion/author";
import { Reactions } from "@/components/discussion/reactions";
import { DiscussionMarkdown } from "@/components/discussion/markdown";
import { Conversation } from "@/components/discussion/conversation";
import {
  CommentComposer,
  type useCommentSubmission,
} from "@/components/discussion/conversation/compose";
import { useReturnFocus } from "@/components/discussion/hooks";
import { timestamp } from "@/components/discussion/time";
import { Button } from "@/components/ui/button";
import { type Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
import { MergePanel, type MergeStatus } from "../merge";
import { BranchUpdate, type BranchPreview } from "../branch-update";
import type { PullRequest } from "../model";
import { PullOverviewCard } from "../overview-card";
import type { SuggestionBatch } from "../reviews/suggestion";
import { PullConversationThreads } from "./threads";
export function PullConversation({
  comparison,
  mergeStatus,
  repo,
  pull,
  csrf,
  refresh,
  refreshing,
  active,
  revision,
  reviewRevision,
  comment,
  suggestions,
  mergeJumpTick,
  onJumpToMerge,
}: {
  comparison: BranchPreview;
  mergeStatus: MergeStatus;
  repo: Repository;
  pull: PullRequest;
  csrf: string;
  refresh: () => void;
  refreshing: boolean;
  active: boolean;
  revision: string;
  reviewRevision: string;
  comment: ReturnType<typeof useCommentSubmission>;
  suggestions: SuggestionBatch;
  mergeJumpTick?: number;
  onJumpToMerge?: () => void;
}) {
  const stateTrigger = useReturnFocus<HTMLButtonElement>(
    (comment.pending && comment.intent === "state") || refreshing,
  );
  const target = "pulls/" + pull.number;
  const missingBranch = pull.state === "closed" && !pull.branches_available;
  const href = repoHref(repo, { view: "pulls", pull: String(pull.number) });
  return (
    <div className="pull-conversation">
      {!repo.public_read_only && (
        <PullOverviewCard
          status={mergeStatus}
          repo={repo}
          pull={pull}
          onJumpToMerge={onJumpToMerge}
        />
      )}
      <article className="panel discussion-card">
        <header>
          <strong>
            <Author author={pull.author} />
          </strong>
          <span className="muted">commented {timestamp(pull.created_at)}</span>
          {pull.has_edit_history && (
            <EditHistory repo={repo} csrf={csrf} target={target} />
          )}
        </header>
        <DiscussionMarkdown>{pull.body}</DiscussionMarkdown>
        <Reactions
          repo={repo}
          csrf={csrf}
          target={target}
          summary={pull.reactions}
        />
      </article>
      <Conversation
        repo={repo}
        target={target}
        href={href}
        csrf={csrf}
        revision={revision}
        liveRevision={reviewRevision}
        active={active}
        onChanged={refresh}
      >
        {(busy, posted) => (
          <>
            {!repo.public_read_only && (
              <PullConversationThreads
                active={active}
                repo={repo}
                pull={pull}
                csrf={csrf}
                revision={revision}
                suggestions={suggestions}
                onChanged={refresh}
              />
            )}
            {!repo.public_read_only && (
              <MergePanel
                comparison={comparison}
                repo={repo}
                pull={pull}
                csrf={csrf}
                refresh={refresh}
                active={active}
                jumpTick={mergeJumpTick}
              />
            )}
            {pull.can_update_branch && (
              <BranchUpdate
                key={`${pull.version}:${pull.base_oid}:${pull.head_oid}`}
                comparison={comparison}
                repo={repo}
                pull={pull}
                csrf={csrf}
                refresh={refresh}
              />
            )}
            {!repo.public_read_only &&
              (!repo.archived || comment.body || comment.intent) && (
                <CommentComposer
                  href={href}
                  onCreated={posted}
                  id="pull-comment"
                  className="pull-comment-form"
                  comment={comment}
                  busy={busy || refreshing}
                  readOnly={repo.archived}
                  onStateChanged={refresh}
                  actions={(change, withComment) =>
                    withComment &&
                    pull.can_manage &&
                    !repo.archived && (
                      <Button
                        ref={comment.conflict ? undefined : stateTrigger}
                        variant={
                          pull.state === "open" ? "destructive" : "outline"
                        }
                        disabled={
                          busy ||
                          refreshing ||
                          missingBranch ||
                          comment.pending ||
                          Boolean(comment.intent) ||
                          comment.conflict
                        }
                        onClick={() =>
                          change({
                            version: pull.version,
                            state: pull.state === "open" ? "closed" : "open",
                          })
                        }
                      >
                        {pull.state === "open"
                          ? "Close with comment"
                          : "Reopen with comment"}
                      </Button>
                    )
                  }
                />
              )}
            {comment.conflict && (
              <Button
                ref={stateTrigger}
                variant="outline"
                onClick={() => {
                  comment.review();
                  refresh();
                }}
              >
                Reload pull request
              </Button>
            )}
          </>
        )}
      </Conversation>
    </div>
  );
}
