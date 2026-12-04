import type { Repository } from "@/lib/api";
import type { TeamGrant } from "@/lib/contracts";
import { isRepositoryRole } from "@/lib/repository-roles";

export interface TeamAccessDraft {
  format: 1;
  account: string;
  repository: Pick<Repository, "id" | "owner" | "name">;
  organization: string;
  revision: number;
  grants: TeamGrant[];
  names: Record<string, string>;
  submitted: boolean;
}

export const teamAccessDraftPrefix = (account: string) =>
  `crab.team-access.draft.v1:${encodeURIComponent(account)}:`;
export const teamAccessDraftKey = (account: string, repository: string) =>
  teamAccessDraftPrefix(account) + repository;

const object = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value);
const id = (value: unknown): value is string =>
  typeof value === "string" &&
  /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(value);

export function parseTeamAccessDraft(
  key: string,
  raw: string,
  account: string,
): TeamAccessDraft {
  if (raw.length > 256 * 1024)
    throw new Error("The saved team access proposal is too large.");
  const value: unknown = JSON.parse(raw);
  if (
    !object(value) ||
    value.format !== 1 ||
    value.account !== account ||
    !object(value.repository) ||
    !id(value.repository.id) ||
    key !== teamAccessDraftKey(account, value.repository.id) ||
    typeof value.repository.owner !== "string" ||
    typeof value.repository.name !== "string" ||
    !id(value.organization) ||
    typeof value.revision !== "number" ||
    !Number.isSafeInteger(value.revision) ||
    value.revision < 0 ||
    !Array.isArray(value.grants) ||
    value.grants.length > 100 ||
    !value.grants.every(
      (grant) =>
        object(grant) &&
        id(grant.team) &&
        typeof grant.access === "string" &&
        isRepositoryRole(grant.access) &&
        Object.keys(grant).length === 2,
    ) ||
    !object(value.names) ||
    Object.keys(value.names).length > 100 ||
    !Object.entries(value.names).every(
      ([team, name]) => id(team) && typeof name === "string",
    ) ||
    typeof value.submitted !== "boolean"
  )
    throw new Error("The saved team access proposal could not be read.");
  return value as unknown as TeamAccessDraft;
}
