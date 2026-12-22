import {
  createContext,
  useContext,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  type ReactNode,
} from "react";
import {
  ChevronDownIcon,
  PanelLeftCloseIcon,
  PanelLeftOpenIcon,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  Tooltip,
  TooltipContent,
  TooltipTrigger,
} from "@/components/ui/tooltip";
import { useBrowserPreference } from "@/lib/browser-preference";
import { useMediaQuery } from "@/lib/media-query";
import { Link } from "./link";

const Sidebar = createContext<{ collapsed: boolean; close: () => void } | null>(
  null,
);

export function WorkspaceItem({
  label,
  icon,
  active,
  description,
  children,
  ...action
}: {
  label: string;
  icon: ReactNode;
  active?: boolean;
  description?: string;
  children?: ReactNode;
} & ({ href: string } | { onSelect: () => void })) {
  const sidebar = useContext(Sidebar);
  const content = (
    <>
      {icon}
      <span
        className={
          children
            ? "discussion-sidebar-label min-w-0 flex-1"
            : "discussion-sidebar-label"
        }
      >
        {children ?? label}
      </span>
    </>
  );
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        {"href" in action ? (
          <Link
            className={active ? "active" : ""}
            aria-label={label}
            aria-current={active ? "page" : undefined}
            href={action.href}
            onClick={sidebar?.close}
          >
            {content}
          </Link>
        ) : (
          <Button
            variant="ghost"
            className={active ? "workspace-action active" : "workspace-action"}
            aria-label={label}
            aria-pressed={active}
            aria-description={description}
            onClick={() => {
              sidebar?.close();
              action.onSelect();
            }}
          >
            {content}
          </Button>
        )}
      </TooltipTrigger>
      {sidebar?.collapsed && (
        <TooltipContent side="right" className="wrap-anywhere">
          {label}
          {description && " · " + description}
        </TooltipContent>
      )}
    </Tooltip>
  );
}

export function RepositoryWorkspace({
  label,
  current,
  navigation,
  focused = false,
  children,
}: {
  label: string;
  current: string;
  navigation: ReactNode;
  focused?: boolean;
  children: ReactNode;
}) {
  const id = useId();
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
    // Keep long menus scrollable between the repository header and footer.
    // The sidebar itself spans the entire page, including tall job logs.
    const update = () => {
      const { top, bottom } = element.getBoundingClientRect();
      const available = Math.min(innerHeight, bottom) - Math.max(0, top);
      element.style.setProperty(
        "--sidebar-visible-height",
        `${Math.max(200, available)}px`,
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
  }, [compact, focused]);
  const collapsed = !compact && sidebar === "collapsed";
  const toggle = collapsed ? "Expand sidebar" : "Collapse sidebar";
  const ToggleIcon = collapsed ? PanelLeftOpenIcon : PanelLeftCloseIcon;
  function close() {
    if (!compact) return;
    setMobileExpanded(false);
    mobileToggle.current?.focus({ preventScroll: true });
  }
  return (
    <div
      className="discussion-workspace"
      data-sidebar={focused ? "hidden" : compact ? undefined : sidebar}
    >
      {!focused && (
        <aside
          ref={sidebarElement}
          className="discussion-sidebar repository-sidebar"
          aria-label={label}
          onKeyDown={(event) => {
            if (!compact || !mobileExpanded || event.key !== "Escape") return;
            event.stopPropagation();
            close();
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
              <span className="min-w-0 overflow-hidden text-ellipsis">
                {current}
              </span>
              <ChevronDownIcon data-icon="inline-end" />
            </Button>
          )}
          <nav id={id} aria-label={label} hidden={compact && !mobileExpanded}>
            <Sidebar.Provider value={{ collapsed, close }}>
              {navigation}
            </Sidebar.Provider>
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
      )}
      <div className="discussion-workspace-main">{children}</div>
    </div>
  );
}
