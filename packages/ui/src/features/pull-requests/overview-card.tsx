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
import type { MergeStatus } from "./merge-status";
import { mergeMethod } from "./merge-methods";
import type { PullRequest } from "./model";
import { checkFailed } from "./required-checks";
import { branch } from "./presentation";

export const summaryIcons: Record<
  MergeStatus["tone"],
  typeof CheckCircleFillIcon
> = {
  merged: GitMergeIcon,
  muted: ShieldLockIcon,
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

export function pullMetrics(
  pull: PullRequest,
  repo: Repository,
  mergeAnchor: string,
) {
  const req = pull.merge_requirements;
  const route = { view: "pulls", pull: String(pull.number) };
  // A required context can have two reports. Both must pass, and a
  // failure on either side takes precedence over a pending report.
  const totalChecks = req.checks.length;
  const passedChecks = req.checks.filter(
    (c) =>
      c.state === "success" &&
      (!c.additional_report || c.additional_report.state === "success"),
  ).length;
  const failedChecks = req.checks.filter(checkFailed).length;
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
      ? "None required"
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
      ? "See inline threads"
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
          : "None required";
  const approvalsPercent =
    changesRequested > 0
      ? 100
      : requiredApprovals > 0
        ? Math.round((approvals / requiredApprovals) * 100)
        : approvals > 0
          ? 100
          : 0;

  return [
    {
      label: "Checks",
      summary: checksSummary,
      tone: checksTone,
      percent: checksPercent,
      href: repoHref(repo, { ...route, pull_tab: "checks" }),
    },
    {
      label: "Approvals",
      summary: approvalsSummary,
      tone: approvalsTone,
      percent: approvalsPercent,
      href: mergeAnchor,
    },
    {
      label: "Conversations",
      summary: conversationsSummary,
      tone: conversationsTone,
      percent: conversationsPercent,
      href: repoHref(repo, {
        ...route,
        pull_tab: "files",
        ...(unresolved ? { threads: "unresolved" } : {}),
      }),
    },
  ] as const;
}

export function PullOverviewCard({
  status,
  repo,
  pull,
}: {
  status: MergeStatus;
  repo: Repository;
  pull: PullRequest;
}) {
  const Icon = summaryIcons[status.tone];
  const headlineNote = pull.merge ? (
    <>
      <Author author={pull.merge.author} />{" "}
      {mergeMethod(pull.merge.method).completion}{" "}
      <code>{short(pull.merge.commit_oid)}</code> into{" "}
      <code>{branch(pull.base_ref)}</code>.
    </>
  ) : (
    status.hint
  );

  const mergeAnchor = `${repoHref(repo, {
    view: "pulls",
    pull: String(pull.number),
  })}#merge-requirements`;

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
        <Link className="pull-overview-action" href={mergeAnchor}>
          Merge requirements
          <ChevronRightIcon size={14} aria-hidden="true" />
        </Link>
      </div>
      <div className="pull-overview-metrics">
        {pullMetrics(pull, repo, mergeAnchor).map(
          ({ label, summary, tone, percent, href }) => (
            <Link className="pull-overview-metric" key={label} href={href}>
              <div className="pull-overview-metric-row">
                <span className="pull-overview-metric-name">{label}</span>
                <span className="pull-overview-metric-value">{summary}</span>
                <ChevronRightIcon size={14} aria-hidden="true" />
              </div>
              <div className="pull-overview-track" aria-hidden="true">
                <span
                  className={`pull-overview-fill ${tone}`}
                  style={{ width: `${metricFill(percent)}%` }}
                />
              </div>
            </Link>
          ),
        )}
      </div>
    </section>
  );
}
