import { beforeEach, afterEach, expect, it, vi } from "vitest";
import {
  readRecord,
  writeRecord,
  removeRecord,
  recordKey,
  type CreationRecord,
} from "./storage";

const record: CreationRecord = {
  format: 1,
  account: "alice",
  repo: { id: "repository", owner: "team", name: "project" },
  kind: "issues",
  draft: {
    title: "Original",
    body: "other/repo#1",
    metadata: { labels: [], assignees: [], milestone: null },
    issue: {
      template: null,
      answers: [],
      settings: { type: null, projects: [] },
    },
  },
  attempt: {
    request_id: "01900000-0000-7000-8000-000000000012",
    title: "Original",
    body: "other/repo#1",
    metadata: { label_ids: [1], assignee_ids: ["person"], milestone: 2 },
    template_grant: {
      expires_at_ms: 123,
      proof: "template-proof",
      source: "template-source",
    },
  },
};
const key = recordKey(record.account, record.repo.id, record.kind);
let values: Map<string, string>;
beforeEach(() => {
  values = new Map();
  vi.stubGlobal("sessionStorage", {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => values.set(key, value),
    removeItem: (key: string) => values.delete(key),
  });
  vi.stubGlobal("window", { dispatchEvent: vi.fn() });
});
afterEach(() => vi.unstubAllGlobals());
it("retains normalized wire bytes with every original immutable creation field", () => {
  const prepared = JSON.stringify({
    ...record.attempt,
    body: "[other/repo#1](/-/repositories/reference/issues/1)",
  });
  const captured = { ...record, prepared };
  writeRecord(captured, null);
  expect(readRecord(key, record.account)).toEqual(captured);
});
const alternatives = {
  request_id: "01900000-0000-7000-8000-000000000099",
  title: "Changed title",
  metadata: { label_ids: [2], assignee_ids: ["other-person"], milestone: 3 },
  template_grant: {
    expires_at_ms: 456,
    proof: "different-template-proof",
    source: "different-template-source",
  },
  expected: { base_oid: "a".repeat(40), head_oid: "b".repeat(40) },
  base_ref: "refs/heads/other-main",
  head_ref: "refs/heads/other-feature",
  head_repository: "01900000-0000-7000-8000-000000000098",
  draft: true,
};
it.each(Object.entries(alternatives))(
  "rejects a valid but altered %s in prepared bytes without deleting the record",
  (field, value) => {
    const prepared = JSON.stringify({ ...record.attempt, [field]: value });
    const raw = JSON.stringify({ ...record, prepared });
    values.set(key, raw);
    expect(() => readRecord(key, record.account)).toThrow();
    expect(values.get(key)).toBe(raw);
  },
);
it.each([
  "",
  "{",
  JSON.stringify({ ...record, format: 2 }),
  JSON.stringify({ ...record, account: "bob" }),
  JSON.stringify({
    ...record,
    draft: {
      ...record.draft,
      metadata: { labels: [{}], assignees: [], milestone: null },
    },
  }),
])("retains malformed, future and cross-account records", (raw) => {
  values.set(key, raw);
  expect(() => readRecord(key, record.account)).toThrow();
  expect(values.get(key)).toBe(raw);
});
it("refuses stale checkpoint replacement and acknowledgement cleanup", () => {
  const original = writeRecord(record, null);
  values.set(key, "a newer local record");
  expect(() => writeRecord(record, original)).toThrow("changed");
  expect(() => removeRecord(key, original)).toThrow("changed");
  expect(values.get(key)).toBe("a newer local record");
});
it("retains the checkpoint when successful-result cleanup is denied", () => {
  const original = writeRecord(record, null);
  sessionStorage.removeItem = () => {
    throw new DOMException("Denied", "SecurityError");
  };
  expect(() => removeRecord(key, original)).toThrow("Denied");
  expect(readRecord(key, record.account)).toEqual(record);
});
