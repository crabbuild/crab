import { useEffect, useId, useRef, useState } from "react";
import {
  Command,
  FileDiff,
  GitCommitHorizontal,
  GitMerge,
  Inbox,
  Layers,
  ListChecks,
  MessagesSquare,
  PencilLine,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { useOverlayState } from "@/components/ui/use-overlay-state";
import { navigate, type Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
import { reviewInboxHref } from "../personal-work";

export function PullCommands({
  repo,
  number,
  stack,
  onStack,
  onReview,
  onMerge,
}: {
  repo: Repository;
  number: number;
  stack: boolean;
  onStack?: () => void;
  onReview?: () => void;
  onMerge: () => void;
}) {
  const dialog = useOverlayState({});
  const trigger = useRef<HTMLButtonElement>(null);
  const pending = useRef<(() => void) | null>(null);
  const list = useId();
  const [query, setQuery] = useState("");
  const [index, setIndex] = useState(0);
  useEffect(() => {
    function shortcut(event: KeyboardEvent) {
      if (
        event.code !== "KeyP" ||
        !event.altKey ||
        !event.shiftKey ||
        event.metaKey ||
        event.ctrlKey ||
        event.repeat ||
        event.defaultPrevented ||
        event.isComposing
      )
        return;
      if (
        event.target instanceof HTMLElement &&
        (event.target.isContentEditable ||
          event.target.closest("textarea,input,select,[role=textbox]"))
      )
        return;
      if (
        !trigger.current?.getClientRects().length ||
        document.querySelector(
          '[role="dialog"],[role="alertdialog"],[role="menu"]',
        )
      )
        return;
      event.preventDefault();
      trigger.current.click();
    }
    document.addEventListener("keydown", shortcut);
    return () => document.removeEventListener("keydown", shortcut);
  }, []);
  const route = { view: "pulls", pull: String(number) };
  const go = (pull_tab: string) => () =>
    navigate(repoHref(repo, { ...route, pull_tab }));
  const commands = [
    { label: "Conversation", icon: MessagesSquare, run: go("conversation") },
    { label: "Commits", icon: GitCommitHorizontal, run: go("commits") },
    { label: "Checks", icon: ListChecks, run: go("checks") },
    { label: "Files changed", icon: FileDiff, run: go("files") },
    ...(onReview
      ? [{ label: "Review changes", icon: PencilLine, run: onReview }]
      : []),
    {
      label: "Review unresolved threads",
      icon: MessagesSquare,
      run: () =>
        navigate(
          repoHref(repo, {
            ...route,
            pull_tab: "files",
            threads: "unresolved",
          }),
        ),
    },
    ...(onStack
      ? [
          {
            label: stack ? "Hide stack" : "View stack",
            icon: Layers,
            run: onStack,
          },
        ]
      : []),
    {
      label: "Review merge requirements",
      icon: GitMerge,
      run: () => {
        onMerge();
        navigate(repoHref(repo, route) + "#merge-requirements");
      },
    },
    {
      label: "My review inbox",
      icon: Inbox,
      run: () => navigate(reviewInboxHref),
    },
  ].filter((command) =>
    command.label.toLowerCase().includes(query.trim().toLowerCase()),
  );
  const selected = index < commands.length ? index : 0;
  function choose(run: () => void) {
    pending.current = run;
    dialog.onOpenChange(false);
  }
  return (
    <Dialog
      {...dialog}
      onOpenChange={(open) => {
        if (open) {
          setIndex(0);
          setQuery("");
        }
        dialog.onOpenChange(open);
      }}
    >
      <DialogTrigger asChild>
        <Button
          ref={trigger}
          variant="outline"
          size="sm"
          aria-keyshortcuts="Alt+Shift+P"
          title="Pull request commands (Alt+Shift+P)"
        >
          <Command aria-hidden="true" /> PR commands
        </Button>
      </DialogTrigger>
      <DialogContent
        className="max-h-[90dvh] grid-rows-[auto_auto_minmax(0,1fr)]"
        onCloseAutoFocus={(event) => {
          // Wait for the palette focus trap to release before opening the review dialog.
          const run = pending.current;
          pending.current = null;
          if (run) {
            event.preventDefault();
            run();
          }
        }}
      >
        <DialogHeader>
          <DialogTitle>Pull request commands</DialogTitle>
          <DialogDescription>
            Alt + Shift + P · Use ↑ ↓ to navigate and Enter to choose.
          </DialogDescription>
        </DialogHeader>
        <Input
          role="combobox"
          aria-expanded="true"
          aria-controls={list}
          aria-autocomplete="list"
          aria-activedescendant={
            commands.length ? list + "-" + selected : undefined
          }
          aria-label="Find a command"
          placeholder="Find a command…"
          value={query}
          onChange={(event) => {
            setIndex(0);
            setQuery(event.target.value);
          }}
          onKeyDown={(event) => {
            if (event.nativeEvent.isComposing || !commands.length) return;
            if (event.key === "Enter") {
              event.preventDefault();
              choose(commands[selected].run);
            }
            if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
            event.preventDefault();
            const next =
              (selected +
                (event.key === "ArrowDown" ? 1 : -1) +
                commands.length) %
              commands.length;
            setIndex(next);
            document
              .getElementById(list + "-" + next)
              ?.scrollIntoView({ block: "nearest" });
          }}
        />
        <div className="overflow-y-auto">
          <ul id={list} role="listbox" aria-label="Commands">
            {commands.map(({ label, icon: Icon, run }, i) => (
              <li
                key={label}
                role="option"
                id={list + "-" + i}
                aria-selected={i === selected}
                className="flex cursor-pointer items-center gap-3 rounded-md px-3 py-2 text-sm aria-selected:bg-muted"
                onPointerMove={() => setIndex(i)}
                onClick={() => choose(run)}
              >
                <Icon aria-hidden="true" className="size-4" />
                {label}
              </li>
            ))}
          </ul>
          {!commands.length && (
            <p className="p-3 text-sm text-muted-foreground" role="status">
              No matching commands.
            </p>
          )}
        </div>
      </DialogContent>
    </Dialog>
  );
}
