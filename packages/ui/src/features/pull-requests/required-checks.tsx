import { useState } from "react";
import { ChevronDownIcon, RefreshCwIcon } from "lucide-react";
import { Link } from "@/components/navigation/link";
import { Button } from "@/components/ui/button";
import type { Repository } from "@/lib/api";
import { short } from "@/lib/format";
import { isIntegrationProvider, providerName } from "@/lib/integrations";
import { repoHref } from "@/lib/repository-route";
import {
  CheckCircleFillIcon,
  ClockIcon,
  XCircleFillIcon,
} from "@primer/octicons-react";
import type { PullRequest, RequiredCheckReport } from "./model";

type Checks = PullRequest["merge_requirements"]["checks"];

function waiting(report: RequiredCheckReport) {
  return report.state === null || report.state === "pending";
}

function failed(report: RequiredCheckReport) {
  return report.state === "error" || report.state === "failure";
}

export function checkFailed(check: Checks[number]) {
  return (
    failed(check) ||
    Boolean(check.additional_report && failed(check.additional_report))
  );
}

// A status and run with the same name form one requirement. A failure
// on either side outranks a waiting report, and both must pass.
function checkWaiting(check: Checks[number]) {
  return (
    waiting(check) ||
    Boolean(check.additional_report && waiting(check.additional_report))
  );
}

export function waitingForChecks(checks: Checks) {
  return checks.some(checkWaiting);
}

export function groupChecks(checks: Checks) {
  const failing: Checks = [];
  const pending: Checks = [];
  const passed: Checks = [];
  for (const check of checks) {
    if (checkFailed(check)) failing.push(check);
    else if (checkWaiting(check)) pending.push(check);
    else passed.push(check);
  }
  return { failing, pending, passed };
}

function reports(check: Checks[number]) {
  return check.additional_report ? [check, check.additional_report] : [check];
}

export function requiredRunOrder(checks: Checks) {
  // IDs distinguish the current report from an older attempt with the same name.
  const runs = checks
    .flatMap(reports)
    .filter((report) => report.run_id != null);
  return new Map(
    runs.map((report) => [
      report.run_id,
      failed(report) ? 0 : waiting(report) ? 1 : 2,
    ]),
  );
}

function stateLabel(report: RequiredCheckReport) {
  switch (report.state) {
    case null:
      return report.description
        ? "Waiting"
        : "Expected — Waiting for status to be reported.";
    case "pending":
      return report.run_status === "queued" ? "Queued" : "In progress";
    case "success":
      return "Passed";
    case "failure":
      return "Failed";
    case "error":
      return "Error";
  }
}

