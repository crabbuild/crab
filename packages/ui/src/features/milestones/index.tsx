import { useState } from "react";
import { ArrowLeftIcon, SearchIcon } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Empty,
  EmptyDescription,
  EmptyHeader,
  EmptyMedia,
  EmptyTitle,
} from "@/components/ui/empty";
import {
  IssueOpenedIcon,
  IssueClosedIcon,
  GitPullRequestIcon,
  GitMergeIcon,
  MilestoneIcon,
} from "@primer/octicons-react";
import { endpoint, navigate, useRequest, type Repository } from "@/lib/api";
import { useMutation } from "@/components/discussion/mutations";
import { DiscussionMarkdown } from "@/components/discussion/markdown";
import { RelativeTime } from "@/components/discussion/time";
import { repoHref, repositoryRoute } from "@/lib/repository-route";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { MilestoneForm } from "./form";
import { MilestoneDate, MilestoneProgress } from "./progress";
import type { Milestone, MilestoneDetail, MilestonePage } from "./model";

export default function Milestones({
  repo,
  url,
  csrf,
}: {
  repo: Repository;
  url: URL;
  csrf: string;
}) {
  const route = repositoryRoute(url);
  if (route?.action === "new")
    return repo.archived ? (
      <p className="notice">
        Unarchive this repository before creating a milestone.
      </p>
    ) : (
      <MilestoneForm repo={repo} csrf={csrf} />
    );
  if (route?.milestone)
    return (
      <MilestoneDetailPage
        key={route.milestone}
        repo={repo}
        number={Number(route.milestone)}
        csrf={csrf}
      />
    );
  return <MilestoneList repo={repo} url={url} />;
}

function MilestoneList({ repo, url }: { repo: Repository; url: URL }) {
  const state = url.searchParams.get("state") ?? "open";
  const before = url.searchParams.get("before") ?? undefined;
  const resource = useRequest<MilestonePage>(
    endpoint(repo, "milestones", { state, before }),
  );
  return (
    <section className="milestones-page">
      <div className="issues-heading">
        <h2>Milestones</h2>
        {resource.data?.can_manage && !repo.archived && (
          <Button
            variant="default"
            onClick={() =>
              navigate(repoHref(repo, { view: "milestones", action: "new" }))
            }
          >
            New milestone
          </Button>
        )}
      </div>
      <p className="muted">
        Track a release, a project, or a shared goal across issues and pull
        requests.
      </p>
      <nav className="milestone-filters" aria-label="Milestone state">
        {["open", "closed", "all"].map((value) => (
          <Link
            key={value}
            aria-current={state === value ? "page" : undefined}
            href={repoHref(repo, { view: "milestones", state: value })}
          >
            {value[0].toUpperCase() + value.slice(1)}
          </Link>
        ))}
      </nav>
      <Result state={resource} timingLabel="Milestones">
        {(page) => (
          <>
            {page.items.length ? (
              <ul className="milestone-list panel">
                {page.items.map((value) => (
                  <li key={value.number}>
                    <div className="milestone-overview">
                      <h3>
                        <Link
                          href={repoHref(repo, {
                            view: "milestones",
                            milestone: String(value.number),
                          })}
                        >
                          {value.title}
                        </Link>
                      </h3>
                      <div className="milestone-details">
                        <span className={`milestone-state ${value.state}`}>
                          {value.state === "open" ? "Open" : "Closed"}
                        </span>
                        <MilestoneDate milestone={value} />
                      </div>
                      {value.description && (
                        <p className="milestone-description">
                          {value.description.slice(0, 240)}
                          {value.description.length > 240 ? "…" : ""}
                        </p>
                      )}
                    </div>
                    <MilestoneProgress milestone={value} />
                  </li>
                ))}
              </ul>
            ) : (
              <Empty className="min-h-56 py-12 panel">
                <EmptyHeader>
                  <EmptyMedia variant="icon">
                    <MilestoneIcon aria-hidden="true" />
                  </EmptyMedia>
                  <EmptyTitle role="heading" aria-level={3}>
                    No {state === "all" ? "" : `${state} `}milestones
                  </EmptyTitle>
                  <EmptyDescription>
                    {state === "open"
                      ? "Create a milestone to bring related work together and track completion."
                      : "Milestones matching this state will appear here."}
                  </EmptyDescription>
                </EmptyHeader>
              </Empty>
            )}
            <div className="discussion-pagination">
              {before && (
                <Link
                  className="button-link"
                  href={repoHref(repo, { view: "milestones", state })}
                >
                  First page
                </Link>
              )}
              {page.next !== null && (
                <Link
                  className="button-link"
                  href={repoHref(repo, {
                    view: "milestones",
                    state,
                    before: String(page.next),
                  })}
                >
                  Older milestones
                </Link>
              )}
            </div>
          </>
        )}
      </Result>
    </section>
  );
}

