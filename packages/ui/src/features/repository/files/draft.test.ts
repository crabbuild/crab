import { beforeEach, afterEach, expect, it, vi } from "vitest";
import {
  clearFileDraft,
  fileDraftKey,
  listFileDrafts,
  readFileDraft,
  saveFileDraft,
  type FileDraft,
} from "./draft";
import { fileJournal, type TextIntent } from "./journal";
const account = "account-A";
const repo = {
  id: "00000000-0000-4000-8000-000000000010",
  owner: "team",
  name: "private",
};
const draft: FileDraft = {
  format: 1,
  account,
  repo,
  source: {
    kind: "create",
    branch: "refs/heads/main",
    head: "a".repeat(40),
    path_hex: "",
  },
  data: {
    name: "new.txt",
    content: "Substantive text\n",
    message: "Create text",
    mode: "pull",
    new_branch: "topic",
  },
};
let records: Map<string, string>;
beforeEach(() => {
  records = new Map();
  vi.stubGlobal("window", { dispatchEvent: vi.fn() });
  vi.stubGlobal("sessionStorage", {
    get length() {
      return records.size;
    },
    key: (i: number) => [...records.keys()][i] ?? null,
    getItem: (k: string) => records.get(k) ?? null,
    setItem: (k: string, v: string) => records.set(k, v),
    removeItem: (k: string) => records.delete(k),
  });
});
afterEach(() => vi.unstubAllGlobals());
it("restores only exact account, UUID, operation and original source predicates", () => {
  expect(readFileDraft(account, repo.id, draft.source)).toBeNull();
  expect(records.size).toBe(0);
  saveFileDraft(draft, null);
  expect(readFileDraft(account, repo.id, draft.source)?.record).toEqual(draft);
  for (const source of [
    { ...draft.source, head: "b".repeat(40) },
    { ...draft.source, path_hex: "6162" },
    { ...draft.source, kind: "edit" as const, blob: "c".repeat(40) },
  ])
    expect(readFileDraft(account, repo.id, source)).toBeNull();
  expect(readFileDraft("account-B", repo.id, draft.source)).toBeNull();
  expect(
    readFileDraft(
      account,
      "00000000-0000-4000-8000-000000000020",
      draft.source,
    ),
  ).toBeNull();
  expect(listFileDrafts(account)).toHaveLength(1);
});
it("never overwrites an unreadable or newer raw draft and still exports it", () => {
  const key = fileDraftKey(account, repo.id, draft.source);
  const raw = JSON.stringify({ format: 99, original: "unreadable" });
  records.set(key, raw);
  expect(() => saveFileDraft(draft, null)).toThrow();
  expect(listFileDrafts(account)[0]).toEqual({
    key,
    content: raw,
    record: undefined,
  });
  records.clear();
  const old = saveFileDraft(draft, null);
  const newer = saveFileDraft(
    { ...draft, data: { ...draft.data, content: "Newer" } },
    old.content,
  );
  expect(() => saveFileDraft(draft, old.content)).toThrow("changed");
  expect(clearFileDraft(old)).toBe(false);
  expect(records.get(newer.key)).toBe(newer.content);
});
it("acknowledgement clears only its captured draft while a newer local edit survives", () => {
  const checkpoint = saveFileDraft(draft, null);
  const body = {
    request_id: "00000000-0000-4000-8000-000000000011",
    branch: draft.source.branch,
    expected_head: draft.source.head,
    path_hex: "6e65772e747874",
    content: draft.data.content,
    message: draft.data.message,
    new_branch: "topic",
  };
  const intent: TextIntent = {
    account,
    repo,
    kind: "text",
    method: "POST",
    body,
    prepared: JSON.stringify(body),
    draft: checkpoint,
  };
  fileJournal.save(intent);
  expect(fileJournal.read(account)).toEqual(intent);
  const newer = saveFileDraft(
    { ...draft, data: { ...draft.data, message: "Newer authored message" } },
    checkpoint.content,
  );
  expect(clearFileDraft(intent.draft!)).toBe(false);
  fileJournal.remove(intent);
  expect(readFileDraft(account, repo.id, draft.source)?.checkpoint).toEqual(
    newer,
  );
  expect(clearFileDraft(newer)).toBe(true);
});
it("a foreign draft reference cannot accompany an otherwise valid command", () => {
  const checkpoint = saveFileDraft(draft, null);
  const body = {
    request_id: "00000000-0000-4000-8000-000000000011",
    branch: draft.source.branch,
    expected_head: draft.source.head,
    path_hex: "6e65772e747874",
    content: "Different command",
    message: draft.data.message,
    new_branch: "topic",
  };
  const raw = JSON.stringify({
    format: 1,
    intent: {
      account,
      repo,
      kind: "text",
      method: "POST",
      body,
      prepared: JSON.stringify(body),
      draft: checkpoint,
    },
  });
  records.set(`crab.files.submission.v1:${account}`, raw);
  expect(() => fileJournal.read(account)).toThrow();
  expect(fileJournal.raw(account)).toBe(raw);
});

it("uses native Unicode scalar message limits without truncating the original", () => {
  for (const count of [160, 256]) {
    records.clear();
    const original = {
      ...draft,
      data: { ...draft.data, message: ` ${"🦀".repeat(count)} ` },
    };
    saveFileDraft(original, null);
    expect(
      readFileDraft(account, repo.id, draft.source)?.record.data.message,
    ).toBe(original.data.message);
  }
  const raw = readFileDraft(account, repo.id, draft.source)!.checkpoint.content;
  expect(() =>
    saveFileDraft(
      { ...draft, data: { ...draft.data, message: "🦀".repeat(257) } },
      raw,
    ),
  ).toThrow("Commit messages must be at most 256 characters");
  expect(
    readFileDraft(account, repo.id, draft.source)?.checkpoint.content,
  ).toBe(raw);
});
it.each(["create", "edit"] as const)(
  "retains uppercase path bytes through a %s draft and its exact command binding",
  (kind) => {
    const source = {
      ...draft.source,
      kind,
      path_hex: kind === "create" ? "ABCD" : "ABCD2E747874",
      ...(kind === "edit" ? { blob: "b".repeat(40) } : {}),
    };
    const original: FileDraft = { ...draft, source };
    const checkpoint = saveFileDraft(original, null);
    expect(readFileDraft(account, repo.id, source)?.record).toEqual(original);
    const body = {
      request_id: "00000000-0000-4000-8000-000000000011",
      branch: source.branch,
      expected_head: source.head,
      path_hex: kind === "create" ? "ABCD2f6e65772e747874" : source.path_hex,
      ...(kind === "edit" ? { expected_blob: source.blob } : {}),
      content: original.data.content,
      message: original.data.message,
      new_branch: original.data.new_branch,
    };
    const intent: TextIntent = {
      account,
      repo,
      kind: "text",
      method: kind === "create" ? "POST" : "PATCH",
      body,
      prepared: JSON.stringify(body),
      draft: checkpoint,
    };
    fileJournal.save(intent);
    expect(fileJournal.read(account)).toEqual(intent);
  },
);
