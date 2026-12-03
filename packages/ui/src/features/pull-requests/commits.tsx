import {
  endpoint,
  useRequest,
  type Changes,
  type Commit,
  type Repository,
} from "@/lib/api";
import { CommitSummary } from "@/features/repository/commits/summary";
import { ChangeComparison } from "@/features/repository/diff";
import { Button } from "@/components/ui/button";
import type { CodeThemes } from "@/lib/code-theme";
import { date, short } from "@/lib/format";
import { repoHref } from "@/lib/repository-route";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import {
  CheckIcon,
  CodeIcon,
  CopyIcon,
  GitCommitIcon,
} from "@primer/octicons-react";
import { useEffect, useState } from "react";

import type { Page, PullRequest } from "./model";
import { branch } from "./presentation";

function groupCommitsByDay(commits: Commit[]) {
  const groups: Array<{ day: string; items: Commit[] }> = [];
  for (const commit of commits) {
    const day = date(commit.author_seconds);
    const last = groups[groups.length - 1];
    if (last && last.day === day) last.items.push(commit);
    else groups.push({ day, items: [commit] });
  }
  return groups;
}

export function PullCommits({
  repo,
  pull,
  url,
  selected,
  theme,
  codeThemes,
  onCount,
}: {
  repo: Repository;
  pull: PullRequest;
  url: URL;
  selected?: string;
  theme: "light" | "dark";
  codeThemes: CodeThemes;
  onCount?: (label: string) => void;
}) {
  const cursor = url.searchParams.get("commit_after") ?? undefined;
  const headRepo = pull.head_repository ?? repo;
  const saved = pull.merge
    ? `pulls/${pull.number}/merged-comparison/commits`
    : undefined;
  const commits = useRequest<Page<Commit, string>>(
    selected
      ? null
      : saved
        ? endpoint(repo, saved, { limit: "50", cursor })
        : endpoint(headRepo, "commits", {
            rev: pull.head_oid,
            base: pull.base_oid,
            upstream: pull.head_repository ? repo.id : undefined,
            limit: "50",
            cursor,
          }),
    saved ? repo.id : undefined,
  );
  const [copiedOid, setCopiedOid] = useState<string>();
  const commitPage = commits.data;
  useEffect(() => {
    if (!commitPage || cursor) return;
    onCount?.(
      commitPage.next
        ? `${commitPage.items.length}+`
        : String(commitPage.items.length),
    );
  }, [commitPage, cursor, onCount]);

  async function copyOid(oid: string) {
    try {
      await navigator.clipboard?.writeText(oid);
      setCopiedOid(oid);
      window.setTimeout(() => {
        setCopiedOid((current) => (current === oid ? undefined : current));
      }, 2000);
    } catch {
      // Clipboard may be unavailable outside secure contexts.
    }
  }
  function href(after?: string, oid?: string) {
    return repoHref(repo, {
      view: "pulls",
      pull: String(pull.number),
      pull_tab: "commits",
      pull_commit: oid,
      commit_after: after,
      repository_id: saved ? repo.id : undefined,
    });
  }
  if (selected) {
    return (
      <section className="pull-commits grid min-w-0 gap-4">
        <Link className="justify-self-start" href={href(cursor)}>
          Back to commits
        </Link>
        {saved ? (
          <SavedCommit
            repo={repo}
            resource={`${saved}/${encodeURIComponent(selected)}`}
            theme={theme}
            codeThemes={codeThemes}
          />
        ) : (
          <div className="notice">Select a commit from the pull request.</div>
        )}
      </section>
    );
  }
  return (
    <section className="pull-commits" aria-labelledby="pull-commits-heading">
      <div className="section-heading">
        <div>
          <h3 id="pull-commits-heading">Commits</h3>
          {saved ? (
            <p className="muted">Original commits at merge time.</p>
          ) : (
            <p className="muted">
              Commits proposed from <code>{branch(pull.head_ref)}</code> into{" "}
              <code>{branch(pull.base_ref)}</code>.
            </p>
          )}
        </div>
        <Button variant="outline" size="sm" onClick={commits.retry}>
          Refresh
        </Button>
      </div>
      <Result state={commits} timingLabel="Pull request commits">
        {(page) =>
          page.items.length ? (
            <div className="pull-commit-timeline">
              {groupCommitsByDay(page.items).map((group) => (
                <div key={group.day} className="pull-commit-group">
                  <div className="pull-commit-group-header">
                    <GitCommitIcon aria-hidden="true" />
                    <span>Commits on {group.day}</span>
                  </div>
                  <section className="panel">
                    <ol className="commit-list">
                      {group.items.map((commit) => {
                        const subject = commit.message.split("\n", 1)[0].trim();
                        const commitLink = saved
                          ? href(cursor, commit.oid)
                          : repoHref(headRepo, {
                              view: "commit",
                              rev: commit.oid,
                            });
                        const copied = copiedOid === commit.oid;
                        return (
                          <li key={commit.oid}>
                            <span className="commit-icon" aria-hidden="true">
                              <GitCommitIcon />
                            </span>
                            <div>
                              <Link
                                className="commit-subject"
                                href={commitLink}
                              >
                                {subject || "Untitled commit"}
                              </Link>
                              <p className="muted">
                                <strong>{commit.author}</strong> committed on{" "}
                                {date(commit.author_seconds)}
                              </p>
                            </div>
                            <div className="pull-commit-actions">
                              {saved ? (
                                <Link className="oid" href={commitLink}>
                                  {short(commit.oid)}
                                </Link>
                              ) : (
                                <Link className="oid" href={commitLink}>
                                  {short(commit.oid)}
                                </Link>
                              )}
                              <Button
                                type="button"
                                variant="ghost"
                                size="icon-sm"
                                aria-label={`Copy commit SHA ${short(commit.oid)}`}
                                title={copied ? "Copied" : "Copy full SHA"}
                                onClick={() => void copyOid(commit.oid)}
                              >
                                {copied ? (
                                  <CheckIcon aria-hidden="true" />
                                ) : (
                                  <CopyIcon aria-hidden="true" />
                                )}
                              </Button>
                              {!saved && (
                                <Button
                                  asChild
                                  variant="ghost"
                                  size="icon-sm"
                                  aria-label={`Browse files at ${short(commit.oid)}`}
                                  title="Browse repository at this commit"
                                >
                                  <Link
                                    href={repoHref(headRepo, {
                                      rev: commit.oid,
                                    })}
                                  >
                                    <CodeIcon aria-hidden="true" />
                                  </Link>
                                </Button>
                              )}
                            </div>
                          </li>
                        );
                      })}
                    </ol>
                  </section>
                </div>
              ))}
            </div>
          ) : (
            <div className="notice">
              <GitCommitIcon size={24} />
              <strong>No commits to show</strong>
            </div>
          )
        }
      </Result>
      {(cursor || commits.data?.next) && (
        <div className="discussion-pagination">
          {cursor && <Link href={href()}>Newest commits</Link>}
          {commits.data?.next && (
            <Link href={href(commits.data.next)}>Older commits →</Link>
          )}
        </div>
      )}
    </section>
  );
}

function SavedCommit({
  repo,
  resource,
  theme,
  codeThemes,
}: {
  repo: Repository;
  resource: string;
  theme: "light" | "dark";
  codeThemes: CodeThemes;
}) {
  const commit = useRequest<Changes & { metadata: Commit }>(
    endpoint(repo, resource),
    repo.id,
  );
  return (
    <Result state={commit} timingLabel="Pull request commit">
      {(summary) => (
        <>
          <CommitSummary value={summary.metadata} />
          <ChangeComparison
            state={commit}
            repo={repo}
            rev={summary.commit}
            theme={theme}
            codeThemes={codeThemes}
            fileAction={`${resource}/file`}
          />
        </>
      )}
    </Result>
  );
}
