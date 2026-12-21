export interface Submission {
  path: string;
  body: {
    submission_id: string;
    expected_commit: string;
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
    Object.keys(body).length === 3 &&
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
      if (operation === "retry") return entries;
      entries.splice(index, 1);
    }
    if (entries.length)
      sessionStorage.setItem(key, JSON.stringify({ scope, entries }));
    else sessionStorage.removeItem(key);
    return entries;
  }
  return { read, change };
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
    commit === submission.body.expected_commit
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
) {
  if (!account || !uuid(run) || !Number.isSafeInteger(attempt) || attempt < 1)
    throw new Error("Invalid rerun scope");
  const key =
    "crab.actions.rerun.v1:" +
    JSON.stringify([account, repository, run, attempt]);
  const submission = sessionStorage.getItem(key) ?? crypto.randomUUID();
  if (!uuid(submission)) throw new Error("Invalid rerun request");
  sessionStorage.setItem(key, submission);
  return {
    body: { submission_id: submission, expected_attempt: attempt },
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
