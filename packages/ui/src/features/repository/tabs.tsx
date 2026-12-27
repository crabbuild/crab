import { ContextMenu } from "radix-ui";
import { Ellipsis, Pin } from "lucide-react";
import { TabCommands, TabIcon, TabSearch } from "./tab-tools";
import {
  XIcon,
  CodeIcon,
  DatabaseIcon,
  GearIcon,
  GitPullRequestIcon,
  IssueOpenedIcon,
  ProjectIcon,
  WorkflowIcon,
  HubotIcon,
  TableIcon,
} from "@primer/octicons-react";
import {
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type DragEvent,
  type KeyboardEvent,
} from "react";
import { Link } from "@/components/navigation/link";
import type { Repository } from "@/lib/api";
import { useMediaQuery } from "@/lib/media-query";
import { repoHref, type RepositoryRoute } from "@/lib/repository-route";
import type { Item, useOpenItems } from "./open-items";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";

const tabs = [
  { view: "code", label: "Code", Icon: CodeIcon },
  { view: "issues", label: "Issues", Icon: IssueOpenedIcon },
  { view: "pulls", label: "Pull requests", Icon: GitPullRequestIcon },
  { view: "actions", label: "Actions", Icon: WorkflowIcon },
  { view: "agents", label: "Agents", Icon: HubotIcon },
  { view: "projects", label: "Projects", Icon: ProjectIcon },
  { view: "datasets", label: "Datasets", Icon: DatabaseIcon },
  { view: "tables", label: "Tables", Icon: TableIcon },
  { view: "settings", label: "Settings", Icon: GearIcon },
] as const;

type Tab = (typeof tabs)[number]["view"];

function focusTab(event: KeyboardEvent<HTMLElement>) {
  if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
  if (
    !(event.target instanceof HTMLAnchorElement) ||
    !event.currentTarget.contains(event.target)
  )
    return;
  const links = Array.from(event.currentTarget.querySelectorAll("a"));
  const index = links.indexOf(event.target);
  const next = {
    ArrowLeft: (index + links.length - 1) % links.length,
    ArrowRight: (index + 1) % links.length,
    Home: 0,
    End: links.length - 1,
  }[event.key];
  if (next === undefined) return;
  event.preventDefault();
  links[next].focus();
}

export function RepositoryTabs({
  repo,
  route,
  url,
  revision,
  issuesView,
  open,
}: {
  repo: Repository;
  route: RepositoryRoute;
  url: URL;
  revision?: string;
  issuesView: boolean;
  open: ReturnType<typeof useOpenItems>;
}) {
  const compact = useMediaQuery("(max-width: 640px)");
  const active = issuesView
    ? "issues"
    : (tabs.find((tab) => tab.view === route.view)?.view ?? "code");
  const [locations, setLocations] = useState<Partial<Record<Tab, string>>>({});
  const [lastRevision, setLastRevision] = useState<string>();
  const hasRevision =
    active === "code" || active === "datasets" || active === "tables";
  const dataRevision = hasRevision ? revision : lastRevision;
  useEffect(() => {
    if (hasRevision) setLastRevision(revision);
  }, [hasRevision, revision]);
  const address = url.pathname + url.search + url.hash;
  const remember =
    active !== "settings" &&
    route.issue !== "new" &&
    route.pull !== "new" &&
    route.action !== "new" &&
    route.action !== "edit" &&
    !["create", "upload", "delete"].includes(route.view);
  useEffect(() => {
    if (remember) setLocations((last) => ({ ...last, [active]: address }));
  }, [active, address, remember]);

  return (
    <>
      <div className="repo-header">
        <nav
          className="repository-tabs"
          aria-label="Repository"
          onKeyDown={focusTab}
        >
          {tabs.map(({ view, label, Icon }) => {
            if (
              repo.public_read_only &&
              (view === "actions" || view === "projects" || view === "settings")
            )
              return null;
            if (view === "agents" && !repo.agent_enabled) return null;
            const current = active === view;
            const root = repoHref(repo, {
              view,
              rev:
                view === "datasets" || view === "tables"
                  ? dataRevision
                  : undefined,
              section:
                view === "settings" && !repo.can_admin && !repo.can_maintain
                  ? "security"
                  : undefined,
            });
            const href = current ? root : (locations[view] ?? root);
            return (
              <Link
                key={view}
                href={href}
                aria-current={current ? "page" : undefined}
                title={
                  current && root !== address ? `Back to ${label}` : undefined
                }
              >
                <Icon aria-hidden="true" />
                <span className="max-[440px]:sr-only">
                  {compact && view === "pulls" ? "Pulls" : label}
                </span>
              </Link>
            );
          })}
        </nav>
      </div>
      <OpenItems
        {...open}
        onClose={(removed) => {
          const closed = new Set(removed.map((item) => item.href));
          setLocations((last) =>
            Object.fromEntries(
              Object.entries(last).filter(([, href]) => !closed.has(href)),
            ),
          );
          open.close(
            removed,
            repoHref(repo, {
              view: active,
              mode: active === "datasets" ? "files" : undefined,
              rev:
                active === "datasets" || active === "tables"
                  ? dataRevision
                  : undefined,
            }),
          );
        }}
      />
    </>
  );
}

