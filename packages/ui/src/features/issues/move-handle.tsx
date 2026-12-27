import { useLayoutEffect, useRef, useState, type PointerEvent } from "react";
import { createPortal } from "react-dom";
import { GripVertical } from "lucide-react";
import { Button } from "@/components/ui/button";
import type { IssueListItem } from "./model";
import type { Placement } from "./ordering";

function hit(panel: Element, item: IssueListItem, x: number, y: number) {
  const row = document
    .elementFromPoint(x, y)
    ?.closest<HTMLElement>("[data-issue-drop]");
  if (!row || !panel.contains(row)) return;
  const id = Number(row.dataset.issueDrop);
  const parent = item.hierarchy?.parent;
  if (id === item.number || id === parent || (!id && !parent)) return;
  let mode: "inside" | Placement["position"] = "inside";
  if (parent && Number(row.dataset.parent) === parent) {
    const box = row.getBoundingClientRect();
    const fraction = (y - box.top) / box.height;
    if (fraction < 0.28) mode = "before";
    if (fraction > 0.72) mode = "after";
  }
  return { row, mode, id };
}

export function MoveHandle({
  item,
  disabled,
  open,
  move,
  reorder,
}: {
  item: IssueListItem;
  disabled: boolean;
  open: () => void;
  move: (item: IssueListItem, parent: number | null) => void;
  reorder: (item: IssueListItem, placement: Placement) => void;
}) {
  const stop = useRef<() => void>(null);
  const dragged = useRef(false);
  const [hint, setHint] = useState("");
  useLayoutEffect(() => () => stop.current?.(), [item, disabled]);

  function start(event: PointerEvent<HTMLButtonElement>) {
    if (!event.isPrimary || event.button !== 0 || stop.current) return;
    const handle: HTMLButtonElement = event.currentTarget;
    const panel = handle.closest(".issue-list-panel");
    if (!panel) return;
    const { pointerId, clientX: startX, clientY: startY } = event;
    handle.setPointerCapture(pointerId);
    dragged.current = false;
    const controller = new AbortController();
    const options = { signal: controller.signal };
    let frame = 0;
    let x = startX,
      y = startY;
    let target: ReturnType<typeof hit>;

    function finish() {
      controller.abort();
      cancelAnimationFrame(frame);
      if (target) delete target.row.dataset.drop;
      if (handle.hasPointerCapture(pointerId))
        handle.releasePointerCapture(pointerId);
      setHint("");
      stop.current = null;
    }

    // Only paint the two affected rows. Inserting feedback above the list
    // would move the drop targets while the pointer is captured.
    const paint = () => {
      frame = 0;
      const height = window.innerHeight;
      const delta = y < 36 ? -12 : y > height - 36 ? 12 : 0;
      if (delta) {
        const before = window.scrollY;
        window.scrollBy({ top: delta, behavior: "instant" });
        if (window.scrollY !== before) frame = requestAnimationFrame(paint);
      }
      const next = hit(panel, item, x, y);
      if (next?.row === target?.row && next?.mode === target?.mode) return;
      if (target) delete target.row.dataset.drop;
      target = next;
      if (target) target.row.dataset.drop = target.mode;
      const where = !target
        ? "onto an issue"
        : !target.id
          ? "to root"
          : (target.mode === "inside" ? "under" : target.mode) +
            " #" +
            target.id;
      setHint("Move #" + item.number + " " + where);
    };

    stop.current = finish;
    handle.addEventListener(
      "pointermove",
      (e) => {
        if (e.pointerId !== pointerId) return;
        x = e.clientX;
        y = e.clientY;
        if (!dragged.current && Math.hypot(x - startX, y - startY) < 5) return;
        dragged.current = true;
        if (!frame) frame = requestAnimationFrame(paint);
      },
      options,
    );
    handle.addEventListener(
      "pointerup",
      (e) => {
        if (e.pointerId !== pointerId) return;
        // A release can arrive before the scheduled frame, or after a scroll.
        const drop = dragged.current && hit(panel, item, e.clientX, e.clientY);
        finish();
        if (!drop) return;
        if (drop.mode === "inside") move(item, drop.id || null);
        else reorder(item, { sibling: drop.id, position: drop.mode });
      },
      options,
    );
    handle.addEventListener("lostpointercapture", finish, options);
    handle.addEventListener("pointercancel", finish, options);
    window.addEventListener("blur", finish, options);
    window.addEventListener(
      "keydown",
      (e) => {
        if (e.key === "Escape") {
          dragged.current = true;
          finish();
        }
      },
      options,
    );
  }
  return (
    <>
      <Button
        type="button"
        size="icon-sm"
        variant="ghost"
        className="touch-none cursor-grab select-none text-muted-foreground active:cursor-grabbing"
        aria-label={"Move issue #" + item.number}
        title="Drag or click to move"
        disabled={disabled}
        onPointerDown={start}
        onClick={(event) => {
          if (!event.detail || !dragged.current) open();
        }}
      >
        <GripVertical />
      </Button>
      {hint &&
        createPortal(
          <div
            role="status"
            className="pointer-events-none fixed bottom-5 left-1/2 z-50 -translate-x-1/2 rounded-md bg-foreground px-3 py-2 text-sm text-background shadow-lg"
          >
            {hint}
          </div>,
          document.body,
        )}
    </>
  );
}
