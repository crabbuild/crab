import { useIssueWorkspace } from "./table";
import { discussionFilters } from "@/components/discussion/list";
import { DiscussionResults } from "@/components/discussion/results";
import { repoHref } from "@/lib/repository-route";

import { Button } from "@/components/ui/button";

import { navigate, type Repository } from "@/lib/api";

import { DiscussionSearch } from "@/components/discussion/search";
import { PinnedIssues } from "./pins";
import { BookmarkPlusIcon } from "lucide-react";

export function IssueList({
  repo,
  url,
  csrf,
  account,
}: {
  repo: Repository;
  url: URL;
  csrf: string;
  account: string | null;
}) {
  const workspace = useIssueWorkspace();
  const filters = discussionFilters(url);
  const query = url.searchParams.get("q") ?? "";
  return (
    <section className="issues-page">
      <div className="issues-heading">
        <h2>All issues</h2>
        <div className="flex shrink-0 items-center gap-2">
          {account && (
            <Button
              variant="outline"
              onClick={() =>
                navigate(
                  repoHref(repo, {
                    view: "issue-views",
                    ...filters,
                    q: query || "is:issue is:open",
                    new: "1",
                  }),
                )
              }
            >
              <BookmarkPlusIcon data-icon="inline-start" /> Save view
            </Button>
          )}
          {!repo.archived && !repo.public_read_only && (
            <Button
              variant="default"
              onClick={() =>
                navigate(repoHref(repo, { view: "issues", issue: "new" }))
              }
            >
              New issue
            </Button>
          )}
        </div>
      </div>
      <PinnedIssues repo={repo} csrf={csrf} />
      <DiscussionSearch
        repo={repo}
        label="Search issues"
        placeholder="Search all issues"
        value={query}
        onSearch={(value) =>
          navigate(
            repoHref(repo, {
              view: "issues",
              ...filters,
              q: value || undefined,
            }),
          )
        }
      />
      <DiscussionResults
        workspace={workspace}
        repo={repo}
        url={url}
        view="issues"
        csrf={csrf}
      />
    </section>
  );
}
