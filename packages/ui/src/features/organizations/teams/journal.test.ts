import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { teamJournal, type TeamIntent } from "./journal";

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
