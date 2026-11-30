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
    <div className="my-4 flex flex-wrap items-center gap-2 text-sm">
      <p className="text-muted-foreground" role="status">
        {recovery.saved
          ? "Draft recovery is saved in this tab for your account. Closing this tab ends its saved draft."
          : "Your current input can be exported. Browser recovery must be saved before submission."}
      </p>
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
  );
}
