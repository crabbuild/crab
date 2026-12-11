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
import { hashFile } from "@/lib/file-identity";
import { useRequestLifetime } from "@/lib/request-lifetime";
import {
  fileJournal,
  matchesFileResult,
  validProjectEdits,
  type FileIntent,
  type FileMetadata,
  type FileMethod,
  type FileRequest,
  type FileResult,
  type ProjectRequest,
  type UploadIntent,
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
async function uploadBody(
  intent: UploadIntent,
  files: File[],
  signal: AbortSignal,
  current: () => boolean,
) {
  if (files.length !== intent.files.length)
    throw new Error("Select all original files before retrying this upload.");
  const selected = new Map(files.map((f) => [f.name, f]));
  if (selected.size !== files.length)
    throw new Error("Select each original file once.");
  const rows = [];
  for (const entry of intent.files) {
    const file = selected.get(entry.name);
    if (
      !file ||
      file.size !== entry.size ||
      (await hashFile(file, signal)) !== entry.sha256
    )
      throw new Error(
        "The selected files differ from the original upload. No request was sent.",
      );
    if (!current()) return;
    const bytes = await file.arrayBuffer();
    if (!current()) return;
    rows.push({ path_hex: entry.path_hex, content_base64: base64(bytes) });
  }
  const prepared = JSON.stringify({ ...intent.body, files: rows });
  if (
    (await hashFile(new File([prepared], "file-command.json"), signal)) !==
    intent.wire_sha256
  )
    throw new Error(
      "The rebuilt upload differs from the original request. No request was sent.",
    );
  return current() ? prepared : undefined;
}
interface Commands {
  locked: boolean;
  pending: boolean;
  error?: string;
  raw: string | null;
  intent: FileIntent | null;
  confirmed: FileResult | null;
  unsent: boolean;
  reload: () => void;
  discard: (raw: string) => void;
  retry: (files?: File[]) => Promise<FileResult | undefined>;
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
    files: { file: File; path_hex: string }[],
    current: () => boolean,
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
        save: () => {
          fileJournal.save(intent);
          setSaved({
            intent,
            raw: fileJournal.raw(intent.account),
            error: undefined,
          });
        },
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
      if (lifetime.current()) setPreparing(false);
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
            const prepared =
              intent.kind === "upload"
                ? await uploadBody(intent, files, signal, current)
                : intent.kind === "text"
                  ? intent.prepared
                  : JSON.stringify(intent.body);
            if (prepared && current()) return send(intent, prepared, current);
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
        upload: (repo, body, files, ownerCurrent) => {
          if (!available() || !account || !ownerCurrent())
            return Promise.resolve(undefined);
          return run(async (signal, current) => {
            const request = { ...body, request_id: crypto.randomUUID() };
            if (
              !files.length ||
              files.length > 100 ||
              files.some(({ file }) => file.size > 900 * 1024) ||
              files.reduce((sum, { file }) => sum + file.size, 0) >
                4 * 1024 * 1024
            )
              throw new Error(
                "Choose 1–100 files, each at most 900 KB and at most 4 MB in total.",
              );
            const manifest = [];
            const rows = [];
            for (const { file, path_hex } of files) {
              const sha256 = await hashFile(file, signal);
              if (!current() || !ownerCurrent()) return;
              const bytes = await file.arrayBuffer();
              if (!current() || !ownerCurrent()) return;
              manifest.push({
                name: file.name,
                path_hex,
                size: file.size,
                sha256,
              });
              rows.push({ path_hex, content_base64: base64(bytes) });
            }
            const prepared = JSON.stringify({ ...request, files: rows });
            const wire_sha256 = await hashFile(
              new File([prepared], "file-command.json"),
              signal,
            );
            if (!current() || !ownerCurrent()) return;
            const intent: UploadIntent = {
              account,
              repo: { id: repo.id, owner: repo.owner, name: repo.name },
              kind: "upload",
              body: request,
              files: manifest,
              wire_sha256,
            };
            remember(intent);
            return send(intent, prepared, current);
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
