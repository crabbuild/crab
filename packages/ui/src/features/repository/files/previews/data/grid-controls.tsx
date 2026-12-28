import {
  useCallback,
  useRef,
  useState,
  type CSSProperties,
  type KeyboardEvent,
  type ReactNode,
} from "react";
import {
  ColumnsIcon,
  PinIcon,
  CopyIcon,
  CheckIcon,
} from "@primer/octicons-react";
import { Button } from "@/components/ui/button";
import { Label } from "@/components/ui/label";
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover";
import { Checkbox } from "@/components/ui/checkbox";
import { displayCell } from "../model";

function savedLayout(key: string | undefined, columns: string[]) {
  if (!key || !columns.length) return;
  try {
    const value: unknown = JSON.parse(localStorage.getItem(key) ?? "null");
    if (
      !value ||
      typeof value !== "object" ||
      !("columns" in value) ||
      JSON.stringify(value.columns) !== JSON.stringify(columns)
    )
      return;
    const indices = (ids: unknown): ids is number[] =>
      Array.isArray(ids) &&
      ids.every((i) => Number.isInteger(i) && i >= 0 && i < columns.length) &&
      new Set(ids).size === ids.length;
    if (
      !("hidden" in value) ||
      !indices(value.hidden) ||
      value.hidden.length >= columns.length ||
      !("pins" in value) ||
      !indices(value.pins) ||
      !("widths" in value) ||
      !value.widths ||
      typeof value.widths !== "object"
    )
      return;
    const widths: Record<number, number> = {};
    for (const [index, width] of Object.entries(value.widths)) {
      const i = Number(index);
      if (
        Number.isInteger(i) &&
        i >= 0 &&
        i < columns.length &&
        typeof width === "number" &&
        width >= 100 &&
        width <= 640
      )
        widths[i] = width;
    }
    return {
      hidden: value.hidden,
      pins: value.pins,
      widths,
      compact: "compact" in value && value.compact === true,
    };
  } catch {
    return;
  }
}

