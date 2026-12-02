import { afterEach, beforeEach, expect, it, vi } from "vitest";
import {
  teamJournal,
  type TeamIntent,
  type IdentityGroupIntent,
  type ProvisioningRetryIntent,
} from "./journal";

const intent: TeamIntent = {
  account: JSON.stringify(["https://identity.example", "alice"]),
  organization: "01900000-0000-7000-8000-000000000010",
  actor: "01900000-0000-7000-8000-000000000011",
  label: "Create team",
  body: {
    request_id: "01900000-0000-7000-8000-000000000012",
    command: {
      kind: "create",
      name: "Platform",
      description: "",
      visibility: "secret",
    },
  },
};
const key = `crab.teams.submission.v1:${intent.account}`;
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

it("recovers the exact original request and refuses another unresolved writer", () => {
  teamJournal.save(intent);
  expect(teamJournal.read(intent.account)).toEqual(intent);
  const changed = {
    ...intent,
    body: {
      ...intent.body,
      command: { ...intent.body.command, name: "Replacement" },
    },
  };
  expect(() => teamJournal.save(changed)).toThrow("needs recovery");
  expect(() => teamJournal.remove(changed)).toThrow("changed");
  expect(teamJournal.read(intent.account)).toEqual(intent);
});

it("retains unreadable and cross-account records without silently replacing them", () => {
  for (const content of [
    "{",
    JSON.stringify({ format: 2, intent }),
    JSON.stringify({ format: 1, intent: { ...intent, account: "bob" } }),
  ]) {
    records.set(key, content);
    expect(() => teamJournal.save(intent)).toThrow();
    expect(records.get(key)).toBe(content);
  }
});

it("keeps the checkpoint if acknowledging the server result cannot clear storage", () => {
  teamJournal.save(intent);
  sessionStorage.removeItem = () => {
    throw new DOMException("Storage denied", "SecurityError");
  };
  expect(() => teamJournal.remove(intent)).toThrow("result was received");
  expect(teamJournal.read(intent.account)).toEqual(intent);
});

function identityIntent(): IdentityGroupIntent {
  const body: IdentityGroupIntent["body"] = {
    request_id: "01900000-0000-7000-8000-000000000020",
    version: 7,
    change: {
      kind: "link",
      group: "01900000-0000-7000-8000-000000000021",
      enrollment: "enroll_members",
    },
  };
  return {
    account: intent.account,
    organization: intent.organization,
    actor: intent.actor,
    team: "01900000-0000-7000-8000-000000000022",
    label: "Enroll group members",
    body,
    prepared: JSON.stringify(body),
  };
}

it("retains identity consent and exact wire bytes in the same single-writer team journal", () => {
  const original = identityIntent();
  teamJournal.save(original);
  const restored = teamJournal.read(original.account);
  expect(restored).toEqual(original);
  expect(() => teamJournal.save(intent)).toThrow("needs recovery");
  expect(teamJournal.read("another account")).toBeNull();
  expect(records.get(key)).toBe(
    JSON.stringify({ format: 1, intent: original }),
  );
});

it("retains a saved identity command whose wire bytes and reviewed intent disagree", () => {
  const original = identityIntent();
  const changed = { ...original, body: { ...original.body, version: 8 } };
  const raw = JSON.stringify({ format: 1, intent: changed });
  records.set(key, raw);
  expect(() => teamJournal.read(original.account)).toThrow("retained");
  expect(records.get(key)).toBe(raw);
});

it("keeps the captured unlink generation rather than adopting a replacement binding", () => {
  const original = identityIntent();
  original.body.change = {
    kind: "unlink",
    generation: "01900000-0000-7000-8000-000000000030",
  };
  original.prepared = JSON.stringify(original.body);
  teamJournal.save(original);
  const changed = {
    ...original,
    body: {
      ...original.body,
      change: {
        kind: "unlink" as const,
        generation: "01900000-0000-7000-8000-000000000031",
      },
    },
  };
  changed.prepared = JSON.stringify(changed.body);
  expect(() => teamJournal.save(changed)).toThrow("needs recovery");
  expect(teamJournal.read(original.account)).toEqual(original);
});

function projectionIntent(): ProvisioningRetryIntent {
  const body = {
    group: "01900000-0000-7000-8000-000000000021",
    generation: "01900000-0000-7000-8000-000000000030",
    projection_revision: 7,
  };
  return {
    account: intent.account,
    organization: intent.organization,
    actor: intent.actor,
    team: "01900000-0000-7000-8000-000000000022",
    label: "Retry saved projection",
    body,
    prepared: JSON.stringify(body),
  };
}

it("recovers one exact projection target without allocating a consent request", () => {
  const original = projectionIntent();
  teamJournal.save(original);
  expect(teamJournal.read(original.account)).toEqual(original);
  expect(() => teamJournal.save(identityIntent())).toThrow("needs recovery");
  const changed = {
    ...original,
    body: { ...original.body, projection_revision: 8 },
  };
  changed.prepared = JSON.stringify(changed.body);
  expect(() => teamJournal.save(changed)).toThrow("needs recovery");
  expect(teamJournal.read(original.account)).toEqual(original);
});

it("retains malformed projection checkpoints instead of broadening their target", () => {
  const original = projectionIntent();
  for (const body of [
    { ...original.body, request_id: "01900000-0000-7000-8000-000000000040" },
    { ...original.body, projection_revision: 0 },
    { ...original.body, generation: "" },
  ]) {
    const raw = JSON.stringify({
      format: 1,
      intent: { ...original, body, prepared: JSON.stringify(body) },
    });
    records.set(key, raw);
    expect(() => teamJournal.read(original.account)).toThrow("retained");
    expect(records.get(key)).toBe(raw);
  }
});
