import { Disclosure } from "@/components/ui/collapsible";
import { Button } from "@/components/ui/button";
import {
  Popover,
  PopoverContent,
  PopoverHeader,
  PopoverTitle,
  PopoverTrigger,
} from "@/components/ui/popover";
import { cn } from "@/lib/utils";
import { XIcon } from "@primer/octicons-react";
import { useState, type ReactNode } from "react";

// Saved work waits behind a header chip, like discussion and project drafts,
// so recovery never pushes page content aside. Each child block pads itself;
// the panel draws the dividers between blocks.
export function RecoveryPanel({
  title,
  label,
  icon,
  count,
  alert = false,
  description,
  children,
}: {
  title: string;
  label: string;
  icon: ReactNode;
  count?: number;
  alert?: boolean;
  description?: string;
  children: ReactNode;
}) {
  const [open, setOpen] = useState(false);
  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        <Button
          variant="outline"
          size="sm"
          className={cn(
            "h-7 gap-1.5 bg-background/60 px-2 text-xs",
            alert
              ? "border-destructive/40 text-destructive"
              : "text-muted-foreground hover:text-foreground",
          )}
          aria-label={count === undefined ? title : `${title} (${count})`}
        >
          {icon}
          <span className="hidden sm:inline">{label}</span>
          {count !== undefined && (
            <span className="rounded-full bg-muted px-1.5 text-[11px] font-medium text-foreground">
              {count}
            </span>
          )}
        </Button>
      </PopoverTrigger>
      <PopoverContent
        align="end"
        sideOffset={8}
        collisionPadding={16}
        role="region"
        aria-label={title}
        className="max-h-[70vh] w-[min(30rem,calc(100vw-2rem))] overflow-y-auto p-0 text-sm"
      >
        <PopoverHeader className="flex-row items-center justify-between border-b px-4 py-2.5">
          <PopoverTitle>{title}</PopoverTitle>
          <Button
            variant="ghost"
            size="icon-xs"
            aria-label={`Close ${title.charAt(0).toLowerCase()}${title.slice(1)}`}
            onClick={() => setOpen(false)}
          >
            <XIcon />
          </Button>
        </PopoverHeader>
        <div className="divide-y">
          {description && (
            <p className="px-4 py-3 text-xs text-muted-foreground">
              {description}
            </p>
          )}
          {children}
        </div>
      </PopoverContent>
    </Popover>
  );
}

export function RecoveryDetails({
  label,
  values,
}: {
  label: string;
  values: ReadonlyArray<readonly [string, string]>;
}) {
  return (
    <Disclosure
      summary={label}
      summaryClassName="min-h-8 font-medium text-muted-foreground hover:text-foreground"
    >
      <dl className="mt-1 grid gap-x-4 gap-y-2 text-xs sm:grid-cols-[max-content_minmax(0,1fr)]">
        {values.map(([name, value]) => (
          <div key={name} className="grid gap-0.5 sm:contents">
            <dt className="text-muted-foreground">{name}</dt>
            <dd className="font-mono wrap-anywhere">{value}</dd>
          </div>
        ))}
      </dl>
    </Disclosure>
  );
}
