import type { useIssueEditor } from "@/features/issues/editor";
import type { MouseEventHandler } from "react";
import { PullRollups } from "@/features/pull-requests/rollups";
import { TreeLines, StackToggle, type TreePosition } from "./tree";
import { PullRowActions } from "@/features/pull-requests/row-actions";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Progress } from "@/components/ui/progress";
import {
  ArrowRight,
  ChevronDown,
  ChevronRight,
  CircleSlashIcon,
  Eye,
  Layers,
} from "lucide-react";
import { IssueClosedIcon, IssueOpenedIcon } from "@primer/octicons-react";
import { Link } from "@/components/navigation/link";
import { LabelBadges } from "@/features/labels/selection";
import { IssueTableRow, type TableLayout } from "@/features/issues/table";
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
  position,
  selecting,
  pullList,
  onPreview,
  onOpen,
  table,
  editor,
}: {
  position?: TreePosition;
  selecting?: boolean;
  pullList?: boolean;
  table?: TableLayout;
  editor?: ReturnType<ReturnType<typeof useIssueEditor>["row"]>;
  onPreview?: (trigger: HTMLElement) => void;
  onOpen?: MouseEventHandler<HTMLAnchorElement>;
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
  const hierarchy = item.kind === "issue" && item.hierarchy;
  const href = repoHref(
    repo,
    item.kind === "pull"
      ? {
          view: "pulls",
          pull: String(item.number),
          stack: position ? "1" : undefined,
        }
      : { view: "issues", issue: String(item.number) },
  );
  const checkbox = selection && (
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
  );
  const link = (
    <Link
      className="issue-link"
      onClick={onOpen}
      href={href}
      title={item.title}
      aria-keyshortcuts={onPreview ? "Space" : undefined}
      onKeyDown={(event) => {
        if (
          !onPreview ||
          event.key !== " " ||
          event.altKey ||
          event.metaKey ||
          event.ctrlKey ||
          event.shiftKey
        )
          return;
        event.preventDefault();
        onPreview(event.currentTarget);
      }}
    >
      {item.title}
    </Link>
  );
  const preview = onPreview && (
    <Button
      variant="ghost"
      size="icon-sm"
      className="self-center text-muted-foreground hover:text-foreground group-hover/row:text-foreground"
      title="Preview issue (Space)"
      aria-haspopup="dialog"
      aria-label={`Preview issue #${item.number}`}
      onClick={(event) => onPreview(event.currentTarget)}
    >
      <Eye />
    </Button>
  );
  if (table && item.kind === "issue")
    return (
      <IssueTableRow
        item={item}
        repo={repo}
        layout={table}
        stateAction={editor?.state}
      >
        {checkbox}
        <span className="text-xs text-muted-foreground">#{item.number}</span>
        <span className="min-w-0 flex-1">{editor?.field || link}</span>
        {editor?.rename}
        {preview}
      </IssueTableRow>
    );
  return (
    <li className="group/row" {...editor?.dropProps}>
      {editor?.handle}
      {checkbox}
      {position && (
        <TreeLines lines={position.lines} expanded={position.expanded} />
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
            {editor?.field || link}
            {editor?.rename}
            {hierarchy && hierarchy.progress.total > 0 && (
              <span className="ms-2 inline-flex items-center gap-1.5 align-middle text-xs tabular-nums text-muted-foreground">
                <Progress
                  className="w-10 bg-border [&>div]:bg-done"
                  value={hierarchy.progress.closed}
                  max={hierarchy.progress.total}
                  aria-label={`Closed sub-issues of #${item.number}`}
                />
                {hierarchy.progress.closed}/{hierarchy.progress.total}
              </span>
            )}
            {item.kind === "issue" && position?.toggle && (
              <Button
                size="xs"
                variant="ghost"
                className="ms-1.5 h-5 px-1.5 align-middle text-muted-foreground"
                aria-label={`Sub-issues of #${item.number} on this page`}
                aria-expanded={position.expanded}
                disabled={!!selecting}
                onClick={position.toggle}
              >
                {position.expanded ? <ChevronDown /> : <ChevronRight />}
              </Button>
            )}
            {position?.step ? (
              <span className="ms-2 inline-flex items-center gap-1 align-middle text-xs tabular-nums text-muted-foreground">
                <Layers className="size-3.5" aria-hidden="true" />
                {position.step}
              </span>
            ) : (
              item.kind === "pull" &&
              position?.size && (
                <StackToggle
                  position={position}
                  number={item.number}
                  disabled={!!selecting}
                />
              )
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
              {hierarchy && hierarchy.parent && (
                <>
                  {" "}
                  ·{" "}
                  <Link
                    className="underline underline-offset-2"
                    aria-label={`Parent issue #${hierarchy.parent}`}
                    href={repoHref(repo, {
                      view: "issues",
                      issue: String(hierarchy.parent),
                    })}
                  >
                    Parent #{hierarchy.parent}
                  </Link>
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
                {position?.parent && (
                  <Link
                    className="text-muted-foreground hover:underline"
                    aria-label={`Parent pull request #${position.parent}`}
                    href={repoHref(repo, {
                      view: "pulls",
                      pull: String(position.parent),
                      stack: "1",
                    })}
                  >
                    #{position.parent}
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
      {preview}
      {pull?.head_ref && (
        <PullRowActions
          repo={repo}
          number={pull.number}
          stacked={!!position?.step}
        />
      )}
    </li>
  );
}
