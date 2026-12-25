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
import { stacks, type StackNode } from "./stack";
import type { PullListItem } from "./model";

export interface StackPosition {
  parent?: number;
  // Each level with a later sibling needs a continuous vertical line.
  lines: boolean[];
  size?: number;
  expanded?: boolean;
  toggle?: () => void;
}

export function useStackList(
  items: DiscussionItem[],
  enabled: boolean,
  scope: string,
) {
  const [view, setView] = useBrowserPreference("crab-pull-layout", [
    "tree",
    "list",
  ]);
  const [folds, setFolds] = useState<{ scope: string; ids: number[] }>({
    scope,
    ids: [],
  });
  const folded = folds.scope === scope ? folds.ids : [];
  const list = useRef<HTMLUListElement>(null);
  useEffect(() => {
    if (!enabled) return;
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
  }, [enabled]);

  const roots = enabled
    ? stacks(items.filter((item) => item.kind === "pull"))
    : [];
  const positions = new Map<number, StackPosition>();
  const groups = new Map<number, PullListItem[]>();
  for (const root of roots) {
    const group: PullListItem[] = [];
    function visit(
      node: StackNode<PullListItem>,
      lines: boolean[],
      parent?: number,
    ) {
      const number = node.pull.number;
      // Bound indentation on narrow screens. The explicit parent link
      // still identifies the immediate base at every depth.
      positions.set(number, {
        parent,
        lines,
        expanded: node.children.length > 0,
      });
      groups.set(number, group);
      group.push(node.pull);
      node.children.forEach((child, i) =>
        visit(
          child,
          [...lines.slice(-3), i < node.children.length - 1],
          number,
        ),
      );
    }
    visit(root, []);
    const id = root.pull.number;
    const expanded = !folded.includes(id);
    positions.set(id, {
      lines: [],
      size: group.length,
      expanded,
      toggle: () => {
        setFolds({
          scope,
          ids: expanded ? [...folded, id] : folded.filter((n) => n !== id),
        });
      },
    });
    if (!expanded) group.length = 1;
  }
  // The first matching row sets a stack's place in the current sort.
  // Bulk range selection must follow exactly the same order as navigation.
  const seen = new Set<PullListItem[]>();
  const tree = roots.length > 0 && view === "tree";
  const visible = tree
    ? items.flatMap((item) => {
        const group = item.kind === "pull" && groups.get(item.number);
        if (!group) return [item];
        if (seen.has(group)) return [];
        seen.add(group);
        return group;
      })
    : items;
  const toolbar = roots.length > 0 && (
    <div className="flex flex-wrap items-center gap-x-4 gap-y-2 border-b px-4 py-2 text-xs text-muted-foreground">
      <ToggleGroup
        className="discussion-segments text-foreground"
        type="single"
        size="sm"
        spacing={0}
        aria-label="Pull request layout"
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
        {positions.size} PRs in {roots.length}{" "}
        {roots.length === 1 ? "stack" : "stacks"} on this page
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
  position: StackPosition;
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
