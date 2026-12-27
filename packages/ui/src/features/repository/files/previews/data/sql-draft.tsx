import { useState } from "react";
import { AlertIcon, HistoryIcon } from "@primer/octicons-react";
import { Button } from "@/components/ui/button";

export function useSqlDraft(
  key: string | undefined,
  initialSql: string | undefined,
  sample: string,
) {
  // A shared link wins over local text. Opening a link alone must never
  // replace the user's own draft or execute it.
  const [restored] = useState(() => {
    if (!key || initialSql !== undefined) return;
    try {
      return sessionStorage.getItem(key) ?? undefined;
    } catch {
      return undefined;
    }
  });
  const [text, setText] = useState(initialSql ?? restored);
  const [unsaved, setUnsaved] = useState(false);
  const sql = text ?? sample;
  function edit(next: string) {
    setText(next);
    if (!key) return;
    // Persist at the edit boundary so a panel switch cannot drop the last edit.
    try {
      if (next === sample) sessionStorage.removeItem(key);
      else sessionStorage.setItem(key, next);
      setUnsaved(false);
    } catch {
      setUnsaved(true);
    }
  }
  return { sql, edit, restored, unsaved };
}

export function SqlStatus({
  draft,
  executed,
  idle,
  plan = false,
  onRestore,
}: {
  draft: ReturnType<typeof useSqlDraft>;
  executed?: string;
  idle: boolean;
  onRestore?: () => void;
  plan?: boolean;
}) {
  const stale = executed !== undefined && executed.trim() !== draft.sql.trim();
  const recovered = idle && draft.restored === draft.sql;
  if (!stale && !recovered && !draft.unsaved) return null;
  return (
    <div
      className={
        stale || draft.unsaved
          ? "border-y border-warning/30 bg-warning/10 px-3.5 py-2 text-xs"
          : "data-query-notice"
      }
    >
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1.5 text-foreground">
        <div className="flex min-w-0 flex-1 items-center gap-2" role="status">
          {stale || draft.unsaved ? (
            <AlertIcon className="shrink-0" />
          ) : (
            <HistoryIcon className="shrink-0" />
          )}
          <div>
            {stale && (
              <span>
                <strong>SQL edited.</strong>{" "}
                {plan ? "Showing an earlier plan." : "Showing earlier results."}
              </span>
            )}
            {recovered && (
              <span>
                <strong>Draft restored.</strong> Run the query to see results.
              </span>
            )}
            {draft.unsaved && (
              <span className="block">
                Draft could not be saved. Copy your SQL before leaving.
              </span>
            )}
          </div>
        </div>
        {stale && (
          <Button
            variant="outline"
            size="sm"
            type="button"
            onClick={() => {
              draft.edit(executed);
              onRestore?.();
            }}
          >
            Restore SQL
          </Button>
        )}
      </div>
    </div>
  );
}
