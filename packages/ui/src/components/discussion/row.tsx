import { PullRollups } from "@/features/pull-requests/rollups";
import {
  StackToggle,
  type StackPosition,
} from "@/features/pull-requests/stack-list";
import { PullRowActions } from "@/features/pull-requests/row-actions";
import { Badge } from "@/components/ui/badge";
import { ArrowRight, CircleSlashIcon } from "lucide-react";
import { IssueClosedIcon, IssueOpenedIcon } from "@primer/octicons-react";
import { Link } from "@/components/navigation/link";
import { LabelBadges } from "@/features/labels/selection";
import type { IssueListItem } from "@/features/issues/model";
import type { PullListItem } from "@/features/pull-requests/model";
import {
  branch,
  pullIcons,
  pullStatus,
} from "@/features/pull-requests/presentation";
import type { Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
import { DiscussionCommentCount } from "./list";
import { BlockedBadge } from "./blocked-badge";
import { IssueTypeBadge } from "./issue-type-badge";
import { AssigneeAvatars } from "./metadata";
import { RelativeTime } from "./time";
import { Author } from "./author";
import { Checkbox } from "@/components/ui/checkbox";

export type DiscussionItem = IssueListItem | PullListItem;

export function DiscussionRow({
  item,
  repo,
  selection,
  stack,
  selecting,
  pullList,
}: {
  stack?: StackPosition;
  selecting?: boolean;
  pullList?: boolean;
  item: DiscussionItem;
  repo: Repository;
  selection?: {
    checked: boolean;
    disabled: boolean;
    toggle: (range: boolean) => void;
  };
}) {
  const status =
    item.kind === "pull"
      ? pullStatus(item)
      : item.state === "closed" && item.state_reason === "not_planned"
        ? "not-planned"
        : item.state;
  const Icon =
    item.kind === "pull"
      ? pullIcons[pullStatus(item)]
      : item.state === "open"
        ? IssueOpenedIcon
        : item.state_reason === "not_planned"
          ? CircleSlashIcon
          : IssueClosedIcon;
  const pull = pullList && item.kind === "pull" ? item : undefined;
  const href = repoHref(
    repo,
    item.kind === "pull"
      ? {
          view: "pulls",
          pull: String(item.number),
          stack: stack ? "1" : undefined,
        }
      : { view: "issues", issue: String(item.number) },
  );
  return (
    <li>
      {selection && (
        <Checkbox
          className="discussion-row-checkbox"
          aria-label={`Select ${item.kind === "pull" ? "pull request" : "issue"} #${item.number}: ${item.title}`}
          checked={selection.checked}
          disabled={selection.disabled}
          onCheckedChange={() => selection.toggle(false)}
          onClick={(event) => {
            if (event.shiftKey) {
              event.preventDefault();
              selection.toggle(true);
            }
          }}
        />
      )}
      {stack && (
        <span
          className="pull-tree-lines"
          data-children={stack.expanded || undefined}
          aria-hidden="true"
        >
          {stack.lines.map((more, index) => (
            <span key={index} data-more={more || undefined} />
          ))}
        </span>
      )}
      <span
        className={`discussion-row-status ${item.kind === "pull" ? "pull" : "issue"}-status-icon ${status}`}
        role="img"
        aria-label={status}
      >
        <Icon />
      </span>
      <div className="discussion-row-main">
        <div className="discussion-row-content">
          <div className="discussion-row-title">
            <Link className="issue-link" href={href} title={item.title}>
              {item.title}
            </Link>
            {stack?.size && (
              <StackToggle
                position={stack}
                number={item.number}
                disabled={!!selecting}
              />
            )}
            {pull?.draft && (
              <Badge className="ms-2 align-middle" variant="secondary">
                Draft
              </Badge>
            )}
            {item.kind === "issue" && item.blocked && (
              <span className="ms-2 inline-flex">
                <BlockedBadge />
              </span>
            )}
            {item.kind === "issue" && item.issue_type && (
              <span className="ms-2 inline-flex max-w-full">
                <IssueTypeBadge type={item.issue_type} />
              </span>
            )}
            <LabelBadges labels={item.labels} />
          </div>
          <div className="discussion-details">
            <p className="discussion-row-meta muted">
              {item.state === "open" ? (
                <>
                  #{item.number} opened <RelativeTime value={item.created_at} />{" "}
                  by <Author author={item.author} />
                </>
              ) : (
                <>
                  #{item.number} by <Author author={item.author} /> was{" "}
                  {item.state === "merged" ? "merged" : "closed"}{" "}
                  <RelativeTime
                    value={
                      item.kind === "pull" && item.state === "merged"
                        ? item.merged_at
                        : item.closed_at
                    }
                  />
                </>
              )}
              {item.kind === "pull" && !pull && item.draft && " · Draft"}
              {!pull && item.kind === "pull" && item.rollup && (
                <span className="ml-2 inline-flex flex-wrap items-center gap-2">
                  <PullRollups repo={repo} rollup={item.rollup} />
                </span>
              )}
            </p>
            {item.kind === "pull" && item.head_ref && (
              <p className="pull-branches muted">
                <code>
                  {item.head_repository &&
                    `${item.head_repository.owner}/${item.head_repository.name}:`}
                  {branch(item.head_ref)}
                </code>
                {pull ? (
                  <>
                    <ArrowRight className="size-3" aria-hidden="true" />
                    <span className="sr-only">into</span>
                  </>
                ) : (
                  <span>into</span>
                )}
                <code>{branch(item.base_ref)}</code>
                {stack?.parent && (
                  <Link
                    className="text-muted-foreground hover:underline"
                    aria-label={`Parent pull request #${stack.parent}`}
                    href={repoHref(repo, {
                      view: "pulls",
                      pull: String(stack.parent),
                      stack: "1",
                    })}
                  >
                    #{stack.parent}
                  </Link>
                )}
              </p>
            )}
          </div>
        </div>
        {pull?.rollup && (
          <span className="pull-row-rollups">
            <PullRollups repo={repo} rollup={pull.rollup} />
          </span>
        )}
      </div>
      <AssigneeAvatars assignees={item.assignees} />
      <DiscussionCommentCount count={item.comment_count} href={href} />
      {pull?.head_ref && <PullRowActions repo={repo} number={pull.number} />}
    </li>
  );
}
