import { useState } from "react";
import { GitPullRequestIcon } from "lucide-react";
import { Button } from "@/components/ui/button";
import { FieldSelect } from "@/components/ui/field-select";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Link } from "@/components/navigation/link";
import { type Ref, type Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
import { short } from "@/lib/format";
import type { IcebergTableView } from "@/lib/contracts";
import { useTableCatalog } from "./table-read";
import { compareSchema, risks } from "./table-diff";

export function TablePull({
  repo,
  branches,
  reference,
  expectedHead,
  table,
  namespace,
  detail,
  onClose,
}: {
  repo: Repository;
  branches: Ref[];
  reference: string;
  expectedHead: string;
  table: string;
  namespace: string;
  detail: IcebergTableView;
  onClose: () => void;
}) {
  const [name, setName] = useState(branches[0].name);
  const base = branches.find((branch) => branch.name === name);
  const before = useTableCatalog(
    repo,
    base ? { rev: base.oid, namespace, table } : null,
  );
  const previous =
    before.data?.commit === base?.oid ? before.data?.table : null;
  const schema = previous && compareSchema(previous.schema, detail.schema);
  const changes = schema?.fields.filter((field) => field.change);
  const warnings = changes?.flatMap((field) => risks(field));
  const comparison = repoHref(repo, {
    view: "tables",
    rev: expectedHead,
    namespace,
    table,
    panel: "compare",
    from_commit: base?.oid,
    to_commit: expectedHead,
  });
  const label = namespace + "." + table;
  const note = !previous
    ? "Review the table on the source branch. Base table unavailable."
    : previous.uuid !== detail.uuid
      ? "Check table identity and downstream readers."
      : changes && warnings
        ? changes.length +
          " schema changes · " +
          warnings.length +
          " compatibility warnings."
        : "Review schema compatibility in Tables.";
  const body = [
    "## Data review",
    label + " · " + short(base?.oid ?? "") + " → " + short(expectedHead),
    note,
    (previous ? "[Review pinned table revisions](" : "[Review source table](") +
      new URL(
        previous
          ? comparison
          : repoHref(repo, {
              view: "tables",
              rev: expectedHead,
              namespace,
              table,
            }),
        location.origin,
      ).href +
      ")",
    "- [ ] Check schema compatibility and downstream queries",
    "- [ ] Verify row changes and quality checks",
  ].join("\n\n");
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent className="max-h-[92dvh] grid-cols-1 gap-4 overflow-auto wrap-anywhere sm:p-6">
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2">
            <GitPullRequestIcon className="size-5" />
            Data pull request
          </DialogTitle>
          <DialogDescription>
            Review {label} from <strong>{reference.slice(11)}</strong> at{" "}
            {short(expectedHead)}. The pull request includes all branch changes.
          </DialogDescription>
        </DialogHeader>
        <div className="grid gap-2 text-sm">
          <span className="font-medium">Merge into</span>
          <FieldSelect
            label="Merge into"
            className="w-full"
            value={name}
            onValueChange={setName}
            options={branches.map((branch) => ({
              value: branch.name,
              label: branch.name.slice(11) + " · " + short(branch.oid),
            }))}
          />
        </div>
        <section
          className="space-y-2 rounded-lg border bg-muted/30 p-4 text-sm"
          aria-label="Table review"
        >
          <h3 className="m-0 font-semibold">Reviewer checklist</h3>
          <p role="status">
            {before.loading
              ? "Reading base schema…"
              : before.error
                ? "Base table unavailable. Check for a new or renamed table."
                : note}
          </p>
          {previous && (
            <p className="text-xs text-muted-foreground">
              Schema {previous.schema_id} → {detail.schema_id} · Snapshot{" "}
              {previous.current_snapshot ?? "—"} →{" "}
              {detail.current_snapshot ?? "—"}
            </p>
          )}
          {previous && (
            <a
              target="_blank"
              rel="noreferrer"
              href={comparison}
              className="inline-block font-medium text-info hover:underline"
            >
              Compare schema and rows
            </a>
          )}
        </section>
        <DialogFooter className="sm:-mx-6 sm:-mb-6 sm:px-6">
          <Button variant="outline" onClick={onClose}>
            Cancel
          </Button>
          {base && !before.loading && (
            <Button asChild>
              <Link
                href={repoHref(repo, {
                  view: "pulls",
                  pull: "new",
                  head: reference,
                  base: name,
                  title: "Update " + label,
                  body,
                })}
              >
                Continue to pull request
              </Link>
            </Button>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
