import { beforeEach, afterEach, expect, it, vi } from "vitest";
import type { GitImportJob } from "@/lib/api";
import {
  readImportIntent,
  readAbandonedImportIntent,
  archiveAbandonedImport,
  clearImportIntent,
  discardAbandonedImport,
  saveImportIntent,
  type ImportIntent,
} from "./recovery";
const intent: ImportIntent = {
  format: 1,
  account: "alice",
  kind: "git",
  body: {
    request_id: "01900000-0000-7000-8000-000000000012",
    source: "https://git.example/team/project.git",
    name: "project",
    owner: "alice",
    visibility: "private",
  },
};
let values: Map<string, string>;
beforeEach(() => {
  values = new Map();
  vi.stubGlobal("sessionStorage", {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => values.set(key, value),
  });
});
afterEach(() => vi.unstubAllGlobals());
it("recovers a non-secret original import and refuses a replacement request", () => {
  saveImportIntent("key", intent);
  expect(readImportIntent("key", "alice")).toEqual(intent);
  expect(() =>
    saveImportIntent("key", {
      ...intent,
      body: { ...intent.body, name: "replacement" },
    }),
  ).toThrow("original import");
  expect(readImportIntent("key", "alice")).toEqual(intent);
});
it.each([
  "",
  "{",
  JSON.stringify({ ...intent, format: 2 }),
  JSON.stringify({ ...intent, account: "bob" }),
  JSON.stringify({
    ...intent,
    body: { ...intent.body, token: "must-not-be-persisted" },
  }),
  JSON.stringify({
    ...intent,
    body: {
      ...intent.body,
      source: "https://user:secret@git.example/team/project.git",
    },
  }),
])(
  "retains malformed, other-account and credential-bearing submissions",
  (raw) => {
    values.set("key", raw);
    expect(() => saveImportIntent("key", intent)).toThrow();
    expect(values.get("key")).toBe(raw);
  },
);
it("fails before an import can escape when checkpoint storage is denied", () => {
  sessionStorage.setItem = () => {
    throw new DOMException("Denied", "SecurityError");
  };
  expect(() => saveImportIntent("key", intent)).toThrow("Denied");
  expect(readImportIntent("key", "alice")).toBeNull();
});

it("retains one abandoned original while a separate reviewed submission starts", () => {
  values.set(
    "key",
    JSON.stringify({ format: 2, current: null, abandoned: intent }),
  );
  expect(readImportIntent("key", "alice")).toBeNull();
  const next = {
    ...intent,
    body: {
      ...intent.body,
      request_id: "01900000-0000-7000-8000-000000000099",
    },
  };
  saveImportIntent("key", next);
  expect(readImportIntent("key", "alice")).toEqual(next);
  expect(JSON.parse(values.get("key")!).abandoned).toEqual(intent);
});

