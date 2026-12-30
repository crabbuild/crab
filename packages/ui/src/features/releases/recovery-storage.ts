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
export interface ReleaseCreateIntent {
  account: string;
  repo: ReleaseRepository;
  body: ReleaseCreate;
  prepared: string;
  draft: ReleaseDraftCheckpoint;
}
export interface ReleaseAssetFile {
  request_id: string;
  version: number;
  name: string;
  content_type: string;
  size: number;
  sha256: string;
}
export interface ReleaseAssetIntent {
  kind: "assets";
  account: string;
  repo: ReleaseRepository;
  release: number;
  files: ReleaseAssetFile[];
}
export interface ReleaseEditBody {
  policy_version?: number;
  version: number;
  title: string;
  body: string;
  prerelease: boolean;
  draft: boolean;
}
export interface ReleaseEditDraftRecord {
  format: 1;
  kind: "edit";
  account: string;
  repo: ReleaseRepository;
  release: number;
  tag: string;
  data: ReleaseEditBody;
}
export interface ReleaseEditIntent {
  kind: "edit";
  account: string;
  repo: ReleaseRepository;
  release: number;
  tag: string;
  body: ReleaseEditBody;
  prepared: string;
  draft: ReleaseDraftCheckpoint;
}
export type ReleaseIntent =
  | ReleaseCreateIntent
  | ReleaseAssetIntent
  | ReleaseEditIntent;
