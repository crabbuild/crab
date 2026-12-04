import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { forkJournal, type ForkIntent } from "./fork-journal";
const intent: ForkIntent = {
  account: "alice",
  repo: {
    id: "00000000-0000-4000-8000-000000000010",
    owner: "team",
    name: "fork",
  },
  body: {
    branch: "refs/heads/main",
    fork_oid: null,
    upstream_repository_id: "00000000-0000-4000-8000-000000000011",
    upstream_oid: "a".repeat(40),
    request_id: "00000000-0000-4000-8000-000000000012",
  },
};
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
it.each([
  intent.body,
  {
    ...intent.body,
    request_id: "00000000-0000-4000-8000-000000000098",
    fork_oid: "b".repeat(40),
  },
])("preserves exact copy or update bytes and refuses retargeting", (body) => {
  const captured = JSON.parse(
    JSON.stringify({ ...intent, body }),
  ) as ForkIntent;
  forkJournal.save(captured);
  expect(JSON.stringify(forkJournal.read(intent.account)?.body)).toBe(
    JSON.stringify(captured.body),
  );
  const changed = {
    ...captured,
    body: {
      ...captured.body,
      upstream_repository_id: "00000000-0000-4000-8000-000000000099",
    },
  };
  expect(() => forkJournal.save(changed)).toThrow("needs recovery");
  expect(() => forkJournal.remove(changed)).toThrow("changed");
  expect(forkJournal.read("bob")).toBeNull();
});
it.each([
  "{",
  JSON.stringify({ format: 99, intent }),
  JSON.stringify({ format: 1, intent: { ...intent, account: "bob" } }),
  JSON.stringify({
    format: 1,
    intent: {
      ...intent,
      body: { ...intent.body, request_id: undefined, fork_oid: "b".repeat(40) },
    },
  }),
])("retains invalid records without replacement", (raw) => {
  records.set(`crab.forks.submission.v1:${intent.account}`, raw);
  expect(() => forkJournal.save(intent)).toThrow();
  expect(forkJournal.raw(intent.account)).toBe(raw);
});

it("never clears a changed raw checkpoint after an acknowledgement", () => {
  forkJournal.save(intent);
  const key = `crab.forks.submission.v1:${intent.account}`;
  const changed = `${records.get(key)}\n`;
  records.set(key, changed);
  expect(() => forkJournal.remove(intent)).toThrow("changed");
  expect(forkJournal.raw(intent.account)).toBe(changed);
});
it("refuses to replace an unresolved destination with a reused repository address", () => {
  forkJournal.save(intent);
  const replacement = {
    ...intent,
    repo: { ...intent.repo, id: "00000000-0000-4000-8000-000000000099" },
  };
  expect(() => forkJournal.save(replacement)).toThrow("needs recovery");
  expect(forkJournal.read(intent.account)).toEqual(intent);
});

it("discards only the exact unreadable bytes explicitly selected", () => {
  const key = `crab.forks.submission.v1:${intent.account}`;
  const malformed = '{"format":99,"note":"keep this"}';
  records.set(key, malformed);
  records.set(key, `${malformed}\n`);
  expect(() => forkJournal.discardRaw(intent.account, malformed)).toThrow(
    "changed",
  );
  expect(forkJournal.raw(intent.account)).toBe(`${malformed}\n`);
  forkJournal.discardRaw(intent.account, `${malformed}\n`);
  expect(forkJournal.raw(intent.account)).toBeNull();
});
