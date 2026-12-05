import {
  createContext,
  useContext,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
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
import {
  AtSignIcon,
  BookmarkIcon,
  ChevronDownIcon,
  ClockIcon,
  PanelLeftCloseIcon,
  PanelLeftOpenIcon,
} from "lucide-react";
import { inboxHref } from "@/features/notifications/filters";
import { Button } from "@/components/ui/button";
import {
  Tooltip,
  TooltipContent,
  TooltipTrigger,
} from "@/components/ui/tooltip";
import { Link } from "@/components/navigation/link";
import { type Repository } from "@/lib/api";
import { useBrowserPreference } from "@/lib/browser-preference";
import { useMediaQuery } from "@/lib/media-query";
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
  const id = useId();
  const [selection, report] = useState<Selection>();
  const sidebarElement = useRef<HTMLElement>(null);
  const mobileToggle = useRef<HTMLButtonElement>(null);
  const compact = useMediaQuery("(max-width: 640px)");
  const [mobileExpanded, setMobileExpanded] = useState(false);
  const [sidebar, setSidebar] = useBrowserPreference(
    "crab-discussion-sidebar",
    ["expanded", "collapsed"] as const,
  );
  useLayoutEffect(() => {
    const element = sidebarElement.current;
    if (!element || compact) return;
    // Diagnostic headers and narrow header wrapping change the available height.
    // Measure the sticky position so the collapse action stays in the viewport.
    const update = () => {
      const top = Math.max(0, element.getBoundingClientRect().top);
      element.style.setProperty(
        "--discussion-sidebar-height",
        `${Math.max(200, innerHeight - top)}px`,
      );
    };
    update();
    const observer = new ResizeObserver(update);
    observer.observe(document.body);
    window.addEventListener("resize", update);
    window.addEventListener("scroll", update, { passive: true });
    return () => {
      observer.disconnect();
      window.removeEventListener("resize", update);
      window.removeEventListener("scroll", update);
    };
  }, [showNavigation, compact]);
  if (!showNavigation) return children;
  const collapsed = !compact && sidebar === "collapsed";
  const pulls = view === "pulls";
  const label = pulls ? "Pull request navigation" : "Issue navigation";
  const toggle = collapsed ? "Expand sidebar" : "Collapse sidebar";
  const ToggleIcon = collapsed ? PanelLeftOpenIcon : PanelLeftCloseIcon;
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
      <div
        className="discussion-workspace"
        data-sidebar={compact ? undefined : sidebar}
      >
        <aside
          ref={sidebarElement}
          className="discussion-sidebar"
          aria-label={label}
          onKeyDown={(event) => {
            if (!compact || !mobileExpanded || event.key !== "Escape") return;
            event.stopPropagation();
            setMobileExpanded(false);
            mobileToggle.current?.focus();
          }}
        >
          {compact && (
            <Button
              ref={mobileToggle}
              variant="outline"
              className="discussion-mobile-toggle"
              aria-label={label}
              aria-expanded={mobileExpanded}
              aria-controls={id}
              onClick={(event) => {
                event.currentTarget.focus({ preventScroll: true });
                setMobileExpanded(!mobileExpanded);
              }}
            >
              {currentView?.label ?? (pulls ? "Pull requests" : "Issues")}
              <ChevronDownIcon data-icon="inline-end" />
            </Button>
          )}
          <nav id={id} aria-label={label} hidden={compact && !mobileExpanded}>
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
                  <Tooltip key={label}>
                    <TooltipTrigger asChild>
                      <Link
                        className={active ? "active" : ""}
                        aria-label={label}
                        aria-current={active ? "page" : undefined}
                        href={href}
                        onClick={() => {
                          if (compact) {
                            setMobileExpanded(false);
                            mobileToggle.current?.focus({
                              preventScroll: true,
                            });
                          }
                        }}
                      >
                        <Icon
                          size={16}
                          className="size-4 shrink-0"
                          aria-hidden="true"
                        />
                        <span className="discussion-sidebar-label">
                          {label}
                        </span>
                      </Link>
                    </TooltipTrigger>
                    {collapsed && (
                      <TooltipContent side="right">{label}</TooltipContent>
                    )}
                  </Tooltip>
                ))}
              </div>
            ))}
          </nav>
          {!compact && (
            <Tooltip>
              <TooltipTrigger asChild>
                <Button
                  variant="ghost"
                  size="lg"
                  className="discussion-sidebar-toggle h-11"
                  aria-label={toggle}
                  aria-controls={id}
                  aria-expanded={!collapsed}
                  onClick={() =>
                    setSidebar(collapsed ? "expanded" : "collapsed")
                  }
                >
                  <ToggleIcon data-icon="inline-start" />
                  <span className="discussion-sidebar-label">{toggle}</span>
                </Button>
              </TooltipTrigger>
              {collapsed && (
                <TooltipContent side="right">{toggle}</TooltipContent>
              )}
            </Tooltip>
          )}
        </aside>
        <div className="discussion-workspace-main">{children}</div>
      </div>
    </Navigation.Provider>
  );
}
