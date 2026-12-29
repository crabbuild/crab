import { ServerComparison, serverRows } from "./server-review";
import { useMemo, useState } from "react";
import { Button } from "@/components/ui/button";
import { Label } from "@/components/ui/label";
import { Checkbox } from "@/components/ui/checkbox";
import { FieldSelect } from "@/components/ui/field-select";
import { exactJson } from "@/lib/exact-json";
import type { Repository } from "@/lib/api";
import type { Ready } from "./profile";
import { keyedReview, windowSize } from "./row-diff";
import { ChangeCard } from "./row-review";
import { useWholeSplit, maxScanRows } from "./whole-split";

type Side = { repo: Pick<Repository, "id" | "owner" | "name">; rev: string };
type Pair = { before: Side; after: Side; left: Ready; right: Ready };
export function KeyReview(props: Pair) {
  const { left, right } = props;
  const fields = left.columns
    .map((c) => c.name)
    .filter((name) => right.columns.some((c) => c.name === name));
  const [keys, setKeys] = useState(() => (fields.includes("id") ? ["id"] : []));
  const [active, start] = useState(false);
  const server =
    left.rows > maxScanRows ||
    right.rows > maxScanRows ||
    left.sharded ||
    right.sharded;
  if (server && props.before.repo.id !== props.after.repo.id)
    return (
      <p>Large comparisons require both revisions in the same repository.</p>
    );
  if (left.rows > serverRows || right.rows > serverRows || !fields.length)
    return (
      <p>
        Key comparison needs shared fields and at most 250,000 rows per split.
      </p>
    );
  return (
    <section
      aria-label="Primary key comparison"
      className="grid gap-3 min-w-0 rounded-md border p-3"
    >
      <div>
        <h3 className="font-semibold">Match records by primary key</h3>
        <p className="text-xs text-muted-foreground">
          Choose fields that identify each record uniquely. Ignores reordering.
          {server
            ? "The server checks up to 250,000 rows and 256 MiB per revision. Choose up to 16 fields."
            : "Reads both splits on demand, up to 100 pages and 16 MiB each."}
        </p>
      </div>
      <div className="flex flex-wrap gap-3 max-h-36 overflow-auto p-1">
        {fields.map((name) => (
          <Label key={name} className="wrap-anywhere">
            <Checkbox
              checked={keys.includes(name)}
              disabled={!!server && keys.length >= 16 && !keys.includes(name)}
              onCheckedChange={(on) => {
                start(false);
                setKeys(on ? [...keys, name] : keys.filter((k) => k !== name));
              }}
            />
            {name || "Unnamed field"}
          </Label>
        ))}
      </div>
      <div>
        <Button
          size="sm"
          disabled={!keys.length}
          onClick={() => start(!active)}
        >
          {active ? "Close key comparison" : "Compare by key"}
        </Button>
      </div>
      {active &&
        (server ? (
          <ServerComparison
            repo={props.after.repo}
            left={left}
            right={right}
            keys={keys}
          />
        ) : (
          <Result {...props} keys={keys} />
        ))}
    </section>
  );
}

function Result({
  before,
  after,
  left,
  right,
  keys,
}: Pair & { keys: string[] }) {
  const a = useWholeSplit(before.repo, left),
    b = useWholeSplit(after.repo, right);
  const [kind, select] = useState("all"),
    [offset, jump] = useState(0);
  const result = useMemo(() => {
    if (!a.data || !b.data) return;
    try {
      return keyedReview(a.data, b.data, keys);
    } catch (e) {
      return e instanceof Error ? e : new Error("Invalid keys.");
    }
  }, [a.data, b.data, keys]);
  const error =
    a.error || b.error || (result instanceof Error && result.message);
  if (error)
    return (
      <p role="alert">
        {error} Check both revisions or choose different key fields.
      </p>
    );
  if (!result || result instanceof Error)
    return <p role="status">Checking all records…</p>;
  const { counts, changes } = result;
  const visible =
    kind === "all" ? changes : changes.filter((c) => c.kind === kind);
  function download() {
    const a = document.createElement("a");
    const report = {
      version: 1,
      config: left.config,
      split: left.split,
      base: { repository_id: before.repo.id, commit: before.rev },
      head: { repository_id: after.repo.id, commit: after.rev },
      keys,
      counts,
      changes,
    };
    a.href = URL.createObjectURL(
      new Blob([exactJson(report)], { type: "application/json" }),
    );
    a.download = "dataset-changes-" + after.rev.slice(0, 8) + ".json";
    a.click();
    window.setTimeout(() => URL.revokeObjectURL(a.href), 60000);
  }
  return (
    <>
      <p role="status">
        {counts.added} added · {counts.removed} removed · {counts.modified}{" "}
        modified · {counts.unchanged} unchanged
      </p>
      <div className="flex flex-wrap gap-2">
        <FieldSelect
          label="Show changes"
          options={{
            all: "All changes",
            added: "Added",
            removed: "Removed",
            modified: "Modified",
          }}
          value={kind}
          onValueChange={(v) => {
            select(v);
            jump(0);
          }}
        />
        <Button size="sm" variant="outline" onClick={download}>
          Download all changes (JSON)
        </Button>
      </div>
      {!visible.length && <p>No matching changes.</p>}
      {visible.slice(offset, offset + windowSize).map((c) => (
        <ChangeCard
          key={c.key}
          before={before}
          after={after}
          split={left}
          title={c.kind + " · " + c.key}
          base={c.base}
          head={c.head}
        />
      ))}
      {visible.length > windowSize && (
        <div className="flex items-center gap-2">
          <Button
            size="sm"
            disabled={!offset}
            onClick={() => jump(offset - windowSize)}
          >
            Previous changes
          </Button>
          {offset + 1}–{Math.min(offset + windowSize, visible.length)} of{" "}
          {visible.length}
          <Button
            size="sm"
            disabled={offset + windowSize >= visible.length}
            onClick={() => jump(offset + windowSize)}
          >
            Next changes
          </Button>
        </div>
      )}
    </>
  );
}
