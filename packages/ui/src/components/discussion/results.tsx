import { useIssueEditor } from "@/features/issues/editor";
import { Button } from "@/components/ui/button";
import { useState, type MouseEvent } from "react";
import { IssueTable, type Workspace } from "@/features/issues/table";
import { IssuePreview } from "@/features/issues/preview";
import type { IssueListItem } from "@/features/issues/model";
import { useBrowserPreference } from "@/lib/browser-preference";
import { branch } from "@/features/pull-requests/presentation";
import { CircleDotIcon, FileDiff, GitPullRequestIcon } from "lucide-react";
import {
  Empty,
  EmptyHeader,
  EmptyMedia,
  EmptyTitle,
  EmptyDescription,
} from "@/components/ui/empty";
import { Link } from "@/components/navigation/link";
import { StackToggle, useDiscussionTree } from "./tree";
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
  workspace,
  href = (filters) => repoHref(repo, { view, ...filters }),
}: {
  repo: Repository;
  url: URL;
  view: "issues" | "pulls";
  csrf: string;
  workspace?: Workspace;
  href?: (filters: Record<string, string | undefined>) => string;
}) {
  const [density, setDensity] = useBrowserPreference(
    "crab-discussion-density",
    ["default", "comfortable", "compact"] as const,
  );
  const filters = discussionFilters(url);
  const before = url.searchParams.get("before") ?? undefined;
  const query = url.searchParams.get("q") ?? "";
  const [preview, setPreview] = useState<{
    scope: string;
    trigger: HTMLElement;
    items: IssueListItem[];
    initial: number;
  }>();
  const [revision, setRevision] = useState(0);
  const page = useRequest<DiscussionPage<DiscussionItem>>(
    endpoint(repo, view, { ...filters, before }),
    undefined,
    undefined,
    revision ? { revision } : undefined,
  );
  const scope = repo.id + url.pathname + url.search;
  const layout = useDiscussionTree(
    page.data?.items ?? [],
    view === "pulls",
    scope,
    workspace,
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
  const editor = useIssueEditor(repo, csrf, scope, () => {
    if (before) navigate(href(filters));
    else setRevision((value) => value + 1);
  });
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
        disabled={editor.editing || !selectable || page.loading}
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
  function openIssue(event: MouseEvent<HTMLAnchorElement>) {
    if (
      event.defaultPrevented ||
      event.button !== 0 ||
      event.metaKey ||
      event.ctrlKey ||
      event.shiftKey ||
      event.altKey
    )
      return;
    const destination = event.currentTarget.getAttribute("href");
    if (!destination) return;
    event.preventDefault();
    layout.remember(destination);
    navigate(destination);
    history.replaceState({ ...history.state, issueOrigin: repo.id }, "");
  }
  const editable =
    view === "issues" &&
    selectable &&
    !bulk.identityChanged &&
    !bulk.locked &&
    !bulk.selected.length;
  const issues = layout.visible.filter((item) => item.kind === "issue");
  const row = (item: DiscussionItem) => (
    <DiscussionRow
      key={`${item.kind}:${item.number}`}
      item={item}
      table={layout.table}
      editor={
        editable &&
        item.kind === "issue" &&
        (layout.table || (layout.organizing && item.hierarchy))
          ? editor.row(item, issues, layout.organizing)
          : undefined
      }
      onOpen={
        view === "issues" && item.kind === "issue" ? openIssue : undefined
      }
      onPreview={
        view === "issues" && item.kind === "issue" && !bulk.identityChanged
          ? (trigger) => {
              const items = layout.visible.filter(
                (row) => row.kind === "issue",
              );
              setPreview({
                scope,
                trigger,
                items,
                initial: items.indexOf(item),
              });
            }
          : undefined
      }
      position={layout.tree ? layout.positions.get(item) : undefined}
      selecting={editor.editing || !!bulk.selected.length}
      pullList={view === "pulls"}
      repo={repo}
      selection={
        selectable || bulk.selected.length
          ? {
              checked: bulk.checked(item),
              disabled:
                editor.editing ||
                !selectable ||
                bulk.locked ||
                bulk.identityChanged,
              toggle: (range) => bulk.toggle(item, range),
            }
          : undefined
      }
    />
  );
  const Icon = view === "issues" ? CircleDotIcon : GitPullRequestIcon;
  return (
    <>
      {preview && preview.scope === scope && !bulk.identityChanged && (
        <IssuePreview
          {...preview}
          onOpen={openIssue}
          repo={repo}
          csrf={csrf}
          selecting={Boolean(bulk.selected.length || bulk.recovering)}
          onClose={(changed) => {
            setPreview(undefined);
            // Refresh once after triage. A label change can remove the active
            // match, so keep the navigation order stable until the drawer closes.
            if (!changed) return;
            if (before) navigate(href(filters));
            else setRevision((value) => value + 1);
          }}
        />
      )}
      {before && (
        <Link className="discussion-page-reset" href={href(filters)}>
          Back to first page
        </Link>
      )}
      <RequestWidget
        timing={page.timing}
        label={view === "issues" ? "Issues" : "Pull requests"}
      >
        <div className="issue-list-panel panel" ref={layout.list}>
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
                <div
                  inert={
                    editor.editing ||
                    (bulk.selected.length > 0 &&
                      (view === "pulls" || layout.hasFolds))
                  }
                >
                  {layout.toolbar(!!bulk.selected.length)}
                </div>
                {editable && layout.treeView && (
                  <div className="flex flex-wrap items-center gap-2 border-b px-4 py-2 text-xs text-muted-foreground">
                    <Button
                      size="xs"
                      variant="outline"
                      aria-pressed={layout.organizing}
                      disabled={editor.locked}
                      onClick={() => {
                        editor.cancel();
                        layout.setEditing(!layout.organizing);
                      }}
                    >
                      {layout.organizing ? "Done organizing" : "Organize tree"}
                    </Button>
                    {layout.organizing && (
                      <>
                        Drag a handle or click it to move. Siblings follow saved
                        priority.
                        <span
                          data-issue-drop={0}
                          className="ml-auto rounded border border-dashed px-3 py-1.5 data-[drop]:border-primary data-[drop]:bg-accent"
                        >
                          Drop to make root
                        </span>
                      </>
                    )}
                  </div>
                )}
                {editable && editor.status}
                {layout.table ? (
                  <IssueTable layout={layout.table}>
                    {layout.visible.map(row)}
                  </IssueTable>
                ) : layout.stackGroups?.length === 0 ? (
                  <Empty className="min-h-48">
                    <EmptyHeader>
                      <EmptyTitle role="heading" aria-level={3}>
                        No stacks on this page
                      </EmptyTitle>
                      <EmptyDescription>
                        Choose List to see all matching pull requests, or open
                        another results page.
                      </EmptyDescription>
                    </EmptyHeader>
                  </Empty>
                ) : layout.stackGroups ? (
                  layout.stackGroups.map((group) => {
                    const pull = group[0];
                    if (pull.kind !== "pull") return null;
                    const position = layout.positions.get(pull)!;
                    return (
                      <section key={pull.number}>
                        <header className="flex flex-wrap items-center gap-2 border-y bg-muted px-4 py-2.5">
                          <h3 className="m-0 text-sm font-semibold">
                            Stack from #{pull.number}
                          </h3>
                          <StackToggle
                            position={position}
                            number={pull.number}
                            disabled={!!bulk.selected.length}
                          />
                          <span className="min-w-0 flex-1 basis-28 text-xs text-muted-foreground wrap-anywhere">
                            Base <code>{branch(pull.base_ref)}</code>
                          </span>
                          <Button variant="outline" size="sm" asChild>
                            <Link
                              aria-label={`Review stack from #${pull.number} in Files changed`}
                              href={repoHref(repo, {
                                view: "pulls",
                                pull: String(pull.number),
                                pull_tab: "files",
                                stack: "compact",
                              })}
                            >
                              <FileDiff /> Review stack
                            </Link>
                          </Button>
                        </header>

                        <ul
                          className="issue-list"
                          data-density={density}
                          data-pulls
                          aria-label={`Stack from #${pull.number}`}
                        >
                          {group.map(row)}
                        </ul>
                      </section>
                    );
                  })
                ) : data.items.length ? (
                  <ul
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
                    {layout.visible.map(row)}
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
