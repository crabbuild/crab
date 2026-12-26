import { useEffect, useRef, useState } from "react";
import {
  ChevronDown,
  ChevronRight,
  Layers,
  List,
  ListTree,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import type { DiscussionItem } from "@/components/discussion/row";
import { useBrowserPreference } from "@/lib/browser-preference";
import { stacks, type StackNode } from "@/features/pull-requests/stack";
import type { PullListItem } from "@/features/pull-requests/model";
import type { IssueListItem } from "@/features/issues/model";

interface IssueNode {
  issue: IssueListItem;
  children: IssueNode[];
}

function issueTrees(items: DiscussionItem[]) {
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
  return roots.filter((node) => node.children.length);
}

export interface TreePosition {
  parent?: number;
  // Each level with a later sibling needs a continuous vertical line.
  lines: boolean[];
  size?: number;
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
) {
  const [view, setView] = useBrowserPreference(
    pulls ? "crab-pull-layout" : "crab-issue-layout",
    ["tree", "list"],
  );
  const [folds, setFolds] = useState<{ scope: string; ids: number[] }>({
    scope,
    ids: [],
  });
  const folded = folds.scope === scope ? folds.ids : [];
  const list = useRef<HTMLUListElement>(null);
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

  const roots = pulls
    ? stacks(items.filter((item) => item.kind === "pull"))
    : issueTrees(items);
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
        node.children.length > 0 && !(collapsible && folded.includes(id));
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
            ids: expanded ? [...folded, id] : folded.filter((n) => n !== id),
          });
      }
      return size;
    }
    visit(root, [], false);
  }
  // The first matching row anchors the group in the current sort, even
  // when that row is hidden. Keyboard and bulk actions share visible order.
  const seen = new Set<DiscussionItem[]>();
  const tree = roots.length > 0 && view === "tree";
  const visible = tree
    ? items.flatMap((item) => {
        const group = groups.get(item);
        if (!group) return [item];
        if (seen.has(group)) return [];
        seen.add(group);
        return group;
      })
    : items;
  const toolbar = (roots.length > 0 ||
    (!pulls &&
      items.some((item) => item.kind === "issue" && item.hierarchy))) && (
    <div className="flex flex-wrap items-center gap-x-4 gap-y-2 border-b px-4 py-2 text-xs text-muted-foreground">
      <ToggleGroup
        className="discussion-segments text-foreground"
        type="single"
        size="sm"
        spacing={0}
        aria-label={pulls ? "Pull request layout" : "Issue layout"}
        value={view}
        onValueChange={(value) => {
          if (value === "list" || value === "tree") setView(value);
        }}
      >
        <ToggleGroupItem value="list">
          <List />
          List
        </ToggleGroupItem>
        <ToggleGroupItem value="tree">
          <ListTree />
          Tree
        </ToggleGroupItem>
      </ToggleGroup>
      <span>
        {pulls
          ? `${positions.size} PRs in ${roots.length} ${roots.length === 1 ? "stack" : "stacks"} on this page`
          : roots.length
            ? `${positions.size} related issues on this page`
            : "No related issues on this page"}
      </span>
      <span className="ml-auto hidden items-center gap-1.5 lg:flex [&_kbd]:rounded-sm [&_kbd]:border [&_kbd]:bg-muted [&_kbd]:px-1">
        <kbd>J</kbd>
        <kbd>K</kbd> Navigate <kbd className="ml-2">Enter</kbd> Open
      </span>
    </div>
  );
  return { visible, positions, tree, list, toolbar };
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
