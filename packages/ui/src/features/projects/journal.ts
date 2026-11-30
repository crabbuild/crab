import type { BulkEdit, Command, ProjectTarget } from "./model";
import type { WorkspaceCommand } from "./workspace/model";
import type { DraftCheckpoint } from "./draft-storage";
import { submissionJournal } from "@/lib/submission-journal";

export interface ProjectIntent {
  account: string;
  target: ProjectTarget;
  body: { request_id: string; command: Command | WorkspaceCommand };
  draft?: DraftCheckpoint;
  undo?: BulkEdit[];
}

function object(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}
function uuid(value: unknown): value is string {
  return (
    typeof value === "string" &&
    /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(value)
  );
}
function target(value: unknown): value is ProjectTarget {
  if (!object(value)) return false;
  if ("organization" in value)
    return uuid(value.organization) && !("repo" in value);
  return (
    object(value.repo) &&
    uuid(value.repo.id) &&
    typeof value.repo.owner === "string" &&
    value.repo.owner.length > 0 &&
    typeof value.repo.name === "string" &&
    value.repo.name.length > 0 &&
    typeof value.repo.archived === "boolean"
  );
}

function parse(
  intent: Record<string, unknown>,
  account: string,
): ProjectIntent {
  if (
    intent.account !== account ||
    !target(intent.target) ||
    !object(intent.body) ||
    !uuid(intent.body.request_id) ||
    !object(intent.body.command) ||
    (intent.undo !== undefined &&
      (intent.body.command.kind !== "bulk_fields" ||
        !Array.isArray(intent.undo) ||
        intent.undo.length < 1 ||
        intent.undo.length > 50 ||
        !intent.undo.every(
          (edit) =>
            object(edit) &&
            uuid(edit.item) &&
            typeof edit.version === "number" &&
            Number.isSafeInteger(edit.version) &&
            edit.version > 0 &&
            object(edit.change),
        ))) ||
    (intent.draft !== undefined &&
      (!object(intent.draft) ||
        typeof intent.draft.key !== "string" ||
        !intent.draft.key.startsWith(
          `crab.projects.draft.v1:${encodeURIComponent(account)}:`,
        ) ||
        typeof intent.draft.content !== "string")) ||
    ![
      "create",
      "copy",
      "edit",
      "column_limit",
      "reorder_views",
      "set_access",
      "link_team",
      "link_repository",
      "set_default_repository",
      "set_default_access",
      "planning",
      "repository",
      "item",
      "bulk_fields",
      "remove",
      "parent",
      "sub_issue",
      "reorder_sub_issue",
      "create_issue",
    ].includes(String(intent.body.command.kind))
  )
    throw new Error(
      "The saved project submission does not match this account or project format. Its recovery record has been retained.",
    );
  // The journal checks identity and routing. The native command owner validates
  // the unchanged payload before any effect; browser data grants no authority.
  return intent as unknown as ProjectIntent;
}

export const {
  read: readProjectIntent,
  save: saveProjectIntent,
  remove: removeProjectIntent,
} = submissionJournal("project", parse);