function MilestoneDetailPage({
  repo,
  number,
  csrf,
}: {
  repo: Repository;
  number: number;
  csrf: string;
}) {
  const resource = useRequest<MilestoneDetail>(
    Number.isSafeInteger(number) && number > 0
      ? endpoint(repo, `milestones/${number}`)
      : null,
  );
  const [editing, setEditing] = useState(false);
  const mutation = useMutation(csrf, repo);
  if (!Number.isSafeInteger(number) || number <= 0)
    return <p className="notice error">Milestone not found.</p>;
  return (
    <section className="milestones-page">
      <Link
        className="milestone-back-link"
        href={repoHref(repo, { view: "milestones" })}
      >
        <ArrowLeftIcon size={14} aria-hidden="true" />
        Back to milestones
      </Link>
      <Result state={resource} timingLabel="Milestone">
        {({ milestone, can_manage }) =>
          editing ? (
            <MilestoneForm
              repo={repo}
              milestone={milestone}
              csrf={csrf}
              onCancel={() => setEditing(false)}
              onSaved={() => {
                setEditing(false);
                resource.retry();
              }}
            />
          ) : (
            <>
              <header className="milestone-detail-header">
                <div className="milestone-detail-heading">
                  <h1>{milestone.title}</h1>
                  <div className="milestone-detail-actions">
                    {can_manage && !repo.archived && (
                      <>
                        <Button
                          variant="outline"
                          size="sm"
                          disabled={mutation.pending}
                          onClick={() => setEditing(true)}
                        >
                          Edit
                        </Button>
                        <Button
                          variant="outline"
                          size="sm"
                          disabled={mutation.pending}
                          onClick={async () => {
                            const value = await mutation.run<Milestone>(
                              endpoint(repo, `milestones/${number}`),
                              "PATCH",
                              {
                                version: milestone.version,
                                title: milestone.title,
                                description: milestone.description,
                                due_on: milestone.due_on,
                                state:
                                  milestone.state === "open"
                                    ? "closed"
                                    : "open",
                              },
                            );
                            if (value) resource.retry();
                          }}
                        >
                          {milestone.state === "open"
                            ? "Close milestone"
                            : "Reopen milestone"}
                        </Button>
                      </>
                    )}
                    {!repo.archived && !repo.public_read_only && (
                      <Button
                        variant="default"
                        size="sm"
                        onClick={() =>
                          navigate(
                            repoHref(repo, {
                              view: "issues",
                              issue: "new",
                              initial_milestone: String(number),
                            }),
                          )
                        }
                      >
                        New issue
                      </Button>
                    )}
                  </div>
                </div>
                <div className="milestone-detail-meta">
                  <Badge
                    variant={
                      milestone.state === "open" ? "success" : "secondary"
                    }
                  >
                    {milestone.state === "open" ? "Open" : "Closed"}
                  </Badge>
                  <MilestoneDate milestone={milestone} />
                  <span className="muted" aria-hidden="true">
                    ·
                  </span>
                  <span className="muted">
                    Last updated <RelativeTime value={milestone.updated_at} />
                  </span>
                </div>
                {milestone.description.trim() && (
                  <div className="milestone-detail-description">
                    <DiscussionMarkdown>
                      {milestone.description}
                    </DiscussionMarkdown>
                  </div>
                )}
                <MilestoneProgress milestone={milestone} compact />
              </header>
              {mutation.error && (
                <p className="notice error" role="alert">
                  {mutation.error}{" "}
                  <Button variant="ghost" onClick={resource.retry}>
                    Reload milestone
                  </Button>
                </p>
              )}
              <MilestoneWork repo={repo} milestone={milestone} />
            </>
          )
        }
      </Result>
    </section>
  );
}

interface MilestoneWorkPage {
  items: Array<{
    subject: { kind: "issue" | "pull"; number: number };
    title: string;
    state: "open" | "closed" | "merged";
  }>;
  next: number | null;
}

