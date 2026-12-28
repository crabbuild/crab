import { useState } from "react";
import {
  ArrowRightIcon,
  ExternalLinkIcon,
  GitCompareArrowsIcon,
} from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import { CopyButton } from "@/features/packages/copy-button";
import { short } from "@/lib/format";
import { migrationSql, risks, type Pair } from "./table-diff";

function guidance({ before, after }: Pair, reasons: string[]) {
  if (!after)
    return "Update consumers before dropping this field. A new field with the same name has a different identity.";
  if (!before)
    return after.required
      ? "Check defaults for historical rows and confirm every writer supplies a value."
      : "Existing readers can omit this optional field. Check queries that select all columns.";
  const hints: string[] = [];
  if (before.name !== after.name)
    hints.push(
      "Update name-based references or keep the original name with an alias.",
    );
  if (before.definition !== after.definition)
    hints.push(
      reasons.includes("Type changed")
        ? "Review the full type and convert values explicitly if needed."
        : "Confirm readers accept the wider type.",
    );
  if (before.required !== after.required)
    hints.push(
      after.required
        ? "Check for nulls and backfill before requiring values."
        : "Handle nulls in downstream queries.",
    );
  if (before.identifier !== after.identifier)
    hints.push("Recheck join keys and uniqueness.");
  if (before.defaults !== after.defaults)
    hints.push("Compare defaults for existing rows and new writes.");
  if (before.position !== after.position)
    hints.push("Use explicit columns instead of positional reads.");
  return hints.join(" ") || "Only descriptive metadata changed.";
}

export function MigrationPreview({
  fields,
  table,
  commit,
  snapshot,
  href,
}: {
  fields: Pair[];
  table: string;
  commit: string;
  snapshot?: string;
  href: string;
}) {
  return (
    <Dialog>
      <DialogTrigger asChild>
        <Button variant="outline" size="sm">
          <GitCompareArrowsIcon />
          Migration preview
        </Button>
      </DialogTrigger>
      <DialogContent className="max-h-[92dvh] grid-cols-1 gap-4 overflow-auto sm:max-w-2xl sm:p-6">
        <DialogHeader>
          <DialogTitle className="pr-6 text-lg font-semibold">
            Migration preview
          </DialogTitle>
          <DialogDescription className="m-0 wrap-anywhere">
            <strong className="text-foreground">{table}</strong> · Target{" "}
            <code title={commit}>{short(commit)}</code>
            {snapshot && (
              <>
                {" "}
                · Snapshot <code>{snapshot}</code>
              </>
            )}
            . Advisory checks on top-level fields.
          </DialogDescription>
        </DialogHeader>
        <Migration fields={fields} href={href} />
      </DialogContent>
    </Dialog>
  );
}

function Migration({ fields, href }: { fields: Pair[]; href: string }) {
  const [review, setReview] = useState(false);
  const [limit, setLimit] = useState(20);
  const changes = fields
    .filter((f) => f.change)
    .map((field) => ({ field, reasons: risks(field) }));
  const flagged = changes.filter((c) => c.reasons.length);
  const shown = review ? flagged : changes;
  const sql = migrationSql(fields);
  return (
    <>
      <div className="flex flex-wrap gap-1 rounded-lg bg-muted p-1">
        {[false, true].map((v) => (
          <Button
            key={String(v)}
            aria-pressed={v === review}
            variant={v === review ? "outline" : "ghost"}
            size="sm"
            onClick={() => {
              setReview(v);
              setLimit(20);
            }}
          >
            {v ? "Needs review" : "All changes"} (
            {v ? flagged.length : changes.length})
          </Button>
        ))}
      </div>
      <div className="max-h-[36dvh] divide-y overflow-auto rounded-lg border">
        {shown.slice(0, limit).map(({ field, reasons }) => (
          <div key={field.id} className="space-y-2 p-3 wrap-anywhere">
            <div className="flex flex-wrap items-center gap-2">
              <Badge variant={reasons.length ? "warning" : "secondary"}>
                {field.change}
              </Badge>
              <code>{field.before?.name ?? field.after?.name}</code>
              {field.before &&
                field.after &&
                field.before.name !== field.after.name && (
                  <>
                    <ArrowRightIcon className="size-3.5 text-muted-foreground" />
                    <code>{field.after.name}</code>
                  </>
                )}
              <span className="ml-auto text-xs text-muted-foreground">
                Field #{field.id}
              </span>
            </div>
            <div className="text-xs leading-5 text-muted-foreground">
              {guidance(field, reasons)}
            </div>
          </div>
        ))}
        {!shown.length && (
          <div className="p-4 text-sm">No flagged changes.</div>
        )}
        {shown.length > limit && (
          <Button
            variant="ghost"
            className="w-full"
            onClick={() => setLimit(limit + 20)}
          >
            Show more changes
          </Button>
        )}
      </div>
      <section className="min-w-0 space-y-2">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <h3 className="m-0 text-sm font-semibold">Original column layout</h3>
          {sql && <CopyButton label="Copy SQL" value={sql} />}
        </div>
        {sql ? (
          <>
            <pre
              aria-label="Migration SQL"
              tabIndex={0}
              className="m-0 max-h-[23dvh] overflow-auto rounded-lg border bg-muted/40 p-3 text-xs leading-5 whitespace-pre-wrap wrap-anywhere"
            >
              <code>{sql}</code>
            </pre>
            <div className="pt-2 text-xs leading-5 text-muted-foreground">
              Preserves original names and order. Types and nullability follow
              the target.
              {new TextEncoder().encode(sql).length > 8192 && (
                <p role="alert" className="m-0 text-foreground">
                  Remove columns to fit the 8 KiB server query limit.
                </p>
              )}
            </div>
            <div className="flex flex-wrap items-center gap-2 pt-1">
              <Button asChild size="sm" variant="outline">
                <a href={href} target="_blank" rel="noopener noreferrer">
                  Open target in SQL <ExternalLinkIcon />
                </a>
              </Button>
              <span className="text-xs text-muted-foreground">
                Paste the copied query in the new tab.
              </span>
            </div>
          </>
        ) : (
          <div className="rounded-lg border p-3 text-sm">
            Cannot recreate the original layout. Resolve missing field IDs
            before writing a replacement query.
          </div>
        )}
      </section>
    </>
  );
}
