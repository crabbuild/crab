import {
  type GitImportInput,
  type GitImportJob,
  type Repository,
  type RepositoryForkInput,
} from "@/lib/api";
import { parseGitRepository } from "./source";

export type ImportIntent = {
  format: 1;
  account: string;
  organization?: string;
} & (
  | { kind: "git"; body: Omit<GitImportInput, "token"> }
  | {
      kind: "fork";
      source: Pick<Repository, "id" | "owner" | "name">;
      body: RepositoryForkInput;
    }
);
type RecoveryRecord = {
  format: 2;
  current: ImportIntent | null;
  abandoned: ImportIntent | null;
};
const MAX_RECOVERY_BYTES = 288 * 1024;
const unreadable =
  "The saved import submission could not be read. Its recovery record has been retained; export it before starting another import.";
function object(value: unknown): value is { [key: string]: unknown } {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}
function keys(value: { [key: string]: unknown }, allowed: string[]) {
  return Object.keys(value).every((key) => allowed.includes(key));
}
function intent(
  value: unknown,
  account: string,
  sourceId?: string,
): ImportIntent {
  if (
    !object(value) ||
    value.format !== 1 ||
    value.account !== account ||
    !keys(value, [
      "format",
      "account",
      "organization",
      "kind",
      "body",
      "source",
    ]) ||
    (value.organization !== undefined &&
      typeof value.organization !== "string") ||
    !object(value.body) ||
    typeof value.body.request_id !== "string" ||
    !/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(
      value.body.request_id,
    ) ||
    typeof value.body.name !== "string" ||
    (value.body.description !== undefined &&
      typeof value.body.description !== "string") ||
    (value.kind === "git"
      ? sourceId !== undefined ||
        "source" in value ||
        !keys(value.body, [
          "request_id",
          "source",
          "owner",
          "name",
          "description",
          "visibility",
          "properties",
          "mirror",
          "include_issues_and_pulls",
        ]) ||
        typeof value.body.source !== "string" ||
        !parseGitRepository(value.body.source) ||
        (value.body.owner !== undefined &&
          typeof value.body.owner !== "string") ||
        (value.body.include_issues_and_pulls !== undefined &&
          typeof value.body.include_issues_and_pulls !== "boolean") ||
        (value.body.mirror !== undefined &&
          typeof value.body.mirror !== "boolean") ||
        !["public", "private"].includes(String(value.body.visibility))
      : value.kind !== "fork" ||
        !keys(value.body, [
          "request_id",
          "destination",
          "organization",
          "name",
          "description",
          "default_branch_only",
          "properties",
        ]) ||
        !object(value.source) ||
        !keys(value.source, ["id", "owner", "name"]) ||
        value.source.id !== sourceId ||
        typeof value.source.owner !== "string" ||
        typeof value.source.name !== "string" ||
        !["personal", "organization"].includes(
          String(value.body.destination),
        ) ||
        typeof value.body.default_branch_only !== "boolean")
  )
    throw new Error(unreadable);
  return value as ImportIntent;
}
function read(key: string, account: string, sourceId?: string): RecoveryRecord {
  const raw = sessionStorage.getItem(key);
  if (raw === null) return { format: 2, current: null, abandoned: null };
  if (
    raw.length > MAX_RECOVERY_BYTES ||
    new TextEncoder().encode(raw).length > MAX_RECOVERY_BYTES
  )
    throw new Error(unreadable);
  const value: unknown = JSON.parse(raw);
  // Existing preview request records are retained user data. Decode that exact
  // format read-only; an explicit save/archive wraps it without changing its body.
  if (object(value) && value.format === 1)
    return {
      format: 2,
      current: intent(value, account, sourceId),
      abandoned: null,
    };
  if (
    !object(value) ||
    value.format !== 2 ||
    !keys(value, ["format", "current", "abandoned"]) ||
    !("current" in value) ||
    !("abandoned" in value)
  )
    throw new Error(unreadable);
  const current =
    value.current === null ? null : intent(value.current, account, sourceId);
  const abandoned =
    value.abandoned === null
      ? null
      : intent(value.abandoned, account, sourceId);
  if (
    current &&
    abandoned &&
    current.body.request_id === abandoned.body.request_id
  )
    throw new Error(unreadable);
  return { format: 2, current, abandoned };
}
function write(key: string, record: RecoveryRecord) {
  const raw = JSON.stringify(record);
  if (
    raw.length > MAX_RECOVERY_BYTES ||
    new TextEncoder().encode(raw).length > MAX_RECOVERY_BYTES
  )
    throw new Error(
      "The import recovery record exceeds its local storage bound. Export or discard the retained abandoned copy first.",
    );
  sessionStorage.setItem(key, raw);
}
export function readImportIntent(
  key: string,
  account: string,
  sourceId?: string,
): ImportIntent | null {
  return read(key, account, sourceId).current;
}
export function readAbandonedImportIntent(
  key: string,
  account: string,
  sourceId?: string,
): ImportIntent | null {
  return read(key, account, sourceId).abandoned;
}
export function saveImportIntent(key: string, next: ImportIntent) {
  const sourceId = next.kind === "fork" ? next.source.id : undefined;
  const valid = intent(next, next.account, sourceId);
  const record = read(key, next.account, sourceId);
  if (
    record.current &&
    JSON.stringify(record.current) !== JSON.stringify(valid)
  )
    throw new Error(
      "The original import submission still needs recovery. Retry it before starting another import.",
    );
  if (record.abandoned?.body.request_id === valid.body.request_id)
    throw new Error(
      "A new import must use a distinct request ID; the abandoned original is retained.",
    );
  write(key, { ...record, current: valid });
}
export function clearImportIntent(
  key: string,
  account: string,
  requestId: string,
  sourceId?: string,
) {
  const record = read(key, account, sourceId);
  if (record.current?.body.request_id !== requestId) return;
  write(key, { ...record, current: null });
}

