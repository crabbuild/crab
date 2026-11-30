import type { TeamSubmission } from "@/lib/contracts";
import { submissionJournal } from "@/lib/submission-journal";
import { teamDraftPrefix, type TeamDraftCheckpoint } from "./draft";

export interface TeamIntent {
  account: string;
  organization: string;
  actor: string;
  body: TeamSubmission;
  label: string;
  draft?: TeamDraftCheckpoint;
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
    !object(intent.body) ||
    !uuid(intent.body.request_id) ||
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
  return intent as unknown as TeamIntent;
}
export const teamJournal = submissionJournal("team", parse);
