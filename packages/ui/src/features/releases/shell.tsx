import { useLayoutEffect, useRef, type ReactNode } from "react";
import { PanelLeftCloseIcon, PanelLeftOpenIcon } from "lucide-react";
import { ListUnorderedIcon, RocketIcon, TagIcon } from "@primer/octicons-react";
import { Link } from "@/components/navigation/link";
import { Button } from "@/components/ui/button";
import {
  Tooltip,
  TooltipContent,
  TooltipTrigger,
} from "@/components/ui/tooltip";
import type { Repository } from "@/lib/api";
import { useBrowserPreference } from "@/lib/browser-preference";
import { useMediaQuery } from "@/lib/media-query";
import { repoHref } from "@/lib/repository-route";
import type { Release } from "./api";

export function ReleaseShell({
  repo,
  active,
  items,
  selectedTag,
  title,
  controls,
  children,
}: {
  repo: Repository;
  active: "releases" | "tags";
  items?: Release[];
  selectedTag?: string;
  title?: ReactNode;
  controls?: ReactNode;
  children: ReactNode;
}) {
  const sidebarElement = useRef<HTMLElement>(null);
  const compact = useMediaQuery("(max-width: 640px)");
  const [sidebar, setSidebar] = useBrowserPreference("crab-release-sidebar", [
    "expanded",
    "collapsed",
  ] as const);
  const collapsed = !compact && sidebar === "collapsed";
  const toggle = collapsed ? "Expand sidebar" : "Collapse sidebar";
  const ToggleIcon = collapsed ? PanelLeftOpenIcon : PanelLeftCloseIcon;

  useLayoutEffect(() => {
    const element = sidebarElement.current;
    if (!element || compact) return;
    // Measure sticky position so the collapse button remains pinned in the viewport.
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
  }, [compact]);

  const navItems = [
    {
      label: "Releases",
      Icon: RocketIcon,
      href: repoHref(repo, { view: "releases" }),
      isActive: active === "releases",
    },
    {
      label: "Tags",
      Icon: TagIcon,
      href: repoHref(repo, { view: "tags" }),
      isActive: active === "tags",
    },
  ];

  return (
    <section className="releases-page">
      <div
        className="discussion-workspace"
        data-sidebar={compact ? undefined : sidebar}
      >
        <aside
          ref={sidebarElement}
          className="discussion-sidebar"
          aria-label="Release navigation"
        >
          <nav aria-label="Releases and tags">
            <div
              className="discussion-sidebar-group"
              role="group"
              aria-label="Views"
            >
              {navItems.map(({ label, Icon, href, isActive }) => (
                <Tooltip key={label}>
                  <TooltipTrigger asChild>
                    <Link
                      className={isActive ? "active" : undefined}
                      aria-label={label}
                      aria-current={isActive ? "page" : undefined}
                      href={href}
                    >
                      <Icon
                        size={16}
                        className="size-4 shrink-0"
                        aria-hidden="true"
                      />
                      <span className="discussion-sidebar-label">{label}</span>
                    </Link>
                  </TooltipTrigger>
                  {collapsed && (
                    <TooltipContent side="right">{label}</TooltipContent>
                  )}
                </Tooltip>
              ))}
            </div>
            {active === "releases" &&
              !collapsed &&
              items &&
              items.length > 0 && (
                <div
                  className="discussion-sidebar-group release-index"
                  role="group"
                  aria-label="Release list"
                >
                  <h3>
                    <ListUnorderedIcon aria-hidden="true" />
                    Release list
                  </h3>
                  {items.map((release, index) => {
                    const isSelected = selectedTag
                      ? release.tag_name === selectedTag
                      : index === 0;
                    return (
                      <Link
                        key={release.number}
                        className={
                          isSelected
                            ? "release-index-link selected"
                            : "release-index-link"
                        }
                        href={repoHref(repo, {
                          view: "releases",
                          release: release.tag_name,
                        })}
                      >
                        <span className="truncate">
                          {release.title || release.tag_name}
                        </span>
                      </Link>
                    );
                  })}
                </div>
              )}
          </nav>
          {!compact && (
            <Tooltip>
              <TooltipTrigger asChild>
                <Button
                  type="button"
                  variant="ghost"
                  size="lg"
                  className="discussion-sidebar-toggle h-11"
                  aria-label={toggle}
                  aria-expanded={!collapsed}
                  onClick={() =>
                    setSidebar(collapsed ? "expanded" : "collapsed")
                  }
                >
                  <ToggleIcon data-icon="inline-start" aria-hidden="true" />
                  <span className="discussion-sidebar-label">{toggle}</span>
                </Button>
              </TooltipTrigger>
              {collapsed && (
                <TooltipContent side="right">{toggle}</TooltipContent>
              )}
            </Tooltip>
          )}
        </aside>
        <div className="discussion-workspace-main">
          <div className="release-main-inner">
            {(title || controls) && (
              <div className="release-main-header">
                <div className="release-main-title">{title}</div>
                {controls && (
                  <div className="release-main-controls">{controls}</div>
                )}
              </div>
            )}
            {children}
          </div>
        </div>
      </div>
    </section>
  );
}
