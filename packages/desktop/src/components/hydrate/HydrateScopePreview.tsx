import { Button } from "@/components/ui/button";
import { ChevronDown, ChevronRight, Download, Upload } from "lucide-react";
import { useState } from "react";
import { HydrationEntry } from "../../ipc";
import { formatBytes } from "../../lib/format";
import { storageLabel, type ResolvedScope } from "../../lib/hydrateScope";

interface Props {
  hydrate: ResolvedScope;
  dehydrate: ResolvedScope;
}

/**
 * Live preview panel for the Hydrate tab. Shows what each verb would
 * affect for the currently-selected scope, side by side. The matched
 * file list is collapsed by default — most of the time the user only
 * needs the count + total bytes; the list is there for the cases
 * where they want to spot-check before pulling the trigger.
 */
export function HydrateScopePreview({ hydrate, dehydrate }: Props) {
  const [expanded, setExpanded] = useState<"hydrate" | "dehydrate" | null>(null);
  const total = hydrate.matched.length + dehydrate.matched.length;

  return (
    <div className="rounded border border-border bg-background">
      <div className="flex flex-wrap divide-border">
        <PreviewCell
          icon={<Download size={12} />}
          label="Will hydrate"
          resolved={hydrate}
          expanded={expanded === "hydrate"}
          onToggle={() => setExpanded(expanded === "hydrate" ? null : "hydrate")}
        />
        <PreviewCell
          icon={<Upload size={12} />}
          label="Will dehydrate"
          resolved={dehydrate}
          expanded={expanded === "dehydrate"}
          onToggle={() => setExpanded(expanded === "dehydrate" ? null : "dehydrate")}
        />
      </div>

      {expanded === "hydrate" && (
        <FileList entries={hydrate.matched} skipped={hydrate.skipped} />
      )}
      {expanded === "dehydrate" && (
        <FileList entries={dehydrate.matched} skipped={dehydrate.skipped} />
      )}

      {total === 0 && (
        <div className="border-t border-border px-3 py-1.5 text-[11px] text-muted-foreground">
          Nothing in the current scope is eligible. Adjust the scope above.
        </div>
      )}
    </div>
  );
}

function PreviewCell({
  icon,
  label,
  resolved,
  expanded,
  onToggle,
}: {
  icon: React.ReactNode;
  label: string;
  resolved: ResolvedScope;
  expanded: boolean;
  onToggle: () => void;
}) {
  const isEmpty = resolved.matched.length === 0;
  return (
    <Button
      variant="ghost"
      size="compact"
      type="button"
      aria-expanded={expanded}
      onClick={onToggle}
      disabled={isEmpty && resolved.skipped.length === 0}
      className="flex h-auto min-w-0 flex-1 basis-72 flex-wrap items-center justify-between gap-2 px-3 py-2 text-left text-xs transition hover:bg-background/50 disabled:cursor-default disabled:hover:bg-transparent"
    >
      <span className="flex items-center gap-2 text-muted-foreground">
        {icon}
        <span>{label}</span>
      </span>
      <span className="flex items-center gap-2">
        <span className={isEmpty ? "text-muted-foreground" : "font-mono text-foreground"}>
          {resolved.matched.length.toLocaleString()}{" "}
          {resolved.matched.length === 1 ? "file" : "files"}
        </span>
        <span className="font-mono text-muted-foreground">
          {formatBytes(resolved.bytes)}
        </span>
        {resolved.skipped.length > 0 && (
          <span className="text-[10px] text-muted-foreground">
            ({resolved.skipped.length} skipped)
          </span>
        )}
        {!isEmpty || resolved.skipped.length > 0 ? (
          expanded ? (
            <ChevronDown size={12} />
          ) : (
            <ChevronRight size={12} />
          )
        ) : null}
      </span>
    </Button>
  );
}

function FileList({
  entries,
  skipped,
}: {
  entries: HydrationEntry[];
  skipped: HydrationEntry[];
}) {
  const MAX = 200;
  const truncated = entries.length > MAX;
  const shown = truncated ? entries.slice(0, MAX) : entries;

  return (
    <div className="max-h-48 overflow-auto border-t border-border bg-background px-3 py-2 font-mono text-[11px]">
      {shown.length === 0 && skipped.length === 0 ? (
        <div className="text-muted-foreground">No files matched.</div>
      ) : (
        <>
          {shown.map((e) => (
            <div key={e.path} className="flex items-center justify-between gap-3 py-px">
              <span title={e.path} className="min-w-0 flex-1 truncate text-foreground">{e.path}</span>
              <span className="text-muted-foreground">{storageLabel(e.kind)}</span>
              <span className="shrink-0 text-muted-foreground">
                {formatBytes(e.logical)}
              </span>
            </div>
          ))}
          {truncated && (
            <div className="pt-1 text-muted-foreground">
              … and {(entries.length - MAX).toLocaleString()} more
            </div>
          )}
          {skipped.length > 0 && (
            <div className="mt-2 border-t border-border pt-1.5 text-[10px] text-muted-foreground">
              {skipped.length.toLocaleString()} outside the eligible file
              states.
            </div>
          )}
        </>
      )}
    </div>
  );
}