function abandonedJob(original: ImportIntent): GitImportJob {
  return {
    id: original.body.request_id,
    owner: "alice",
    name: original.body.name,
    source:
      original.kind === "git" ? original.body.source : "crab://team/project",
    visibility: "private",
    state: "abandoned",
    message: "Retired unpublished reservation",
    resumable: false,
    ...(original.kind === "fork"
      ? {
          fork_source: original.source.id,
          default_branch_only: original.body.default_branch_only,
        }
      : {}),
  };
}
it("only exact authoritative abandonment archives the current intent", () => {
  saveImportIntent("key", intent);
  const original = values.get("key");
  for (const job of [
    { ...abandonedJob(intent), state: "failed" as const },
    { ...abandonedJob(intent), resumable: true },
    { ...abandonedJob(intent), id: "01900000-0000-7000-8000-000000000099" },
    {
      ...abandonedJob(intent),
      source: "https://different.example/team/project.git",
    },
    { ...abandonedJob(intent), owner: "bob" },
  ]) {
    expect(() => archiveAbandonedImport("key", "alice", job)).toThrow();
    expect(values.get("key")).toBe(original);
  }
  expect(() =>
    archiveAbandonedImport(
      "key",
      "alice",
      abandonedJob(intent),
      "other-organization",
    ),
  ).toThrow();
  expect(values.get("key")).toBe(original);
  archiveAbandonedImport("key", "alice", abandonedJob(intent));
  expect(readImportIntent("key", "alice")).toBeNull();
  expect(readAbandonedImportIntent("key", "alice")).toEqual(intent);
});
it("late acknowledgement and a second retirement cannot erase the archived original", () => {
  saveImportIntent("key", intent);
  archiveAbandonedImport("key", "alice", abandonedJob(intent));
  const next: ImportIntent = {
    ...intent,
    body: {
      ...intent.body,
      request_id: "01900000-0000-7000-8000-000000000099",
    },
  };
  saveImportIntent("key", next);
  clearImportIntent("key", "alice", intent.body.request_id);
  expect(readImportIntent("key", "alice")).toEqual(next);
  expect(readAbandonedImportIntent("key", "alice")).toEqual(intent);
  expect(() =>
    archiveAbandonedImport("key", "alice", abandonedJob(next)),
  ).toThrow("discard");
  expect(() => discardAbandonedImport("key", "alice", next)).toThrow("changed");
  discardAbandonedImport("key", "alice", intent);
  expect(readImportIntent("key", "alice")).toEqual(next);
  archiveAbandonedImport("key", "alice", abandonedJob(next));
  expect(readAbandonedImportIntent("key", "alice")).toEqual(next);
});
it("storage denial during archive preserves the exact original current record", () => {
  saveImportIntent("key", intent);
  const original = values.get("key");
  sessionStorage.setItem = () => {
    throw new DOMException("Denied", "SecurityError");
  };
  expect(() =>
    archiveAbandonedImport("key", "alice", abandonedJob(intent)),
  ).toThrow("Denied");
  expect(values.get("key")).toBe(original);
  expect(readImportIntent("key", "alice")).toEqual(intent);
});
it("decodes the exact preview record without rewriting it before an explicit save", () => {
  const raw = JSON.stringify(intent);
  values.set("key", raw);
  expect(readImportIntent("key", "alice")).toEqual(intent);
  expect(values.get("key")).toBe(raw);
  saveImportIntent("key", intent);
  expect(JSON.parse(values.get("key")!).format).toBe(2);
  expect(readImportIntent("key", "alice")).toEqual(intent);
});
it("bounds encoded UTF-8 bytes and retains other-account archived evidence", () => {
  saveImportIntent("key", intent);
  const huge: ImportIntent = {
    ...intent,
    body: { ...intent.body, description: "é".repeat(150_000) },
  };
  clearImportIntent("key", "alice", intent.body.request_id);
  const cleared = values.get("key");
  expect(() => saveImportIntent("key", huge)).toThrow("bound");
  expect(values.get("key")).toBe(cleared);
  values.set(
    "key",
    JSON.stringify({
      format: 2,
      current: null,
      abandoned: { ...intent, account: "bob" },
    }),
  );
  const foreign = values.get("key");
  expect(() => saveImportIntent("key", intent)).toThrow();
  expect(values.get("key")).toBe(foreign);
});
it.each([
  "crabbuild/crab",
  "github.com:crabbuild/crab.git",
  "git@github.com:crabbuild/crab.git",
  "ssh://git@github.com/crabbuild/crab",
])(
  "matches server-normalized source identity without altering the original %s",
  (source) => {
    const original: ImportIntent = {
      ...intent,
      kind: "git",
      body: { ...intent.body, source },
    };
    saveImportIntent("key", original);
    archiveAbandonedImport("key", "alice", {
      ...abandonedJob(original),
      source: "https://github.com/crabbuild/crab.git",
    });
    expect(readAbandonedImportIntent("key", "alice")).toEqual(original);
  },
);
it("rejects a replacement fork source UUID even when the route and name match", () => {
  const original: ImportIntent = {
    format: 1,
    account: "alice",
    kind: "fork",
    source: { id: "original-upstream", owner: "team", name: "project" },
    body: {
      request_id: intent.body.request_id,
      destination: "personal",
      name: "project",
      default_branch_only: true,
    },
  };
  saveImportIntent("key", original);
  const raw = values.get("key");
  expect(() =>
    archiveAbandonedImport(
      "key",
      "alice",
      { ...abandonedJob(original), fork_source: "replacement-upstream" },
      undefined,
      original.source.id,
    ),
  ).toThrow();
  expect(values.get("key")).toBe(raw);
});
