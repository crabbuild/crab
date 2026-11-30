import { beforeEach, afterEach, expect, it, vi } from "vitest";
import {
  readImportIntent,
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
