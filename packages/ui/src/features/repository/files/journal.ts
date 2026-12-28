import { maxFiles, maxInlineBytes, maxInlineTotal } from "./upload";
import { UNBORN_HEAD, parseFileDraft, type FileDraftCheckpoint } from "./draft";
import type { Repository } from "@/lib/api";
import { submissionJournal } from "@/lib/submission-journal";

export type FileRepository = Pick<Repository, "id" | "owner" | "name">;
export type FileMethod = "POST" | "PATCH" | "DELETE";
export interface FileMetadata {
  request_id: string;
  branch: string;
  expected_head: string;
  new_branch?: string;
  message: string;
}
export interface FileRequest extends FileMetadata {
  path_hex: string;
  content?: string;
  expected_blob?: string;
}
export interface ProjectEdit {
  path_hex: string;
  content?: string;
  expected_blob?: string;
}
export interface ProjectRequest extends FileMetadata {
  files: ProjectEdit[];
}
export interface UploadManifest {
  name: string;
  path_hex: string;
  size: number;
  sha256: string;
  lfs?: true;
}
interface OwnedIntent {
  account: string;
  repo: FileRepository;
}
export interface TextIntent extends OwnedIntent {
  kind: "text";
  method: FileMethod;
  body: FileRequest;
  prepared: string;
  draft?: FileDraftCheckpoint;
}
export interface UploadIntent extends OwnedIntent {
  kind: "upload";
  body: FileMetadata;
  files: UploadManifest[];
  // A generated companion file has no original on disk to reselect after
  // reload. Keep its exact text and expected blob with the upload receipt.
  generated?: ProjectEdit;
  wire_sha256: string;
}
export interface ProjectIntent extends OwnedIntent {
  kind: "project";
  body: ProjectRequest;
}
export type FileIntent = TextIntent | UploadIntent | ProjectIntent;
export interface FileResult {
  request_id: string;
  repository_id: string;
  branch: string;
  commit: string;
  path_hex?: string;
  paths_hex?: string[];
}
const object = (v: unknown): v is Record<string, unknown> =>
  v !== null && typeof v === "object" && !Array.isArray(v);
const keys = (v: Record<string, unknown>, allowed: string[]) =>
  Object.keys(v).every((key) => allowed.includes(key));
const uuid = (v: unknown): v is string =>
  typeof v === "string" &&
  /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(v) &&
  !/^0{8}-0{4}-0{4}-0{4}-0{12}$/.test(v);
const oid = (v: unknown): v is string =>
  typeof v === "string" && /^[0-9a-f]{40}$/i.test(v) && !/^0{40}$/.test(v);
const path = (v: unknown): v is string =>
  typeof v === "string" && /^(?:[0-9a-f]{2}){1,1024}$/i.test(v);
const sha = (v: unknown): v is string =>
  typeof v === "string" && /^[0-9a-f]{64}$/.test(v);
