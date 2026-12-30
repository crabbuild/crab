import { afterEach, beforeEach, expect, it, vi } from "vitest";
import {
  clearReleaseDraft,
  listReleaseDrafts,
  matchesReleaseReceipt,
  readReleaseDraft,
  releaseDraftKey,
  releaseJournal,
  saveReleaseDraft,
  readReleaseEditDraft,
  saveReleaseEditDraft,
  releaseEditDraftKey,
  isEditIntent,
  isAssetIntent,
  type ReleaseDraft,
  type ReleaseCreateIntent,
} from "./recovery-storage";
import type { Release } from "./api";
const account = JSON.stringify(["https://identity.example", "alice"]);
const repo = {
  id: "00000000-0000-4000-8000-000000000010",
  owner: "team",
  name: "project",
};
const data: ReleaseDraft = {
  tag: "v1",
  branch: "refs/heads/main",
  target_oid: "a".repeat(40),
  title: "Release",
  body: "Exact notes\n",
  prerelease: true,
  action: "publish",
};
let records: Map<string, string>;
beforeEach(() => {
  records = new Map();
  vi.stubGlobal("window", { dispatchEvent: vi.fn() });
  vi.stubGlobal("sessionStorage", {
    get length() {
      return records.size;
    },
    key: (index: number) => [...records.keys()][index] ?? null,
    getItem: (key: string) => records.get(key) ?? null,
    setItem: (key: string, value: string) => records.set(key, value),
    removeItem: (key: string) => records.delete(key),
  });
});
afterEach(() => vi.unstubAllGlobals());
function capture(draft = data): ReleaseCreateIntent {
  const checkpoint = saveReleaseDraft(account, repo, draft);
  const body = {
    request_id: "00000000-0000-4000-8000-000000000012",
    tag_name: draft.tag.trim(),
    target_oid: draft.target_oid!,
    title: draft.title,
    body: draft.body,
    prerelease: draft.prerelease,
    draft: draft.action === "draft",
  };
  return {
    account,
    repo,
    body,
    prepared: JSON.stringify(body),
    draft: checkpoint,
  };
}
it.each(["publish", "draft"] as const)(
  "retains exact %s input and refuses replacement before recovery",
  (action) => {
    const intent = capture({ ...data, action });
    releaseJournal.save(intent);
    expect(releaseJournal.read(account)).toMatchObject({
      prepared: intent.prepared,
    });
    expect(readReleaseDraft(account, repo.id)?.data.target_oid).toBe(
      data.target_oid,
    );
    expect(() =>
      releaseJournal.save({
        ...intent,
        body: { ...intent.body, target_oid: "b".repeat(40) },
      }),
    ).toThrow("needs recovery");
    expect(releaseJournal.read("another-account")).toBeNull();
    expect(
      readReleaseDraft(account, "00000000-0000-4000-8000-000000000099"),
    ).toBeNull();
  },
);
it("clears only the acknowledged draft and exact submission bytes", () => {
  const intent = capture();
  releaseJournal.save(intent);
  saveReleaseDraft(account, repo, { ...data, title: "Newer authored text" });
  expect(clearReleaseDraft(intent.draft)).toBe(false);
  releaseJournal.remove(intent);
  expect(readReleaseDraft(account, repo.id)?.data.title).toBe(
    "Newer authored text",
  );
  releaseJournal.save(intent);
  const key = `crab.releases.submission.v1:${account}`;
  records.set(key, `${records.get(key)}\n`);
  expect(() => releaseJournal.remove(intent)).toThrow("changed");
  expect(releaseJournal.read(account)).toMatchObject({
    body: { request_id: intent.body.request_id },
  });
});
it("keeps malformed and future drafts exportable without hiding valid siblings", () => {
  saveReleaseDraft(account, repo, data);
  const invalidKey = releaseDraftKey(
    account,
    "00000000-0000-4000-8000-000000000099",
  );
  const raw = JSON.stringify({ format: 99, private: "retained text" });
  records.set(invalidKey, raw);
  expect(
    listReleaseDrafts(account).map((entry) => entry.record?.data.title),
  ).toEqual(["Release", undefined]);
  expect(listReleaseDrafts(account)[1].content).toBe(raw);
  expect(listReleaseDrafts("another-account")).toEqual([]);
  expect(() =>
    saveReleaseDraft(
      account,
      { ...repo, id: "00000000-0000-4000-8000-000000000099" },
      data,
    ),
  ).toThrow();
  expect(records.get(invalidKey)).toBe(raw);
});
it.each(["prepared", "body", "draft", "future", "secret"])(
  "retains an invalid %s submission rather than rebuilding it",
  (change) => {
    const intent = capture();
    const invalid =
      change === "prepared"
        ? { ...intent, prepared: `${intent.prepared} ` }
        : change === "body"
          ? { ...intent, body: { ...intent.body, target_oid: "b".repeat(40) } }
          : change === "draft"
            ? { ...intent, draft: { ...intent.draft, key: "other-account" } }
            : change === "secret"
              ? { ...intent, csrf: "must-not-be-replayed" }
              : intent;
    const raw = JSON.stringify({
      format: change === "future" ? 2 : 1,
      intent: invalid,
    });
    const key = `crab.releases.submission.v1:${account}`;
    records.set(key, raw);
    expect(() => releaseJournal.read(account)).toThrow();
    expect(() => releaseJournal.save(intent)).toThrow();
    expect(releaseJournal.raw(account)).toBe(raw);
    releaseJournal.discardRaw(account, raw);
    expect(records.has(key)).toBe(false);
  },
);
it("accepts the immutable creation receipt when current release metadata changed", () => {
  const intent = capture();
  const result: Release = {
    number: 7,
    tag_name: "v1",
    target_oid: data.target_oid!,
    tag_oid: "c".repeat(40),
    title: "Edited later",
    body: "New notes",
    prerelease: false,
    draft: false,
    version: 9,
    author: "Renamed author",
    created_at: 1,
    immutable: false,
    locked_at_ms: null,
    published_at: 2,
    updated_at: 3,
    assets: [],
  };
  expect(matchesReleaseReceipt(result, intent)).toBe(true);
  expect(
    matchesReleaseReceipt({ ...result, target_oid: "b".repeat(40) }, intent),
  ).toBe(false);
  expect(matchesReleaseReceipt({ ...result, tag_name: "v2" }, intent)).toBe(
    false,
  );
});

