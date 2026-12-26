import { useBrowserPreference } from "@/lib/browser-preference";
import { CircleDotIcon, GitPullRequestIcon } from "lucide-react";
import {
  Empty,
  EmptyHeader,
  EmptyMedia,
  EmptyTitle,
  EmptyDescription,
} from "@/components/ui/empty";
import { Link } from "@/components/navigation/link";
import { useDiscussionTree } from "./tree";
import { Result, RequestWidget } from "@/components/request/result";
import { endpoint, navigate, useRequest, type Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
import {
  DiscussionListControls,
  discussionFilters,
  discussionQuery,
  type DiscussionPage,
} from "./list";
import { useDiscussionNavigation } from "./workspace";
import { DiscussionRow, type DiscussionItem } from "./row";
import { BulkActions, BulkCheckbox, useBulkEdit } from "./bulk";

export function DiscussionResults({
  repo,
  url,
  view,
  csrf,
  href = (filters) => repoHref(repo, { view, ...filters }),
}: {
  repo: Repository;
  url: URL;
  view: "issues" | "pulls";
  csrf: string;
  href?: (filters: Record<string, string | undefined>) => string;
}) {
  const [density, setDensity] = useBrowserPreference(
    "crab-discussion-density",
    ["default", "comfortable", "compact"] as const,
  );
  const filters = discussionFilters(url);
  const before = url.searchParams.get("before") ?? undefined;
  const query = url.searchParams.get("q") ?? "";
  const page = useRequest<DiscussionPage<DiscussionItem>>(
    endpoint(repo, view, { ...filters, before }),
  );
  const scope = url.pathname + url.search;
  const layout = useDiscussionTree(
    page.data?.items ?? [],
    view === "pulls",
    repo.id + scope,
  );
  const bulk = useBulkEdit(
    repo,
    csrf,
    layout.visible,
    page.data?.repository_id,
    scope,
    () => {
      if (before) navigate(href(filters));
      else page.retry();
    },
  );
  const selectable = Boolean(page.data?.can_bulk_edit && !repo.archived);
  const selection =
    selectable || bulk.selected.length ? (
      <BulkCheckbox
        bulk={bulk}
        count={layout.visible.length}
        filtered={
          layout.tree &&
          layout.visible.length !== page.data?.items.length &&
          view
        }
        disabled={!selectable || page.loading}
        loading={page.loading}
      />
    ) : undefined;
  useDiscussionNavigation(
    view,
    discussionQuery(url, view),
    page.data?.authored_by_me,
    page.data?.assigned_to_me,
    page.data?.review_requested_from_me,
  );
  const Icon = view === "issues" ? CircleDotIcon : GitPullRequestIcon;
  return (
    <>
      {before && (
        <Link className="discussion-page-reset" href={href(filters)}>
          Back to first page
        </Link>
      )}
      <RequestWidget
        timing={page.timing}
        label={view === "issues" ? "Issues" : "Pull requests"}
      >
        <div className="issue-list-panel panel">
          <div className="discussion-toolbar">
            {selection && (
              <div className="discussion-toolbar-selection">{selection}</div>
            )}
            {/* Keep the filter layout to hold row positions while selection
                checks run. The select-all button stays mounted in both modes. */}
            <DiscussionListControls
              repo={repo}
              href={href}
              url={url}
              view={view}
              data={page.data}
              loading={page.loading}
              density={density}
              onDensityChange={setDensity}
              withSelectAll={Boolean(selection)}
              selecting={Boolean(bulk.selected.length || bulk.recovering)}
            />
            <BulkActions repo={repo} bulk={bulk} />
          </div>
          <Result state={{ ...page, timing: undefined }}>
            {(data) => (
              <>
                {layout.toolbar && (
                  <div inert={!!bulk.selected.length}>{layout.toolbar}</div>
                )}
                {data.items.length ? (
                  <ul
                    ref={layout.list}
                    className="issue-list"
                    data-density={density}
                    data-pulls={view === "pulls" || undefined}
                    aria-label={
                      layout.tree
                        ? view === "pulls"
                          ? "Stacked pull requests"
                          : "Issue hierarchy"
                        : undefined
                    }
                  >
                    {layout.visible.map((item) => (
                      <DiscussionRow
                        key={`${item.kind}:${item.number}`}
                        item={item}
                        position={
                          layout.tree ? layout.positions.get(item) : undefined
                        }
                        selecting={!!bulk.selected.length}
                        pullList={view === "pulls"}
                        repo={repo}
                        selection={
                          selectable || bulk.selected.length
                            ? {
                                checked: bulk.checked(item),
                                disabled:
                                  !selectable ||
                                  bulk.locked ||
                                  bulk.identityChanged,
                                toggle: (range) => bulk.toggle(item, range),
                              }
                            : undefined
                        }
                      />
                    ))}
                  </ul>
                ) : (
                  <Empty className="min-h-64 py-12">
                    <EmptyHeader>
                      <EmptyMedia variant="icon">
                        <Icon aria-hidden="true" />
                      </EmptyMedia>
                      <EmptyTitle role="heading" aria-level={3}>
                        {view === "issues"
                          ? query
                            ? `No results match “${query}”`
                            : "No results"
                          : query
                            ? `No pulls match “${query}”`
                            : "No matching pulls"}
                      </EmptyTitle>
                      <EmptyDescription>
                        {query
                          ? "Try adjusting your search or filters."
                          : view === "issues"
                            ? "Try adjusting your search filters."
                            : "Compare two branches to start a review."}
                      </EmptyDescription>
                    </EmptyHeader>
                  </Empty>
                )}
                {data.next && (
                  <div className="discussion-pagination">
                    <Link href={href({ ...filters, before: data.next })}>
                      {view === "issues" ? "Older results →" : "Older pulls →"}
                    </Link>
                  </div>
                )}
              </>
            )}
          </Result>
        </div>
      </RequestWidget>
    </>
  );
}