function metadata(v: Record<string, unknown>) {
  return (
    uuid(v.request_id) &&
    typeof v.branch === "string" &&
    v.branch.startsWith("refs/heads/") &&
    (oid(v.expected_head) ||
      (v.expected_head === UNBORN_HEAD && v.new_branch === undefined)) &&
    (v.new_branch === undefined ||
      (typeof v.new_branch === "string" && !!v.new_branch)) &&
    typeof v.message === "string"
  );
}
export function validProjectEdits(files: unknown): files is ProjectEdit[] {
  if (!Array.isArray(files) || !files.length || files.length > 100)
    return false;
  const paths = new Set<string>();
  let total = 0;
  for (const file of files) {
    if (
      !object(file) ||
      !keys(file, ["path_hex", "content", "expected_blob"]) ||
      !path(file.path_hex) ||
      paths.has(file.path_hex.toLowerCase()) ||
      (file.expected_blob !== undefined && !oid(file.expected_blob)) ||
      (file.content === undefined
        ? file.expected_blob === undefined
        : typeof file.content !== "string")
    )
      return false;
    const size = new TextEncoder().encode(
      file.content as string | undefined,
    ).length;
    if (size > 900 * 1024) return false;
    total += size;
    paths.add(file.path_hex.toLowerCase());
  }
  return total <= 4 * 1024 * 1024;
}
export const fileJournal = submissionJournal<FileIntent>(
  "file",
  (value, account) => {
    const body = value.body;
    const repo = value.repo;
    const invalid = () =>
      new Error(
        "The saved file command could not be read for this account. Its exact record has been retained for export.",
      );
    if (
      value.account !== account ||
      !object(repo) ||
      !uuid(repo.id) ||
      typeof repo.owner !== "string" ||
      !repo.owner ||
      typeof repo.name !== "string" ||
      !repo.name ||
      !keys(repo, ["id", "owner", "name"]) ||
      !object(body) ||
      !metadata(body) ||
      (body.expected_head === UNBORN_HEAD &&
        value.kind !== "upload" &&
        !(value.kind === "text" && value.method === "POST"))
    )
      throw invalid();
    const common = [
      "request_id",
      "branch",
      "expected_head",
      "new_branch",
      "message",
    ];
    if (value.kind === "text") {
      if (
        !["POST", "PATCH", "DELETE"].includes(String(value.method)) ||
        !path(body.path_hex) ||
        (value.method !== "POST" && !oid(body.expected_blob)) ||
        (value.method !== "DELETE" &&
          (typeof body.content !== "string" ||
            new TextEncoder().encode(body.content).length > 900 * 1024)) ||
        (value.method === "POST" && body.expected_blob !== undefined) ||
        (value.method === "DELETE" && body.content !== undefined) ||
        !keys(body, [...common, "path_hex", "content", "expected_blob"]) ||
        typeof value.prepared !== "string" ||
        value.prepared !== JSON.stringify(body) ||
        !keys(value, [
          "account",
          "repo",
          "kind",
          "method",
          "body",
          "prepared",
          "draft",
        ])
      )
        throw invalid();
      if (value.draft !== undefined) {
        if (
          !object(value.draft) ||
          typeof value.draft.key !== "string" ||
          typeof value.draft.content !== "string" ||
          !keys(value.draft, ["key", "content"])
        )
          throw invalid();
        const draft = parseFileDraft(
          value.draft as unknown as FileDraftCheckpoint,
          account,
        );
        if (
          draft.repo.id !== repo.id ||
          draft.source.branch !== body.branch ||
          draft.source.head !== body.expected_head ||
          (value.method === "POST"
            ? draft.source.kind !== "create" ||
              `${draft.source.path_hex}${draft.source.path_hex ? "2f" : ""}${Array.from(new TextEncoder().encode(draft.data.name.trim()), (b) => b.toString(16).padStart(2, "0")).join("")}` !==
                body.path_hex
            : value.method !== "PATCH" ||
              draft.source.kind !== "edit" ||
              draft.source.path_hex !== body.path_hex ||
              draft.source.blob !== body.expected_blob) ||
          draft.data.content !== body.content ||
          draft.data.message.trim() !== body.message ||
          (draft.data.mode === "pull"
            ? draft.data.new_branch.trim()
            : undefined) !== body.new_branch
        )
          throw invalid();
      }
    } else if (value.kind === "upload") {
      if (
        !keys(body, common) ||
        !sha(value.wire_sha256) ||
        !Array.isArray(value.files) ||
        !value.files.length ||
        value.files.length > maxFiles ||
        !keys(value, [
          "account",
          "repo",
          "kind",
          "body",
          "files",
          "wire_sha256",
          "generated",
        ])
      )
        throw invalid();
      let total = 0;
      const names = new Set<string>();
      const paths = new Set<string>();
      for (const f of value.files) {
        if (
          !object(f) ||
          !keys(f, ["name", "path_hex", "size", "sha256", "lfs"]) ||
          typeof f.name !== "string" ||
          !f.name ||
          names.has(f.name) ||
          !path(f.path_hex) ||
          paths.has(f.path_hex.toLowerCase()) ||
          !sha(f.sha256) ||
          typeof f.size !== "number" ||
          !Number.isSafeInteger(f.size) ||
          f.size < 0 ||
          (f.lfs === undefined
            ? f.size > maxInlineBytes
            : f.lfs !== true || f.size === 0)
        )
          throw invalid();
        names.add(f.name);
        paths.add(f.path_hex.toLowerCase());
        if (!f.lfs) total += f.size;
      }
      if (value.generated !== undefined) {
        const generated = value.generated;
        if (
          !object(generated) ||
          typeof generated.content !== "string" ||
          !validProjectEdits([generated]) ||
          value.files.length >= maxFiles ||
          paths.has(String(generated.path_hex).toLowerCase())
        )
          throw invalid();
        total += new TextEncoder().encode(generated.content).length;
      }
      if (total > maxInlineTotal) throw invalid();
    } else if (value.kind === "project") {
      if (
        !keys(value, ["account", "repo", "kind", "body"]) ||
        !keys(body, [...common, "files"]) ||
        !validProjectEdits(body.files)
      )
        throw invalid();
    } else throw invalid();
    return value as unknown as FileIntent;
  },
);
export function matchesFileResult(result: FileResult, intent: FileIntent) {
  const branch = intent.body.new_branch
    ? `refs/heads/${intent.body.new_branch}`
    : intent.body.branch;
  return (
    result?.request_id === intent.body.request_id &&
    result.repository_id === intent.repo.id &&
    result.branch === branch &&
    oid(result.commit) &&
    (intent.kind === "text"
      ? result.path_hex === intent.body.path_hex.toLowerCase()
      : Array.isArray(result.paths_hex) &&
        JSON.stringify(result.paths_hex) ===
          JSON.stringify(
            (intent.kind === "project"
              ? intent.body.files
              : intent.generated
                ? [...intent.files, intent.generated]
                : intent.files
            ).map((f) => f.path_hex.toLowerCase()),
          ))
  );
}
