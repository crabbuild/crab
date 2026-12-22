import {
  createContext,
  useContext,
  useEffect,
  useState,
  type ReactNode,
  type Dispatch,
  type SetStateAction,
} from "react";
import {
  IssueOpenedIcon,
  CircleIcon,
  PencilIcon,
  PersonIcon,
  GitPullRequestIcon,
  TagIcon,
  MilestoneIcon,
  ProjectIcon,
} from "@primer/octicons-react";
import { AtSignIcon, BookmarkIcon, ClockIcon } from "lucide-react";
import { inboxHref } from "@/features/notifications/filters";
import {
  RepositoryWorkspace,
  WorkspaceItem,
} from "@/components/navigation/workspace";
import { type Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
import { discussionQuery } from "./list";

type Selection = {
  view: "issues" | "pulls";
  query: string;
  mine: boolean;
  assigned: boolean;
  reviewRequested: boolean;
};
const Navigation = createContext<Dispatch<
  SetStateAction<Selection | undefined>
> | null>(null);

export function useDiscussionNavigation(
  view: "issues" | "pulls",
  query: string,
  mine: boolean | undefined,
  assigned: boolean | undefined,
  reviewRequested: boolean | undefined,
) {
  const report = useContext(Navigation);
  useEffect(() => {
    if (
      mine !== undefined &&
      assigned !== undefined &&
      reviewRequested !== undefined
    )
      report?.({ view, query, mine, assigned, reviewRequested });
  }, [view, query, mine, assigned, reviewRequested, report]);
}

export function DiscussionWorkspace({
  repo,
  url,
  view,
  showNavigation,
  children,
}: {
  repo: Repository;
  url: URL;
  view:
    | "issues"
    | "pulls"
    | "labels"
    | "milestones"
    | "issue-views"
    | "projects";
  showNavigation: boolean;
  children: ReactNode;
}) {
  const [selection, report] = useState<Selection>();
  if (!showNavigation) return children;
  const pulls = view === "pulls";
  const label = pulls ? "Pull request navigation" : "Issue navigation";
  const query = discussionQuery(url, pulls ? "pulls" : "issues");
  const mine =
    selection?.view === view && selection.query === query
      ? selection.mine
      : undefined;
  const assigned =
    selection?.view === view && selection.query === query
      ? selection.assigned
      : undefined;
  const reviewRequested =
    selection?.view === view && selection.query === query
      ? selection.reviewRequested
      : undefined;
  const root = pulls ? "pulls" : "issues";
  const recent =
    !pulls &&
    view === "issues" &&
    query === "is:issue is:open" &&
    url.searchParams.get("sort") === "updated" &&
    (url.searchParams.get("direction") ?? "desc") === "desc";
  const links = [
    {
      label: pulls ? "Pull requests" : "Issues",
      Icon: pulls ? GitPullRequestIcon : IssueOpenedIcon,
      active:
        view === root &&
        !recent &&
        ((mine === false && assigned === false && reviewRequested === false) ||
          (!url.searchParams.get("q") &&
            mine !== true &&
            assigned !== true &&
            reviewRequested !== true)),
      href: repoHref(repo, { view: root }),
    },
    {
      label: "Assigned to me",
      Icon: PersonIcon,
      active: view === root && assigned === true && reviewRequested !== true,
      href: repoHref(repo, {
        view: root,
        q: pulls ? "assignee:@me is:open" : "is:issue assignee:@me is:open",
      }),
    },
    {
      label: pulls ? "Authored by me" : "Created by me",
      Icon: PencilIcon,
      active:
        view === root &&
        mine === true &&
        assigned !== true &&
        reviewRequested !== true,
      href: repoHref(repo, {
        view: root,
        q: pulls ? "author:@me is:open" : "is:issue author:@me is:open",
      }),
    },
    ...(pulls
      ? [
          {
            label: "Review requests",
            Icon: CircleIcon,
            active: view === root && reviewRequested === true,
            href: repoHref(repo, {
              view: root,
              q: "is:open review-requested:@me",
            }),
          },
        ]
      : [
          {
            label: "Mentioned",
            Icon: AtSignIcon,
            active: false,
            href: inboxHref({
              view: "all",
              repository: repo.id,
              reason: "mention",
              kind: "issue",
            }),
          },
          {
            label: "Recent activity",
            Icon: ClockIcon,
            active: recent,
            href: repoHref(repo, {
              view: "issues",
              q: "is:issue is:open",
              sort: "updated",
              direction: "desc",
            }),
          },
        ]),
  ];
  const planning = [
    ...(!pulls
      ? [
          {
            label: "Views",
            Icon: BookmarkIcon,
            active: view === "issue-views",
            href: repoHref(repo, { view: "issue-views" }),
          },
        ]
      : []),
    {
      label: "Projects",
      Icon: ProjectIcon,
      active: view === "projects",
      href: repoHref(repo, { view: "projects" }),
    },
    {
      label: "Milestones",
      Icon: MilestoneIcon,
      active: view === "milestones",
      href: repoHref(repo, { view: "milestones" }),
    },
    {
      label: "Labels",
      Icon: TagIcon,
      active: view === "labels",
      href: repoHref(repo, { view: "labels" }),
    },
  ];
  const currentView = [...links, ...planning].find((link) => link.active);
  return (
    <Navigation.Provider value={report}>
      <RepositoryWorkspace
        label={label}
        current={currentView?.label ?? (pulls ? "Pull requests" : "Issues")}
        navigation={
          <>
            {[
              { label: "Discussion filters", items: links },
              { label: "Planning", items: planning },
            ].map((group) => (
              <div
                className="discussion-sidebar-group"
                role="group"
                aria-label={group.label}
                key={group.label}
              >
                {group.items.map(({ label, Icon, active, href }) => (
                  <WorkspaceItem
                    key={label}
                    label={label}
                    active={active}
                    href={href}
                    icon={
                      <Icon
                        size={16}
                        className="size-4 shrink-0"
                        aria-hidden="true"
                      />
                    }
                  />
                ))}
              </div>
            ))}
          </>
        }
      >
        {children}
      </RepositoryWorkspace>
    </Navigation.Provider>
  );
}
