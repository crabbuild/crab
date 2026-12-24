import { useState } from "react";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { endpoint, useRequest, type Repository } from "@/lib/api";

interface Listing {
  pull_request_workflows?: {
    id: string;
    path: string;
    reference: string;
    merge_group?: boolean;
  }[];
}

export function RequiredWorkflows({
  repo,
  selected = [],
  disabled,
  branch,
  queued,
  onChange,
}: {
  repo: Repository;
  selected?: string[];
  disabled: boolean;
  branch?: string;
  queued?: boolean;
  onChange: (ids: string[]) => void;
}) {
  const [open, setOpen] = useState(selected.length > 0);
  const { data, error } = useRequest<Listing>(
    open ? endpoint(repo, "actions/workflows") : null,
  );
  if (!open)
    return (
      <Button
        type="button"
        variant="outline"
        disabled={disabled}
        onClick={() => setOpen(true)}
      >
        Require a Crab Actions workflow
      </Button>
    );
  const approved = data?.pull_request_workflows ?? [];
  const paths = new Map(approved.map(({ id, path }) => [id, path]));
  // All approvals of a server name the same branch.
  const target = approved[0]?.reference.replace(/^refs\/heads\//, "");
  const choices = [...new Set([...selected, ...paths.keys()])];
  const unqueued = approved.filter(
    ({ id, merge_group }) => selected.includes(id) && !merge_group,
  );
  return (
    <fieldset className="grid gap-2" disabled={disabled}>
      <legend className="font-medium">Required Crab Actions workflows</legend>
      {error ? (
        <p role="alert">
          Could not load workflow approvals. Saved requirements are preserved.
        </p>
      ) : !data ? (
        <p role="status">Loading workflows…</p>
      ) : (
        !approved.length && (
          <p className="settings-help-inline">
            No workflow is available. Enable a signed pull request approval with
            updates and register the workflow by running it.
          </p>
        )
      )}
      {choices.map((id) => (
        <label key={id} className="flex items-center gap-2 break-all">
          <Checkbox
            checked={selected.includes(id)}
            onCheckedChange={(checked) =>
              onChange(
                checked === true
                  ? [...selected, id]
                  : selected.filter((item) => item !== id),
              )
            }
          />
          {paths.get(id) ?? "Saved workflow " + id}
        </label>
      ))}
      {target && (
        <p className="settings-help-inline">
          Approved for {target}. This checks the proposed merge against the
          current target branch.
        </p>
      )}
      {selected.length > 0 &&
        data &&
        (queued && unqueued.length > 0 ? (
          <p role="status">
            Queue candidates need a signed merge group plan. No queue approval
            covers {unqueued.map(({ path }) => path).join(", ")}.
          </p>
        ) : (
          (selected.some((id) => !paths.has(id)) ||
            (branch && branch.trim() !== target)) && (
            <p role="status">
              An unavailable workflow or a different target branch will block
              merging.
            </p>
          )
        ))}
    </fieldset>
  );
}
