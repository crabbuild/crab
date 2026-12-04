import { hashFile } from "@/lib/file-identity";
import {
  attachmentPlaceholder,
  escapeAttachmentName,
  validAttachment,
  type AttachmentIntent,
  type AttachmentDraft,
} from "./attachment-draft";
import { useRequestLifetime, isStaleRequest } from "@/lib/request-lifetime";
import { Input } from "@/components/ui/input";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { PaperclipIcon, XIcon } from "lucide-react";
import { Button } from "@/components/ui/button";
import { endpoint, type Repository } from "@/lib/api";

const MAX_BYTES = 25 * 1024 * 1024;
const MAX_FILES = 20;

type Upload = AttachmentIntent & { file?: File; error?: string };
type Asset = { url: string; name: string; inline: boolean };
type Scope = Pick<Repository, "id" | "owner" | "name">;

function uploadUrl(repo: Scope, id: string) {
  return `/api/discussion-attachments/${repo.id}/${id}`;
}

export function useEditorAttachments(
  repo: Scope | null,
  csrf: string,
  value: string,
  onChange: (next: string) => void,
  recovery?: AttachmentDraft,
) {
  const restored = () =>
    (recovery?.items ?? []).filter((item) => value.includes(item.placeholder));
  const [uploads, setUploads] = useState<Upload[]>(restored);
  const [hashing, setHashing] = useState(false);
  const hashController = useRef<AbortController | null>(null);
  const manifest = useRef(recovery?.items ?? []);
  const savedDraft = useRef(recovery);
  const previousOwner = useRef(recovery?.owner);
  const [error, setError] = useState<string>();
  const draft = useRef({ value, onChange });
  const transfers = useRef(new Map<string, AbortController>());
  const capture = useRequestLifetime({
    scope: repo?.id,
    route: true,
    reset: () => {
      for (const controller of transfers.current.values()) controller.abort();
      transfers.current.clear();
      hashController.current?.abort();
      setHashing(false);
      setUploads(restored());
      setError(undefined);
    },
  });
  function owns(upload: AttachmentIntent) {
    return manifest.current.some(
      (item) =>
        item.id === upload.id &&
        item.placeholder === upload.placeholder &&
        item.name === upload.name &&
        item.content_type === upload.content_type &&
        item.size === upload.size &&
        item.sha256 === upload.sha256,
    );
  }
  useLayoutEffect(() => {
    draft.current = { value, onChange };
    savedDraft.current = recovery;
    const ownerChanged = previousOwner.current !== recovery?.owner;
    previousOwner.current = recovery?.owner;
    if (ownerChanged) {
      hashController.current?.abort();
      hashController.current = null;
      for (const controller of transfers.current.values()) controller.abort();
      transfers.current.clear();
      setHashing(false);
      setError(undefined);
    }
    manifest.current =
      recovery?.items ?? (ownerChanged ? [] : manifest.current);
    // A reset may retain copied text in the same mounted editor. Only the
    // actual current manifest owns callbacks, never a matching HTML/body string.
    for (const item of uploads)
      if (!owns(item)) transfers.current.get(item.id)?.abort();
    const retained = ownerChanged ? [] : uploads.filter(owns);
    for (const item of restored())
      if (!retained.some((upload) => upload.id === item.id))
        retained.push(item);
    if (
      retained.length !== uploads.length ||
      retained.some((item, index) => item !== uploads[index])
    )
      setUploads(retained);
  }, [value, onChange, recovery, uploads]);
  useEffect(() => {
    const current = transfers.current;
    return () => {
      hashController.current?.abort();
      for (const controller of current.values()) controller.abort();
      current.clear();
    };
  }, []);

  function captureUpload(controller: AbortController) {
    const owner = savedDraft.current?.owner;
    return capture(
      () =>
        !controller.signal.aborted &&
        (!owner || (owner.current() && savedDraft.current?.owner === owner)),
    );
  }

  function commit(next: string, items: AttachmentIntent[]) {
    if (savedDraft.current) savedDraft.current.save(next, items);
    else draft.current.onChange(next);
    manifest.current = items;
    draft.current.value = next;
  }

  async function send(upload: Upload) {
    if (!repo || !upload.file || transfers.current.has(upload.id)) return;
    const file = upload.file;
    const controller = new AbortController();
    const lifetime = captureUpload(controller);
    transfers.current.set(upload.id, controller);
    setUploads((items) =>
      items.map((item) =>
        item.id === upload.id ? { ...item, error: undefined } : item,
      ),
    );
    try {
      if (!owns(upload))
        throw new Error(
          "This upload no longer belongs to the current draft manifest. No retry was sent.",
        );
      if (!draft.current.value.includes(upload.placeholder))
        throw new Error(
          "The original upload placeholder changed. Its retained request was not replayed.",
        );
      const response = await lifetime.fetch(
        endpoint(repo, "discussion-attachments", {
          id: upload.id,
          name: upload.name,
          size: String(upload.size),
          sha256: upload.sha256,
        }),
        {
          method: "POST",
          headers: {
            "X-CSRF-Token": csrf,
            "X-Crab-Repository-Id": repo.id,
            "Content-Type": upload.content_type,
          },
          body: file,
          signal: AbortSignal.any([
            controller.signal,
            AbortSignal.timeout(125_000),
          ]),
        },
      );
      if (!response.ok) {
        const responseError = (await lifetime.read(() =>
          response.json().catch(() => null),
        )) as {
          error?: { message?: string };
        } | null;
        throw new Error(
          responseError?.error?.message ?? `Upload failed (${response.status})`,
        );
      }
      const asset: Asset = await lifetime.read(() => response.json());
      if (
        asset.url !== uploadUrl(repo, upload.id) ||
        asset.name !== upload.name.trim()
      )
        throw new Error("Attachment response changed the upload URL");
      if (!lifetime.current()) return;
      const text = draft.current.value;
      if (!owns(upload))
        throw new Error(
          "The original upload was retired from this draft. Its reply cannot change the current draft.",
        );
      if (!text.includes(upload.placeholder))
        throw new Error(
          "The file is ready, but its original placeholder changed. The retained request was not applied to another draft.",
        );
      const next = text.replace(
        upload.placeholder,
        () =>
          `${asset.inline ? "!" : ""}[${escapeAttachmentName(asset.name)}](${asset.url})`,
      );
      commit(
        next,
        manifest.current.filter((item) => item.id !== upload.id),
      );
      setUploads((items) => items.filter((item) => item.id !== upload.id));
    } catch (error) {
      if (
        controller.signal.aborted ||
        isStaleRequest(error) ||
        !lifetime.current()
      )
        return;
      setUploads((items) =>
        items.map((item) =>
          item.id === upload.id
            ? {
                ...item,
                error:
                  error instanceof Error
                    ? error.message
                    : "Upload failed. Retry or remove the attachment.",
              }
            : item,
        ),
      );
    } finally {
      if (transfers.current.get(upload.id) === controller)
        transfers.current.delete(upload.id);
    }
  }

  async function add(files: FileList | File[]) {
    if (!repo || !files.length || hashing) return;
    setError(undefined);
    if (
      files.length + uploads.length > MAX_FILES ||
      Array.from(files).some((file) => file.size > MAX_BYTES)
    ) {
      setError("Choose up to 20 files of 25 MiB each.");
      return;
    }
    const controller = new AbortController();
    hashController.current?.abort();
    hashController.current = controller;
    const lifetime = captureUpload(controller);
    setHashing(true);
    try {
      const batch: Upload[] = [];
      for (const file of Array.from(files)) {
        const id = crypto.randomUUID();
        const item = {
          id,
          name: file.name,
          content_type: file.type || "application/octet-stream",
          size: file.size,
          sha256: await hashFile(file, controller.signal),
          placeholder: attachmentPlaceholder(repo.id, id, file.name),
        };
        lifetime.check();
        if (!validAttachment(item, repo.id))
          throw new Error("Choose a valid attachment filename and type.");
        batch.push({ ...item, file });
      }
      const markup = batch.map((upload) => upload.placeholder).join("\n\n");
      const body = draft.current.value
        ? `${draft.current.value}\n\n${markup}`
        : markup;
      if (new TextEncoder().encode(body).length > 65_536)
        throw new Error("The draft is too long to add these attachments.");
      const metadata = batch.map(({ file: _file, ...item }) => item);
      // Persist the placeholder and exact public manifest together before POST.
      // A storage error must not leave a server effect with no recoverable ID.
      commit(body, [...manifest.current, ...metadata]);
      setUploads((items) => [...items, ...batch]);
      for (const upload of batch) void send(upload);
    } catch (cause) {
      if (lifetime.current())
        setError(
          cause instanceof Error
            ? cause.message
            : "The files could not be verified or checkpointed. No upload was sent.",
        );
    } finally {
      if (hashController.current === controller) hashController.current = null;
      if (lifetime.current()) setHashing(false);
    }
  }
  async function reselect(upload: Upload, file: File) {
    const controller = new AbortController();
    hashController.current?.abort();
    hashController.current = controller;
    const lifetime = captureUpload(controller);
    setHashing(true);
    setError(undefined);
    try {
      if (
        file.name !== upload.name ||
        file.size !== upload.size ||
        (file.type || "application/octet-stream") !== upload.content_type ||
        (await hashFile(file, controller.signal)) !== upload.sha256
      )
        throw new Error(
          "The file differs from the saved name, type, size or SHA256. No upload was sent.",
        );
      lifetime.check();
      setUploads((items) =>
        items.map((item) =>
          item.id === upload.id ? { ...item, file, error: undefined } : item,
        ),
      );
    } catch (cause) {
      if (lifetime.current())
        setError(
          cause instanceof Error
            ? cause.message
            : "The original file could not be verified.",
        );
    } finally {
      if (hashController.current === controller) hashController.current = null;
      if (lifetime.current()) setHashing(false);
    }
  }
  function remove(upload: Upload) {
    try {
      transfers.current.get(upload.id)?.abort();
      const text = draft.current.value;
      const next = text.includes(`\n\n${upload.placeholder}`)
        ? text.replace(`\n\n${upload.placeholder}`, "")
        : text.replace(upload.placeholder, "");
      commit(
        next,
        manifest.current.filter((item) => item.id !== upload.id),
      );
      setUploads((items) => items.filter((item) => item.id !== upload.id));
    } catch (cause) {
      setError(
        cause instanceof Error
          ? cause.message
          : "The attachment record could not be updated.",
      );
    }
  }

  return { add, remove, send, reselect, uploads, error, hashing };
}

