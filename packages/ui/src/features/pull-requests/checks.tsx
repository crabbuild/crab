import { useEffect, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { requiredRunOrder } from "./required-checks";
import { RetrievalComparison } from "./retrieval";
import type { PullRequest } from "./model";
import { Disclosure } from "@/components/ui/collapsible";
import { repoHref } from "@/lib/repository-route";
import {
  CheckCircleFillIcon,
  ClockIcon,
  DotFillIcon,
  SkipIcon,
  XCircleFillIcon,
} from "@primer/octicons-react";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import { DiscussionMarkdown } from "@/components/discussion/markdown";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { short } from "@/lib/format";
import { providerName, type IntegrationProvider } from "@/lib/integrations";

type CheckStatus = "queued" | "in_progress" | "completed";
type CheckConclusion =
  | "action_required"
  | "cancelled"
  | "failure"
  | "neutral"
  | "skipped"
  | "success"
  | "timed_out";

interface CheckStep {
  name: string;
  status: CheckStatus;
  conclusion: CheckConclusion | null;
  log: string | null;
}

interface CheckAnnotation {
  path: string;
  start_line: number;
  end_line: number;
  level: "notice" | "warning" | "failure";
  title: string | null;
  message: string;
}

interface CheckOutput {
  title: string;
  summary: string;
  text: string | null;
  steps: CheckStep[];
  annotations: CheckAnnotation[];
}

interface CheckRun {
  id: number;
  head_sha: string;
  name: string;
  status: CheckStatus;
  conclusion: CheckConclusion | null;
  details_url: string | null;
  output_title: string;
  author: string;
  provider?: "crab" | "crab_actions" | IntegrationProvider;
  actions_run_id?: string;
  version: number;
  started_at: number | null;
  completed_at: number | null;
  created_at: number;
  updated_at: number;
  output?: CheckOutput;
  scan_comparison?: ScanComparison;
}

function checkProvider(provider: "crab_actions" | IntegrationProvider) {
  return provider === "crab_actions" ? "Crab Actions" : providerName(provider);
}

type FindingState = "introduced" | "existing" | "unclassified";

type ScanComparison = { baseline_sha: string } & (
  | {
      state: "ready";
      introduced: number;
      existing: number;
      unclassified: number;
      annotations: FindingState[];
    }
  | { state: "missing" | "incomplete" | "tools_changed" | "unreachable" }
);

const findingLabels: Record<FindingState, string> = {
  introduced: "New",
  existing: "Existing",
  unclassified: "Unclassified",
};

const comparisonMessages = {
  missing: "No matching scan has been reported for this base commit.",
  incomplete: "At least one scan did not finish successfully.",
  tools_changed: "The scans used different tools.",
  unreachable: "This base commit is unavailable.",
};

interface CheckPage {
  sha: string;
  items: CheckRun[];
  next: number | null;
}

function outcome(run: Pick<CheckRun, "status" | "conclusion">) {
  if (run.status !== "completed") return run.status;
  return run.conclusion ?? "failure";
}

function needsAttention(run: Pick<CheckRun, "status" | "conclusion">) {
  return (
    run.status === "completed" &&
    !["success", "skipped", "neutral"].includes(outcome(run))
  );
}

function elapsed(run: CheckRun) {
  if (!run.started_at || !run.completed_at || run.completed_at < run.started_at)
    return;
  const seconds = Math.floor((run.completed_at - run.started_at) / 1000);
  if (!seconds) return "<1s";
  return seconds < 60
    ? `${seconds}s`
    : `${Math.floor(seconds / 60)}m ${seconds % 60}s`;
}

function OutcomeIcon({
  status,
  conclusion,
}: Pick<CheckRun, "status" | "conclusion">) {
  const value = outcome({ status, conclusion });
  if (value === "success") return <CheckCircleFillIcon />;
  if (value === "neutral" || value === "skipped") return <SkipIcon />;
  if (value === "queued" || value === "in_progress") return <ClockIcon />;
  return <XCircleFillIcon />;
}

function label(run: Pick<CheckRun, "status" | "conclusion">) {
  if (run.status === "queued") return "Queued";
  if (run.status === "in_progress") return "In progress";
  return (run.conclusion ?? "failure")
    .split("_")
    .map((part) => part[0].toUpperCase() + part.slice(1))
    .join(" ");
}

function timestamp(value: number | null) {
  if (value === null) return null;
  return new Date(value).toLocaleString(undefined, {
    dateStyle: "medium",
    timeStyle: "short",
  });
}

export function CheckRuns({
  repo,
  pull,
  oid,
  baseOid,
  selected,
  before,
  required = [],
  scopeToPull,
  candidate = false,
  live = false,
  scanHref,
}: {
  repo: Repository;
  oid: string;
  baseOid?: string;
  selected?: number;
  before?: number;
  required?: PullRequest["merge_requirements"]["checks"];
  scopeToPull?: boolean;
  candidate?: boolean;
  live?: boolean;
} & (
  | { pull: number; scanHref?: never }
  | { pull?: never; scanHref: (filters?: Record<string, string>) => string }
)) {
  const scope = scopeToPull && pull !== undefined ? String(pull) : undefined;
  const page = useRequest<CheckPage>(
    endpoint(repo, `commits/${oid}/check-runs`, {
      limit: "50",
      before: before ? String(before) : undefined,
      pull: scope,
      scans_only: scanHref ? "true" : undefined,
    }),
    repo.id,
    undefined,
    live && !before
      ? {
          interval: ({ items }) =>
            items.some((run) => run.status !== "completed") ? 5_000 : 15_000,
        }
      : undefined,
  );
  const requiredOrder = requiredRunOrder(required);
  const rank = (run: CheckRun) => requiredOrder.get(run.id) ?? 3;
  const runs = [...(page.data?.items ?? [])].sort((a, b) => rank(a) - rank(b));
  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState<"All" | "Failed" | "Active">("All");
  const needle = query.trim().toLowerCase();
  const matching = runs.filter((run) =>
    run.name.toLowerCase().includes(needle),
  );
  const groups = {
    All: matching,
    // Required integrations can block merging even on a skipped or neutral run.
    Failed: matching.filter((run) => rank(run) === 0 || needsAttention(run)),
    Active: matching.filter((run) => run.status !== "completed"),
  };
  // Filtering the list must not replace a log being read or fetch a new one on each keystroke.
  const active = page.data && (selected ?? runs[0]?.id);
  const activeRun = page.data?.items.find((run) => run.id === active);
  const baseline =
    activeRun && !activeRun.name.startsWith("Code scanning / ")
      ? undefined
      : baseOid;
  const detail = useRequest<CheckRun>(
    active
      ? endpoint(repo, `commits/${oid}/check-runs/${active}`, {
          pull: scope,
          baseline,
          scans_only: scanHref ? "true" : undefined,
        })
      : null,
    repo.id,
    undefined,
    live
      ? {
          revision: activeRun?.version,
          interval: baseline ? () => 15_000 : undefined,
        }
      : undefined,
  );
  const detailPanel = useRef<HTMLDivElement>(null);
  const selectedDetail =
    !scanHref && selected === detail.data?.id ? selected : undefined;
  useEffect(() => {
    // On narrow screens the results list is stacked above the log. Wait
    // for the selected detail to render before scrolling, never on poll.
    if (selectedDetail && window.matchMedia("(max-width: 640px)").matches) {
      detailPanel.current?.scrollIntoView({ block: "start" });
    }
  }, [selectedDetail]);
  const checkHref =
    scanHref ??
    ((filters: Record<string, string> = {}) =>
      repoHref(repo, {
        view: "pulls",
        pull: String(pull),
        pull_tab: "checks",
        candidate: candidate ? "1" : undefined,
        ...filters,
      }));
  return (
    <section
      className="check-runs"
      aria-label={scanHref ? "Scan reports" : "Checks"}
    >
      <Result state={page} timingLabel="Check runs">
        {(data) =>
          data.items.length ? (
            <>
              <aside
                className="check-run-list"
                aria-label={scanHref ? "Reports for this commit" : "Check runs"}
              >
                <header>
                  <strong>
                    {scanHref ? "Reports for this commit" : "Check runs"}
                  </strong>
                  <code>{short(data.sha)}</code>
                </header>
                {!scanHref && (
                  <div className="check-run-filters">
                    <Input
                      type="search"
                      placeholder="Find a check…"
                      aria-label="Find a check on this page"
                      value={query}
                      onChange={(event) => setQuery(event.target.value)}
                    />
                    <div role="group" aria-label="Filter runs on this page">
                      {(["All", "Failed", "Active"] as const).map((key) => (
                        <button
                          type="button"
                          key={key}
                          aria-pressed={filter === key}
                          onClick={() => setFilter(key)}
                        >
                          {key} <span>{groups[key].length}</span>
                        </button>
                      ))}
                    </div>
                  </div>
                )}
                <nav>
                  {groups[filter].map((run) => {
                    const duration = !scanHref && elapsed(run);
                    return (
                      <Link
                        key={run.id}
                        className={`${active === run.id ? "active" : ""} ${outcome(run)}`}
                        aria-current={active === run.id ? "page" : undefined}
                        href={checkHref({
                          check: String(run.id),
                          ...(before && { check_before: String(before) }),
                        })}
                      >
                        <OutcomeIcon {...run} />
                        <span>
                          <strong>{run.name}</strong>
                          <small>
                            {label(run)}
                            {requiredOrder.has(run.id) && " · Required"}
                            {duration && ` · ${duration}`}
                          </small>
                          {run.provider && run.provider !== "crab" && (
                            <small>{checkProvider(run.provider)}</small>
                          )}
                        </span>
                      </Link>
                    );
                  })}
                </nav>
                {!groups[filter].length && (
                  <div className="grid justify-items-start gap-2 p-4 text-sm">
                    <span role="status">No matching runs on this page.</span>
                    <Button
                      size="sm"
                      variant="outline"
                      onClick={() => {
                        setQuery("");
                        setFilter("All");
                      }}
                    >
                      Clear filters
                    </Button>
                  </div>
                )}
                {(before || data.next) && (
                  <footer>
                    {before && (
                      <Link href={checkHref()}>
                        {scanHref ? "Newest reports" : "Newest checks"}
                      </Link>
                    )}
                    {data.next && (
                      <Link
                        href={checkHref({ check_before: String(data.next) })}
                      >
                        {scanHref ? "Older reports" : "Older checks"}
                      </Link>
                    )}
                  </footer>
                )}
              </aside>
              <div ref={detailPanel} className="check-run-detail">
                <Result state={detail} timingLabel="Check details">
                  {(run) => (
                    <CheckRunDetail
                      key={run.id}
                      review={!scanHref}
                      repo={repo}
                      run={run}
                      sourceRepo={scopeToPull || candidate ? undefined : repo}
                    />
                  )}
                </Result>
              </div>
            </>
          ) : (
            <div className="notice check-empty">
              <ClockIcon size={32} />
              <h3>
                {scanHref
                  ? "No scan reports for this commit"
                  : required.length
                    ? "No detailed check runs"
                    : "No checks have been reported"}
              </h3>
              {!scanHref && (
                <p>
                  {required.length
                    ? "See the required checks above for reported statuses."
                    : "CI check runs for this commit will appear here."}
                </p>
              )}
            </div>
          )
        }
      </Result>
    </section>
  );
}

function CheckRunDetail({
  repo,
  run,
  review,
  sourceRepo,
}: {
  repo: Repository;
  review: boolean;
  run: CheckRun;
  sourceRepo?: Repository;
}) {
  const output = run.output;
  const failedStep = useRef<HTMLElement>(null);
  if (!output) return null;
  const comparison = run.scan_comparison;
  const failureIndex = review ? output.steps.findIndex(needsAttention) : -1;
  return (
    <article className="check-run-content">
      <header className={`check-run-heading ${outcome(run)}`}>
        <OutcomeIcon {...run} />
        <div>
          <h3>{run.name}</h3>
          {run.provider && run.provider !== "crab" && (
            <p className="text-sm font-medium">
              Provider · {checkProvider(run.provider)}
            </p>
          )}
          <p className="muted">
            {label(run)} for <code>{short(run.head_sha)}</code> · reported by{" "}
            {run.author}
            {run.completed_at && ` · completed ${timestamp(run.completed_at)}`}
          </p>
        </div>
        {failureIndex >= 0 && (
          <Button
            variant="outline"
            size="sm"
            onClick={() => {
              const step = failedStep.current?.closest("button");
              if (step?.getAttribute("aria-expanded") === "false") step.click();
              step?.focus();
              step?.scrollIntoView({ block: "center" });
            }}
          >
            Jump to failed step
          </Button>
        )}
        {run.provider === "crab_actions" && run.actions_run_id && (
          <Link
            href={repoHref(repo, { view: "actions", run: run.actions_run_id })}
          >
            View workflow run
          </Link>
        )}
        {run.details_url && (
          <a href={run.details_url} target="_blank" rel="noreferrer">
            External details
          </a>
        )}
      </header>
      {comparison && (
        <section
          aria-label="Scan comparison"
          className="grid gap-1 rounded-md border p-3 text-sm"
        >
          <p>
            Compared with base{" "}
            <code title={comparison.baseline_sha}>
              {short(comparison.baseline_sha)}
            </code>
          </p>
          <p className="text-muted-foreground">
            {comparison.state === "ready"
              ? `${comparison.introduced} new · ${comparison.existing} existing · ${comparison.unclassified} unclassified`
              : comparisonMessages[comparison.state]}
          </p>
        </section>
      )}
      {output.annotations.length > 0 && (
        <section className="check-annotations" aria-label="Annotations">
          <h4>Annotations</h4>
          <ul>
            {output.annotations.map((annotation, index) => {
              const finding =
                comparison?.state === "ready"
                  ? comparison.annotations[index]
                  : undefined;
              const severity = {
                failure: "Error",
                warning: "Warning",
                notice: "Notice",
              }[annotation.level];
              const location =
                `${annotation.path}:${annotation.start_line}` +
                (annotation.end_line === annotation.start_line
                  ? ""
                  : `–${annotation.end_line}`);
              const href =
                sourceRepo &&
                sourceLocation(sourceRepo, run.head_sha, annotation);
              return (
                <li
                  className={annotation.level}
                  key={`${annotation.path}:${annotation.start_line}:${index}`}
                >
                  <DotFillIcon aria-hidden="true" />
                  <div>
                    <strong className="wrap-anywhere">
                      {severity}
                      {annotation.title && ` · ${annotation.title}`}
                    </strong>
                    {finding && (
                      <span className="text-xs text-muted-foreground">
                        {findingLabels[finding]}
                      </span>
                    )}
                    {href ? (
                      <Link className="wrap-anywhere underline" href={href}>
                        <code>{location}</code>
                      </Link>
                    ) : (
                      <code className="wrap-anywhere">{location}</code>
                    )}
                    <p className="whitespace-pre-wrap">{annotation.message}</p>
                  </div>
                </li>
              );
            })}
          </ul>
        </section>
      )}
      <section className="check-output panel">
        <h3>{output.title}</h3>
        <DiscussionMarkdown>{output.summary}</DiscussionMarkdown>
        {output.text && <DiscussionMarkdown>{output.text}</DiscussionMarkdown>}
      </section>
      <section className="check-steps panel" aria-label="Steps">
        <h3>Steps</h3>
        {output.steps.length ? (
          output.steps.map((step, index) => (
            <Disclosure
              key={`${step.name}:${index}`}
              expanded={index === failureIndex}
              summaryClassName={outcome(step)}
              summary={
                <>
                  <OutcomeIcon {...step} />
                  <strong ref={index === failureIndex ? failedStep : undefined}>
                    {step.name}
                  </strong>
                  <span>{label(step)}</span>
                </>
              }
            >
              {run.provider &&
              run.provider !== "crab" &&
              run.provider !== "crab_actions" &&
              (step.name === "Retrieval quality" ||
                step.name === "Retrieval release") &&
              step.log ? (
                <RetrievalComparison
                  repo={repo}
                  head={run.head_sha}
                  log={step.log}
                />
              ) : (
                <pre>
                  <code>{step.log || "No log output was reported."}</code>
                </pre>
              )}
            </Disclosure>
          ))
        ) : (
          <p className="muted">No steps were reported.</p>
        )}
      </section>
    </article>
  );
}

function sourceLocation(
  repo: Repository,
  sha: string,
  annotation: CheckAnnotation,
) {
  const path = annotation.path;
  if (
    path.includes("\\") ||
    path.split("/").some((part) => !part || part === "." || part === "..")
  )
    return undefined;
  const hex = Array.from(new TextEncoder().encode(path), (byte) =>
    byte.toString(16).padStart(2, "0"),
  ).join("");
  const href = repoHref(repo, {
    rev: sha,
    path: hex,
    kind: "Blob",
    repository_id: repo.id,
  });
  return `${href}#L${annotation.start_line}`;
}
