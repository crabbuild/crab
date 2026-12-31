// Adapted from shadcn/ui Trace (Radix Nova, MIT).
// Native disclosure keeps receipts mounted so review can reveal and focus them.
import type { ReactNode } from "react";
import { ChevronRight, LoaderCircle, type LucideIcon } from "lucide-react";

export function Trace({
  summary,
  children,
}: {
  summary: ReactNode;
  children: ReactNode;
}) {
  return (
    <details open data-slot="trace" className="group/trace min-w-0 text-xs">
      <summary
        data-slot="trace-collapsible-trigger"
        className="flex w-fit max-w-full cursor-pointer list-none items-center gap-1 rounded-md py-1 text-left font-medium outline-none focus-visible:ring-2 focus-visible:ring-ring [&::-webkit-details-marker]:hidden"
      >
        {summary}
        <ChevronRight
          aria-hidden
          className="size-4 shrink-0 text-muted-foreground motion-safe:transition-transform group-open/trace:rotate-90"
        />
      </summary>
      <div
        data-slot="trace-collapsible-content"
        className="ml-2 grid min-w-0 gap-2 border-l pl-4 pt-2 [overflow-wrap:anywhere]"
      >
        {children}
      </div>
    </details>
  );
}

export function TraceLine({
  icon: Icon,
  children,
  running,
}: {
  icon: LucideIcon;
  children: ReactNode;
  running?: boolean;
}) {
  return (
    <span
      data-slot="trace-line"
      data-status={running ? "running" : undefined}
      className="flex min-w-0 items-center gap-2 text-sm text-muted-foreground data-[status=running]:text-info in-[[data-slot=trace-collapsible-content]]:-ml-6 in-[[data-slot=trace-collapsible-trigger]]:text-foreground"
    >
      <span
        data-slot="trace-icon"
        aria-hidden
        className="shrink-0 bg-background ring-4 ring-background [&>svg]:size-4"
      >
        {running ? (
          <LoaderCircle className="motion-safe:animate-spin" />
        ) : (
          <Icon />
        )}
      </span>
      <span
        data-slot="trace-title"
        className="min-w-0 [overflow-wrap:anywhere]"
      >
        {children}
      </span>
    </span>
  );
}