export function EditorAttachments({
  disabled,
  controller,
}: {
  disabled: boolean;
  controller: ReturnType<typeof useEditorAttachments>;
}) {
  const picker = useRef<HTMLInputElement>(null);
  return (
    <div className="editor-attachments">
      <Input
        ref={picker}
        type="file"
        hidden
        multiple
        disabled={disabled || controller.hashing}
        onChange={(event) => {
          if (event.currentTarget.files)
            controller.add(event.currentTarget.files);
          event.currentTarget.value = "";
        }}
      />
      <Button
        variant="ghost"
        size="sm"
        disabled={disabled || controller.hashing}
        onClick={() => picker.current?.click()}
      >
        <PaperclipIcon data-icon="inline-start" /> Attach files
      </Button>
      {controller.error && <span role="alert">{controller.error}</span>}
      {controller.uploads.length > 0 && (
        <ul aria-label="Attachment uploads">
          {controller.uploads.map((upload) => (
            <li key={upload.id}>
              <span role={upload.error ? "alert" : "status"}>
                {upload.error
                  ? `${upload.name}: ${upload.error}`
                  : upload.file
                    ? `Uploading ${upload.name}…`
                    : `Reselect ${upload.name} to recover its saved upload.`}
              </span>
              {!upload.file && (
                <Input
                  type="file"
                  aria-label={`Reselect ${upload.name}`}
                  disabled={disabled || controller.hashing}
                  onChange={(event) => {
                    const file = event.currentTarget.files?.[0];
                    event.currentTarget.value = "";
                    if (file) void controller.reselect(upload, file);
                  }}
                />
              )}
              {upload.file && (
                <Button
                  variant="ghost"
                  size="sm"
                  disabled={disabled || controller.hashing}
                  onClick={() => void controller.send(upload)}
                >
                  Retry
                </Button>
              )}
              <Button
                variant="ghost"
                size="icon-sm"
                aria-label={`Remove ${upload.name}`}
                disabled={disabled || controller.hashing}
                onClick={() => controller.remove(upload)}
              >
                <XIcon />
              </Button>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
