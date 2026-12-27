import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import {
  ChevronDown,
  ChevronRight,
  Layers,
  List,
  ListTree,
  Table2,
  Columns3,
  CalendarRange,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import type { DiscussionItem } from "@/components/discussion/row";
import { useBrowserPreference } from "@/lib/browser-preference";
import { stacks, type StackNode } from "@/features/pull-requests/stack";
import type { PullListItem } from "@/features/pull-requests/model";
import { issueTable, type Workspace } from "@/features/issues/table";
import type { IssueListItem } from "@/features/issues/model";

interface IssueNode {
  issue: IssueListItem;
  children: IssueNode[];
}

function issueTrees(items: DiscussionItem[], organizing: boolean) {
  const nodes = new Map<number, IssueNode>();
  for (const issue of items) {
    if (issue.kind === "issue")
      nodes.set(issue.number, { issue, children: [] });
  }
  const roots: IssueNode[] = [];
  // Never pull filtered or off-page relatives into bulk selection. Roots
  // without a matching parent retain a link to it in the row metadata.
  for (const node of nodes.values()) {
    const number = node.issue.hierarchy?.parent;
    const parent = number && nodes.get(number);
    if (parent) parent.children.push(node);
    else roots.push(node);
  }
  for (const { children } of nodes.values()) {
    if (
      organizing ||
      children.some(({ issue }) => issue.hierarchy?.priority !== undefined)
    ) {
      children.sort(
        (a, b) =>
          (a.issue.hierarchy?.priority ?? Infinity) -
            (b.issue.hierarchy?.priority ?? Infinity) ||
          a.issue.number - b.issue.number,
      );
    }
  }
  return roots.filter((node) => node.children.length);
}

export interface TreePosition {
  parent?: number;
  // Each level with a later sibling needs a continuous vertical line.
  lines: boolean[];
  size?: number;
  step?: string;
  expanded?: boolean;
  toggle?: () => void;
}

export function TreeLines({
  lines,
  expanded,
}: Pick<TreePosition, "lines" | "expanded">) {
  return (
    <span
      className="discussion-tree-lines"
      data-children={expanded || undefined}
      aria-hidden="true"
    >
      {lines.map((more, index) => (
        <span key={index} data-more={more || undefined} />
      ))}
    </span>
  );
}

export function useDiscussionTree(
  items: DiscussionItem[],
  pulls: boolean,
  scope: string,
  workspace?: Workspace,
) {
  const [pullView, setPullView] = useBrowserPreference("crab-pull-layout", [
    "tree",
    "list",
    "stacks",
  ]);
  const view = workspace?.value.mode ?? pullView;
  const [restore] = useState(() => {
    if (pulls || typeof history === "undefined") return;
    const entry:
      | { scope: string; ids: number[]; href: string; scroll: number }
      | undefined = history.state?.issueList;
    return entry?.scope === scope ? entry : undefined;
  });
  const [folds, setFolds] = useState<{ scope: string; ids: number[] }>({
    scope,
    ids: restore?.ids ?? [],
  });
  const folded = folds.scope === scope ? folds.ids : [];
  const list = useRef<HTMLDivElement>(null);
  const restored = useRef(false);
  // A history entry owns its folds and focus. Wait for the requested page
  // before restoring scroll because the loading skeleton is much shorter.
  useLayoutEffect(() => {
    if (
      restored.current ||
      restore?.scope !== scope ||
      !items.length ||
      !list.current
    )
      return;
    restored.current = true;
    const link = Array.from(
      list.current.querySelectorAll<HTMLAnchorElement>(".issue-link"),
    ).find((row) => row.getAttribute("href") === restore.href);
    window.scrollTo({ top: restore.scroll, behavior: "instant" });
    link?.focus({ preventScroll: true });
    link?.scrollIntoView({
      block: "nearest",
      inline: "nearest",
      behavior: "instant",
    });
  }, [items, restore, scope]);
  function remember(href: string) {
    history.replaceState(
      {
        ...history.state,
        issueList: { scope, ids: folded, href, scroll: window.scrollY },
      },
      "",
    );
  }
  useEffect(() => {
    function move(event: KeyboardEvent) {
      if (
        (event.key !== "j" && event.key !== "k") ||
        event.defaultPrevented ||
        event.isComposing ||
        event.altKey ||
        event.ctrlKey ||
        event.metaKey ||
        event.shiftKey ||
        !list.current ||
        !(event.target instanceof HTMLElement) ||
        (event.target !== document.body &&
          (!list.current.contains(event.target) ||
            !event.target.matches(".issue-link"))) ||
        document.querySelector('[role="dialog"], [role="menu"]')
      )
        return;
      const links = Array.from(
        list.current.querySelectorAll<HTMLAnchorElement>(".issue-link"),
      );
      const index = links.findIndex((link) => link === event.target);
      const next =
        event.key === "j" ? index + 1 : (index < 0 ? links.length : index) - 1;
      if (links[next]) {
        event.preventDefault();
        links[next].focus();
      }
    }
    document.addEventListener("keydown", move);
    return () => document.removeEventListener("keydown", move);
  }, []);

  const [editing, setEditing] = useState(false);
  const organizing = editing && view === "tree" && !pulls;
  const { roots, positions, ordered, tree, stacksOnly, stackGroups, showTree } =
    useMemo(() => {
      const folded = folds.scope === scope ? folds.ids : [];
      const collapsed = new Set(folded);
      const roots = pulls
        ? stacks(items.filter((item) => item.kind === "pull"))
        : issueTrees(items, organizing);
      const positions = new Map<DiscussionItem, TreePosition>();
      const groups = new Map<DiscussionItem, DiscussionItem[]>();
      for (const root of roots) {
        const group: DiscussionItem[] = [];
        function visit(
          node: StackNode<PullListItem> | IssueNode,
          lines: boolean[],
          hidden: boolean,
          parent?: number,
        ) {
          const item = "pull" in node ? node.pull : node.issue;
          const id = item.number;
          const collapsible = node.children.length > 0 && (!pulls || !parent);
          const expanded =
            node.children.length > 0 && !(collapsible && collapsed.has(id));
          const position: TreePosition = { parent, lines, expanded };
          positions.set(item, position);
          groups.set(item, group);
          if (!hidden) group.push(item);
          let size = 1;
          node.children.forEach((child, i) => {
            // Cap the visual indent for narrow screens. Each row also links
            // to its immediate parent, even beyond the last visible guide.
            size += visit(
              child,
              [...lines.slice(-3), i < node.children.length - 1],
              hidden || !expanded,
              id,
            );
          });
          if (collapsible) {
            position.size = size;
            position.toggle = () =>
              setFolds({
                scope,
                ids: expanded
                  ? [...folded, id]
                  : folded.filter((n) => n !== id),
              });
          }
          return size;
        }
        const total = visit(root, [], false);
        if (pulls && view === "stacks") {
          group.forEach((item, index) => {
            positions.get(item)!.step = `${index + 1}/${total}`;
          });
        }
      }
      // The first matching row anchors the group in the current sort, even
      // when that row is hidden. Keyboard and bulk actions share visible order.
      const seen = new Set<DiscussionItem[]>();
      const stacksOnly = pulls && view === "stacks" && items.length > 0;
      const tree = stacksOnly || (roots.length > 0 && view === "tree");
      const ordered = tree
        ? items.flatMap((item) => {
            const group = groups.get(item);
            if (!group) return stacksOnly ? [] : [item];
            if (seen.has(group)) return [];
            seen.add(group);
            return group;
          })
        : items;
      const showTree =
        roots.length > 0 ||
        (!pulls &&
          items.some((item) => item.kind === "issue" && item.hierarchy));
      return {
        roots,
        positions,
        ordered,
        tree,
        stacksOnly,
        stackGroups: stacksOnly ? [...seen] : undefined,
        showTree,
      };
    }, [items, pulls, organizing, view, folds, scope]);
  const issues =
    !pulls && items.every((item) => item.kind === "issue") ? items : [];
  const table =
    workspace && issues.length && view !== "list" && view !== "tree"
      ? issueTable(issues, workspace)
      : undefined;
  const visible = table?.visible ?? ordered;
  const toolbar = (selecting: boolean) =>
    (showTree || stacksOnly || issues.length > 0) && (
      <div className="flex flex-wrap items-center gap-x-4 gap-y-2 border-b px-4 py-2 text-xs text-muted-foreground">
        <ToggleGroup
          className="discussion-segments max-w-full flex-wrap text-foreground"
          type="single"
          size="sm"
          spacing={0}
          aria-label={pulls ? "Pull request layout" : "Issue layout"}
          value={
            table || stacksOnly || (view === "tree" && showTree) ? view : "list"
          }
          onValueChange={(value) => {
            if (pulls) {
              if (value === "tree" || value === "list" || value === "stacks")
                setPullView(value);
            } else if (
              value === "list" ||
              value === "tree" ||
              value === "table" ||
              value === "board" ||
              value === "timeline"
            ) {
              setEditing(false);
              workspace?.change({ mode: value });
            }
          }}
        >
          <ToggleGroupItem value="list">
            <List />
            List
          </ToggleGroupItem>
          {showTree && (
            <ToggleGroupItem value="tree">
              <ListTree />
              Tree
            </ToggleGroupItem>
          )}
          {pulls && (
            <ToggleGroupItem value="stacks">
              <Layers />
              Stacks
            </ToggleGroupItem>
          )}
          {issues.length > 0 && (
            <>
              <ToggleGroupItem value="table">
                <Table2 />
                Table
              </ToggleGroupItem>
              <ToggleGroupItem value="board">
                <Columns3 />
                Board
              </ToggleGroupItem>
              <ToggleGroupItem value="timeline">
                <CalendarRange />
                Timeline
              </ToggleGroupItem>
            </>
          )}
        </ToggleGroup>
        {table
          ? table.controls
          : showTree && (
              <span>
                {pulls
                  ? `${positions.size} PRs in ${roots.length} ${roots.length === 1 ? "stack" : "stacks"} on this page`
                  : roots.length
                    ? `${positions.size} related issues on this page`
                    : "No related issues on this page"}
              </span>
            )}
        {!pulls && tree && (
          <Button
            size="xs"
            variant="ghost"
            disabled={selecting}
            onClick={() => {
              setFolds({
                scope,
                ids: folded.length
                  ? []
                  : roots.map(
                      (root) =>
                        ("issue" in root ? root.issue : root.pull).number,
                    ),
              });
            }}
          >
            {folded.length ? "Expand all" : "Collapse all"}
          </Button>
        )}
        {visible.length > 0 && (
          <span className="ml-auto hidden items-center gap-1.5 lg:flex [&_kbd]:rounded-sm [&_kbd]:border [&_kbd]:bg-muted [&_kbd]:px-1">
            <kbd>J</kbd>
            <kbd>K</kbd> Navigate{" "}
            {!pulls && (
              <>
                <kbd className="ml-2">Space</kbd> Preview
              </>
            )}{" "}
            <kbd className="ml-2">Enter</kbd> Open
          </span>
        )}
      </div>
    );
  return {
    hasFolds: folded.length > 0,
    organizing,
    setEditing,
    treeView: view === "tree" && showTree && !pulls,
    visible,
    stackGroups,
    positions,
    tree,
    list,
    toolbar,
    table,
    remember,
  };
}

export function StackToggle({
  position,
  number,
  disabled,
}: {
  position: TreePosition;
  number: number;
  disabled: boolean;
}) {
  return (
    <Button
      size="xs"
      variant="ghost"
      className="ms-1.5 h-5 bg-info/10 px-1.5 align-middle text-info-foreground"
      aria-label={`Stack of ${position.size} pull requests starting at #${number}`}
      aria-expanded={position.expanded}
      disabled={disabled}
      onClick={position.toggle}
    >
      <Layers />
      {position.size} PRs
      {position.expanded ? <ChevronDown /> : <ChevronRight />}
    </Button>
  );
}