export function RequiredChecks({
  repo,
  pull,
  oid,
  checks,
  candidate,
  queue,
  source,
  refresh,
}: {
  repo: Repository;
  pull: number;
  oid: string | null;
  checks: Checks;
  candidate?: boolean;
  queue?: boolean;
  source?: PullRequest["head_repository"];
  refresh?: () => void;
}) {
  const [showPassed, setShowPassed] = useState(false);
  if (!checks.length) return null;
  const testedOid = checks[0]?.head_sha ?? oid;
  const groups = groupChecks(checks);
  const unsuccessful = groups.failing.length > 0;
  const pending = groups.pending.length > 0;
  const foldPassed = groups.passed.length > 0 && checks.length > 2;
  const visible = [...groups.failing, ...groups.pending];
  if (!foldPassed || showPassed) visible.push(...groups.passed);
  const SummaryIcon = unsuccessful
    ? XCircleFillIcon
    : pending
      ? ClockIcon
      : CheckCircleFillIcon;
  return (
    <div
      className={`required-checks ${unsuccessful ? "failure" : pending ? "pending" : "success"}`}
    >
      <div className="required-checks-summary">
        <SummaryIcon size={20} />
        <div className="min-w-0 flex-1">
          <strong aria-live="polite">
            {unsuccessful
              ? "Required checks failed"
              : pending
                ? "Required checks are waiting"
                : queue
                  ? "Required checks passed on the PR head"
                  : "All required checks have passed"}
          </strong>
          {testedOid && (
            <p className="m-0 text-xs text-muted-foreground">
              {candidate ? "Merge candidate commit" : "Pull request head"}{" "}
              {candidate ? (
                <code title={testedOid}>{short(testedOid)}</code>
              ) : (
                <Link
                  href={repoHref(source ?? repo, {
                    view: "commit",
                    rev: testedOid,
                    repository_id: source?.id,
                  })}
                >
                  <code title={testedOid}>{short(testedOid)}</code>
                </Link>
              )}
            </p>
          )}
        </div>
        <div className="required-progress">
          <span
            className="flex overflow-hidden rounded-full"
            aria-hidden="true"
          >
            <span
              className="h-1.5 bg-success"
              style={{ flex: groups.passed.length }}
            />
            <span
              className="h-1.5 bg-warning"
              style={{ flex: groups.pending.length }}
            />
            <span
              className="h-1.5 bg-destructive"
              style={{ flex: groups.failing.length }}
            />
          </span>
          <span>
            {[
              groups.failing.length && `${groups.failing.length} failed`,
              groups.pending.length && `${groups.pending.length} pending`,
              `${groups.passed.length} passed`,
            ]
              .filter(Boolean)
              .join(" · ")}
          </span>
        </div>
        {foldPassed && (
          <Button
            variant="outline"
            size="sm"
            aria-expanded={showPassed}
            onClick={() => setShowPassed(!showPassed)}
          >
            {showPassed ? "Hide passed" : "Show passed"}
            <ChevronDownIcon
              aria-hidden="true"
              className={showPassed ? "rotate-180" : undefined}
            />
          </Button>
        )}
        {refresh && (
          <Button variant="outline" size="sm" onClick={refresh}>
            <RefreshCwIcon aria-hidden="true" /> Refresh checks
          </Button>
        )}
      </div>
      <ul>
        {visible.flatMap((check) =>
          reports(check).map((report) => {
            const provider =
              report.provider === "crab_actions"
                ? "Required workflow · Crab Actions"
                : report.provider === "integration"
                  ? "Required provider"
                  : isIntegrationProvider(report.provider)
                    ? `Required provider · ${providerName(report.provider)}`
                    : report.provider === "crab_status_or_check_run" ||
                        (report.state === null && !report.provider)
                      ? "Expected source · Crab commit status or check run"
                      : report.provider === "crab_check_run" || report.run_id
                        ? "Crab check run"
                        : "Crab commit status";
            const CheckIcon =
              report.state === "success"
                ? CheckCircleFillIcon
                : report.state === "failure" || report.state === "error"
                  ? XCircleFillIcon
                  : ClockIcon;
            return (
              <li
                key={`${check.context}:${report.workflow_id ?? check.integration_id ?? ""}:${provider}`}
                className={report.state ?? "expected"}
              >
                <CheckIcon />
                <span>
                  <span className="flex flex-wrap items-center gap-x-2">
                    <strong>{check.context}</strong>
                    <span className="required-state">
                      {stateLabel(report)}
                      {report.conclusion &&
                        report.conclusion !== report.state &&
                        ` · ${report.conclusion.replaceAll("_", " ")}`}
                    </span>
                  </span>
                  <small>
                    {report.description && `${report.description} · `}
                    {provider}
                    {report.author && ` · Reported by ${report.author}`}
                  </small>
                </span>
                {report.actions_run_id && report.tested_sha ? (
                  <Link
                    href={repoHref(repo, {
                      view: "actions",
                      run: report.actions_run_id,
                    })}
                    title={report.tested_sha}
                  >
                    Tested merge {short(report.tested_sha)}
                  </Link>
                ) : report.run_id ? (
                  <Link
                    href={repoHref(repo, {
                      view: "pulls",
                      pull: String(pull),
                      candidate: candidate ? "1" : undefined,
                      pull_tab: "checks",
                      check: String(report.run_id),
                    })}
                  >
                    Details
                  </Link>
                ) : report.target_url ? (
                  <a href={report.target_url} target="_blank" rel="noreferrer">
                    Details
                  </a>
                ) : null}
              </li>
            );
          }),
        )}
      </ul>
    </div>
  );
}
