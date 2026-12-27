import { useEffect, useRef, useState } from "react";
import {
  ArrowDown,
  ArrowUp,
  ChevronDown,
  GitBranch,
  Layers,
  Plus,
  X,
} from "lucide-react";
import { TreeLines } from "@/components/discussion/tree";
import { Link } from "@/components/navigation/link";
import { Button } from "@/components/ui/button";
import { ButtonGroup } from "@/components/ui/button-group";
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover";
import { navigate, type Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
import { branch, pullIcons, pullStatus } from "./presentation";
import { localHead, type StackNode } from "./stack";

export function AddToStack({
  repo,
  pull,
}: {
  repo: Repository;
  pull: StackNode["pull"];
}) {
  const head = localHead(pull);
  if (!head || repo.public_read_only || repo.archived) return null;
  return (
    <Button variant="outline" size="sm" asChild>
      <Link
        href={repoHref(repo, { view: "pulls", pull: "new", stack_base: head })}
        title={`Open a pull request targeting ${branch(head)}`}
      >
        <Plus /> Add to stack
      </Link>
    </Button>
  );
}

export function StackSwitcher({
  repo,
  nodes,
  current,
  partial,
  tab,
}: {
  repo: Repository;
  nodes: StackNode[];
  current: number;
  partial: boolean;
  tab: string;
}) {
  const [open, setOpen] = useState(false);
  const trigger = useRef<HTMLButtonElement>(null);
  const menu = useRef<HTMLDivElement>(null);
  const index = nodes.findIndex(({ pull }) => pull.number === current);
  const position = `${index + 1}/${nodes.length}`;
  const href = (number: number) =>
    repoHref(repo, {
      view: "pulls",
      pull: String(number),
      pull_tab: tab,
      stack: "compact",
    });
  const previous = nodes[index - 1]?.pull;
  const next = nodes[index + 1]?.pull;
  const up = previous && href(previous.number);
  const down = next && href(next.number);

  useEffect(() => {
    function move(event: KeyboardEvent) {
      if (
        !event.shiftKey ||
        event.altKey ||
        event.ctrlKey ||
        event.metaKey ||
        event.defaultPrevented ||
        event.repeat ||
        event.isComposing
      )
        return;
      const destination =
        event.code === "KeyJ" ? down : event.code === "KeyK" ? up : undefined;
      if (!destination || !trigger.current?.getClientRects().length) return;
      const target = event.target;
      if (
        !(target instanceof HTMLElement) ||
        target.isContentEditable ||
        target.closest(
          "textarea,input,select,[role=textbox],[role=combobox]",
        ) ||
        (!menu.current?.contains(target) &&
          document.querySelector(
            ':is([role="dialog"],[role="alertdialog"],[role="menu"],[role="listbox"]):not([data-state="closed"])',
          ))
      )
        return;
      event.preventDefault();
      setOpen(false);
      navigate(destination);
    }
    document.addEventListener("keydown", move);
    return () => document.removeEventListener("keydown", move);
  }, [down, up]);

  // Draw each sibling under its actual parent, even when a previous
  // sibling has several dependents of its own.
  const paths = new Map<StackNode, boolean[]>();
  for (const node of nodes) {
    const lines = paths.get(node) ?? [];
    node.children.forEach((child, i) =>
      paths.set(child, [...lines.slice(-3), i < node.children.length - 1]),
    );
  }
  return (
    <ButtonGroup aria-label="Stack navigation">
      <Popover open={open} onOpenChange={setOpen}>
        <PopoverTrigger asChild>
          <Button
            ref={trigger}
            variant="outline"
            size="sm"
            className="tabular-nums"
            aria-label={`Switch pull request in ${partial ? "partial stack" : "stack"}, ${position}`}
          >
            <Layers /> {partial ? "Partial" : "Stack"} {position}{" "}
            <ChevronDown />
          </Button>
        </PopoverTrigger>
        <PopoverContent
          ref={menu}
          aria-label="Switch pull request"
          align="start"
          collisionPadding={12}
          className="w-[min(30rem,calc(100vw-1.5rem))] max-h-[max(40dvh,var(--radix-popover-content-available-height))] gap-0 overflow-auto p-0"
          onKeyDown={(event) => {
            if (event.key !== "ArrowUp" && event.key !== "ArrowDown") return;
            const choices = Array.from(
              event.currentTarget.querySelectorAll<HTMLAnchorElement>(
                ".stack-choice",
              ),
            );
            const active = choices.findIndex(
              (choice) => choice === event.target,
            );
            if (active < 0) return;
            event.preventDefault();
            choices[active + (event.key === "ArrowUp" ? -1 : 1)]?.focus();
          }}
          onOpenAutoFocus={(event) => {
            event.preventDefault();
            menu.current
              ?.querySelector<HTMLElement>('[aria-current="page"]')
              ?.focus();
          }}
        >
          <div className="flex flex-wrap items-center gap-2 border-b px-3 py-2">
            <strong className="mr-auto">
              {partial ? "Partial stack" : "Review order"}
            </strong>
            <AddToStack repo={repo} pull={nodes[index].pull} />
            <Button
              size="icon-sm"
              variant="ghost"
              aria-label="Close stack switcher"
              onClick={() => setOpen(false)}
            >
              <X />
            </Button>
          </div>
          <div className="min-h-24 overflow-y-auto overscroll-contain p-1.5">
            <div className="flex items-center gap-2 px-2.5 py-2 text-xs text-muted-foreground">
              <GitBranch className="size-4 shrink-0" aria-hidden="true" /> Base
              <code className="truncate">{branch(nodes[0].pull.base_ref)}</code>
            </div>
            {nodes.map((node, i) => {
              const { pull } = node;
              const state = pullStatus(pull);
              const Icon = pullIcons[state];
              const source = pull.head_repository;
              return (
                <Link
                  key={pull.number}
                  href={href(pull.number)}
                  aria-current={pull.number === current ? "page" : undefined}
                  onClick={() => setOpen(false)}
                  className="stack-choice"
                  title={pull.title}
                >
                  <TreeLines
                    lines={paths.get(node) ?? []}
                    expanded={node.children.length > 0}
                  />
                  <span className={`pull-status-icon ${state}`}>
                    <Icon aria-label={state} />
                  </span>
                  <span className="grid min-w-0 flex-1 gap-0.5">
                    <span className="truncate font-medium">{pull.title}</span>
                    <span className="truncate text-xs text-muted-foreground">
                      #{pull.number} ·{" "}
                      {source && `${source.owner}/${source.name}:`}
                      {branch(pull.head_ref)} → {branch(pull.base_ref)}
                    </span>
                  </span>
                  <span className="text-xs tabular-nums text-muted-foreground">
                    {i + 1}/{nodes.length}
                  </span>
                </Link>
              );
            })}
          </div>
          <div className="flex flex-wrap items-center justify-between gap-1 border-t bg-muted/40 px-4 py-2.5 text-xs text-muted-foreground [&_kbd]:rounded-sm [&_kbd]:border [&_kbd]:bg-background [&_kbd]:px-1">
            <span>
              <kbd>Shift + K</kbd> Previous
            </span>
            <span>
              <kbd>Shift + J</kbd> Next
            </span>
          </div>
        </PopoverContent>
      </Popover>
      <Button
        variant="outline"
        size="icon-sm"
        aria-keyshortcuts="Shift+K"
        disabled={!up}
        aria-label="Previous pull request in stack"
        title={
          previous
            ? `#${previous.number} ${previous.title} (Shift K)`
            : "First in stack"
        }
        onClick={() => up && navigate(up)}
      >
        <ArrowUp />
      </Button>
      <Button
        variant="outline"
        size="icon-sm"
        aria-keyshortcuts="Shift+J"
        disabled={!down}
        aria-label="Next pull request in stack"
        title={
          next ? `#${next.number} ${next.title} (Shift J)` : "Last in stack"
        }
        onClick={() => down && navigate(down)}
      >
        <ArrowDown />
      </Button>
    </ButtonGroup>
  );
}
