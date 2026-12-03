import { Author } from "@/components/discussion/author";
import { Link } from "@/components/navigation/link";
import { type Repository } from "@/lib/api";
import { short } from "@/lib/format";
import { repoHref } from "@/lib/repository-route";
import {
  CheckCircleFillIcon,
  ChevronRightIcon,
  ClockIcon,
  GitMergeIcon,
  GitPullRequestClosedIcon,
  GitPullRequestDraftIcon,
  ShieldLockIcon,
} from "@primer/octicons-react";
import { mergeStatusSummary, type MergeStatusIcon } from "./merge";
import { mergeMethod } from "./merge-methods";
import type { PullRequest } from "./model";
import { branch } from "./presentation";

const summaryIcons: Record<MergeStatusIcon, typeof CheckCircleFillIcon> = {
  merge: GitMergeIcon,
  closed: GitPullRequestClosedIcon,
  draft: GitPullRequestDraftIcon,
  pending: ClockIcon,
  ready: CheckCircleFillIcon,
  blocked: ShieldLockIcon,
};

type MetricTone = "success" | "warning" | "danger" | "neutral";

function metricFill(percent: number) {
  if (percent <= 0) return 0;
  return Math.max(8, Math.min(100, percent));
}

export function PullOverviewCard({
  repo,
  pull,
  onJumpToMerge,
}: {
  repo: Repository;
  pull: PullRequest;
  onJumpToMerge?: () => void;
}) {
  const status = mergeStatusSummary(pull, repo);
  const Icon = summaryIcons[status.icon];
  const req = pull.merge_requirements;

  const totalChecks = req.checks.length;
  const passedChecks = req.checks.filter((c) => c.state === "success").length;
  const failedChecks = req.checks.filter(
    (c) => c.state === "failure" || c.state === "error",
  ).length;
  const pendingChecks = totalChecks - passedChecks - failedChecks;

  const checksTone: MetricTone =
    totalChecks === 0
      ? "neutral"
      : failedChecks > 0
        ? "danger"
        : pendingChecks > 0
          ? "warning"
          : "success";
  const checksSummary =
    totalChecks === 0
      ? "No required checks"
      : failedChecks > 0
        ? `${failedChecks} failing${passedChecks ? ` · ${passedChecks} passed` : ""}`
        : pendingChecks > 0
          ? `${pendingChecks} pending${passedChecks ? ` · ${passedChecks} passed` : ""}`
          : `${passedChecks} of ${totalChecks} passed`;
  const checksPercent =
    totalChecks === 0
      ? 0
      : failedChecks > 0
        ? 100
        : pendingChecks > 0
          ? Math.max(35, Math.round((passedChecks / totalChecks) * 100))
          : 100;

  const unresolved = req.unresolved_conversations;
  const conversationsTone: MetricTone =
    unresolved == null ? "neutral" : unresolved > 0 ? "warning" : "success";
  const conversationsSummary =
    unresolved == null
      ? "View inline threads"
      : unresolved === 0
        ? "All resolved"
        : unresolved === 1
          ? "1 unresolved"
          : `${unresolved} unresolved`;
  const conversationsPercent = unresolved == null ? 0 : 100;

  const approvals = req.approvals;
  const requiredApprovals = req.required_approvals;
  const changesRequested = req.changes_requested;
  const approvalsTone: MetricTone =
    changesRequested > 0
      ? "danger"
      : requiredApprovals > 0
        ? approvals >= requiredApprovals
          ? "success"
          : "warning"
        : approvals > 0
          ? "success"
          : "neutral";
  const approvalsSummary =
    changesRequested > 0
      ? `${changesRequested} changes requested`
      : requiredApprovals > 0
        ? `${approvals} of ${requiredApprovals} required`
        : approvals > 0
          ? `${approvals} approved`
          : "No approvals required";
  const approvalsPercent =
    changesRequested > 0
      ? 100
      : requiredApprovals > 0
        ? Math.round((approvals / requiredApprovals) * 100)
        : approvals > 0
          ? 100
          : 0;

  const headlineNote = pull.merge ? (
    <>
      <Author author={pull.merge.author} />{" "}
      {mergeMethod(pull.merge.method).completion}{" "}
      <code>{short(pull.merge.commit_oid)}</code> into{" "}
      <code>{branch(pull.base_ref)}</code>.
    </>
  ) : pull.state === "closed" ? (
    "Reopen this pull request to resume review or merge."
  ) : pull.draft ? (
    "Mark this pull request ready when you want reviews."
  ) : !pull.branches_available ? (
    "Source or base branch is unavailable."
  ) : status.tone === "ready" ? (
    "All configured merge requirements are satisfied."
  ) : (
    "Review the requirements below before merging."
  );

  const mergeAnchor = `${repoHref(repo, {
    view: "pulls",
    pull: String(pull.number),
  })}#merge-requirements`;

  const filesHref = repoHref(repo, {
    view: "pulls",
    pull: String(pull.number),
    pull_tab: "files",
    ...(unresolved && unresolved > 0 ? { threads: "unresolved" } : {}),
  });

  const checksHref = repoHref(repo, {
    view: "pulls",
    pull: String(pull.number),
    pull_tab: "checks",
  });

  return (
    <section
      className={`pull-overview-card ${status.tone}`}
      aria-label="Pull request status summary"
    >
      <div className="pull-overview-head">
        <div className="pull-overview-title">
          <span className="pull-overview-icon" aria-hidden="true">
            <Icon size={18} />
          </span>
          <div>
            <strong>{status.label}</strong>
            <p>{headlineNote}</p>
          </div>
        </div>
        <Link
          className="pull-overview-action"
          href={mergeAnchor}
          onClick={onJumpToMerge}
        >
          Merge requirements
          <ChevronRightIcon size={14} aria-hidden="true" />
        </Link>
      </div>
      <div className="pull-overview-metrics">
        <Link className="pull-overview-metric" href={checksHref}>
          <div className="pull-overview-metric-row">
            <span className="pull-overview-metric-name">Checks</span>
            <span className="pull-overview-metric-value">{checksSummary}</span>
            <ChevronRightIcon size={14} aria-hidden="true" />
          </div>
          <div className="pull-overview-track" aria-hidden="true">
            <span
              className={`pull-overview-fill ${checksTone}`}
              style={{ width: `${metricFill(checksPercent)}%` }}
            />
          </div>
        </Link>
        <Link className="pull-overview-metric" href={filesHref}>
          <div className="pull-overview-metric-row">
            <span className="pull-overview-metric-name">Conversations</span>
            <span className="pull-overview-metric-value">
              {conversationsSummary}
            </span>
            <ChevronRightIcon size={14} aria-hidden="true" />
          </div>
          <div className="pull-overview-track" aria-hidden="true">
            <span
              className={`pull-overview-fill ${conversationsTone}`}
              style={{
                width: `${metricFill(conversationsPercent)}%`,
              }}
            />
          </div>
        </Link>
        <Link
          className="pull-overview-metric"
          href={mergeAnchor}
          onClick={onJumpToMerge}
        >
          <div className="pull-overview-metric-row">
            <span className="pull-overview-metric-name">Approvals</span>
            <span className="pull-overview-metric-value">
              {approvalsSummary}
            </span>
            <ChevronRightIcon size={14} aria-hidden="true" />
          </div>
          <div className="pull-overview-track" aria-hidden="true">
            <span
              className={`pull-overview-fill ${approvalsTone}`}
              style={{
                width: `${metricFill(approvalsPercent)}%`,
              }}
            />
          </div>
        </Link>
      </div>
    </section>
  );
}
