import { beforeEach, afterEach, expect, it, vi } from "vitest";
import {
  listRecords,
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
    key: (index: number) => [...values.keys()][index] ?? null,
    get length() {
      return values.size;
    },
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
it("keeps a draft for one comparison apart from a draft for another", () => {
  const pull = (head: string): CreationRecord => ({
    format: 1,
    account: record.account,
    repo: record.repo,
    kind: "pulls",
    draft: {
      title: head,
      body: "",
      metadata: { labels: [], assignees: [], milestone: null },
      pull: {
        link: { base: "main", head },
        sourceRepository: record.repo.id,
        base: "refs/heads/main",
        fork: null,
        heads: {},
        description: null,
        draft: false,
      },
    },
  });
  writeRecord(pull("alpha"), null);
  writeRecord(pull("beta"), null);
  const titles = listRecords(record.account).map(
    (key) => readRecord(key, record.account)?.draft.title,
  );
  expect(titles).toEqual(["alpha", "beta"]);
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

it("checkpoints attachment identity with the exact original draft placeholder", () => {
  const item = {
    id: "00000000-0000-4000-8000-000000000077",
    name: "notes.txt",
    content_type: "text/plain",
    size: 5,
    sha256: "a".repeat(64),
    placeholder: `[Uploading notes.txt](/api/discussion-attachments/${record.repo.id}/00000000-0000-4000-8000-000000000077?uploading)`,
  };
  const captured = {
    ...record,
    draft: { ...record.draft, body: item.placeholder },
    attachments: [item],
  };
  const raw = writeRecord(captured, null);
  expect(
    readRecord(
      recordKey(record.account, record.repo.id, record.kind),
      record.account,
    ),
  ).toEqual(captured);
  expect(raw).not.toMatch(/base64|blob:|csrf|lastModified/);
  expect(() =>
    writeRecord(
      {
        ...captured,
        attachments: [
          {
            ...item,
            placeholder: item.placeholder.replace(
              record.repo.id,
              "another-repository",
            ),
          },
        ],
      },
      raw,
    ),
  ).toThrow("retained");
});
