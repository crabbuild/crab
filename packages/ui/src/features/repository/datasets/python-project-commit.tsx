import { useState } from "react";
import { Button } from "@/components/ui/button";
import { DialogTrigger } from "@/components/ui/dialog";
import { displayHex, type Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
import { useRequestLifetime } from "@/lib/request-lifetime";
import { GitCommitIcon } from "@primer/octicons-react";
import { CommitDialog, proposedBranch, useCommitTarget } from "../files/commit";
import { useFileCommands } from "../files/commands";
import type { ProjectEdit } from "../files/journal";
import { projectFolder } from "./python-project";

export function PythonProjectCommit({
  repo,
  branch,
  rev,
  selection,
  edits,
  disabled,
}: {
  repo: Repository;
  branch: string;
  rev: string;
  selection: { config: string; split: string };
  edits: ProjectEdit[];
  disabled: boolean;
}) {
  const [open, setOpen] = useState(false);
  const [message, setMessage] = useState("Update Python workbench project");
  const commands = useFileCommands();
  const target = useCommitTarget(repo, branch);
  const capture = useRequestLifetime({
    scope: `${repo.id}:${rev}`,
    route: true,
  });

  return (
    <CommitDialog
      open={open}
      onOpenChange={setOpen}
      filename="the Python project in workbench/python/"
      review={
        <ul
          aria-label="Project changes"
          className="max-h-40 space-y-1 overflow-auto rounded-md border p-2 text-xs"
        >
          {edits.map((edit) => (
            <li key={edit.path_hex} className="flex min-w-0 items-start gap-2">
              <span className="w-12 shrink-0 text-muted-foreground">
                {edit.content === undefined
                  ? "Delete"
                  : edit.expected_blob
                    ? "Modify"
                    : "Add"}
              </span>
              <code className="break-all">
                {displayHex(edit.path_hex).slice(projectFolder.length + 1)}
              </code>
            </li>
          ))}
        </ul>
      }
      message={message}
      setMessage={setMessage}
      placeholder="Update Python workbench project"
      saving={commands.pending}
      locked={commands.locked || disabled || !edits.length}
      error={open ? commands.error : undefined}
      branch={branch}
      target={target}
      onSubmit={async (event) => {
        event.preventDefault();
        if (disabled || commands.locked || !edits.length || !message.trim())
          return;
        const lifetime = capture();
        const result = await commands.project(
          repo,
          {
            branch,
            expected_head: rev,
            new_branch: proposedBranch(target),
            message: message.trim(),
            files: edits,
          },
          lifetime.current,
        );
        if (!lifetime.current() || !result) return;
        window.location.assign(
          repoHref(
            repo,
            result.branch === branch
              ? {
                  view: "datasets",
                  rev: result.branch,
                  ...selection,
                  panel: "python",
                  repository_id: repo.id,
                }
              : {
                  view: "pulls",
                  pull: "new",
                  base: branch,
                  head: result.branch,
                  title: message.trim(),
                },
          ),
        );
      }}
    >
      <DialogTrigger asChild>
        <Button
          size="sm"
          variant="outline"
          disabled={disabled || commands.locked || !edits.length}
        >
          <GitCommitIcon /> Commit project…
        </Button>
      </DialogTrigger>
    </CommitDialog>
  );
}
