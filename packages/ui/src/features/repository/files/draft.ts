import type { FileRepository } from "./journal";

// Git uses a null old object ID to require that the destination ref is absent.
export const UNBORN_HEAD = "0".repeat(40);

export interface FileDraftSource {
  kind: "create" | "edit";
  branch: string;
  head: string;
  path_hex: string;
  blob?: string;
}
export interface FileDraftData {
  name: string;
  content: string;
  message: string;
  mode: "direct" | "pull";
  new_branch: string;
}
export interface FileDraft {
  format: 1;
  account: string;
  repo: FileRepository;
  source: FileDraftSource;
  data: FileDraftData;
}
export interface FileDraftCheckpoint {
  key: string;
  content: string;
}
export class FileDraftError extends Error {}

export const fileDraftEvent = "crab-file-drafts-changed";
const prefix = (account: string) =>
  `crab.files.draft.v1:${encodeURIComponent(account)}:`;
export const fileDraftKey = (
  account: string,
  repository: string,
  source: FileDraftSource,
) =>
  `${prefix(account)}${encodeURIComponent(JSON.stringify([repository, source.kind, source.branch, source.head, source.path_hex, source.blob ?? null]))}`;
const object = (v: unknown): v is Record<string, unknown> =>
  !!v && typeof v === "object" && !Array.isArray(v);
const keys = (v: Record<string, unknown>, allowed: string[]) =>
  Object.keys(v).every((k) => allowed.includes(k));
const uuid = (v: unknown): v is string =>
  typeof v === "string" &&
  /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(v) &&
  !/^0{8}-0{4}-0{4}-0{4}-0{12}$/.test(v);
const oid = (v: unknown): v is string =>
  typeof v === "string" && /^[0-9a-f]{40}$/.test(v) && !/^0{40}$/.test(v);
export function parseFileDraft(
  checkpoint: FileDraftCheckpoint,
  account: string,
): FileDraft {
  const v: unknown = JSON.parse(checkpoint.content);
  if (
    !object(v) ||
    !keys(v, ["format", "account", "repo", "source", "data"]) ||
    v.format !== 1 ||
    v.account !== account ||
    !object(v.repo) ||
    !keys(v.repo, ["id", "owner", "name"]) ||
    !uuid(v.repo.id) ||
    typeof v.repo.owner !== "string" ||
    !v.repo.owner ||
    typeof v.repo.name !== "string" ||
    !v.repo.name ||
    !object(v.source) ||
    !keys(v.source, ["kind", "branch", "head", "path_hex", "blob"]) ||
    !["create", "edit"].includes(String(v.source.kind)) ||
    typeof v.source.branch !== "string" ||
    !v.source.branch.startsWith("refs/heads/") ||
    v.source.branch.length > 4096 ||
    (!oid(v.source.head) &&
      !(v.source.kind === "create" && v.source.head === UNBORN_HEAD)) ||
    typeof v.source.path_hex !== "string" ||
    !/^(?:[0-9a-f]{2}){0,1024}$/i.test(v.source.path_hex) ||
    (v.source.kind === "edit"
      ? !v.source.path_hex || !oid(v.source.blob)
      : v.source.blob !== undefined) ||
    !object(v.data) ||
    !keys(v.data, ["name", "content", "message", "mode", "new_branch"]) ||
    typeof v.data.name !== "string" ||
    typeof v.data.content !== "string" ||
    typeof v.data.message !== "string" ||
    !["direct", "pull"].includes(String(v.data.mode)) ||
    (v.source.head === UNBORN_HEAD && v.data.mode !== "direct") ||
    typeof v.data.new_branch !== "string"
  )
    throw new FileDraftError(
      "The saved file draft cannot be read. Export its exact record before discarding it.",
    );
  if (v.data.name.length > 1024)
    throw new FileDraftError(
      "File names must be at most 1024 characters before saving the draft.",
    );
  if (new TextEncoder().encode(v.data.content).length > 900 * 1024)
    throw new FileDraftError(
      "File content must be 900 KiB or smaller before saving the draft.",
    );
  if (Array.from(v.data.message.trim()).length > 256)
    throw new FileDraftError(
      "Commit messages must be at most 256 characters before saving the draft.",
    );
  if (v.data.new_branch.length > 4096)
    throw new FileDraftError(
      "The proposed branch name must be at most 4096 characters before saving the draft.",
    );
  const record = v as unknown as FileDraft;
  if (checkpoint.key !== fileDraftKey(account, record.repo.id, record.source))
    throw new FileDraftError(
      "The saved file draft belongs to another source. Its exact record is retained.",
    );
  return record;
}
export function readFileDraft(
  account: string,
  repo: string,
  source: FileDraftSource,
) {
  const key = fileDraftKey(account, repo, source);
  const content = sessionStorage.getItem(key);
  if (content === null) return null;
  const checkpoint = { key, content };
  return { record: parseFileDraft(checkpoint, account), checkpoint };
}
export function saveFileDraft(
  record: FileDraft,
  previous: string | null,
  owner?: object,
) {
  const checkpoint = {
    key: fileDraftKey(record.account, record.repo.id, record.source),
    content: JSON.stringify(record),
  };
  parseFileDraft(checkpoint, record.account);
  // A mounted editor owns exactly the raw version it restored or last saved.
  // Never overwrite another editor, an unreadable original, or a newer draft.
  if (sessionStorage.getItem(checkpoint.key) !== previous)
    throw new FileDraftError(
      "The saved file draft changed. Export or discard its original copy before replacing it.",
    );
  sessionStorage.setItem(checkpoint.key, checkpoint.content);
  window.dispatchEvent(
    new CustomEvent(fileDraftEvent, { detail: { ...checkpoint, owner } }),
  );
  return checkpoint;
}
export function clearFileDraft(checkpoint: FileDraftCheckpoint) {
  if (sessionStorage.getItem(checkpoint.key) !== checkpoint.content)
    return false;
  sessionStorage.removeItem(checkpoint.key);
  window.dispatchEvent(
    new CustomEvent(fileDraftEvent, {
      detail: { ...checkpoint, removed: true },
    }),
  );
  return true;
}
export function listFileDrafts(account: string) {
  return Array.from({ length: sessionStorage.length }, (_, i) =>
    sessionStorage.key(i),
  )
    .filter(
      (key): key is string => key !== null && key.startsWith(prefix(account)),
    )
    .flatMap((key) => {
      const content = sessionStorage.getItem(key);
      if (content === null) return [];
      const checkpoint = { key, content };
      let record: FileDraft | undefined;
      try {
        record = parseFileDraft(checkpoint, account);
      } catch {
        /* Retain malformed siblings for explicit export/discard. */
      }
      return [{ ...checkpoint, record }];
    });
}
