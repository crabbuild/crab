import type { Repository } from "@/lib/api";
import { submissionJournal } from "@/lib/submission-journal";
import type { Release, ReleaseCreate } from "./api";

export type ReleaseRepository = Pick<Repository, "id" | "owner" | "name">;
export interface ReleaseDraft {
  tag: string;
  branch: string;
  target_oid: string | null;
  title: string;
  body: string;
  prerelease: boolean;
  action: "draft" | "publish";
}
export interface ReleaseDraftRecord {
  format: 1;
  account: string;
  repo: ReleaseRepository;
  data: ReleaseDraft;
}
export interface ReleaseDraftCheckpoint {
  key: string;
  content: string;
}
export interface ReleaseIntent {
  account: string;
  repo: ReleaseRepository;
  body: ReleaseCreate;
  prepared: string;
  draft: ReleaseDraftCheckpoint;
}
export const releaseDraftEvent = "crab-release-drafts-changed";
const prefix = (account: string) =>
  `crab.releases.draft.v1:${encodeURIComponent(account)}:`;
export const releaseDraftKey = (account: string, repository: string) =>
  `${prefix(account)}${repository}`;
const object = (value: unknown): value is Record<string, unknown> =>
  value !== null && typeof value === "object" && !Array.isArray(value);
const uuid = (value: unknown): value is string =>
  typeof value === "string" &&
  /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(value) &&
  !/^0{8}-0{4}-0{4}-0{4}-0{12}$/.test(value);
const oid = (value: unknown): value is string =>
  typeof value === "string" &&
  /^[0-9a-f]{40}$/.test(value) &&
  !/^0{40}$/.test(value);
const keys = (value: Record<string, unknown>, allowed: string[]) =>
  Object.keys(value).every((key) => allowed.includes(key));
function repository(value: unknown): value is ReleaseRepository {
  return (
    object(value) &&
    uuid(value.id) &&
    typeof value.owner === "string" &&
    !!value.owner &&
    typeof value.name === "string" &&
    !!value.name &&
    keys(value, ["id", "owner", "name"])
  );
}
function parseDraft(
  content: string,
  account: string,
  id: string,
): ReleaseDraftRecord {
  const saved: unknown = JSON.parse(content);
  if (
    !object(saved) ||
    saved.format !== 1 ||
    saved.account !== account ||
    !repository(saved.repo) ||
    saved.repo.id !== id ||
    !object(saved.data) ||
    !keys(saved, ["format", "account", "repo", "data"]) ||
    !keys(saved.data, [
      "tag",
      "branch",
      "target_oid",
      "title",
      "body",
      "prerelease",
      "action",
    ]) ||
    typeof saved.data.tag !== "string" ||
    typeof saved.data.branch !== "string" ||
    !(saved.data.target_oid === null || oid(saved.data.target_oid)) ||
    typeof saved.data.title !== "string" ||
    typeof saved.data.body !== "string" ||
    typeof saved.data.prerelease !== "boolean" ||
    !["draft", "publish"].includes(String(saved.data.action))
  )
    throw new Error(
      "The saved release draft could not be read. Export its retained record before discarding it.",
    );
  return saved as unknown as ReleaseDraftRecord;
}
export function readReleaseDraft(account: string, id: string) {
  const content = sessionStorage.getItem(releaseDraftKey(account, id));
  return content === null ? null : parseDraft(content, account, id);
}
export function saveReleaseDraft(
  account: string,
  repo: ReleaseRepository,
  data: ReleaseDraft,
) {
  const checkpoint = {
    key: releaseDraftKey(account, repo.id),
    content: JSON.stringify({
      format: 1,
      account,
      repo: { id: repo.id, owner: repo.owner, name: repo.name },
      data,
    } satisfies ReleaseDraftRecord),
  };
  // Never overwrite an unreadable original with a freshly mounted empty form.
  readReleaseDraft(account, repo.id);
  sessionStorage.setItem(checkpoint.key, checkpoint.content);
  window.dispatchEvent(new Event(releaseDraftEvent));
  return checkpoint;
}
export function clearReleaseDraft(checkpoint: ReleaseDraftCheckpoint) {
  if (sessionStorage.getItem(checkpoint.key) !== checkpoint.content)
    return false;
  sessionStorage.removeItem(checkpoint.key);
  window.dispatchEvent(
    new CustomEvent(releaseDraftEvent, { detail: checkpoint }),
  );
  return true;
}
export function listReleaseDrafts(account: string) {
  return Array.from({ length: sessionStorage.length }, (_, index) =>
    sessionStorage.key(index),
  )
    .filter(
      (key): key is string => key !== null && key.startsWith(prefix(account)),
    )
    .flatMap((key) => {
      const content = sessionStorage.getItem(key);
      if (content === null) return [];
      let record: ReleaseDraftRecord | undefined;
      try {
        const id = key.slice(prefix(account).length);
        if (uuid(id)) record = parseDraft(content, account, id);
      } catch {
        /* Keep unsupported siblings exportable without hiding valid drafts. */
      }
      return [{ key, content, record }];
    });
}
export const releaseJournal = submissionJournal<ReleaseIntent>(
  "release",
  (value, account) => {
    const body = value.body;
    if (
      value.account !== account ||
      !repository(value.repo) ||
      !object(body) ||
      !uuid(body.request_id) ||
      typeof body.tag_name !== "string" ||
      !body.tag_name ||
      !oid(body.target_oid) ||
      typeof body.title !== "string" ||
      typeof body.body !== "string" ||
      typeof body.prerelease !== "boolean" ||
      typeof body.draft !== "boolean" ||
      !keys(body, [
        "request_id",
        "tag_name",
        "target_oid",
        "title",
        "body",
        "prerelease",
        "draft",
      ]) ||
      typeof value.prepared !== "string" ||
      value.prepared !== JSON.stringify(body) ||
      !object(value.draft) ||
      typeof value.draft.content !== "string" ||
      value.draft.key !== releaseDraftKey(account, value.repo.id) ||
      !keys(value.draft, ["key", "content"]) ||
      !keys(value, ["account", "repo", "body", "prepared", "draft"])
    )
      throw new Error(
        "The saved release submission could not be read for this account. Its original record has been retained for export.",
      );
    const draft = parseDraft(value.draft.content, account, value.repo.id).data;
    if (
      draft.tag.trim() !== body.tag_name ||
      draft.target_oid !== body.target_oid ||
      draft.title !== body.title ||
      draft.body !== body.body ||
      draft.prerelease !== body.prerelease ||
      (draft.action === "draft") !== body.draft
    )
      throw new Error(
        "The saved release submission does not match its captured draft. Retain the original record for export.",
      );
    return value as unknown as ReleaseIntent;
  },
);
export function matchesReleaseReceipt(result: Release, intent: ReleaseIntent) {
  // Replay returns the current record: edits/publication/assets may have changed
  // since creation. Only immutable creation target fields identify this result.
  return (
    Number.isSafeInteger(result?.number) &&
    result.number > 0 &&
    result.tag_name === intent.body.tag_name &&
    result.target_oid === intent.body.target_oid
  );
}
