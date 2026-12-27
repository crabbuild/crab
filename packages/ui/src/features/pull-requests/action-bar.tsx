import type { ReactNode } from "react";
import {
  ArrowDown,
  ArrowRight,
  ClipboardCheck,
  ListChecks,
  MessagesSquare,
} from "lucide-react";
import { Link } from "@/components/navigation/link";
import { Button } from "@/components/ui/button";
import type { Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
import type { BranchPreview } from "./branch-update";
import { mergeStatusSummary } from "./merge-status";
import type { PullRequest } from "./model";
import { pullMetrics, summaryIcons } from "./overview-card";

const metricIcons = {
  Checks: ListChecks,
  Approvals: ClipboardCheck,
  Conversations: MessagesSquare,
};

export function PullActionBar({
  pull,
  repo,
  comparison,
  tab,
  onJumpToMerge,
  children,
}: {
  pull: PullRequest;
  repo: Repository;
  comparison: BranchPreview;
  tab: string;
  onJumpToMerge: () => void;
  children: ReactNode;
}) {
  const status = mergeStatusSummary(pull, repo, comparison);
  const Icon = summaryIcons[status.tone];
  const route = { view: "pulls", pull: String(pull.number) };
  const merge = `${repoHref(repo, route)}#merge-requirements`;
  const destinations = {
    checks: repoHref(repo, { ...route, pull_tab: "checks" }),
    files: repoHref(repo, { ...route, pull_tab: "files" }),
    threads: repoHref(repo, {
      ...route,
      pull_tab: "files",
      threads: "unresolved",
    }),
    queue: repoHref(repo, {
      view: "pulls",
      action: "queue",
      branch: pull.base_ref,
      focus: String(pull.number),
    }),
    pulls: repoHref(repo, { view: "pulls" }),
  };
  const target = status.target === tab ? undefined : status.target;
  const Arrow = target || tab !== "conversation" ? ArrowRight : ArrowDown;
  return (
    <section
      className={`pull-context-bar ${status.tone}`}
      aria-label="Pull request status summary"
    >
      <div className="pull-context-main">
        <Link
          className="pull-status-link"
          href={merge}
          aria-describedby="pull-status-hint"
          aria-label={
            tab === "conversation"
              ? "Merge status"
              : `${status.label} — jump to merge requirements`
          }
          onClick={onJumpToMerge}
        >
          <span className="pull-status-symbol">
            <Icon size={18} />
          </span>
          <span className="min-w-0">
            <strong aria-live="polite">{status.label}</strong>{" "}
            <span className="text-muted-foreground">#{pull.number}</span>
            <span
              id="pull-status-hint"
              className="pull-status-hint"
              title={status.hint}
            >
              {status.hint}
            </span>
          </span>
        </Link>
      </div>
      {pull.state === "open" && pull.branches_available && tab !== "files" && (
        <div className="pull-context-metrics">
          {pullMetrics(pull, repo, merge).map(
            ({ label, summary, tone, href }) => {
              const MetricIcon = metricIcons[label];
              return (
                <Link
                  key={label}
                  href={href}
                  className={tone}
                  onClick={href === merge ? onJumpToMerge : undefined}
                >
                  <MetricIcon className="size-4" aria-hidden="true" />
                  <span>
                    <span className="pull-metric-label">{label}</span>
                    {summary}
                  </span>
                </Link>
              );
            },
          )}
        </div>
      )}
      <div className="pull-context-actions">
        {children}
        {tab !== "files" && (
          <Button
            asChild
            className={
              status.tone === "ready" && pull.can_merge
                ? "pull-review-cta"
                : undefined
            }
          >
            <Link
              href={target ? destinations[target] : merge}
              onClick={target ? undefined : onJumpToMerge}
            >
              {status.target === tab ? "View requirements" : status.action}
              <Arrow data-icon="inline-end" aria-hidden="true" />
            </Link>
          </Button>
        )}
      </div>
    </section>
  );
}
