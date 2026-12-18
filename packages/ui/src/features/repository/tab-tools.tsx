import {
  ArrowLeft,
  ArrowRight,
  Check,
  ChevronsLeft,
  ChevronsLeftRight,
  ChevronsRight,
  CopyX,
  ExternalLink,
  ListX,
  Pin,
  PinOff,
  Search,
  X,
} from "lucide-react";
import { ContextMenu } from "radix-ui";
import { useEffect, useRef, useState, type KeyboardEvent } from "react";
import {
  Dialog,
  DialogContent,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import { DropdownMenuItem } from "@/components/ui/dropdown-menu";
import { navigate } from "@/lib/api";
import { FileTypeIcon } from "./file-type-icon";
import type { Item, useOpenItems } from "./open-items";

export function TabIcon({ item }: { item: Item }) {
  if (["code", "blame", "edit"].includes(item.view))
    return <FileTypeIcon path={item.label} className="size-4" />;
  return <item.Icon size={16} aria-hidden="true" />;
}

export function TabCommands({
  items,
  item,
  context,
  move,
  close,
}: {
  items: Item[];
  item: Item;
  context?: boolean;
  move: ReturnType<typeof useOpenItems>["move"];
  close: (items: Item[]) => void;
}) {
  const Entry = context ? ContextMenu.Item : DropdownMenuItem;
  const index = items.indexOf(item);
  const PinIcon = item.pinned ? PinOff : Pin;
  const unpinned = items.filter((tab) => !tab.pinned);
  const others = unpinned.filter((tab) => tab !== item);
  const actions = [
    { label: "Close other tabs", Icon: ChevronsLeftRight, targets: others },
    {
      label: "Close tabs to the left",
      Icon: ChevronsLeft,
      targets: items.slice(0, index).filter((tab) => !tab.pinned),
    },
    {
      label: "Close tabs to the right",
      Icon: ChevronsRight,
      targets: items.slice(index + 1).filter((tab) => !tab.pinned),
    },
    ...(unpinned.length < items.length
      ? [{ label: "Close unpinned tabs", Icon: ListX, targets: unpinned }]
      : []),
    { label: "Close all tabs", Icon: CopyX, targets: items },
  ];
  const canMove = (neighbor?: Item) =>
    neighbor && !!neighbor.pinned === !!item.pinned;
  return (
    <>
      <Entry onSelect={() => move(item, "pin")}>
        <PinIcon />
        {item.pinned ? "Unpin tab" : "Pin tab"}
      </Entry>
      <Entry
        disabled={!canMove(items[index - 1])}
        onSelect={() => move(item, "left")}
      >
        <ArrowLeft />
        Move tab left
      </Entry>
      <Entry
        disabled={!canMove(items[index + 1])}
        onSelect={() => move(item, "right")}
      >
        <ArrowRight />
        Move tab right
      </Entry>
      <Entry asChild>
        <a href={item.href} target="_blank" rel="noopener noreferrer">
          <ExternalLink />
          Open in new browser tab
        </a>
      </Entry>
      <div role="separator" className="my-1 h-px bg-border" />
      <Entry onSelect={() => close([item])}>
        <X />
        Close tab
      </Entry>
      {actions.map(({ label, Icon, targets }) => (
        <Entry
          key={label}
          disabled={!targets.length}
          onSelect={() => close(targets)}
        >
          <Icon />
          {label}
          <span
            className="ml-auto pl-3 text-xs text-muted-foreground tabular-nums"
            aria-hidden="true"
          >
            {targets.length}
          </span>
        </Entry>
      ))}
    </>
  );
}

export function TabSearch({
  items,
  selected,
}: {
  items: Item[];
  selected?: string;
}) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => {
    function shortcut(event: globalThis.KeyboardEvent) {
      if (
        event.defaultPrevented ||
        !event.altKey ||
        !event.shiftKey ||
        event.ctrlKey ||
        event.metaKey ||
        event.code !== "KeyO" ||
        document.querySelector('[role="dialog"],[role="menu"],dialog[open]')
      )
        return;
      event.preventDefault();
      setQuery("");
      setOpen(true);
    }
    window.addEventListener("keydown", shortcut);
    return () => window.removeEventListener("keydown", shortcut);
  }, []);
  const words = query.trim().toLowerCase().split(/\s+/);
  const matches = items.filter((item) => {
    const kind = ["code", "blame", "edit"].includes(item.view)
      ? "file"
      : item.view === "pulls"
        ? "pull request"
        : "";
    const text = [item.view, kind, item.title, item.description]
      .join(" ")
      .toLowerCase();
    return words.every((word) => text.includes(word));
  });
  function choose(item: Item) {
    setOpen(false);
    navigate(item.href);
  }
  function keys(event: KeyboardEvent) {
    event.stopPropagation();
    if (event.nativeEvent.isComposing) return;
    if (event.target === input.current && event.key === "Enter" && matches[0]) {
      event.preventDefault();
      choose(matches[0]);
    }
    if (event.key !== "ArrowUp" && event.key !== "ArrowDown") return;
    event.preventDefault();
    const buttons = Array.from(
      event.currentTarget.querySelectorAll<HTMLButtonElement>(
        '[role="menuitem"]',
      ),
    );
    const next =
      buttons.indexOf(event.target as HTMLButtonElement) +
      (event.key === "ArrowDown" ? 1 : -1);
    (next === -2 ? buttons.at(-1) : (buttons[next] ?? input.current))?.focus();
  }
  return (
    <Dialog
      open={open}
      onOpenChange={(value) => {
        setOpen(value);
        if (value) setQuery("");
      }}
    >
      <DialogTrigger
        className="tab-tool"
        aria-label={`List open items (${items.length})`}
        aria-keyshortcuts="Alt+Shift+O"
        title="Search open tabs (Alt+Shift+O)"
      >
        <Search size={16} />
        <span>{items.length}</span>
      </DialogTrigger>
      <DialogContent
        className="w-[min(32rem,94vw)] gap-0 overflow-hidden p-0 sm:max-w-lg"
        aria-describedby={undefined}
        onKeyDown={keys}
      >
        <DialogTitle className="sr-only">Search open tabs</DialogTitle>
        <div className="flex items-center gap-2 border-b px-4 pr-12 focus-within:border-ring">
          <Search size={17} className="text-muted-foreground" />
          <input
            ref={input}
            type="search"
            data-slot="tab-search"
            className="h-12 min-w-0 flex-1 text-base outline-none sm:text-sm"
            aria-label="Search open tabs"
            placeholder="Search open tabs…"
            value={query}
            onChange={(event) => setQuery(event.target.value)}
          />
        </div>
        {matches.length > 0 && (
          <div
            role="menu"
            aria-label="Matching tabs"
            className="max-h-[min(56dvh,30rem)] overflow-y-auto p-1"
          >
            {matches.map((item) => (
              <button
                key={item.key}
                type="button"
                role="menuitem"
                className="flex min-h-10 w-full items-center gap-2 rounded-md px-3 py-2 text-left text-sm hover:bg-accent focus-visible:bg-accent"
                onClick={() => choose(item)}
              >
                <TabIcon item={item} />
                <span className="flex min-w-0 flex-1 flex-col gap-0.5">
                  <span className="overflow-hidden text-ellipsis whitespace-nowrap">
                    {item.title}
                  </span>
                  {item.description && (
                    <span className="overflow-hidden text-xs text-ellipsis whitespace-nowrap text-muted-foreground">
                      {item.description}
                    </span>
                  )}
                </span>
                {item.pinned && <Pin size={14} aria-label="Pinned" />}
                {item.id === selected && (
                  <Check size={16} className="text-info" aria-label="Current" />
                )}
              </button>
            ))}
          </div>
        )}
        {!matches.length && (
          <p
            role="status"
            className="px-4 py-6 text-center text-sm text-muted-foreground"
          >
            No matching tabs
          </p>
        )}
        <div className="flex justify-between border-t bg-muted px-4 py-2 text-xs text-muted-foreground">
          <span>
            {matches.length} of {items.length} tabs
          </span>
          <span>↑ ↓ Navigate · Enter Open</span>
        </div>
      </DialogContent>
    </Dialog>
  );
}
