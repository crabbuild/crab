import type { Repository } from "@/lib/api";

export type ProtectionRule = Repository["protected_branches"][number];
export type ProtectionState = { version: number; rules: ProtectionRule[] };
export type ProtectionFields = Omit<ProtectionRule, "required_checks"> & {
  checks: string;
};

export type ProtectionProposal =
  | { kind: "edit"; index: number | null; fields: ProtectionFields }
  | { kind: "remove"; index: number };

export interface ProtectionDraft {
  format: 1;
  account: string;
  repository: Pick<Repository, "id" | "owner" | "name">;
  organization: string | null;
  baseline: ProtectionState;
  proposal: ProtectionProposal;
  submitted?: { expected_version: number; rules: ProtectionRule[] };
}

export const protectionDraftEvent = "crab-protection-drafts-changed";
export const protectionDraftPrefix = (account: string) =>
  `crab.protection.draft.v1:${encodeURIComponent(account)}:`;
export const protectionDraftKey = (account: string, repository: string) =>
  protectionDraftPrefix(account) + repository;

function object(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}
function integer(value: unknown, minimum: number, maximum: number) {
  return (
    typeof value === "number" &&
    Number.isSafeInteger(value) &&
    value >= minimum &&
    value <= maximum
  );
}
function strings(value: unknown, limit: number, width: number) {
  return (
    Array.isArray(value) &&
    value.length <= limit &&
    value.every((item) => typeof item === "string" && item.length <= width)
  );
}
function rule(value: unknown, editing: boolean) {
  if (
    !object(value) ||
    typeof value.branch !== "string" ||
    !integer(value.required_approvals, 0, 20)
  )
    return false;
  const flags = [
    "required_code_owner_reviews",
    "require_last_push_approval",
    "require_conversation_resolution",
    "require_up_to_date",
    "require_merge_queue",
    "require_linear_history",
    "allow_deletions",
  ];
  const fields = [
    "branch",
    "required_approvals",
    "required_integrations",
    editing ? "checks" : "required_checks",
    ...flags,
  ];
  return (
    Object.keys(value).every((field) => fields.includes(field)) &&
    flags.every(
      (flag) => value[flag] === undefined || typeof value[flag] === "boolean",
    ) &&
    (value.required_integrations === undefined ||
      strings(value.required_integrations, 16, 36)) &&
    (editing
      ? typeof value.checks === "string" && value.checks.length <= 64 * 1024
      : strings(value.required_checks, 50, 255))
  );
}

export function parseProtectionDraft(
  key: string,
  raw: string,
  account: string,
): ProtectionDraft {
  if (raw.length > 1024 * 1024)
    throw new Error(
      "The branch protection proposal exceeds the browser recovery limit.",
    );
  const draft: unknown = JSON.parse(raw);
  if (
    !object(draft) ||
    draft.format !== 1 ||
    draft.account !== account ||
    !object(draft.repository) ||
    typeof draft.repository.id !== "string" ||
    key !== protectionDraftKey(account, draft.repository.id) ||
    typeof draft.repository.owner !== "string" ||
    typeof draft.repository.name !== "string" ||
    (draft.organization !== null && typeof draft.organization !== "string") ||
    !object(draft.baseline) ||
    !integer(draft.baseline.version, 0, Number.MAX_SAFE_INTEGER) ||
    !Array.isArray(draft.baseline.rules) ||
    draft.baseline.rules.length > 100 ||
    !draft.baseline.rules.every((item) => rule(item, false)) ||
    !object(draft.proposal)
  )
    throw new Error("The saved branch protection proposal could not be read.");
  const proposal = draft.proposal;
  const existingIndex = integer(
    proposal.index,
    0,
    draft.baseline.rules.length - 1,
  );
  if (
    !(
      (proposal.kind === "remove" && existingIndex) ||
      (proposal.kind === "edit" &&
        (existingIndex || proposal.index === null) &&
        rule(proposal.fields, true))
    ) ||
    (draft.submitted !== undefined &&
      (!object(draft.submitted) ||
        draft.submitted.expected_version !== draft.baseline.version ||
        !Array.isArray(draft.submitted.rules) ||
        draft.submitted.rules.length > 100 ||
        !draft.submitted.rules.every((item) => rule(item, false))))
  )
    throw new Error("The saved branch protection proposal could not be read.");
  return draft as unknown as ProtectionDraft;
}

export function writeProtectionDraft(
  key: string,
  previous: string | null,
  value: string | null,
) {
  if (sessionStorage.getItem(key) !== previous)
    throw new Error(
      "The saved branch protection proposal changed. Reload before replacing it.",
    );
  if (value === null) sessionStorage.removeItem(key);
  else sessionStorage.setItem(key, value);
  window.dispatchEvent(new CustomEvent(protectionDraftEvent, { detail: key }));
}
