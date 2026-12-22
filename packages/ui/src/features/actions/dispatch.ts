import { sha256 } from "@noble/hashes/sha2.js";
import { bytesToHex } from "@noble/hashes/utils.js";

export interface Submission {
  path: string;
  body: {
    submission_id: string;
    expected_commit: string;
    ref?: string;
    inputs: object;
  };
}

function object(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function uuid(value: unknown): value is string {
  return (
    typeof value === "string" &&
    /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/.test(value) &&
    value !== "00000000-0000-0000-0000-000000000000"
  );
}

export function fitsDispatchLimit(body: object) {
  return new TextEncoder().encode(JSON.stringify(body)).length <= 16 * 1024;
}

function valid(value: unknown): value is Submission {
  if (!object(value) || !object(value.body)) return false;
  const { path, body } = value;
  const bytes = new TextEncoder();
  return (
    typeof path === "string" &&
    /^\.github\/workflows\/[^/\\\0]*\.ya?ml$/.test(path) &&
    bytes.encode(path.slice(".github/workflows/".length)).length <= 255 &&
    Object.keys(body).length === (body.ref === undefined ? 3 : 4) &&
    (body.ref === undefined ||
      (typeof body.ref === "string" &&
        /^refs\/heads\/[^\s\0]+$/.test(body.ref))) &&
    uuid(body.submission_id) &&
    typeof body.expected_commit === "string" &&
    /^[0-9a-f]{40}$/.test(body.expected_commit) &&
    !/^0{40}$/.test(body.expected_commit) &&
    object(body.inputs) &&
    fitsDispatchLimit(body)
  );
}

export function dispatchJournal(account: string | null, repository: string) {
  const scope = JSON.stringify([account, repository]);
  const key = "crab.actions.submissions.v1:" + scope;
  // Each tab owns its body. Persist only opaque IDs under a hashed account
  // scope, one key per request so concurrent tabs cannot overwrite each other.
  const prefix =
    "crab.actions.receipt.v1:" +
    bytesToHex(sha256(new TextEncoder().encode(scope))) +
    ":";
  function receipts() {
    if (!account) throw new Error("Missing account");
    return Object.keys(localStorage)
      .filter((name) => name.startsWith(prefix))
      .map((name) => name.slice(prefix.length))
      .filter(uuid);
  }
  function forget(id: string) {
    localStorage.removeItem(prefix + id);
  }
  function read(): Submission[] {
    if (!account) throw new Error("Missing account");
    const raw = sessionStorage.getItem(key);
    if (raw === null) return [];
    const saved: unknown = JSON.parse(raw);
    if (
      !object(saved) ||
      saved.scope !== scope ||
      !Array.isArray(saved.entries) ||
      !saved.entries.every(valid) ||
      new Set(saved.entries.map((entry) => entry.path)).size !==
        saved.entries.length
    )
      throw new Error("Invalid workflow recovery record");
    return saved.entries;
  }

  // Other forms can finish in either order. Update only the exact request
  // that started this operation, preserving every other unresolved file.
  function change(
    submission: Submission,
    operation: "save" | "retry" | "remove",
  ) {
    const entries = read();
    const index = entries.findIndex((entry) => entry.path === submission.path);
    if (operation === "save") {
      if (index !== -1 || !valid(submission))
        throw new Error("Cannot save workflow request");
      entries.push(submission);
    } else {
      if (JSON.stringify(entries[index]) !== JSON.stringify(submission))
        throw new Error("Workflow request changed");
      if (operation === "remove") entries.splice(index, 1);
    }
    const id = submission.body.submission_id;
    if (operation === "remove") forget(id);
    else localStorage.setItem(prefix + id, "");
    if (operation === "retry") return entries;
    try {
      if (entries.length)
        sessionStorage.setItem(key, JSON.stringify({ scope, entries }));
      else sessionStorage.removeItem(key);
    } catch (error) {
      if (operation === "save") forget(id);
      throw error;
    }
    return entries;
  }
  return { read, change, receipts, forget };
}

export function recoveredRun(
  result: unknown,
  repository: string,
  submission: string,
) {
  if (
    object(result) &&
    result.submission_id === submission &&
    object(result.key) &&
    result.key.repository === repository &&
    result.key.attempt === 1 &&
    uuid(result.key.run)
  )
    return result.key.run;
}

export function confirmedRun(
  result: unknown,
  repository: string,
  submission: Submission,
) {
  if (!object(result) || !object(result.run)) return;
  const { key, event, path, commit } = result.run;
  if (
    object(key) &&
    key.repository === repository &&
    key.attempt === 1 &&
    uuid(key.run) &&
    event === submission.body.submission_id &&
    path === submission.path &&
    commit === submission.body.expected_commit &&
    (!submission.body.ref || result.run.reference === submission.body.ref)
  )
    return key.run;
}

// The expected attempt is also the revision guard. A response from an
// earlier request must never clear a newer submission after navigation.
export function retainedRerun(
  account: string | null,
  repository: string,
  run: string,
  attempt: number,
  scope: "all" | "failed" | { job: string } = "all",
) {
  if (!account || !uuid(run) || !Number.isSafeInteger(attempt) || attempt < 1)
    throw new Error("Invalid rerun scope");
  const key =
    "crab.actions.rerun.v1:" +
    JSON.stringify([account, repository, run, attempt]) +
    (typeof scope === "object"
      ? ":job:" + scope.job
      : scope === "failed"
        ? ":failed"
        : "");
  const submission = sessionStorage.getItem(key) ?? crypto.randomUUID();
  if (!uuid(submission)) throw new Error("Invalid rerun request");
  sessionStorage.setItem(key, submission);
  return {
    body: {
      submission_id: submission,
      expected_attempt: attempt,
      ...(typeof scope === "object"
        ? { job: scope.job }
        : scope === "failed"
          ? { failed_only: true }
          : {}),
    },
    confirm(result: unknown) {
      if (!object(result) || !object(result.run) || !object(result.run.key))
        throw new Error("Missing run");
      const next = result.run.key;
      if (
        next.repository !== repository ||
        next.run !== run ||
        next.attempt !== attempt + 1
      )
        throw new Error("Unexpected attempt");
      if (sessionStorage.getItem(key) === submission)
        sessionStorage.removeItem(key);
    },
  };
}
