import { useState } from "react";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { endpoint, useRequest, type Repository } from "@/lib/api";

interface Listing {
  pull_request_workflow?: {
    id: string;
    path: string;
    reference: string;
    merge_group?: boolean;
  };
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
  const approved = data?.pull_request_workflow;
  const target = approved?.reference.replace(/^refs\/heads\//, "");
  const choices =
    approved && !selected.includes(approved.id)
      ? [...selected, approved.id]
      : selected;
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
        !approved && (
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
          {approved?.id === id ? approved.path : "Saved workflow " + id}
        </label>
      ))}
      {approved && (
        <p className="settings-help-inline">
          Approved for {target}. This checks the proposed merge against the
          current target branch.
        </p>
      )}
      {selected.length > 0 &&
        data &&
        (queued && !approved?.merge_group ? (
          <p role="status">
            Queue candidates need a signed merge group plan. This workflow has
            no queue approval.
          </p>
        ) : (
          (selected.some((id) => id !== approved?.id) ||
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
