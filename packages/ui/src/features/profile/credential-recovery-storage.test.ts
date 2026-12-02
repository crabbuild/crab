import { afterEach, beforeEach, expect, it, vi } from "vitest";
import {
  credentialJournal,
  matchesCredentialStatus,
  saveCredentialIntent,
  type CredentialIntent,
} from "./credential-recovery-storage";
const account = JSON.stringify(["https://identity.example", "alice"]);
const request = "01900000-0000-7000-8000-000000000001";
const signIn = "01900000-0000-7000-8000-000000000002";
let records: Map<string, string>;
beforeEach(() => {
  records = new Map();
  vi.stubGlobal("sessionStorage", {
    getItem: (key: string) => records.get(key) ?? null,
    setItem: (key: string, value: string) => records.set(key, value),
    removeItem: (key: string) => records.delete(key),
  });
});
afterEach(() => vi.unstubAllGlobals());
function intent(family: CredentialIntent["family"]): CredentialIntent {
  const common = {
    name: "My client",
    request_id: request,
    expected_sign_in_id: signIn,
    expires_in_days: 30,
  };
  if (family === "personal-access-tokens") {
    const body = { ...common, scopes: ["repo", "read:org"] };
    return { account, family, body, prepared: JSON.stringify(body) };
  }
  const body = { ...common, scope: "read" as const };
  return { account, family, body, prepared: JSON.stringify(body) };
}
it.each(["personal-access-tokens", "s3-access-keys"] as const)(
  "preserves exact %s public bytes and original sign-in across recovery",
  (family) => {
    const captured = intent(family);
    saveCredentialIntent(captured);
    expect(credentialJournal(captured.family).read(account)).toEqual(captured);
    expect(
      credentialJournal(captured.family).read("another account"),
    ).toBeNull();
    const replacement = intent(family);
    replacement.body.request_id = crypto.randomUUID();
    replacement.prepared = JSON.stringify(replacement.body);
    expect(() => saveCredentialIntent(replacement)).toThrow();
    expect(
      credentialJournal(captured.family).read(account)?.body
        .expected_sign_in_id,
    ).toBe(signIn);
  },
);
it("refuses a checkpoint when storage is unavailable", () => {
  sessionStorage.setItem = () => {
    throw new Error("quota");
  };
  expect(() => saveCredentialIntent(intent("personal-access-tokens"))).toThrow(
    "No new changes were sent",
  );
  expect(records.size).toBe(0);
});
it.each(["future", "csrf", "secret", "wire", "account"])(
  "retains unreadable %s data without replacing it",
  (change) => {
    const captured = intent("s3-access-keys");
    const invalid =
      change === "csrf"
        ? { ...captured, csrf: "private" }
        : change === "secret"
          ? {
              ...captured,
              body: { ...captured.body, secret_access_key: "private" },
            }
          : change === "wire"
            ? { ...captured, prepared: captured.prepared + " " }
            : change === "account"
              ? { ...captured, account: "someone else" }
              : captured;
    const raw = JSON.stringify({
      format: change === "future" ? 2 : 1,
      intent: invalid,
    });
    records.set(`crab.s3-keys.submission.v1:${account}`, raw);
    expect(() => credentialJournal(captured.family).read(account)).toThrow();
    expect(() => saveCredentialIntent(captured)).toThrow();
    expect(credentialJournal(captured.family).raw(account)).toBe(raw);
  },
);
it("rejects secret-bearing inputs before any storage write", () => {
  const captured = intent("s3-access-keys");
  const invalid = structuredClone(captured);
  Object.assign(invalid.body, { secret_access_key: "private" });
  expect(() => saveCredentialIntent(invalid)).toThrow();
  expect(records.size).toBe(0);
});
it("conditional discard cannot erase a newer attempt while families remain independent", () => {
  const first = intent("personal-access-tokens");
  const journal = credentialJournal(first.family);
  saveCredentialIntent(first);
  saveCredentialIntent(intent("s3-access-keys"));
  expect(credentialJournal("s3-access-keys").read(account)?.family).toBe(
    "s3-access-keys",
  );
  const previous = journal.raw(account)!;
  journal.discardRaw(account, previous);
  const replacement = intent("personal-access-tokens");
  replacement.body.request_id = crypto.randomUUID();
  replacement.prepared = JSON.stringify(replacement.body);
  saveCredentialIntent(replacement);
  expect(() => journal.discardRaw(account, previous)).toThrow("changed");
  expect(journal.read(account)?.body.request_id).toBe(
    replacement.body.request_id,
  );
});
it("matches absent and active status only by exact request identity", () => {
  const captured = intent("personal-access-tokens");
  const status = {
    request_id: request,
    credential_id: "01900000-0000-8000-8000-000000000004",
    state: "absent" as const,
  };
  expect(matchesCredentialStatus(status, captured)).toBe(true);
  expect(
    matchesCredentialStatus({ ...status, state: "active" }, captured),
  ).toBe(true);
  expect(
    matchesCredentialStatus(
      { ...status, request_id: crypto.randomUUID() },
      captured,
    ),
  ).toBe(false);
});
