import { afterEach, beforeEach, expect, it, vi } from "vitest";
import {
  confirmedRun,
  dispatchJournal,
  recoveredRun,
  retainedRerun,
} from "./dispatch";

const request = {
  path: ".github/workflows/build.yml",
  body: {
    submission_id: "00000000-0000-4000-8000-000000000010",
    expected_commit: "a".repeat(40),
    inputs: { lint: true },
  },
};
const journal = dispatchJournal("alice", "project");
let records: Map<string, string>;
beforeEach(() => {
  records = new Map();
  const persistent: Record<string, string> = {};
  vi.stubGlobal(
    "localStorage",
    Object.assign(persistent, {
      setItem: (key: string, value: string) => {
        persistent[key] = value;
      },
      removeItem: (key: string) => {
        delete persistent[key];
      },
    }),
  );
  vi.stubGlobal("sessionStorage", {
    getItem: (key: string) => records.get(key) ?? null,
    setItem: (key: string, value: string) => records.set(key, value),
    removeItem: (key: string) => records.delete(key),
  });
});
afterEach(() => vi.unstubAllGlobals());

it("pins a recovered dispatch to the selected branch and commit", () => {
  const selected = {
    ...request,
    body: { ...request.body, ref: "refs/heads/release/next" },
  };
  journal.change(selected, "save");
  expect(journal.read()).toEqual([selected]);
  const key = { repository: "project", run: crypto.randomUUID(), attempt: 1 };
  const run = {
    key,
    path: selected.path,
    commit: selected.body.expected_commit,
    event: selected.body.submission_id,
    reference: "refs/heads/main",
  };
  expect(confirmedRun({ run }, "project", selected)).toBeUndefined();
  expect(
    confirmedRun(
      { run: { ...run, reference: selected.body.ref } },
      "project",
      selected,
    ),
  ).toBe(key.run);
  journal.change(selected, "remove");
  expect(() =>
    journal.change(
      { ...request, body: { ...request.body, ref: "refs/tags/v1" } },
      "save",
    ),
  ).toThrow();
});

it("recovers only the exact workflow request for this account and repository", () => {
  const other = {
    path: ".github/workflows/check.yaml",
    body: {
      ...request.body,
      submission_id: "00000000-0000-4000-8000-000000000011",
    },
  };
  journal.change(request, "save");
  journal.change(other, "save");
  expect(dispatchJournal("bob", "project").read()).toEqual([]);
  expect(dispatchJournal("alice", "other").read()).toEqual([]);
  const changed = {
    ...request,
    body: { ...request.body, inputs: { lint: false } },
  };
  for (const operation of ["save", "retry", "remove"] as const) {
    expect(() => journal.change(changed, operation)).toThrow();
  }
  journal.change(other, "remove");
  expect(journal.change(request, "retry")).toEqual([request]);
  journal.change(request, "remove");
  expect(records.size).toBe(0);
  expect(() => journal.change(request, "retry")).toThrow();
});

it("retains only scoped IDs when two tabs lose their workflow bodies", () => {
  journal.change(request, "save");
  records.clear();
  const id = crypto.randomUUID();
  journal.change(
    { ...request, body: { ...request.body, submission_id: id } },
    "save",
  );
  records.clear();
  expect(dispatchJournal("bob", "project").receipts()).toEqual([]);
  expect(dispatchJournal("alice", "other").receipts()).toEqual([]);
  expect(journal.receipts()).toEqual([request.body.submission_id, id]);
  expect(JSON.stringify(localStorage)).not.toMatch(
    /alice|project|build.yml|lint|aaaaaaa/,
  );
  journal.forget(request.body.submission_id);
  expect(journal.receipts()).toEqual([id]);
});

it("keeps the tab editable if persistent storage is unavailable", () => {
  vi.stubGlobal("localStorage", {
    setItem() {
      throw new Error("Storage unavailable");
    },
  });
  expect(() => journal.change(request, "save")).toThrow("Storage unavailable");
  expect(journal.read()).toEqual([]);
});

it.each([
  { ...request, path: ".github/workflows/sub/build.yml" },
  { ...request, path: ".github/workflows/" + "é".repeat(126) + ".yml" },
  { ...request, body: { ...request.body, ref: "other" } },
  { ...request, body: { ...request.body, inputs: [] } },
  { ...request, body: { ...request.body, inputs: { name: "é".repeat(8192) } } },
  { ...request, body: { ...request.body, expected_commit: "main" } },
  { ...request, body: { ...request.body, submission_id: "" } },
])(
  "retains invalid saved records without sending or replacing them (%#)",
  (bad) => {
    journal.change(request, "save");
    const [key] = records.keys();
    const raw = JSON.stringify({
      scope: JSON.stringify(["alice", "project"]),
      entries: [bad],
    });
    records.set(key, raw);
    expect(() => journal.read()).toThrow();
    expect(() => journal.change(request, "save")).toThrow();
    expect(records.get(key)).toBe(raw);
  },
);

it("rejects a receipt for a different repository, run format, submission, file or revision", () => {
  const key = {
    repository: "project",
    attempt: 1,
    run: "01941d40-a8b2-74ee-b639-8d0671d97033",
  };
  const run = {
    key,
    event: request.body.submission_id,
    path: request.path,
    commit: request.body.expected_commit,
  };
  const receipt = { key, submission_id: request.body.submission_id };
  expect(recoveredRun(receipt, "project", request.body.submission_id)).toBe(
    key.run,
  );
  expect(recoveredRun(receipt, "project", key.run)).toBeUndefined();
  expect(
    recoveredRun(receipt, "other", request.body.submission_id),
  ).toBeUndefined();
  expect(
    recoveredRun(
      { ...receipt, key: { ...key, attempt: 2 } },
      "project",
      request.body.submission_id,
    ),
  ).toBeUndefined();
  expect(confirmedRun({ run }, "project", request)).toBe(key.run);
  for (const change of [
    { key: { ...key, repository: "other" } },
    { key: { ...key, run: "wrong" } },
    { key: { ...key, attempt: 2 } },
    { event: key.run },
    { path: "other.yml" },
    { commit: "b".repeat(40) },
  ]) {
    expect(
      confirmedRun({ run: { ...run, ...change } }, "project", request),
    ).toBeUndefined();
  }
});

it("scopes uncertain reruns to the account, repository, run and expected attempt", () => {
  const run = request.body.submission_id;
  const begin = () => retainedRerun("alice", "project", run, 1);
  const saved = begin();
  for (const other of [
    retainedRerun("bob", "project", run, 1),
    retainedRerun("alice", "other", run, 1),
    retainedRerun("alice", "project", crypto.randomUUID(), 1),
    retainedRerun("alice", "project", run, 2),
    retainedRerun("alice", "project", run, 1, "failed"),
    retainedRerun("alice", "project", run, 1, { job: "test[0]" }),
  ])
    expect(other.body.submission_id).not.toBe(saved.body.submission_id);
  const confirm = (attempt: number) =>
    saved.confirm({ run: { key: { repository: "project", run, attempt } } });
  expect(() => confirm(1)).toThrow();
  expect(begin().body).toEqual(saved.body);
  confirm(2);
  const next = begin();
  expect(next.body).not.toEqual(saved.body);
  confirm(2);
  expect(begin().body).toEqual(next.body);
});

it("reuses only the submission for the requested matrix leg", () => {
  const begin = (job: string) =>
    retainedRerun("alice", "project", request.body.submission_id, 1, { job })
      .body;
  const first = begin("test[0]");
  expect(begin("test[0]")).toEqual(first);
  expect(begin("test[1]").submission_id).not.toBe(first.submission_id);
});
