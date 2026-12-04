import type {
  AccountCredentialRequestStatus,
  PersonalTokenCreateRequest,
  S3KeyCreateRequest,
} from "@/lib/contracts";
import { submissionJournal } from "@/lib/submission-journal";

export type CredentialIntent = {
  account: string;
  prepared: string;
} & (
  | { family: "personal-access-tokens"; body: PersonalTokenCreateRequest }
  | { family: "s3-access-keys"; body: S3KeyCreateRequest }
);
const object = (value: unknown): value is Record<string, unknown> =>
  value !== null && typeof value === "object" && !Array.isArray(value);
const uuid = (value: unknown): value is string =>
  typeof value === "string" &&
  /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(value) &&
  !/^0{8}-0{4}-0{4}-0{4}-0{12}$/.test(value);
const keys = (value: Record<string, unknown>, allowed: string[]) =>
  Object.keys(value).every((key) => allowed.includes(key));
function parseIntent(
  value: Record<string, unknown>,
  account: string,
): CredentialIntent {
  const body = value.body;
  if (
    value.account !== account ||
    !keys(value, ["account", "family", "body", "prepared"]) ||
    !["personal-access-tokens", "s3-access-keys"].includes(
      String(value.family),
    ) ||
    !object(body) ||
    !keys(body, [
      "name",
      "scopes",
      "scope",
      "expires_in_days",
      "request_id",
      "expected_sign_in_id",
    ]) ||
    !uuid(body.request_id) ||
    !uuid(body.expected_sign_in_id) ||
    typeof body.name !== "string" ||
    !body.name.trim() ||
    Array.from(body.name).length > 100 ||
    /[\u0000-\u001f\u007f-\u009f]/.test(body.name) ||
    !(
      body.expires_in_days === null ||
      (Number.isSafeInteger(body.expires_in_days) &&
        Number(body.expires_in_days) >= 1 &&
        Number(body.expires_in_days) <= 366)
    ) ||
    (value.family === "personal-access-tokens"
      ? "scope" in body ||
        !Array.isArray(body.scopes) ||
        body.scopes.length > 5 ||
        !body.scopes.every((scope) =>
          ["repo", "read:org", "delete_repo", "gist", "workflow"].includes(
            scope,
          ),
        )
      : "scopes" in body || !["read", "write"].includes(String(body.scope))) ||
    typeof value.prepared !== "string" ||
    value.prepared.length > 8192 ||
    value.prepared !== JSON.stringify(body)
  )
    throw new Error(
      "The saved credential request could not be read. Its original record remains available for export and explicit discard.",
    );
  return value as unknown as CredentialIntent;
}
export type CredentialFamily = CredentialIntent["family"];
function journal(kind: "personal-token" | "s3-key", family: CredentialFamily) {
  return submissionJournal<CredentialIntent>(kind, (value, account) => {
    const intent = parseIntent(value, account);
    if (intent.family !== family)
      throw new Error(
        "The saved credential request belongs to a different credential family. Retain it for export.",
      );
    return intent;
  });
}
const journals = {
  "personal-access-tokens": journal("personal-token", "personal-access-tokens"),
  "s3-access-keys": journal("s3-key", "s3-access-keys"),
};
export const credentialJournal = (family: CredentialFamily) => journals[family];
export function saveCredentialIntent(intent: CredentialIntent) {
  parseIntent({ ...intent }, intent.account);
  credentialJournal(intent.family).save(intent);
}
export function matchesCredentialStatus(
  status: AccountCredentialRequestStatus,
  intent: CredentialIntent,
) {
  return (
    status?.request_id === intent.body.request_id &&
    uuid(status.credential_id) &&
    ["absent", "pending", "active", "revoked", "cancelled"].includes(
      status.state,
    )
  );
}
