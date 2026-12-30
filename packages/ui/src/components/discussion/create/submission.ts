import type { AttachmentDraft, AttachmentIntent } from "../attachment-draft";
import { RequestIdentity } from "@/lib/request-lifetime";
import { useContext, useMemo, useRef, useState } from "react";
import { endpoint, type Repository } from "@/lib/api";
import { useMutation } from "../mutations";
import type { CreationSelection } from "./metadata";
import {
  readRecord,
  writeRecord,
  removeRecord,
  recordKey,
  type Draft,
  type CreationRecord,
  type Kind,
} from "./storage";

export interface TemplateGrant {
  expires_at_ms: number;
  proof: string;
  source?: string;
}
export interface Input {
  title: string;
  body: string;
  metadata: CreationSelection;
  template_grant?: TemplateGrant;
  draft?: boolean;
  base_ref?: string;
  head_ref?: string;
  head_repository?: string;
  expected?: { base_oid: string; head_oid: string };
}
const storageFailure =
  "The browser could not save this recovery record. Copy or export your draft, allow site storage, then retry. No new changes were sent.";
export function useCreateSubmission<
  T extends { number: number; issue_type_version?: number },
>({
  repo,
  kind,
  csrf,
  initial,
  onCreated,
}: {
  repo: Repository;
  kind: Kind;
  csrf: string;
  initial: Draft;
  onCreated: (saved: T) => void;
}) {
  const account = useContext(RequestIdentity);
  const activeAccount = useRef(account);
  activeAccount.current = account;
  const key = recordKey(account ?? "", repo.id, kind, initial.pull?.link);
  const [loaded] = useState(() => {
    try {
      if (!account)
        throw new Error("Sign in before saving a discussion draft.");
      let record = readRecord(key, account);
      // Only a prepared checkpoint can precede fetch. An interrupted preparation
      // therefore restores editable fields, while preserving the stored draft.
      if (record?.attempt && !record.prepared && !record.completed) {
        const { attempt: _attempt, ...editable } = record;
        record = editable;
      }
      return {
        record,
        content: sessionStorage.getItem(key),
        error: undefined as string | undefined,
      };
    } catch (cause) {
      return {
        record: null,
        content: null,
        error: cause instanceof Error ? cause.message : storageFailure,
      };
    }
  });
  const [record, setRecord] = useState<CreationRecord>(
    () =>
      loaded.record ?? {
        format: 1,
        account: account ?? "",
        repo: { id: repo.id, owner: repo.owner, name: repo.name },
        kind,
        draft: initial,
      },
  );
  const current = useRef(record);
  const attachmentOwner = useRef<object>({});
  const capturedOwner = attachmentOwner.current;
  const attachmentScope = useMemo(
    () => ({ current: () => attachmentOwner.current === capturedOwner }),
    [capturedOwner],
  );
  const content = useRef(loaded.content);
  const initialError = useRef(loaded.error);
  const [storageError, setStorageError] = useState(loaded.error);
  const [validation, setValidation] = useState<string>();
  const mutation = useMutation(csrf, repo);
  const busy = useRef(false);
  const recoveredCompletion = useRef(Boolean(loaded.record?.completed));
  const confirmed = useRef<string | undefined>(undefined);
  function persist(next: CreationRecord) {
    if (!account || activeAccount.current !== account)
      throw new Error("Sign in with the account that started this draft.");
    if (initialError.current) throw new Error(initialError.current);
    const serialized = writeRecord(next, content.current);
    content.current = serialized;
    current.current = next;
    setRecord(next);
    setStorageError(undefined);
  }
  function updateDraft(
    update: Draft | ((draft: Draft) => Draft),
    { startsDraft = true } = {},
  ) {
    if (current.current.attempt || current.current.completed) return;
    const draft =
      typeof update === "function" ? update(current.current.draft) : update;
    const next = { ...current.current, draft };
    current.current = next;
    setRecord(next);
    // What the page fills in, or what is picked only to compare, is no draft yet.
    // Saved alone, it would replace what the next link to this comparison names.
    if (!startsDraft && content.current === null) return;
    try {
      persist(next);
    } catch (cause) {
      setStorageError(
        cause instanceof Error
          ? `${storageFailure} ${cause.message}`
          : storageFailure,
      );
    }
  }
  function clear() {
    if (content.current === null) return;
    removeRecord(key, content.current);
    content.current = null;
  }
  async function submit(input: Input) {
    if (busy.current || record.completed) return;
    if (
      !current.current.attempt &&
      current.current.attachments?.some((item) =>
        input.body.includes(item.placeholder),
      )
    ) {
      setValidation(
        "Wait for attachments to finish, recover the original uploads or remove their placeholders before creating this discussion. No creation request was sent.",
      );
      return;
    }
    const next = current.current.attempt ?? {
      ...input,
      request_id: crypto.randomUUID(),
    };
    const bytes = new TextEncoder();
    const limit = kind === "issues" ? 80 * 1024 : 160 * 1024;
    if (
      !next.title.trim() ||
      /[\u0000-\u001f\u007f-\u009f]/.test(next.title) ||
      bytes.encode(next.body).length > 65536 ||
      next.body.includes("\0") ||
      bytes.encode(JSON.stringify(next)).length > limit
    ) {
      setValidation(
        "Check the title and description length before submitting.",
      );
      return;
    }
    setValidation(undefined);
    busy.current = true;
    try {
      // Retain editable fields as well as the wire command. A storage failure
      // must happen before any creation effect can escape this tab.
      persist({ ...current.current, attempt: next });
      const previouslyPrepared = Boolean(current.current.prepared);
      let checkpointSaved = false;
      const saved = await mutation.run<T>(
        endpoint(current.current.repo, kind),
        "POST",
        next,
        current.current.repo,
        {
          prepared: current.current.prepared,
          current: () => activeAccount.current === account,
          save: (prepared) => {
            persist({ ...current.current, attempt: next, prepared });
            checkpointSaved = true;
          },
        },
      );
      if (!saved || activeAccount.current !== account) {
        if (
          !previouslyPrepared &&
          !checkpointSaved &&
          activeAccount.current === account
        ) {
          // The fetch seam never accepted these bytes. Keep the form editable;
          // a previously prepared uncertain write must remain locked instead.
          const {
            attempt: _attempt,
            prepared: _prepared,
            ...editable
          } = current.current;
          current.current = editable;
          setRecord(editable);
        }
        return;
      }
      if (!Number.isSafeInteger(saved.number) || saved.number < 1)
        throw new Error(
          "The result did not identify the created discussion. Retry the original submission.",
        );
      if (
        kind === "issues" &&
        record.draft.issue &&
        (record.draft.issue.settings.type ||
          record.draft.issue.settings.projects.length)
      ) {
        persist({
          ...current.current,
          completed: {
            number: saved.number,
            issue_type_version: saved.issue_type_version,
            transferred: "transferred" in saved && saved.transferred === true,
          },
        });
      } else clear();
      confirmed.current = next.request_id;
      onCreated(saved);
    } catch (cause) {
      setStorageError(cause instanceof Error ? cause.message : storageFailure);
    } finally {
      busy.current = false;
    }
  }
  const exported = JSON.stringify(current.current);
  let savedExport: string | undefined;
  if (initialError.current) {
    try {
      savedExport = sessionStorage.getItem(key) ?? undefined;
    } catch {
      /* Current form stays exportable if storage is denied. */
    }
  }
  // Every editor in one draft shares a single upload manifest, so the submit
  // guard sees placeholders whichever text field they were dropped into.
  function attachmentDraft(
    write: (draft: Draft, text: string) => Draft,
  ): AttachmentDraft {
    return {
      owner: attachmentScope,
      items: record.attachments ?? [],
      save: (text: string, attachments: AttachmentIntent[]) => {
        if (current.current.attempt || current.current.completed)
          throw new Error(
            "The saved discussion submission is locked. Review its outcome before changing attachments.",
          );
        persist({
          ...current.current,
          draft: write(current.current.draft, text),
          attachments,
        });
      },
    };
  }
  return {
    submit,
    draft: record.draft,
    updateDraft,
    attachments: attachmentDraft((draft, body) => ({ ...draft, body })),
    attachmentDraft,
    completed: record.completed,
    attempt: record.attempt,
    recoveredCompletion: recoveredCompletion.current,
    clear,
    pending: mutation.pending,
    locked: Boolean(record.attempt || record.completed),
    error: validation ?? storageError ?? mutation.error,
    storageError,
    existingPull: mutation.existingPull,
    recovering: Boolean(
      record.attempt && !mutation.rejected && !record.completed,
    ),
    rejected: Boolean(record.attempt && mutation.rejected),
    saved: content.current !== null && !storageError,
    exportContent: exported,
    savedExport,
    retryStorage() {
      try {
        if (initialError.current && account) {
          const restored = readRecord(key, account);
          content.current = sessionStorage.getItem(key);
          if (restored) {
            setStorageError(
              "An earlier saved draft was found. Your current input is still here. Export both records, then reload to open the saved draft; no changes were sent.",
            );
            return;
          }
          initialError.current = undefined;
        }
        persist(current.current);
      } catch (cause) {
        setStorageError(
          cause instanceof Error ? cause.message : storageFailure,
        );
      }
    },
    discard() {
      if (record.attempt && !mutation.rejected) return;
      try {
        const saved = sessionStorage.getItem(key);
        if (saved !== null) removeRecord(key, saved);
        window.location.reload();
      } catch (cause) {
        setStorageError(
          cause instanceof Error ? cause.message : storageFailure,
        );
      }
    },
    review() {
      if (!mutation.rejected) return;
      try {
        const {
          attempt: _attempt,
          prepared: _prepared,
          ...draft
        } = current.current;
        persist(draft);
        mutation.reset();
      } catch (cause) {
        setStorageError(
          cause instanceof Error ? cause.message : storageFailure,
        );
      }
    },
    reset() {
      try {
        // Completion callbacks run before submit drains; reset follows exact
        // confirmation and settings finish/discard. One record CAS preserves
        // concurrent drafts and leaves uncertain/rejected attempts immutable.
        if (
          !current.current.attempt ||
          (!current.current.completed &&
            confirmed.current !== current.current.attempt.request_id)
        )
          throw new Error(
            "Confirm the original submission before creating another draft.",
          );
        persist({
          format: 1,
          account: account ?? "",
          repo: { id: repo.id, owner: repo.owner, name: repo.name },
          kind,
          draft: initial,
        });
        // Rotate only after the new record is durably saved. Ordinary edits
        // and upload acknowledgements belong to the same ephemeral draft owner.
        attachmentOwner.current = {};
        confirmed.current = undefined;
        recoveredCompletion.current = false;
        setValidation(undefined);
        mutation.reset();
        return true;
      } catch (cause) {
        setStorageError(
          cause instanceof Error ? cause.message : storageFailure,
        );
        return false;
      }
    },
  };
}