function sameGitSource(original: string, canonical: string): boolean {
  if (!parseGitRepository(original)) return false;
  let value = original.trim();
  if (value.startsWith("git@github.com:"))
    value = "https://github.com/" + value.slice(15);
  else if (value.startsWith("github.com:"))
    value = "https://github.com/" + value.slice(11);
  else if (!value.includes("://")) value = "https://github.com/" + value;
  try {
    const source = new URL(value);
    if (source.protocol === "ssh:") {
      if (source.hostname !== "github.com" || source.port) return false;
    }
    const path =
      source.pathname.replace(/^\/+|\/+$/g, "").replace(/\.git$/, "") + ".git";
    return (
      `${source.protocol === "ssh:" ? "https:" : source.protocol}//${source.host}/${path}` ===
      canonical
    );
  } catch {
    return false;
  }
}

export function archiveAbandonedImport(
  key: string,
  account: string,
  job: GitImportJob,
  organization?: string,
  sourceId?: string,
): ImportIntent {
  const record = read(key, account, sourceId);
  const original = record.current ?? record.abandoned;
  if (
    job.state !== "abandoned" ||
    job.resumable ||
    !original ||
    original.body.request_id !== job.id ||
    original.organization !== organization ||
    original.body.name !== job.name ||
    (original.kind === "fork"
      ? original.source.id !== job.fork_source ||
        original.source.id !== sourceId ||
        original.body.default_branch_only !== (job.default_branch_only ?? false)
      : job.fork_source !== undefined ||
        (organization === undefined
          ? original.body.owner !== job.owner
          : original.body.owner !== undefined) ||
        original.body.visibility !== job.visibility ||
        (original.body.include_issues_and_pulls ?? false) !== !!job.github ||
        (original.body.mirror ?? false) !== (job.mirror ?? false) ||
        !sameGitSource(original.body.source, job.source))
  )
    throw new Error(
      "The original import still needs its exact abandoned status. Its recovery record has been retained.",
    );
  if (record.abandoned && record.abandoned.body.request_id !== job.id)
    throw new Error(
      "Export or explicitly discard the retained abandoned local copy before starting another import.",
    );
  write(key, { format: 2, current: null, abandoned: original });
  return original;
}
export function discardAbandonedImport(
  key: string,
  account: string,
  displayed: ImportIntent,
  sourceId?: string,
) {
  const record = read(key, account, sourceId);
  if (JSON.stringify(record.abandoned) !== JSON.stringify(displayed))
    throw new Error(
      "The retained abandoned copy changed. Reload before discarding its local evidence.",
    );
  write(key, { ...record, abandoned: null });
}
