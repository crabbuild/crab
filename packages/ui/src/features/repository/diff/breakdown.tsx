import { useMemo } from "react";
import { Badge } from "@/components/ui/badge";
import type { Change } from "@/lib/api";

export function changeCategory(kind: string) {
  // Mode and type changes are modifications in both the counts and filters.
  return kind === "Added" || kind === "Deleted" ? kind : "Modified";
}

export function ChangeBreakdown({
  changes,
  selected,
  onSelect,
}: {
  changes: Change[];
  selected?: string;
  onSelect?: (kind?: string) => void;
}) {
  const counts = useMemo(() => {
    let added = 0;
    let deleted = 0;
    let modified = 0;
    for (const file of changes) {
      const kind = changeCategory(file.kind);
      if (kind === "Added") added += 1;
      else if (kind === "Deleted") deleted += 1;
      else modified += 1;
    }
    return { added, modified, deleted };
  }, [changes]);
  if (onSelect) {
    const kinds = [
      ["Added", counts.added, "bg-success"],
      ["Modified", counts.modified, "bg-info"],
      ["Deleted", counts.deleted, "bg-destructive"],
    ] as const;
    return (
      <div
        className="review-change-kinds"
        role="group"
        aria-label="Filter by change type"
      >
        {kinds.map(
          ([kind, count, color]) =>
            count > 0 && (
              <button
                type="button"
                key={kind}
                aria-pressed={selected === kind}
                onClick={() => onSelect(selected === kind ? undefined : kind)}
              >
                <span className={"size-2 rounded-full " + color} />
                {count} {kind.toLowerCase()}
              </button>
            ),
        )}
      </div>
    );
  }
  return (
    <div className="change-workspace-breakdown" aria-label="Change summary">
      {counts.added > 0 && (
        <Badge variant="success">{counts.added} added</Badge>
      )}
      {counts.modified > 0 && (
        <Badge variant="secondary">{counts.modified} modified</Badge>
      )}
      {counts.deleted > 0 && (
        <Badge variant="destructive">{counts.deleted} deleted</Badge>
      )}
    </div>
  );
}
