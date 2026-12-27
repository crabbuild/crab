import { Author } from "@/components/discussion/author";
import { BlockedBadge } from "@/components/discussion/blocked-badge";
import { IssueTypeBadge } from "@/components/discussion/issue-type-badge";
import { CircleSlashIcon } from "lucide-react";
import { IssueClosedIcon, IssueOpenedIcon } from "@primer/octicons-react";
import { timestamp } from "@/components/discussion/time";
import type { Issue } from "./model";

function IssueBadge({ issue }: { issue: Issue }) {
  const { state, state_reason: reason } = issue;
  const notPlanned = state === "closed" && reason === "not_planned";
  return (
    <span
      className={`issue-state ${notPlanned ? "not-planned" : state}`}
      aria-live="polite"
    >
      {state === "open" ? (
        <IssueOpenedIcon />
      ) : notPlanned ? (
        <CircleSlashIcon className="size-4" />
      ) : (
        <IssueClosedIcon />
      )}
      {state === "open"
        ? "Open"
        : notPlanned
          ? "Closed as not planned"
          : "Closed"}
    </span>
  );
}

export function IssueSummary({ current }: { current: Issue }) {
  return (
    <p className="issue-meta">
      <IssueBadge issue={current} />
      {current.blocked && <BlockedBadge />}
      {current.issue_type && <IssueTypeBadge type={current.issue_type} />}
      <span className="muted">
        <Author author={current.author} /> opened this issue{" "}
        {timestamp(current.created_at)}
      </span>
    </p>
  );
}
