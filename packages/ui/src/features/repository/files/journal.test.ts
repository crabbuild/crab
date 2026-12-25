import { beforeEach, afterEach, expect, it, vi } from "vitest";
import {
  fileJournal,
  matchesFileResult,
  type TextIntent,
  type UploadIntent,
} from "./journal";
const account = JSON.stringify(["https://identity.example", "alice"]);
const repo = {
  id: "00000000-0000-4000-8000-000000000010",
  owner: "team",
  name: "private",
};
const body = {
  request_id: "00000000-0000-4000-8000-000000000011",
  branch: "refs/heads/main",
  expected_head: "a".repeat(40),
  path_hex: "4e45572e6d64",
  content: "Retained exact text\n",
  message: "Create file",
};
const intent: TextIntent = {
  account,
  repo,
  kind: "text",
  method: "POST",
  body,
  prepared: JSON.stringify(body),
};
const key = `crab.files.submission.v1:${account}`;
let records: Map<string, string>;
beforeEach(() => {
  records = new Map();
  vi.stubGlobal("sessionStorage", {
    getItem: (k: string) => records.get(k) ?? null,
    setItem: (k: string, v: string) => records.set(k, v),
    removeItem: (k: string) => records.delete(k),
  });
});
afterEach(() => vi.unstubAllGlobals());
it("retains exact original body and blocks a replacement across reload", () => {
  fileJournal.save(intent);
  expect(fileJournal.read(account)).toEqual(intent);
  expect(fileJournal.read("other-account")).toBeNull();
  expect(() =>
    fileJournal.save({
      ...intent,
      body: { ...body, expected_head: "b".repeat(40) },
    }),
  ).toThrow("needs recovery");
  expect(fileJournal.read(account)?.kind).toBe("text");
});
it("does not clear newer or byte-changed recovery records", () => {
  fileJournal.save(intent);
  records.set(key, `${records.get(key)}\n`);
  expect(() => fileJournal.remove(intent)).toThrow("changed");
  expect(fileJournal.raw(account)).toMatch(/\n$/);
});
it("keeps malformed and future records exportable", () => {
  for (const raw of [
    "not json",
    JSON.stringify({ format: 2, intent }),
    JSON.stringify({ format: 1, intent: { ...intent, prepared: "{}" } }),
  ]) {
    records.set(key, raw);
    expect(() => fileJournal.read(account)).toThrow();
    expect(fileJournal.raw(account)).toBe(raw);
  }
});
it("persists an upload identity manifest without binary data or encoded request", () => {
  const { path_hex, content, ...metadata } = body;
  const upload: UploadIntent = {
    account,
    repo,
    kind: "upload",
    body: metadata,
    files: [{ name: "NEW.md", path_hex, size: 20, sha256: "b".repeat(64) }],
    wire_sha256: "c".repeat(64),
  };
  fileJournal.save(upload);
  expect(fileJournal.read(account)).toEqual(upload);
  expect(fileJournal.raw(account)).not.toContain(content);
  expect(fileJournal.raw(account)).not.toContain("content_base64");
  records.set(
    key,
    JSON.stringify({
      format: 1,
      intent: { ...upload, files: [...upload.files, ...upload.files] },
    }),
  );
  expect(() => fileJournal.read(account)).toThrow();
});
it("accepts only a receipt for the original UUID, repository, branch and paths", () => {
  const result = {
    request_id: body.request_id,
    repository_id: repo.id,
    branch: body.branch,
    commit: "b".repeat(40),
    path_hex: body.path_hex.toLowerCase(),
  };
  expect(matchesFileResult(result, intent)).toBe(true);
  for (const changed of [
    { request_id: repo.id },
    { repository_id: body.request_id },
    { branch: "refs/heads/other" },
    { path_hex: "ff" },
    { commit: "0".repeat(40) },
  ])
    expect(matchesFileResult({ ...result, ...changed }, intent)).toBe(false);
});

it("recovers a first commit only for direct creation on an absent head", () => {
  const initial = { ...body, expected_head: "0".repeat(40) };
  const create = {
    ...intent,
    body: initial,
    prepared: JSON.stringify(initial),
  };
  fileJournal.save(create);
  expect(fileJournal.read(account)).toEqual(create);
  const proposed = { ...initial, new_branch: "other" };
  const edit = { ...initial, expected_blob: "a".repeat(40) };
  for (const invalid of [
    { ...create, body: proposed, prepared: JSON.stringify(proposed) },
    { ...create, method: "PATCH", body: edit, prepared: JSON.stringify(edit) },
  ]) {
    records.set(key, JSON.stringify({ format: 1, intent: invalid }));
    expect(() => fileJournal.read(account)).toThrow();
  }
});
