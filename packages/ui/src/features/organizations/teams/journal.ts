import type {
  TeamIdentityGroupRequest,
  TeamSubmission,
  TeamProvisioningTarget,
} from "@/lib/contracts";
import { submissionJournal } from "@/lib/submission-journal";
import { teamDraftPrefix, type TeamDraftCheckpoint } from "./draft";

interface TeamContext {
  account: string;
  organization: string;
  actor: string;
  label: string;
}
export interface NativeTeamIntent extends TeamContext {
  body: TeamSubmission;
  draft?: TeamDraftCheckpoint;
}
export interface IdentityGroupIntent extends TeamContext {
  team: string;
  body: TeamIdentityGroupRequest;
  prepared: string;
  draft?: TeamDraftCheckpoint;
}
export interface ProvisioningRetryIntent extends TeamContext {
  team: string;
  body: TeamProvisioningTarget;
  prepared: string;
  draft?: never;
}
export type TeamIntent =
  | NativeTeamIntent
  | IdentityGroupIntent
  | ProvisioningRetryIntent;

export function isNativeTeamIntent(
  intent: TeamIntent,
): intent is NativeTeamIntent {
  return "command" in intent.body;
}
export function isProvisioningRetryIntent(
  intent: TeamIntent,
): intent is ProvisioningRetryIntent {
  return "projection_revision" in intent.body;
}

export function isIdentityGroupIntent(
  intent: TeamIntent,
): intent is IdentityGroupIntent {
  return "change" in intent.body;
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
function parse(intent: Record<string, unknown>, account: string): TeamIntent {
  if (
    intent.account !== account ||
    !uuid(intent.organization) ||
    !uuid(intent.actor) ||
    typeof intent.label !== "string" ||
    !intent.label ||
    (intent.draft !== undefined &&
      (!object(intent.draft) ||
        typeof intent.draft.key !== "string" ||
        !intent.draft.key.startsWith(teamDraftPrefix(account)) ||
        typeof intent.draft.content !== "string")) ||
    !object(intent.body)
  )
    throw new Error(
      "The saved team submission does not match this account or team format. Its recovery record has been retained.",
    );
  if ("projection_revision" in intent.body) {
    const { group, generation, projection_revision } = intent.body;
    if (
      !uuid(intent.team) ||
      !uuid(group) ||
      !uuid(generation) ||
      !Number.isSafeInteger(projection_revision) ||
      typeof projection_revision !== "number" ||
      projection_revision < 1 ||
      Object.keys(intent.body).some(
        (key) => !["group", "generation", "projection_revision"].includes(key),
      ) ||
      intent.draft !== undefined ||
      typeof intent.prepared !== "string" ||
      intent.prepared !== JSON.stringify(intent.body)
    )
      throw new Error(
        "The saved provisioning retry is invalid. Its recovery record has been retained.",
      );
    return intent as unknown as ProvisioningRetryIntent;
  }
  if (!uuid(intent.body.request_id))
    throw new Error(
      "The saved team submission is invalid. Its recovery record has been retained.",
    );
  if ("change" in intent.body) {
    const { change, version } = intent.body;
    if (
      !uuid(intent.team) ||
      "command" in intent.body ||
      !Number.isSafeInteger(version) ||
      typeof version !== "number" ||
      version < 1 ||
      !object(change) ||
      (change.kind === "link"
        ? !uuid(change.group) ||
          !["existing_members", "enroll_members"].includes(
            String(change.enrollment),
          )
        : change.kind !== "unlink" || !uuid(change.generation)) ||
      typeof intent.prepared !== "string" ||
      intent.prepared !== JSON.stringify(intent.body)
    )
      throw new Error(
        "The saved identity group submission is invalid. Its recovery record has been retained.",
      );
    return intent as unknown as IdentityGroupIntent;
  }
  if (
    intent.team !== undefined ||
    intent.prepared !== undefined ||
    !object(intent.body.command) ||
    ![
      "create",
      "edit",
      "delete",
      "reparent",
      "propose_hierarchy",
      "decide_hierarchy",
      "member",
      "review_routing",
      "policy",
    ].includes(String(intent.body.command.kind)) ||
    (!["create", "policy"].includes(String(intent.body.command.kind)) &&
      !uuid(intent.body.command.team))
  )
    throw new Error(
      "The saved team submission does not match this account or team format. Its recovery record has been retained.",
    );
  // Only identity and routing are trusted here. The native owner validates
  // the original payload again; a browser checkpoint grants no authority.
  return intent as unknown as NativeTeamIntent;
}
export const teamJournal = submissionJournal("team", parse);