function OpenItems({
  items,
  selected,
  move,
  onClose,
}: {
  items: Item[];
  selected?: string;
  move: ReturnType<typeof useOpenItems>["move"];
  onClose: (items: Item[]) => void;
}) {
  const strip = useRef<HTMLDivElement>(null);
  const [drag, setDrag] = useState<number>();
  const from = items.findIndex((item) => item.key === drag);
  const [drop, setDrop] = useState<number>();
  function finishDrag() {
    setDrag(undefined);
    setDrop(undefined);
  }
  function dragOver(event: DragEvent<HTMLDivElement>) {
    if (from < 0) return;
    event.preventDefault();
    const rail = event.currentTarget;
    const bounds = rail.getBoundingClientRect();
    const x = event.clientX - bounds.left;
    const tabs = Array.from(rail.children);
    // Show the insertion edge. A drop in the center takes the hovered tab's
    // position, whether approaching from the left or the right.
    const before = tabs.findIndex((tab, index) => {
      const rect = tab.getBoundingClientRect();
      return (
        event.clientX < rect.left + rect.width * (index > from ? 0.35 : 0.65)
      );
    });
    const slot = before < 0 ? items.length : before;
    const to = slot > from ? slot - 1 : slot;
    const allowed = !!items[from].pinned === !!items[to].pinned;
    event.dataTransfer.dropEffect = allowed ? "move" : "none";
    if (event.type === "drop") {
      finishDrag();
      if (allowed) move(items[from], to);
      return;
    }
    setDrop(allowed && to !== from ? to : undefined);
    if (x < 24 || x > bounds.width - 24) rail.scrollLeft += x < 24 ? -24 : 24;
  }
  const focusAfterClose = useRef(false);
  useLayoutEffect(() => {
    const rail = strip.current;
    if (focusAfterClose.current) {
      focusAfterClose.current = false;
      const target =
        rail?.querySelector<HTMLElement>("a[aria-current]") ??
        rail?.querySelector("a") ??
        document.querySelector<HTMLElement>(".repository-tabs a[aria-current]");
      target?.focus({ preventScroll: true });
    }
    const tab =
      rail?.querySelector<HTMLElement>("[aria-current]")?.parentElement;
    if (!rail || !tab) return;
    const reveal = () => {
      if (tab.offsetLeft < rail.scrollLeft) rail.scrollLeft = tab.offsetLeft;
      else if (
        tab.offsetLeft + tab.offsetWidth >
        rail.scrollLeft + rail.clientWidth
      )
        rail.scrollLeft = tab.offsetLeft + tab.offsetWidth - rail.clientWidth;
    };
    reveal();
    const observer = new ResizeObserver(reveal);
    observer.observe(rail);
    return () => observer.disconnect();
  }, [selected, items]);
  if (!items.length) return null;
  const counts = new Map<string, number>();
  for (const { label } of items)
    counts.set(label, (counts.get(label) ?? 0) + 1);
  const active = items.find((item) => item.id === selected);
  function close(removed: Item[]) {
    if (
      removed.some((item) => item.edited) &&
      !window.confirm(
        "Close tabs with edits? Unsubmitted comments and editor changes may be lost.",
      )
    )
      return;
    focusAfterClose.current = true;
    onClose(removed);
  }
  const commands = { items, move, close };
  return (
    <nav
      aria-label="Open items"
      className="flex min-w-0 border-b bg-muted"
      onKeyDown={focusTab}
    >
      <div
        ref={strip}
        className="open-items"
        onDragOver={dragOver}
        onDrop={dragOver}
        onDragEnd={finishDrag}
        onDragLeave={(event) => {
          if (
            !(event.relatedTarget instanceof Node) ||
            !event.currentTarget.contains(event.relatedTarget)
          )
            setDrop(undefined);
        }}
      >
        {items.map((item, index) => {
          const { id, label, title, pinned, href } = item;
          const name = counts.get(label) === 1 ? label : title;
          return (
            <ContextMenu.Root key={item.key}>
              <ContextMenu.Trigger asChild>
                <div
                  data-pinned={pinned || undefined}
                  data-dragging={from === index || undefined}
                  data-drop={
                    drop === index
                      ? from < index
                        ? "after"
                        : "before"
                      : undefined
                  }
                >
                  <Link
                    href={href}
                    draggable
                    onDragStart={(event) => {
                      setDrag(item.key);
                      event.dataTransfer.clearData();
                      event.dataTransfer.effectAllowed = "move";
                      event.dataTransfer.setData(
                        "application/x-crab-tab",
                        String(item.key),
                      );
                    }}
                    title={
                      item.description ? name + " · " + item.description : title
                    }
                    aria-label={`Switch to ${name}`}
                    aria-current={id === selected ? "page" : undefined}
                    aria-keyshortcuts={
                      pinned ? "Shift+F10" : "Delete Shift+F10"
                    }
                    onAuxClick={(event) => {
                      if (
                        event.button !== 1 ||
                        event.ctrlKey ||
                        event.metaKey ||
                        event.shiftKey
                      )
                        return;
                      event.preventDefault();
                      if (!pinned) close([item]);
                    }}
                    onKeyDown={(event) => {
                      if (event.key === "Delete" && !pinned) {
                        event.preventDefault();
                        close([item]);
                      }
                      if (event.key === "F10" && event.shiftKey) {
                        event.preventDefault();
                        const anchor = event.currentTarget;
                        const { left, bottom } = anchor.getBoundingClientRect();
                        anchor.dispatchEvent(
                          new MouseEvent("contextmenu", {
                            bubbles: true,
                            cancelable: true,
                            clientX: left,
                            clientY: bottom,
                          }),
                        );
                      }
                    }}
                  >
                    <TabIcon item={item} />
                    <span>{name}</span>
                  </Link>
                  <button
                    type="button"
                    title={pinned ? "Unpin tab" : "Close tab"}
                    aria-label={`${pinned ? "Unpin" : "Close"} ${name}`}
                    onClick={() => (pinned ? move(item, "pin") : close([item]))}
                  >
                    {pinned ? (
                      <Pin size={14} aria-hidden="true" />
                    ) : (
                      <XIcon size={14} aria-hidden="true" />
                    )}
                  </button>
                </div>
              </ContextMenu.Trigger>
              <ContextMenu.Portal>
                <ContextMenu.Content
                  aria-label={`Tab actions for ${name}`}
                  className="tab-commands z-50 max-h-(--radix-context-menu-content-available-height) overflow-y-auto rounded-lg bg-popover p-1 text-popover-foreground shadow-[var(--shadow-overlay)]"
                  collisionPadding={6}
                >
                  <TabCommands context item={item} {...commands} />
                </ContextMenu.Content>
              </ContextMenu.Portal>
            </ContextMenu.Root>
          );
        })}
      </div>
      <div className="flex shrink-0 items-center gap-0.5 border-l px-1">
        <TabSearch items={items} selected={selected} />
        {active && (
          <DropdownMenu>
            <DropdownMenuTrigger
              className="tab-tool"
              aria-label="Tab actions"
              title="Tab actions"
            >
              <Ellipsis size={17} />
            </DropdownMenuTrigger>
            <DropdownMenuContent
              align="end"
              className="tab-commands w-auto overflow-y-auto"
            >
              <TabCommands item={active} {...commands} />
            </DropdownMenuContent>
          </DropdownMenu>
        )}
      </div>
    </nav>
  );
}
