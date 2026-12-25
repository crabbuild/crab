import { useContext, useEffect, useRef, useState } from "react";
import type { Repository } from "@/lib/api";
import { RequestIdentity, useRequestLifetime } from "@/lib/request-lifetime";
import {
  UNBORN_HEAD,
  FileDraftError,
  fileDraftKey,
  fileDraftEvent,
  readFileDraft,
  saveFileDraft,
  type FileDraftSource,
  type FileDraftData,
  type FileDraftCheckpoint,
} from "./draft";

export function useFileDraft(
  repo: Repository,
  source: FileDraftSource,
  initialContent: string,
) {
  const account = useContext(RequestIdentity);
  // The first branch has no base for a pull request. Receive enforces
  // protection once a branch exists, including a concurrent first push.
  const protectedBranch =
    source.head !== UNBORN_HEAD &&
    repo.protected_branches.some(
      (rule) => `refs/heads/${rule.branch}` === source.branch,
    );
  const initial: FileDraftData = {
    name: source.head === UNBORN_HEAD ? "README.md" : "",
    content: initialContent,
    message: "",
    mode: protectedBranch ? "pull" : "direct",
    new_branch: "",
  };
  const key = account ? fileDraftKey(account, repo.id, source) : "";
  const capture = useRequestLifetime({ scope: key, route: true });
  const owner = useRef({ key });
  if (owner.current.key !== key) owner.current = { key };
  function load() {
    try {
      const saved = account ? readFileDraft(account, repo.id, source) : null;
      return {
        key,
        data: saved?.record.data ?? initial,
        checkpoint: saved?.checkpoint ?? null,
        touched: !!saved,
        error: undefined as string | undefined,
      };
    } catch {
      return {
        key,
        data: initial,
        checkpoint: null,
        touched: false,
        error:
          "File draft storage is unavailable or contains an unreadable original. Export its retained record; allow storage or explicitly discard the original before submitting.",
      };
    }
  }
  const [state, setState] = useState(load);
  const current = useRef(state);
  if (state.key !== key) {
    const next = load();
    current.current = next;
    setState(next);
  } else current.current = state;
  useEffect(() => {
    const removed = (event: Event) => {
      const checkpoint = (
        event as CustomEvent<FileDraftCheckpoint & { removed?: boolean }>
      ).detail;
      const old = current.current;
      if (!checkpoint?.removed || checkpoint.key !== key) return;
      const visible = JSON.stringify({
        format: 1,
        account,
        repo: { id: repo.id, owner: repo.owner, name: repo.name },
        source,
        data: old.data,
      });
      if (
        old.error &&
        old.checkpoint?.content === checkpoint.content &&
        visible !== checkpoint.content
      ) {
        // An ACK may clear the old durable baseline while newer edits could
        // not be saved. Keep those edits and allow a fresh exact save later.
        const next = { ...old, checkpoint: null };
        current.current = next;
        setState(next);
        return;
      }
      if (
        old.error
          ? visible === checkpoint.content
          : old.checkpoint?.content === checkpoint.content
      ) {
        const next = {
          key,
          data: initial,
          checkpoint: null,
          touched: false,
          error: undefined,
        };
        current.current = next;
        setState(next);
      }
    };
    window.addEventListener(fileDraftEvent, removed);
    return () => window.removeEventListener(fileDraftEvent, removed);
  }, [key]);
  function persist(data: FileDraftData) {
    if (!account || !capture().current()) return;
    const old = current.current;
    try {
      const checkpoint = saveFileDraft(
        {
          format: 1,
          account,
          repo: { id: repo.id, owner: repo.owner, name: repo.name },
          source,
          data,
        },
        old.checkpoint?.content ?? null,
        owner.current,
      );
      const next = { key, data, checkpoint, touched: true, error: undefined };
      current.current = next;
      setState(next);
      return checkpoint;
    } catch (cause) {
      const next = {
        ...old,
        data,
        touched: true,
        error:
          cause instanceof FileDraftError
            ? cause.message
            : "The file draft could not be saved. Allow browser storage or free site storage, then retry saving. No file command will be sent until this draft is durable.",
      };
      current.current = next;
      setState(next);
      window.dispatchEvent(
        new CustomEvent(fileDraftEvent, {
          detail: {
            key,
            content: JSON.stringify({
              format: 1,
              account,
              repo: { id: repo.id, owner: repo.owner, name: repo.name },
              source,
              data,
            }),
            volatile: true,
            owner: owner.current,
          },
        }),
      );
    }
  }
  const update = (change: Partial<FileDraftData>) =>
    persist({ ...current.current.data, ...change });
  return {
    data: state.data,
    error: state.error,
    setName: (name: string) => update({ name }),
    setContent: (content: string) => update({ content }),
    setMessage: (message: string) => update({ message }),
    target: {
      mode: state.data.mode,
      newBranch: state.data.new_branch,
      protected: protectedBranch,
      setMode: (mode: "direct" | "pull") => update({ mode }),
      setNewBranch: (new_branch: string) => update({ new_branch }),
    },
    checkpoint: () => persist(current.current.data),
    retry: () => persist(current.current.data),
    // Volatile edits survive storage failures in the mounted form and remain
    // copyable even when no durable key was ever created.
    volatile:
      state.touched && state.error
        ? JSON.stringify({
            format: 1,
            account,
            repo: { id: repo.id, owner: repo.owner, name: repo.name },
            source,
            data: state.data,
          })
        : null,
  };
}