export function useGrid(columns: string[], gutter = 52, storageKey?: string) {
  const [schema, setSchema] = useState(() => ({
    columns,
    storageKey,
    initial: savedLayout(storageKey, columns),
  }));
  const [hidden, setHidden] = useState<number[]>(schema.initial?.hidden ?? []);
  const [pins, setPins] = useState<number[]>(schema.initial?.pins ?? []);
  const [widths, setWidths] = useState<Record<number, number>>(
    schema.initial?.widths ?? {},
  );
  const [compact, setCompact] = useState(schema.initial?.compact ?? false);
  const [notice, setNotice] = useState("");
  // Positions are meaningful only for the same ordered schema and scope.
  if (
    schema.storageKey !== storageKey ||
    (schema.columns !== columns &&
      (schema.columns.length !== columns.length ||
        schema.columns.some((v, i) => v !== columns[i])))
  ) {
    const initial = savedLayout(storageKey, columns);
    setSchema({ columns, storageKey, initial });
    setHidden(initial?.hidden ?? []);
    setPins(initial?.pins ?? []);
    setWidths(initial?.widths ?? {});
    if (storageKey) setCompact(initial?.compact ?? false);
    setNotice("");
  }
  const visible = columns.map((_, i) => i).filter((i) => !hidden.includes(i));
  const pinned = pins.filter((i) => visible.includes(i));
  const indices = [...pinned, ...visible.filter((i) => !pinned.includes(i))];
  const fixed = !!pinned.length || !!Object.keys(widths).length;
  const [room, setRoom] = useState(0);
  const measure = useCallback((table: HTMLTableElement | null) => {
    const scroll = table?.parentElement;
    if (!scroll) return;
    const update = () => setRoom(scroll.clientWidth);
    const observer = new ResizeObserver(update);
    observer.observe(scroll);
    update();
    return () => observer.disconnect();
  }, []);
  const flexible = indices.filter((i) => !widths[i]);
  const available = indices.reduce(
    (n, i) => n - (widths[i] ?? 0),
    room - gutter,
  );
  const share = Math.floor(available / Math.max(1, flexible.length));
  const width = (i: number) =>
    widths[i] ??
    Math.max(100, share, Math.min(320, columns[i].length * 8 + 38));
  const offsets = new Map<number, number>();
  let total = gutter;
  // Keep at least one scrollable value reachable when a pinned grid narrows.
  for (const i of indices) {
    if (pinned.includes(i) && total + width(i) <= room - 96)
      offsets.set(i, total);
    total += width(i);
  }
  const inset =
    gutter + pinned.reduce((v, id) => v + (offsets.has(id) ? width(id) : 0), 0);
  const table = {
    ref: fixed ? measure : undefined,
    className: "data-grid adjustable-grid" + (compact ? " compact-grid" : ""),
    style: fixed
      ? { width: total, minWidth: 0, tableLayout: "fixed" as const }
      : undefined,
  };
  function style(i: number): CSSProperties | undefined {
    if (!fixed) return;
    if (i === -1) return { width: gutter };
    const left = offsets.get(i);
    return {
      width: width(i),
      left,
      position: left === undefined ? undefined : "sticky",
      scrollMarginLeft: total > room ? inset : undefined,
    };
  }
  const drag = useRef<{ x: number; width: number }>(null);
  function resize(i: number, next: number) {
    setWidths((current) => ({
      ...current,
      [i]: Math.max(100, Math.min(640, Math.round(next))),
    }));
  }
  function handle(i: number) {
    return (
      <span
        role="separator"
        tabIndex={0}
        aria-label={"Resize " + columns[i]}
        aria-orientation="vertical"
        aria-valuemin={100}
        aria-valuemax={640}
        aria-valuenow={width(i)}
        className="grid-resize"
        onPointerDown={(e) => {
          e.preventDefault();
          e.currentTarget.setPointerCapture(e.pointerId);
          const cell = e.currentTarget.parentElement!;
          drag.current = { x: e.clientX, width: cell.offsetWidth };
          if (!fixed)
            setWidths(
              Object.fromEntries(
                indices.map((id, k) => [
                  id,
                  cell.parentElement!.children[k + 1].getBoundingClientRect()
                    .width,
                ]),
              ),
            );
        }}
        onPointerMove={(e) => {
          if (drag.current && e.currentTarget.hasPointerCapture(e.pointerId))
            resize(i, drag.current.width + e.clientX - drag.current.x);
        }}
        onLostPointerCapture={() => {
          drag.current = null;
        }}
        onKeyDown={(e) => {
          if (e.key === "ArrowLeft" || e.key === "ArrowRight") {
            e.preventDefault();
            resize(
              i,
              e.currentTarget.parentElement!.offsetWidth +
                (e.key === "ArrowLeft" ? -16 : 16),
            );
          }
        }}
        onDoubleClick={() =>
          setWidths((current) => {
            const next = { ...current };
            delete next[i];
            return next;
          })
        }
      />
    );
  }
  const tools = (
    <Popover>
      <PopoverTrigger asChild>
        <Button
          size="sm"
          variant="outline"
          aria-label="Grid settings"
          title="Grid settings"
        >
          <ColumnsIcon />
          Grid
          {hidden.length > 0
            ? " · " + visible.length + "/" + columns.length
            : ""}
        </Button>
      </PopoverTrigger>
      <PopoverContent
        aria-label="Grid settings"
        align="end"
        collisionPadding={12}
        className="w-80 max-w-[calc(100vw-1.5rem)] max-h-(--radix-popover-content-available-height) overflow-auto p-3"
      >
        <div className="flex items-center justify-between">
          <strong className="text-sm">Table layout</strong>
          <Button
            size="xs"
            variant="ghost"
            onClick={() => {
              setHidden([]);
              setPins([]);
              setWidths({});
              setCompact(false);
              if (storageKey)
                try {
                  localStorage.removeItem(storageKey);
                  setNotice("Layout reset.");
                } catch {
                  setNotice("Reset for this visit only.");
                }
            }}
          >
            Reset layout
          </Button>
        </div>
        <Label>
          <Checkbox
            checked={compact}
            onCheckedChange={(v) => setCompact(v === true)}
          />
          Compact rows
        </Label>
        <div className="border-t pt-2">
          <div className="mb-1 flex justify-between text-xs text-muted-foreground">
            <span>Visible columns</span>
            <span>Pin left</span>
          </div>
          {columns.map((name, i) => (
            <div key={i} className="flex items-center justify-between gap-2">
              <Label className="min-w-0 wrap-anywhere">
                <Checkbox
                  checked={!hidden.includes(i)}
                  disabled={visible.length === 1 && visible[0] === i}
                  onCheckedChange={(v) =>
                    setHidden(
                      v ? hidden.filter((id) => id !== i) : [...hidden, i],
                    )
                  }
                />
                {name || "Column " + (i + 1)}
              </Label>
              <Button
                variant={pins.includes(i) ? "secondary" : "ghost"}
                size="icon-sm"
                disabled={hidden.includes(i)}
                aria-pressed={pins.includes(i)}
                aria-label={"Pin " + name}
                onClick={() =>
                  setPins(
                    pins.includes(i)
                      ? pins.filter((id) => id !== i)
                      : [...pins, i],
                  )
                }
              >
                <PinIcon />
              </Button>
            </div>
          ))}
        </div>
        {storageKey && (
          <div className="space-y-1">
            <Button
              size="sm"
              variant="outline"
              onClick={() => {
                try {
                  localStorage.setItem(
                    storageKey,
                    JSON.stringify({ columns, hidden, pins, widths, compact }),
                  );
                  setNotice("Saved on this device for this split and commit.");
                } catch {
                  setNotice(
                    "Browser storage unavailable. Layout applies to this visit only.",
                  );
                }
              }}
            >
              Save layout
            </Button>
            {notice && (
              <p className="text-xs" role="status">
                {notice}
              </p>
            )}
          </div>
        )}
        <p className="m-0 text-xs text-muted-foreground">
          Drag column edges to resize. Select a cell to copy. Pins stay left
          while space allows. Hidden fields stay in charts and downloads.
        </p>
      </PopoverContent>
    </Popover>
  );
  return { tools, table, indices, style, handle };
}

