import { FileIcon } from "@primer/octicons-react";
import { Button } from "@/components/ui/button";

export function CreationRecoveryNotice({
  recovery,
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
}) {
  return (
    <div className="my-4 flex flex-wrap items-center justify-between gap-2 rounded-md border bg-muted/30 px-3 py-2 text-sm">
      <div className="flex items-center gap-2" role="status">
        <FileIcon
          aria-hidden="true"
          className="shrink-0 text-muted-foreground"
        />
        <span className="font-medium">
          {recovery.locked
            ? "Original submission"
            : recovery.saved
              ? "Draft saved in this tab"
              : "Draft available to export"}
        </span>
        {recovery.saved && !recovery.locked && (
          <span className="text-muted-foreground">
            Export to keep it after closing the tab.
          </span>
        )}
      </div>
      <div className="flex flex-wrap items-center gap-1">
        <Button asChild variant="ghost" size="sm">
          <a
            download="crab-discussion-draft.json"
            href={`data:application/json;charset=utf-8,${encodeURIComponent(recovery.exportContent)}`}
          >
            Export discussion draft
          </a>
        </Button>
        {recovery.savedExport !== undefined && (
          <Button asChild variant="ghost" size="sm">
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
            size="sm"
            type="button"
            onClick={recovery.retryStorage}
          >
            Retry draft storage
          </Button>
        )}
        <Button
          variant="ghost"
          size="sm"
          type="button"
          disabled={recovery.locked}
          onClick={recovery.discard}
        >
          Discard discussion draft
        </Button>
      </div>
    </div>
  );
}
