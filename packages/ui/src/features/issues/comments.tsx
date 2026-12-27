import { useEffect, useState } from "react";
import type { Issue } from "./model";
import { IssueStateControls } from "./state";
import { Conversation } from "@/components/discussion/conversation";
import {
  CommentComposer,
  useCommentSubmission,
} from "@/components/discussion/conversation/compose";
import { repoHref } from "@/lib/repository-route";
import type { Repository } from "@/lib/api";
export function Comments({
  repo,
  issue,
  version,
  csrf,
  disabled,
  refreshing,
  onChanged,
}: {
  repo: Repository;
  issue: Issue;
  version: string;
  csrf: string;
  disabled: boolean;
  refreshing: boolean;
  onChanged: () => void;
}) {
  const target = "issues/" + issue.number;
  const comment = useCommentSubmission(repo, target, csrf);
  // Metadata writes refresh this issue too. Only a state command or its
  // conflict retry should return focus to the composer after the read.
  const [refreshingState, setRefreshingState] = useState(false);
  function refreshState() {
    setRefreshingState(true);
    onChanged();
  }
  useEffect(() => {
    if (!refreshing) setRefreshingState(false);
  }, [refreshing]);
  const href = repoHref(repo, { view: "issues", issue: String(issue.number) });
  return (
    <section className="issue-comments" aria-label="Discussion">
      <Conversation
        repo={repo}
        target={target}
        href={href}
        csrf={csrf}
        revision={version}
        active
      >
        {(busy, posted) =>
          !repo.public_read_only &&
          (!repo.archived || comment.body || comment.intent) && (
            <CommentComposer
              href={href}
              onCreated={posted}
              id="new-comment"
              className="new-comment"
              comment={comment}
              busy={busy}
              readOnly={repo.archived}
              onStateChanged={refreshState}
              actions={(change, withComment) =>
                issue.can_close &&
                !repo.archived && (
                  <IssueStateControls
                    issue={issue}
                    disabled={
                      disabled ||
                      refreshing ||
                      comment.pending ||
                      Boolean(comment.intent)
                    }
                    pending={comment.pending && comment.intent === "state"}
                    refreshing={refreshingState}
                    conflict={comment.conflict}
                    withComment={withComment}
                    onChange={change}
                    onRefresh={() => {
                      comment.review();
                      refreshState();
                    }}
                  />
                )
              }
            />
          )
        }
      </Conversation>
    </section>
  );
}
