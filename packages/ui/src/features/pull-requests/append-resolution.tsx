import { useState } from "react";
import { GitMergeIcon, Table2Icon } from "lucide-react";
import { useMutation } from "@/components/discussion/mutations";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import type { Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
import type { UpdateInput } from "./branch-update";

type Plan = {
  base_records: string;
  head_records: string;
  total_records: string;
  files: number;
  resolution: string | null;
};
export function AppendResolution({
  repo,
  csrf,
  url,
  update,
  file,
  namespace,
  table,
  disabled,
  resolved,
  onChange,
}: {
  repo: Pick<Repository, "owner" | "name" | "id">;
  csrf: string;
  url: string;
  update: UpdateInput;
  file: { path_hex: string };
  namespace: string;
  table: string;
  disabled: boolean;
  resolved: boolean;
  onChange: (pointer?: string) => void;
}) {
  const mutation = useMutation(csrf, repo);
  const [plan, setPlan] = useState<Plan>();
  const { base_oid, head_oid, version } = update;
  async function check(stage: boolean) {
    const result = await mutation.run<Plan>(
      url.split("?", 1)[0] + "/appends",
      "POST",
      {
        version,
        base_oid,
        head_oid,
        path_hex: file.path_hex,
        stage,
      },
    );
    if (!result) return;
    setPlan(result);
    if (stage && result.resolution) onChange(result.resolution);
  }
  return (
    <section
      aria-label="Resolve table conflict"
      className="min-h-0 space-y-4 overflow-auto p-4 text-sm wrap-anywhere sm:p-6"
    >
      <div className="flex flex-wrap items-center gap-2">
        <Table2Icon className="size-4 text-muted-foreground" />
        <h3 className="m-0 font-semibold">
          {namespace}.{table}
        </h3>
        <Badge variant={resolved ? "success" : "secondary"}>
          {resolved ? "Staged" : "Table conflict"}
        </Badge>
      </div>
      <p>
        Combine independent appends from both branches. Crab checks the shared
        snapshot, schema, storage settings and file history.
      </p>
      {plan && (
        <dl className="grid grid-cols-2 gap-3 rounded-lg border bg-muted/30 p-3 sm:grid-cols-4">
          {[
            ["Head additions", plan.head_records],
            ["Base additions", plan.base_records],
            ["Total records", plan.total_records],
            ["Data files", String(plan.files)],
          ].map(([label, count]) => (
            <div className="min-w-0" key={label}>
              <dt className="text-xs text-muted-foreground">{label}</dt>
              <dd className="mt-1 text-base font-semibold tabular-nums">
                {BigInt(count).toLocaleString()}
              </dd>
            </div>
          ))}
        </dl>
      )}
      <p className="text-xs text-muted-foreground">
        Staging writes a new snapshot for the pull request. Branches stay
        unchanged until you commit. Review duplicates in the data separately.
      </p>
      {mutation.error && (
        <p role="alert" className="text-destructive">
          {mutation.error}
        </p>
      )}
      <div className="flex flex-wrap items-center gap-3">
        {resolved ? (
          <Button
            variant="outline"
            disabled={disabled}
            onClick={() => onChange()}
          >
            Undo resolution
          </Button>
        ) : (
          <Button
            disabled={disabled || mutation.pending}
            onClick={() => void check(!!plan)}
          >
            <GitMergeIcon />
            {mutation.pending
              ? plan
                ? "Staging…"
                : "Checking…"
              : plan
                ? "Stage combined snapshot"
                : "Check append compatibility"}
          </Button>
        )}
        <Button variant="outline" asChild>
          <a
            target="_blank"
            rel="noreferrer"
            href={repoHref(repo, {
              view: "tables",
              rev: head_oid,
              namespace,
              table,
              panel: "compare",
              from_commit: base_oid,
              to_commit: head_oid,
            })}
          >
            Compare branches
          </a>
        </Button>
      </div>
    </section>
  );
}
