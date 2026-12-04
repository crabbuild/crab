import type { Repository } from "@/lib/api";
import type { AccessUpdate } from "@/lib/contracts";
import { isRepositoryRole } from "@/lib/repository-roles";

export interface MemberDraft {
  format: 1;
  account: string;
  repository: Pick<Repository, "id" | "owner" | "name" | "organization_id">;
  update: AccessUpdate;
  submitted: boolean;
}

export const memberDraftPrefix = (account: string) =>
  `crab.members.draft.v1:${encodeURIComponent(account)}:`;
export const memberDraftKey = (account: string, repository: string) =>
  memberDraftPrefix(account) + repository;

const object = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value);

export function parseMemberDraft(
  key: string,
  raw: string,
  account: string,
): MemberDraft {
  if (raw.length > 512 * 1024)
    throw new Error("The saved membership proposal is too large.");
  const value: unknown = JSON.parse(raw);
  if (
    !object(value) ||
    value.format !== 1 ||
    value.account !== account ||
    !object(value.repository) ||
    typeof value.repository.id !== "string" ||
    key !== memberDraftKey(account, value.repository.id) ||
    typeof value.repository.owner !== "string" ||
    typeof value.repository.name !== "string" ||
    (value.repository.organization_id !== undefined &&
      typeof value.repository.organization_id !== "string") ||
    typeof value.submitted !== "boolean" ||
    !object(value.update) ||
    typeof value.update.expected_revision !== "number" ||
    !Number.isSafeInteger(value.update.expected_revision) ||
    value.update.expected_revision < 0 ||
    !Array.isArray(value.update.members) ||
    !value.update.members.every(
      (member) =>
        object(member) &&
        Object.keys(member).length === 3 &&
        typeof member.subject === "string" &&
        typeof member.name === "string" &&
        typeof member.access === "string" &&
        isRepositoryRole(member.access),
    ) ||
    !Array.isArray(value.update.groups) ||
    !value.update.groups.every(
      (grant) =>
        object(grant) &&
        Object.keys(grant).length === 2 &&
        typeof grant.group === "string" &&
        typeof grant.access === "string" &&
        isRepositoryRole(grant.access),
    )
  )
    throw new Error("The saved membership proposal could not be read.");
  return value as unknown as MemberDraft;
}
