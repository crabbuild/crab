import { Button } from "@/components/ui/button";
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover";
import type { FileDiffMetadata } from "@pierre/diffs";
import { ChevronDownIcon, ChevronUpIcon, ListTreeIcon } from "lucide-react";
import { useMemo, useState, type RefObject } from "react";

export function EditNavigation({
  diff,
  container,
}: {
  diff: FileDiffMetadata;
  container: RefObject<HTMLElement | null>;
}) {
  const [open, setOpen] = useState(false);
  const [current, setCurrent] = useState(-1);
  // A hunk can include several edits separated by short runs of context.
  // Keep the old line number for pure deletions, even in unified view.
  const edits = useMemo(
    () =>
      diff.hunks.flatMap((hunk) =>
        hunk.hunkContent.flatMap((block) => {
          if (block.type !== "change") return [];
          const { additions, deletions, additionLineIndex, deletionLineIndex } =
            block;
          const index = additions ? additionLineIndex : deletionLineIndex;
          return [
            {
              additions,
              deletions,
              line: index + 1,
              preview: (additions ? diff.additionLines : diff.deletionLines)[
                index
              ].trim(),
            },
          ];
        }),
      ),
    [diff],
  );
  if (edits.length < 2) return null;
  function jump(index: number) {
    const edit = edits[index];
    const side = edit.additions ? "addition" : "deletion";
    const line = container.current?.shadowRoot?.querySelector<HTMLElement>(
      `[data-line="${edit.line}"][data-line-type="change-${side}"]`,
    );
    if (!line) return;
    setCurrent(index);
    setOpen(false);
    // Scrolling the line itself also shifts both split panes horizontally.
    // Keep the file selected when an early edit is already near its header.
    const panel = container.current?.closest(".diff-panel");
    const bar = panel
      ?.closest(".change-workspace")
      ?.querySelector(".change-workspace-toolbar");
    if (!panel || !bar) return;
    const top =
      getComputedStyle(bar).position === "sticky"
        ? parseFloat(getComputedStyle(bar).top) + bar.clientHeight
        : (panel
            .closest(".pull-detail")
            ?.querySelector(".pull-context-bar")
            ?.getBoundingClientRect().height ?? 0);
    const anchor = Math.max(top + 100, (window.innerHeight + top) / 2);
    window.scrollBy({
      top: Math.max(
        panel.getBoundingClientRect().top - top - 12,
        line.getBoundingClientRect().top - anchor,
      ),
      behavior: "instant",
    });
    line.animate(
      [
        { outline: "2px solid currentColor", outlineOffset: "-2px" },
        { outline: "2px solid transparent", outlineOffset: "-2px" },
      ],
      { duration: 1600 },
    );
  }
  return (
    <div
      role="group"
      aria-label="Navigate edits"
      className="flex items-center rounded-md border bg-background"
    >
      <Button
        size="icon-sm"
        variant="ghost"
        aria-label="Previous edit"
        title="Previous edit"
        disabled={current <= 0}
        onClick={() => jump(current - 1)}
      >
        <ChevronUpIcon aria-hidden="true" />
      </Button>
      <Popover open={open} onOpenChange={setOpen}>
        <PopoverTrigger asChild>
          <Button
            size="sm"
            variant="ghost"
            className="gap-1 text-xs tabular-nums"
            aria-label="Jump to edit"
            title="Jump to edit"
          >
            <ListTreeIcon aria-hidden="true" />
            <span aria-live="polite">
              {current < 0
                ? `${edits.length} edits`
                : `${current + 1} of ${edits.length}`}
            </span>
          </Button>
        </PopoverTrigger>
        <PopoverContent
          aria-label="Jump to edit"
          align="end"
          collisionPadding={8}
          className="max-h-(--radix-popover-content-available-height) w-[min(26rem,94vw)] gap-1 p-1.5"
        >
          <h5 className="px-2 py-1 text-xs font-semibold">Jump to edit</h5>
          <div className="max-h-[min(40vh,20rem)] overflow-y-auto">
            {open &&
              edits.map(({ line, additions, deletions, preview }, index) => (
                <button
                  key={index}
                  type="button"
                  aria-current={current === index ? "true" : undefined}
                  className="flex w-full items-center gap-2 rounded-md p-2 text-left text-xs tabular-nums hover:bg-muted aria-current:bg-muted"
                  onClick={() => jump(index)}
                >
                  <span className="min-w-10 text-muted-foreground">
                    {additions ? "L" : "Old L"}
                    {line}
                  </span>
                  <code className="flex-1 truncate">
                    {preview || "Blank line"}
                  </code>
                  {!!additions && (
                    <span className="text-success">+{additions}</span>
                  )}
                  {!!deletions && (
                    <span className="text-destructive">−{deletions}</span>
                  )}
                </button>
              ))}
          </div>
        </PopoverContent>
      </Popover>
      <Button
        size="icon-sm"
        variant="ghost"
        aria-label="Next edit"
        title="Next edit"
        disabled={current === edits.length - 1}
        onClick={() => jump(current + 1)}
      >
        <ChevronDownIcon aria-hidden="true" />
      </Button>
    </div>
  );
}