function MilestoneWork({
  repo,
  milestone,
}: {
  repo: Repository;
  milestone: Milestone;
}) {
  const [before, setBefore] = useState<string>();
  const [stateFilter, setStateFilter] = useState<"open" | "closed">(() =>
    milestone.open_count === 0 && milestone.closed_count > 0
      ? "closed"
      : "open",
  );
  const resource = useRequest<MilestoneWorkPage>(
    endpoint(repo, `milestones/${milestone.number}/items`, { before }),
  );
  const hasAnyItems = milestone.open_count > 0 || milestone.closed_count > 0;
  return (
    <section className="milestone-work" aria-label="Milestone work">
      <div className="milestone-work-panel panel">
        <div className="milestone-work-toolbar">
          <div
            className="milestone-work-tabs"
            role="group"
            aria-label="Filter milestone work by state"
          >
            <button
              type="button"
              className="milestone-work-tab"
              aria-pressed={stateFilter === "open"}
              onClick={() => setStateFilter("open")}
            >
              Open
              <Badge variant="secondary">{milestone.open_count}</Badge>
            </button>
            <button
              type="button"
              className="milestone-work-tab"
              aria-pressed={stateFilter === "closed"}
              onClick={() => setStateFilter("closed")}
            >
              Closed
              <Badge variant="secondary">{milestone.closed_count}</Badge>
            </button>
          </div>
          <Link
            className="milestone-work-browse"
            href={repoHref(repo, {
              view: "issues",
              q: `milestone:${JSON.stringify(milestone.title)}`,
            })}
          >
            View in issues
          </Link>
        </div>
        <Result state={resource} timingLabel="Milestone work">
          {(page) => {
            const visible = page.items.filter((item) =>
              stateFilter === "open"
                ? item.state === "open"
                : item.state !== "open",
            );
            return (
              <>
                {visible.length ? (
                  <ul className="milestone-work-list">
                    {visible.map((item) => {
                      const Icon =
                        item.subject.kind === "issue"
                          ? item.state === "open"
                            ? IssueOpenedIcon
                            : IssueClosedIcon
                          : item.state === "merged"
                            ? GitMergeIcon
                            : GitPullRequestIcon;
                      const href =
                        item.subject.kind === "issue"
                          ? repoHref(repo, {
                              view: "issues",
                              issue: String(item.subject.number),
                            })
                          : repoHref(repo, {
                              view: "pulls",
                              pull: String(item.subject.number),
                            });
                      return (
                        <li key={`${item.subject.kind}/${item.subject.number}`}>
                          <span
                            className={`discussion-row-status ${item.subject.kind === "pull" ? "pull" : "issue"}-status-icon ${item.state}`}
                            role="img"
                            aria-label={item.state}
                          >
                            <Icon />
                          </span>
                          <div>
                            <Link className="issue-link" href={href}>
                              {item.title}
                            </Link>
                            <p className="muted">
                              {item.subject.kind === "issue"
                                ? "Issue"
                                : "Pull request"}{" "}
                              #{item.subject.number} · {item.state}
                            </p>
                          </div>
                        </li>
                      );
                    })}
                  </ul>
                ) : (
                  <Empty className="min-h-56 py-12">
                    <EmptyHeader>
                      <EmptyMedia variant="icon">
                        {hasAnyItems ? (
                          <SearchIcon aria-hidden="true" />
                        ) : (
                          <IssueOpenedIcon aria-hidden="true" />
                        )}
                      </EmptyMedia>
                      <EmptyTitle role="heading" aria-level={3}>
                        {hasAnyItems
                          ? stateFilter === "open"
                            ? "No open items in this milestone"
                            : "No closed items in this milestone"
                          : "No issues or pull requests yet"}
                      </EmptyTitle>
                      <EmptyDescription>
                        {hasAnyItems
                          ? stateFilter === "open"
                            ? "Switch to Closed above to view completed work assigned to this milestone."
                            : "Switch to Open above to view active work assigned to this milestone."
                          : "Assign issues or pull requests to this milestone from their sidebar, or create a new issue to get started."}
                      </EmptyDescription>
                    </EmptyHeader>
                  </Empty>
                )}
                {(before || page.next !== null) && (
                  <div className="discussion-pagination">
                    {before && (
                      <Button
                        variant="outline"
                        onClick={() => setBefore(undefined)}
                      >
                        First page
                      </Button>
                    )}
                    {page.next !== null && (
                      <Button
                        variant="outline"
                        onClick={() => setBefore(String(page.next))}
                      >
                        Older assignments
                      </Button>
                    )}
                  </div>
                )}
              </>
            );
          }}
        </Result>
      </div>
    </section>
  );
}
