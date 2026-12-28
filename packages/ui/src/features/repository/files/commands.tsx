import { clearFileDraft, type FileDraftCheckpoint } from "./draft";
import {
  createContext,
  useContext,
  useLayoutEffect,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { useMutation } from "@/components/discussion/mutations";
import { endpoint, type Repository } from "@/lib/api";
import { hashFile, hashFiles } from "@/lib/file-identity";
import { lfsPaths, type SelectedFile } from "./upload";
import { captureRequest, useRequestLifetime } from "@/lib/request-lifetime";
import {
  fileJournal,
  matchesFileResult,
  validProjectEdits,
  type FileIntent,
  type FileMetadata,
  type FileMethod,
  type FileRequest,
  type FileResult,
  type ProjectEdit,
  type ProjectRequest,
  type UploadIntent,
  type UploadManifest,
} from "./journal";

function load(account: string | null) {
  let raw: string | null = null;
  try {
    raw = account ? fileJournal.raw(account) : null;
    return {
      raw,
      intent: account ? fileJournal.read(account) : null,
      error: undefined as string | undefined,
    };
  } catch (error) {
    return {
      raw,
      intent: null,
      error:
        error instanceof Error
          ? error.message
          : "File recovery storage is unavailable.",
    };
  }
}
function base64(buffer: ArrayBuffer) {
  const bytes = new Uint8Array(buffer);
  let value = "";
  for (let offset = 0; offset < bytes.length; offset += 0x8000)
    value += String.fromCharCode(...bytes.subarray(offset, offset + 0x8000));
  return btoa(value);
}
async function prepareUpload(
  body: FileMetadata,
  files: (SelectedFile & { path_hex: string })[],
  signal: AbortSignal,
  current: () => boolean,
  progress: (message: string) => void,
  generated?: ProjectEdit,
  original?: UploadIntent,
) {
  progress("Checking file contents…");
  const hashes = await hashFiles(
    files.map(({ file }) => file),
    signal,
    (index, bytes) => {
      if (!current() || (!bytes && index % 25)) return;
      const { name, file } = files[index];
      const percent = bytes
        ? ` · ${Math.floor((bytes / file.size) * 100)}%`
        : "";
      progress(`Checking ${name} (${index + 1} of ${files.length})${percent}…`);
    },
  );
  if (!current()) return;
  const large = lfsPaths(
    files,
    new TextEncoder().encode(generated?.content).length,
  );
  const rows = [];
  const objects = new Map<string, File>();
  const manifest: UploadManifest[] = [];
  for (const [index, { name, file, path_hex }] of files.entries()) {
    const sha256 = hashes[index];
    const saved = original?.files[index];
    if (saved && (saved.size !== file.size || saved.sha256 !== sha256))
      throw new Error(
        "The selected files differ from the original upload. No request was sent.",
      );
    const entry: UploadManifest = { name, path_hex, size: file.size, sha256 };
    if (saved ? saved.lfs : large.has(name)) {
      entry.lfs = true;
      objects.set(sha256, file);
      rows.push({ path_hex, lfs: { sha256, size: file.size } });
    } else {
      const bytes = await file.arrayBuffer();
      if (!current()) return;
      rows.push({ path_hex, content_base64: base64(bytes) });
    }
    manifest.push(entry);
  }
  if (generated) rows.push(generated);
  const prepared = JSON.stringify({ ...body, files: rows });
  const wire_sha256 = await hashFile(
    new File([prepared], "file-command.json"),
    signal,
  );
  if (original && original.wire_sha256 !== wire_sha256)
    throw new Error(
      "The rebuilt upload differs from the original request. No request was sent.",
    );
  if (current()) return { manifest, prepared, wire_sha256, objects };
}
interface Commands {
  locked: boolean;
  pending: boolean;
  progress?: string;
  error?: string;
  raw: string | null;
  intent: FileIntent | null;
  confirmed: FileResult | null;
  unsent: boolean;
  reload: () => void;
  discard: (raw: string) => void;
  retry: (files?: SelectedFile[]) => Promise<FileResult | undefined>;
  text: (
    repo: Repository,
    method: FileMethod,
    body: Omit<FileRequest, "request_id">,
    current: () => boolean,
    draft?: FileDraftCheckpoint,
  ) => Promise<FileResult | undefined>;
  upload: (
    repo: Repository,
    body: Omit<FileMetadata, "request_id">,
    files: (SelectedFile & { path_hex: string })[],
    current: () => boolean,
    generated?: ProjectEdit & { content: string },
  ) => Promise<FileResult | undefined>;
  project: (
    repo: Repository,
    body: Omit<ProjectRequest, "request_id">,
    current: () => boolean,
  ) => Promise<FileResult | undefined>;
}
const Context = createContext<Commands | null>(null);
export function FileCommandsProvider({
  account,
  csrf,
  children,
}: {
  account: string | null;
  csrf: string;
  children: ReactNode;
}) {
  const mutation = useMutation(csrf, null);
  const [saved, setSaved] = useState(() => load(account));
  const [progress, setProgress] = useState<string>();
  const [preparing, setPreparing] = useState(false);
  const [confirmed, setConfirmed] = useState<FileResult | null>(null);
  const original = useRef(saved.intent);
  const capture = useRequestLifetime();
  const busy = useRef(false);
  const hashing = useRef<AbortController | null>(null);
  useLayoutEffect(() => () => hashing.current?.abort(), []);
  const available = () =>
    !!account &&
    !original.current &&
    !saved.raw &&
    !saved.error &&
    !busy.current;
  function remember(intent: FileIntent) {
    original.current = intent;
    setSaved({ intent, raw: null, error: undefined });
    setConfirmed(null);
  }
  function checkpoint(intent: FileIntent) {
    fileJournal.save(intent);
    setSaved({
      intent,
      raw: fileJournal.raw(intent.account),
      error: undefined,
    });
  }
  async function sendUpload(
    intent: UploadIntent,
    prepared: string,
    objects: Map<string, File>,
    signal: AbortSignal,
    current: () => boolean,
  ) {
    const lifetime = captureRequest(current);
    // Checkpoint before the first object transfer. Never publish pointers until
    // all distinct objects have been accepted by this repository.
    if (objects.size) checkpoint(intent);
    let index = 0;
    for (const [sha256, file] of objects) {
      setProgress(
        `Uploading ${file.name} to Git LFS (${++index} of ${objects.size})…`,
      );
      const response = await lifetime.fetch(
        endpoint(intent.repo, "uploads/lfs", {
          sha256,
          size: String(file.size),
        }),
        {
          method: "PUT",
          headers: {
            "Content-Type": "application/octet-stream",
            "X-CSRF-Token": csrf,
            "X-Crab-Repository-Id": intent.repo.id,
          },
          // Fetch streams a disk-backed File with its known length, including
          // over HTTP/1.1. A ReadableStream request would require HTTP/2.
          body: file,
          signal,
          redirect: "error",
        },
      );
      if (!response.ok) {
        const failure = await response.json().catch(() => null);
        throw new Error(
          failure?.error?.message ??
            failure?.message ??
            `Git LFS upload failed for ${file.name} (${response.status}).`,
        );
      }
    }
    if (current()) {
      setProgress("Creating commit…");
      return send(intent, prepared, current);
    }
  }
  async function send(
    intent: FileIntent,
    prepared: string,
    current: () => boolean,
  ) {
    const result = await mutation.run<FileResult>(
      endpoint(intent.repo, intent.kind === "text" ? "contents" : "uploads"),
      intent.kind === "text" ? intent.method : "POST",
      intent.body,
      intent.repo,
      {
        prepared,
        current,
        save: () => checkpoint(intent),
      },
    );
    if (!current() || !result) return;
    if (!matchesFileResult(result, intent))
      throw new Error(
        "The reply does not identify the original file command. Retain the recovery record and retry it.",
      );
    setConfirmed(result);
    if (intent.kind === "text" && intent.draft) clearFileDraft(intent.draft);
    fileJournal.remove(intent);
    original.current = null;
    setSaved({ intent: null, raw: null, error: undefined });
    return result;
  }
  async function run(
    work: (
      signal: AbortSignal,
      current: () => boolean,
    ) => Promise<FileResult | undefined>,
  ) {
    if (busy.current) return;
    const lifetime = capture();
    const controller = new AbortController();
    busy.current = true;
    hashing.current = controller;
    setPreparing(true);
    try {
      return await work(controller.signal, lifetime.current);
    } catch (error) {
      if (lifetime.current())
        setSaved((old) => ({
          ...old,
          error:
            error instanceof Error
              ? error.message
              : "File recovery could not finish.",
        }));
    } finally {
      controller.abort();
      if (hashing.current === controller) hashing.current = null;
      busy.current = false;
      if (lifetime.current()) {
        setProgress(undefined);
        setPreparing(false);
      }
    }
  }
  return (
    <Context
      value={{
        locked:
          !!original.current ||
          !!saved.raw ||
          !!saved.error ||
          preparing ||
          mutation.pending,
        pending: preparing || mutation.pending,
        progress,
        error: saved.error ?? mutation.error,
        intent: saved.intent,
        confirmed,
        raw:
          saved.raw ??
          (saved.intent
            ? JSON.stringify({ format: 1, intent: saved.intent })
            : null),
        unsent: !!saved.intent && saved.raw === null,
        reload: () => {
          const next = load(account);
          if (next.intent || next.raw || next.error || !original.current) {
            original.current = next.intent;
            setSaved(next);
          } else setSaved((old) => ({ ...old, error: undefined }));
          mutation.reset();
        },
        discard: (raw) => {
          if (!account || busy.current) return;
          try {
            if (saved.raw === null && saved.intent) {
              if (
                fileJournal.raw(account) !== null ||
                raw !== JSON.stringify({ format: 1, intent: saved.intent })
              )
                throw new Error(
                  "The saved file command changed. Reload before discarding it.",
                );
            } else fileJournal.discardRaw(account, raw);
            original.current = null;
            setSaved({ intent: null, raw: null, error: undefined });
            setConfirmed(null);
            mutation.reset();
          } catch (error) {
            setSaved((old) => ({
              ...old,
              error:
                error instanceof Error
                  ? error.message
                  : "The saved file command could not be discarded.",
            }));
          }
        },
        retry: (files = []) => {
          const intent = original.current;
          if (!intent || intent.account !== account)
            return Promise.resolve(undefined);
          return run(async (signal, current) => {
            if (intent.kind !== "upload") {
              const prepared =
                intent.kind === "text"
                  ? intent.prepared
                  : JSON.stringify(intent.body);
              if (current()) return send(intent, prepared, current);
              return;
            }
            const selected = new Map(
              files.map(({ name, file }) => [name, file]),
            );
            if (selected.size !== intent.files.length)
              throw new Error(
                "Select all original files before retrying this upload.",
              );
            const ordered = intent.files.map(({ name, path_hex, size }) => {
              const file = selected.get(name);
              if (!file || file.size !== size)
                throw new Error(
                  "The selected files differ from the original upload. No request was sent.",
                );
              return { file, name, path_hex };
            });
            const upload = await prepareUpload(
              intent.body,
              ordered,
              signal,
              current,
              setProgress,
              intent.generated,
              intent,
            );
            if (upload)
              return sendUpload(
                intent,
                upload.prepared,
                upload.objects,
                signal,
                current,
              );
          });
        },
        text: (repo, method, body, ownerCurrent, draft) => {
          if (!available() || !account || !ownerCurrent())
            return Promise.resolve(undefined);
          const request = { ...body, request_id: crypto.randomUUID() };
          const intent: FileIntent = {
            account,
            repo: { id: repo.id, owner: repo.owner, name: repo.name },
            kind: "text",
            method,
            body: request,
            prepared: JSON.stringify(request),
            ...(draft ? { draft } : {}),
          };
          remember(intent);
          return run(async (_signal, current) => {
            if (current() && ownerCurrent())
              return send(intent, intent.prepared, current);
          });
        },
        project: (repo, body, ownerCurrent) => {
          if (!available() || !account || !ownerCurrent())
            return Promise.resolve(undefined);
          return run(async (_signal, current) => {
            if (!validProjectEdits(body.files))
              throw new Error(
                "Commit 1–100 changed files, up to 900 KiB each and 4 MiB total.",
              );
            if (!current() || !ownerCurrent()) return;
            const intent: FileIntent = {
              account,
              repo: { id: repo.id, owner: repo.owner, name: repo.name },
              kind: "project",
              body: { ...body, request_id: crypto.randomUUID() },
            };
            remember(intent);
            return send(intent, JSON.stringify(intent.body), current);
          });
        },
        upload: (repo, body, files, ownerCurrent, generated) => {
          if (!available() || !account || !ownerCurrent())
            return Promise.resolve(undefined);
          return run(async (signal, current) => {
            const request = { ...body, request_id: crypto.randomUUID() };
            const active = () => current() && ownerCurrent();
            const upload = await prepareUpload(
              request,
              files,
              signal,
              active,
              setProgress,
              generated,
            );
            if (!upload || !active()) return;
            const intent: UploadIntent = {
              account,
              repo: { id: repo.id, owner: repo.owner, name: repo.name },
              kind: "upload",
              body: request,
              files: upload.manifest,
              generated,
              wire_sha256: upload.wire_sha256,
            };
            remember(intent);
            return sendUpload(
              intent,
              upload.prepared,
              upload.objects,
              signal,
              current,
            );
          });
        },
      }}
    >
      {children}
    </Context>
  );
}
export function useFileCommands() {
  const value = useContext(Context);
  if (!value) throw new Error("File recovery provider is missing");
  return value;
}