export function GridCell({
  children,
  value,
  text = displayCell(value),
  style,
  first,
}: {
  children?: ReactNode;
  value: unknown;
  text?: string;
  style?: CSSProperties;
  first: boolean;
}) {
  const [status, setStatus] = useState<"Copy" | "Copied" | "Copy failed">();
  async function copy() {
    try {
      await navigator.clipboard.writeText(
        value == null ? text : displayCell(value),
      );
      setStatus("Copied");
    } catch {
      setStatus("Copy failed");
    }
  }
  function navigate(e: KeyboardEvent<HTMLTableCellElement>) {
    // Embedded media controls own Enter and arrow keys while focused.
    if (e.target !== e.currentTarget) return;
    if (
      e.key === "Enter" ||
      ((e.metaKey || e.ctrlKey) &&
        e.key === "c" &&
        !window.getSelection()?.toString())
    ) {
      e.preventDefault();
      void copy();
      return;
    }
    const cell = e.currentTarget;
    const row = cell.parentElement as HTMLTableRowElement;
    const target =
      e.key === "ArrowLeft"
        ? cell.previousElementSibling
        : e.key === "ArrowRight"
          ? cell.nextElementSibling
          : e.key === "ArrowUp"
            ? row.previousElementSibling?.children[cell.cellIndex]
            : e.key === "ArrowDown"
              ? row.nextElementSibling?.children[cell.cellIndex]
              : null;
    if (target instanceof HTMLTableCellElement && target.tagName === "TD") {
      e.preventDefault();
      target.focus();
    }
  }
  return (
    <td
      style={style}
      title={text}
      tabIndex={first ? 0 : -1}
      aria-label={text}
      onKeyDown={navigate}
      onFocus={() => setStatus("Copy")}
      onBlur={(e) => {
        if (!e.currentTarget.contains(e.relatedTarget)) setStatus(undefined);
      }}
    >
      {children ?? text}
      {status && (
        <Button
          variant="secondary"
          size="icon-xs"
          tabIndex={-1}
          aria-label="Copy cell"
          title="Copy cell"
          className="grid-copy h-auto"
          onClick={copy}
        >
          {status === "Copy" ? (
            <CopyIcon />
          ) : status === "Copied" ? (
            <CheckIcon />
          ) : (
            "!"
          )}
          {status !== "Copy" && (
            <span role="status" className="sr-only">
              {status}
            </span>
          )}
        </Button>
      )}
    </td>
  );
}
