import { FileIcon } from "@primer/octicons-react";
import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";

export function CreationRecoveryNotice({
  recovery,
  className,
}: {
  recovery: {
    exportContent: string;
    saved: boolean;
    savedExport?: string;
    storageError?: string;
    locked: boolean;
    retryStorage: () => void;
    discard: () => void;
  };
  className?: string;
}) {
  if (
    !recovery.saved &&
    !recovery.storageError &&
    !recovery.locked &&
    !recovery.savedExport
  )
    return null;
  return (
    <div
      className={cn(
        "my-2 flex flex-wrap items-center justify-between gap-x-3 gap-y-1 text-xs text-muted-foreground",
        className,
      )}
    >
      <div className="flex flex-wrap items-center gap-1.5" role="status">
        <FileIcon
          size={13}
          aria-hidden="true"
          className="shrink-0 text-muted-foreground"
        />
        <span className="font-medium text-muted-foreground">
          {recovery.locked
            ? "Original submission"
            : recovery.saved
              ? "Draft saved in this tab"
              : "Draft available to export"}
        </span>
        {recovery.saved && !recovery.locked && (
          <span>Export to keep it after closing the tab.</span>
        )}
      </div>
      <div className="flex flex-wrap items-center gap-1">
        <Button
          asChild
          variant="ghost"
          size="xs"
          className="text-muted-foreground hover:text-foreground"
        >
          <a
            download="crab-discussion-draft.json"
            href={`data:application/json;charset=utf-8,${encodeURIComponent(recovery.exportContent)}`}
          >
            Export discussion draft
          </a>
        </Button>
        {recovery.savedExport !== undefined && (
          <Button
            asChild
            variant="ghost"
            size="xs"
            className="text-muted-foreground hover:text-foreground"
          >
            <a
              download="crab-saved-discussion.json"
              href={`data:application/json;charset=utf-8,${encodeURIComponent(recovery.savedExport)}`}
            >
              Export earlier saved record
            </a>
          </Button>
        )}
        {recovery.storageError && (
          <Button
            variant="outline"
            size="xs"
            type="button"
            onClick={recovery.retryStorage}
          >
            Retry draft storage
          </Button>
        )}
        <Button
          variant="ghost"
          size="xs"
          type="button"
          className="text-muted-foreground hover:text-foreground"
          disabled={recovery.locked}
          onClick={recovery.discard}
        >
          Discard discussion draft
        </Button>
      </div>
    </div>
  );
}