export function isEditIntent(
  intent: ReleaseIntent,
): intent is ReleaseEditIntent {
  return "kind" in intent && intent.kind === "edit";
}
export function isAssetIntent(
  intent: ReleaseIntent,
): intent is ReleaseAssetIntent {
  return "kind" in intent && intent.kind === "assets";
}
export function validAssetFile(value: unknown): value is ReleaseAssetFile {
  return (
    object(value) &&
    uuid(value.request_id) &&
    Number.isSafeInteger(value.version) &&
    Number(value.version) > 0 &&
    typeof value.name === "string" &&
    value.name.length > 0 &&
    value.name.length <= 255 &&
    /^[\x20-\x7e]+$/.test(value.name) &&
    !/[\\/\"]/.test(value.name) &&
    !value.name.startsWith(".") &&
    !value.name.endsWith(".") &&
    typeof value.content_type === "string" &&
    value.content_type.length > 0 &&
    value.content_type.length <= 255 &&
    !/[\x00-\x1f\x7f]/.test(value.content_type) &&
    Number.isSafeInteger(value.size) &&
    Number(value.size) >= 0 &&
    Number(value.size) <= 512 * 1024 * 1024 &&
    typeof value.sha256 === "string" &&
    /^[0-9a-f]{64}$/.test(value.sha256) &&
    keys(value, [
      "request_id",
      "version",
      "name",
      "content_type",
      "size",
      "sha256",
    ])
  );
}
export function matchesAssetReceipt(
  result: Release,
  intent: ReleaseAssetIntent,
  file: ReleaseAssetFile,
) {
  return (
    result.number === intent.release &&
    result.assets.some(
      (asset) =>
        asset.id === file.request_id &&
        asset.name === file.name &&
        asset.content_type === file.content_type &&
        asset.size === file.size &&
        asset.digest === `sha256:${file.sha256}`,
    )
  );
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
export const releaseEditDraftKey = (
  account: string,
  id: string,
  number: number,
) => `${releaseDraftKey(account, id)}:edit:${number}`;
function validPolicyVersion(value: unknown) {
  return (
    value === undefined || (Number.isSafeInteger(value) && Number(value) >= 0)
  );
}

function editBody(value: unknown): value is ReleaseEditBody {
  return (
    object(value) &&
    Number.isSafeInteger(value.version) &&
    Number(value.version) > 0 &&
    typeof value.title === "string" &&
    typeof value.body === "string" &&
    typeof value.prerelease === "boolean" &&
    typeof value.draft === "boolean" &&
    validPolicyVersion(value.policy_version) &&
    keys(value, [
      "version",
      "title",
      "body",
      "prerelease",
      "draft",
      "policy_version",
    ])
  );
}
function parseEditDraft(
  content: string,
  account: string,
  id: string,
  number: number,
): ReleaseEditDraftRecord {
  const value: unknown = JSON.parse(content);
  if (
    !object(value) ||
    value.format !== 1 ||
    value.kind !== "edit" ||
    value.account !== account ||
    !repository(value.repo) ||
    value.repo.id !== id ||
    value.release !== number ||
    !Number.isSafeInteger(number) ||
    number < 1 ||
    typeof value.tag !== "string" ||
    !value.tag ||
    !editBody(value.data) ||
    !keys(value, [
      "format",
      "kind",
      "account",
      "repo",
      "release",
      "tag",
      "data",
    ])
  )
    throw new Error(
      "The saved release edit could not be read. Export its retained record before discarding it.",
    );
  return value as unknown as ReleaseEditDraftRecord;
}
export function readReleaseEditDraft(
  account: string,
  id: string,
  number: number,
) {
  const content = sessionStorage.getItem(
    releaseEditDraftKey(account, id, number),
  );
  return content === null ? null : parseEditDraft(content, account, id, number);
}
export interface ReleaseEditDraftChange extends ReleaseDraftCheckpoint {
  owner?: object;
  volatile?: boolean;
  removed?: boolean;
  record?: ReleaseEditDraftRecord;
}
export function releaseEditDraftCheckpoint(
  record: ReleaseEditDraftRecord,
): ReleaseDraftCheckpoint {
  return {
    key: releaseEditDraftKey(record.account, record.repo.id, record.release),
    content: JSON.stringify(record),
  };
}
export function saveReleaseEditDraft(
  record: ReleaseEditDraftRecord,
  expected: string | null,
) {
  const checkpoint = releaseEditDraftCheckpoint(record);
  if (sessionStorage.getItem(checkpoint.key) !== expected)
    throw new Error(
      "The saved release edit changed in another editor. Export both originals before explicitly discarding or reopening the current draft. No changes were sent.",
    );
  const old = readReleaseEditDraft(
    record.account,
    record.repo.id,
    record.release,
  );
  if (
    old &&
    (old.data.version !== record.data.version || old.tag !== record.tag)
  )
    throw new Error(
      "The original release version has changed. Export or explicitly discard the saved edit before starting another.",
    );
  try {
    sessionStorage.setItem(checkpoint.key, checkpoint.content);
  } catch (cause) {
    throw new Error(
      "The browser could not save this release edit. Copy your text or allow site storage, then retry. No new changes were sent.",
      { cause },
    );
  }
  window.dispatchEvent(new Event(releaseDraftEvent));
  return checkpoint;
}
export function clearReleaseDraft(checkpoint: ReleaseDraftCheckpoint) {
  if (sessionStorage.getItem(checkpoint.key) !== checkpoint.content)
    return false;
  sessionStorage.removeItem(checkpoint.key);
  window.dispatchEvent(
    new CustomEvent(releaseDraftEvent, {
      detail: { ...checkpoint, removed: true },
    }),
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
      let record: ReleaseDraftRecord | ReleaseEditDraftRecord | undefined;
      try {
        const id = key.slice(prefix(account).length);
        const parts = id.split(":");
        if (parts.length === 1 && uuid(id))
          record = parseDraft(content, account, id);
        else {
          const [repositoryId, family, number] = parts;
          if (
            parts.length === 3 &&
            uuid(repositoryId) &&
            family === "edit" &&
            String(Number(number)) === number
          )
            record = parseEditDraft(
              content,
              account,
              repositoryId,
              Number(number),
            );
        }
      } catch {
        /* Keep unsupported siblings exportable without hiding valid drafts. */
      }
      return [{ key, content, record }];
    });
}
export const releaseJournal = submissionJournal<ReleaseIntent>(
  "release",
  (value, account) => {
    if (value.kind === "assets") {
      const files = value.files;
      if (
        value.account !== account ||
        !repository(value.repo) ||
        !Number.isSafeInteger(value.release) ||
        Number(value.release) < 1 ||
        !Array.isArray(files) ||
        files.length < 1 ||
        files.length > 96 ||
        !files.every(validAssetFile) ||
        new Set(files.map((file) => file.request_id)).size !== files.length ||
        new Set(files.map((file) => file.name)).size !== files.length ||
        !files.every(
          (file, index) => file.version === files[0].version + index,
        ) ||
        !keys(value, ["kind", "account", "repo", "release", "files"])
      )
        throw new Error(
          "The saved asset manifest could not be read. Its original record has been retained for export.",
        );
      return value as unknown as ReleaseAssetIntent;
    }
    if (value.kind === "edit") {
      if (
        value.account !== account ||
        !repository(value.repo) ||
        !Number.isSafeInteger(value.release) ||
        Number(value.release) < 1 ||
        typeof value.tag !== "string" ||
        !value.tag ||
        !editBody(value.body) ||
        typeof value.prepared !== "string" ||
        value.prepared !== JSON.stringify(value.body) ||
        !object(value.draft) ||
        typeof value.draft.content !== "string" ||
        value.draft.key !==
          releaseEditDraftKey(account, value.repo.id, Number(value.release)) ||
        !keys(value.draft, ["key", "content"]) ||
        !keys(value, [
          "kind",
          "account",
          "repo",
          "release",
          "tag",
          "body",
          "prepared",
          "draft",
        ])
      )
        throw new Error(
          "The saved release edit submission could not be read. Its original record has been retained for export.",
        );
      const draft = parseEditDraft(
        value.draft.content,
        account,
        value.repo.id,
        Number(value.release),
      );
      if (
        draft.tag !== value.tag ||
        JSON.stringify(draft.data) !== value.prepared
      )
        throw new Error(
          "The saved release edit does not match its captured draft. Keep the original record for export.",
        );
      return value as unknown as ReleaseEditIntent;
    }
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
      !validPolicyVersion(body.policy_version) ||
      !keys(body, [
        "policy_version",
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
export function matchesReleaseReceipt(
  result: Release,
  intent: ReleaseCreateIntent,
) {
  // Replay returns the current record: edits/publication/assets may have changed
  // since creation. Only immutable creation target fields identify this result.
  return (
    Number.isSafeInteger(result?.number) &&
    result.number > 0 &&
    result.tag_name === intent.body.tag_name &&
    result.target_oid === intent.body.target_oid
  );
}