it("retains exact asset UUIDs, byte declarations and versions without binary or mutable receipt state", () => {
  const intent = {
    kind: "assets" as const,
    account,
    repo,
    release: 2,
    files: [
      {
        request_id: "00000000-0000-4000-8000-000000000022",
        version: 4,
        name: "archive.bin",
        content_type: "application/octet-stream",
        size: 5,
        sha256: "a".repeat(64),
      },
    ],
  };
  releaseJournal.save(intent);
  expect(releaseJournal.read(account)).toEqual(intent);
  expect(() =>
    releaseJournal.save({
      ...intent,
      files: [{ ...intent.files[0], sha256: "b".repeat(64) }],
    }),
  ).toThrow("needs recovery");
  const raw = releaseJournal.raw(account)!;
  expect(raw).not.toMatch(/csrf|base64|blob:|grant|lastModified/);
  records.set(
    `crab.releases.submission.v1:${account}`,
    raw.replace('"size":5', '"size":5,"secret":"forbidden"'),
  );
  expect(() => releaseJournal.read(account)).toThrow("retained for export");
  expect(releaseJournal.raw(account)).toContain("forbidden");
});

it("keeps edit drafts separate from creation and refuses implicit version rebasing", () => {
  saveReleaseDraft(account, repo, data);
  const proposal = {
    version: 4,
    title: "Edited",
    body: "Exact original\n",
    prerelease: false,
    draft: true,
  };
  const record = {
    format: 1 as const,
    kind: "edit" as const,
    account,
    repo,
    release: 7,
    tag: "v1",
    data: proposal,
  };
  const checkpoint = saveReleaseEditDraft(record, null);
  expect(readReleaseDraft(account, repo.id)?.data).toEqual(data);
  expect(readReleaseEditDraft(account, repo.id, 7)?.data).toEqual(proposal);
  expect(() =>
    saveReleaseEditDraft(
      { ...record, data: { ...proposal, version: 5 } },
      checkpoint.content,
    ),
  ).toThrow("original release version");
  const intent = {
    kind: "edit" as const,
    account,
    repo,
    release: 7,
    tag: "v1",
    body: proposal,
    prepared: JSON.stringify(proposal),
    draft: checkpoint,
  };
  releaseJournal.save(intent);
  const saved = releaseJournal.read(account)!;
  expect(isEditIntent(saved)).toBe(true);
  expect(isAssetIntent(saved)).toBe(false);
  expect(saved).toEqual(intent);
  saveReleaseEditDraft(
    { ...record, data: { ...proposal, title: "Newer local text" } },
    checkpoint.content,
  );
  expect(clearReleaseDraft(checkpoint)).toBe(false);
  releaseJournal.remove(intent);
  expect(readReleaseEditDraft(account, repo.id, 7)?.data.title).toBe(
    "Newer local text",
  );
});
it("retains unreadable edit drafts exportably and never overwrites them", () => {
  const key = releaseEditDraftKey(account, repo.id, 7);
  records.set(key, '{"format":99,"body":"retained"}');
  expect(() =>
    saveReleaseEditDraft(
      {
        format: 1,
        kind: "edit",
        account,
        repo,
        release: 7,
        tag: "v1",
        data: {
          version: 1,
          title: "new",
          body: "",
          prerelease: false,
          draft: false,
        },
      },
      records.get(key)!,
    ),
  ).toThrow();
  expect(listReleaseDrafts(account)).toEqual([
    { key, content: records.get(key), record: undefined },
  ]);
});

it("rejects a newer same-version raw draft before replacing any bytes", () => {
  const record = {
    format: 1 as const,
    kind: "edit" as const,
    account,
    repo,
    release: 7,
    tag: "v1",
    data: {
      version: 1,
      title: "Original",
      body: "",
      prerelease: false,
      draft: false,
    },
  };
  const first = saveReleaseEditDraft(record, null);
  const newer = saveReleaseEditDraft(
    { ...record, data: { ...record.data, title: "Other editor" } },
    first.content,
  );
  expect(() =>
    saveReleaseEditDraft(
      { ...record, data: { ...record.data, title: "Stale editor" } },
      first.content,
    ),
  ).toThrow("another editor");
  expect(records.get(first.key)).toBe(newer.content);
});
