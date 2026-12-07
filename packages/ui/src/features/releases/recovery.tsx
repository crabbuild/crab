import {
  createContext,
  useContext,
  useEffect,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { useMutation } from "@/components/discussion/mutations";
import { Link } from "@/components/navigation/link";
import { TagIcon } from "@primer/octicons-react";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import {
  RecoveryDetails,
  RecoveryPanel,
} from "@/components/request/recovery-panel";
import { Button } from "@/components/ui/button";
import { endpoint, type Repository } from "@/lib/api";
import {
  RequestIdentity,
  RequestSession,
  useRequestLifetime,
} from "@/lib/request-lifetime";
import { repoHref } from "@/lib/repository-route";
import { uploadReleaseAsset, removeReleaseAsset, type Release } from "./api";
import { ReleaseEditComparison } from "./edit-recovery";
import { hashFile } from "@/lib/file-identity";
import { Input } from "@/components/ui/input";
import {
  clearReleaseDraft,
  listReleaseDrafts,
  matchesReleaseReceipt,
  releaseDraftEvent,
  releaseJournal,
  type ReleaseIntent,
  type ReleaseCreateIntent,
  type ReleaseAssetIntent,
  isAssetIntent,
  isEditIntent,
  type ReleaseEditIntent,
  matchesAssetReceipt,
  type ReleaseEditDraftChange,
  type ReleaseEditDraftRecord,
  type ReleaseDraftCheckpoint,
} from "./recovery-storage";

function load(account: string | null) {
  let raw: string | null = null;
  try {
    raw = account ? releaseJournal.raw(account) : null;
    return {
      raw,
      intent: account ? releaseJournal.read(account) : null,
      error: undefined as string | undefined,
    };
  } catch (cause) {
    return {
      raw,
      intent: null,
      error:
        cause instanceof Error
          ? cause.message
          : "Release recovery storage is unavailable.",
    };
  }
}
interface Commands {
  locked: boolean;
  pending: boolean;
  error?: string;
  raw: string | null;
  intent: ReleaseIntent | null;
  confirmed: Release | null;
  unsent: boolean;
  retry: () => Promise<Release | undefined>;
  reload: () => void;
  discard: (raw: string) => void;
  submit: (intent: ReleaseCreateIntent) => Promise<Release | undefined>;
  submitEdit: (intent: ReleaseEditIntent) => Promise<Release | undefined>;
  submitAssets: (
    intent: ReleaseAssetIntent,
    files: File[],
  ) => Promise<Release | undefined>;
  retryAssets: (files: File[]) => Promise<Release | undefined>;
  cancelAssets: () => Promise<void>;
}
const Context = createContext<Commands | null>(null);
export function ReleaseRecoveryProvider({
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
  const [confirmed, setConfirmed] = useState<Release | null>(null);
  const current = useRef(saved.intent);
  const hashing = useRef<AbortController | null>(null);
  const capture = useRequestLifetime({
    reset: () => {
      hashing.current?.abort();
      setAssetPending(false);
    },
  });
  const [assetPending, setAssetPending] = useState(false);
  useEffect(() => () => hashing.current?.abort(), []);
  const busy = useRef<ReturnType<typeof capture> | null>(null);
  function reload() {
    const next = load(account);
    current.current = next.intent;
    setSaved(next);
  }
  useEffect(() => {
    if (!saved.intent) return;
    const preserve = (event: BeforeUnloadEvent) => event.preventDefault();
    window.addEventListener("beforeunload", preserve);
    return () => window.removeEventListener("beforeunload", preserve);
  }, [saved.intent]);
  async function send(intent: ReleaseCreateIntent) {
    if (intent.account !== account || busy.current?.current()) return;
    const operation = capture();
    busy.current = operation;
    try {
      const result = await mutation.run<Release>(
        endpoint(intent.repo, "releases"),
        "POST",
        intent.body,
        intent.repo,
        {
          prepared: intent.prepared,
          current: operation.current,
          save: () => {
            releaseJournal.save(intent);
            setSaved({
              intent,
              raw: releaseJournal.raw(intent.account),
              error: undefined,
            });
          },
        },
      );
      // Only the successful reply to these exact bytes settles creation. A
      // permission/tag conflict or generic rejection marker cannot erase intent.
      if (!operation.current() || !result) return;
      if (!matchesReleaseReceipt(result, intent)) {
        setSaved((old) => ({
          ...old,
          error:
            "The reply did not identify the saved release target. Keep the original submission and retry recovery.",
        }));
        return;
      }
      setConfirmed(result);
      // The global receipt may settle after its editor unmounts. Exact raw
      // comparisons protect a newer draft and a replacement command from cleanup.
      clearReleaseDraft(intent.draft);
      releaseJournal.remove(intent);
      current.current = null;
      setSaved({ intent: null, raw: null, error: undefined });
      return result;
    } catch (cause) {
      if (!operation.current()) return;
      setSaved((old) => ({
        ...old,
        error:
          cause instanceof Error
            ? cause.message
            : "Release recovery storage is unavailable.",
      }));
    } finally {
      if (busy.current === operation) busy.current = null;
    }
  }
  async function sendEdit(intent: ReleaseEditIntent) {
    if (intent.account !== account || busy.current?.current()) return;
    const operation = capture();
    busy.current = operation;
    try {
      const result = await mutation.run<Release>(
        endpoint(intent.repo, `releases/${intent.release}`),
        "PATCH",
        intent.body,
        intent.repo,
        {
          prepared: intent.prepared,
          current: operation.current,
          save: () => {
            releaseJournal.save(intent);
            setSaved({
              intent,
              raw: releaseJournal.raw(intent.account),
              error: undefined,
            });
          },
        },
      );
      if (!operation.current() || !result) return;
      // Only this awaited successful PATCH can acknowledge the CAS proposal.
      // A later GET with identical fields cannot establish historical ownership.
      if (
        result.number !== intent.release ||
        result.tag_name !== intent.tag ||
        result.version !== intent.body.version + 1 ||
        result.title !== intent.body.title.trim() ||
        result.body !== intent.body.body ||
        result.prerelease !== intent.body.prerelease ||
        result.draft !== intent.body.draft
      )
        throw new Error(
          "The reply did not confirm the exact saved release edit. Keep the original proposal for comparison.",
        );
      setConfirmed(result);
      clearReleaseDraft(intent.draft);
      releaseJournal.remove(intent);
      current.current = null;
      setSaved({ intent: null, raw: null, error: undefined });
      return result;
    } catch (cause) {
      if (operation.current())
        setSaved((old) => ({
          ...old,
          error:
            cause instanceof Error
              ? cause.message
              : "Keep the original release edit for comparison.",
        }));
    } finally {
      if (busy.current === operation) busy.current = null;
    }
  }
  function retain(intent: ReleaseAssetIntent) {
    releaseJournal.save(intent);
    current.current = intent;
    setSaved({
      intent,
      raw: releaseJournal.raw(intent.account),
      error: undefined,
    });
  }
  async function sendAssets(intent: ReleaseAssetIntent, files: File[]) {
    if (intent.account !== account || busy.current?.current()) return;
    const operation = capture();
    busy.current = operation;
    setAssetPending(true);
    try {
      if (
        files.length !== intent.files.length ||
        !intent.files.every(
          (item, index) =>
            files[index]?.name === item.name &&
            files[index].size === item.size &&
            (files[index].type || "application/octet-stream") ===
              item.content_type,
        )
      )
        throw new Error(
          "Reselect every original file in the saved order with the same name, type and bytes.",
        );
      // The producer/reselection owner has already hashed these immutable Files.
      // Checkpoint the whole manifest before the first request can escape.
      retain(intent);
      let result: Release | undefined;
      for (let index = 0; index < intent.files.length; index++) {
        operation.check();
        result = await uploadReleaseAsset(
          intent.repo,
          csrf,
          intent,
          intent.files[index],
          files[index],
          operation,
        );
        operation.check();
        if (!matchesAssetReceipt(result, intent, intent.files[index]))
          throw new Error(
            "The response did not prove the exact saved asset. Keep the original manifest for recovery.",
          );
      }
      if (!result) return;
      setConfirmed(result);
      releaseJournal.remove(intent);
      current.current = null;
      setSaved({ intent: null, raw: null, error: undefined });
      return result;
    } catch (cause) {
      if (operation.current())
        setSaved((old) => ({
          ...old,
          error:
            cause instanceof Error
              ? cause.message
              : "The asset outcome is unknown. Keep the manifest and retry only the original files.",
        }));
    } finally {
      if (busy.current === operation) {
        busy.current = null;
        if (operation.current()) setAssetPending(false);
      }
    }
  }
  async function reselectAssets(files: File[]) {
    const intent = current.current;
    if (!intent || !isAssetIntent(intent) || busy.current?.current()) return;
    const controller = new AbortController();
    const operation = capture(() => !controller.signal.aborted);
    busy.current = operation;
    hashing.current?.abort();
    hashing.current = controller;
    setAssetPending(true);
    try {
      if (files.length !== intent.files.length)
        throw new Error("Reselect every saved file in its original order.");
      for (let index = 0; index < files.length; index++) {
        const item = intent.files[index];
        const file = files[index];
        if (
          file.name !== item.name ||
          file.size !== item.size ||
          (file.type || "application/octet-stream") !== item.content_type ||
          (await hashFile(file, controller.signal)) !== item.sha256
        )
          throw new Error(
            "The selected file differs from the saved name, type, size or SHA256. No upload was sent.",
          );
        operation.check();
      }
      operation.check();
      if (busy.current === operation) busy.current = null;
      return await sendAssets(intent, files);
    } catch (cause) {
      if (operation.current())
        setSaved((old) => ({
          ...old,
          error:
            cause instanceof Error
              ? cause.message
              : "The original files could not be verified. No upload was sent.",
        }));
    } finally {
      if (busy.current === operation) busy.current = null;
      if (hashing.current === controller) {
        hashing.current = null;
        if (operation.current()) setAssetPending(false);
      }
    }
  }
  async function cancelAssets() {
    const intent = current.current;
    if (!intent || !isAssetIntent(intent) || busy.current?.current()) return;
    const operation = capture();
    busy.current = operation;
    setAssetPending(true);
    try {
      // Cancellation is a new reviewed negative, never a rebase of the saved
      // positive versions. The exact CIDs also fence a not-yet-arrived POST.
      for (const file of intent.files) {
        const response = await operation.fetch(
          endpoint(intent.repo, `releases/${intent.release}`),
          { headers: { "X-Crab-Repository-Id": intent.repo.id } },
        );
        const release: Release = await operation.read(() => response.json());
        operation.check();
        if (!response.ok || release.number !== intent.release)
          throw new Error(
            "Current release access is required to cancel these exact requests.",
          );
        if (
          !window.confirm(
            `Cancel or remove ${file.name} from release #${intent.release} at version ${release.version}? An upload may already have completed.`,
          )
        )
          return;
        await removeReleaseAsset(
          intent.repo,
          csrf,
          release,
          file.request_id,
          operation,
        );
        operation.check();
      }
      releaseJournal.remove(intent);
      current.current = null;
      setSaved({ intent: null, raw: null, error: undefined });
    } catch (cause) {
      if (operation.current())
        setSaved((old) => ({
          ...old,
          error:
            cause instanceof Error
              ? cause.message
              : "Cancellation may have completed. The exact original requests are retained.",
        }));
    } finally {
      if (busy.current === operation) {
        busy.current = null;
        if (operation.current()) setAssetPending(false);
      }
    }
  }
  return (
    <Context
      value={{
        locked:
          !!current.current ||
          !!saved.raw ||
          !!saved.error ||
          mutation.pending ||
          assetPending,
        pending: mutation.pending || assetPending,
        error: saved.error ?? mutation.error,
        raw:
          saved.raw ??
          (saved.intent
            ? JSON.stringify({ format: 1, intent: saved.intent })
            : null),
        intent: saved.intent,
        confirmed,
        unsent: !!saved.intent && saved.raw === null,
        reload,
        retry: () =>
          current.current &&
          !isAssetIntent(current.current) &&
          !isEditIntent(current.current)
            ? send(current.current)
            : Promise.resolve(undefined),
        discard: (raw) => {
          if (!account || busy.current?.current()) return;
          try {
            if (saved.raw === null && saved.intent) {
              // Failed checkpointing can leave only an in-memory copy. Never
              // discard a record another writer saved while storage was blocked.
              if (
                releaseJournal.raw(account) !== null ||
                raw !== JSON.stringify({ format: 1, intent: saved.intent })
              )
                throw new Error(
                  "The saved release submission changed. Reload before discarding it.",
                );
            } else releaseJournal.discardRaw(account, raw);
            current.current = null;
            setSaved({ intent: null, raw: null, error: undefined });
            setConfirmed(null);
            mutation.reset();
          } catch (cause) {
            setSaved((old) => ({
              ...old,
              error:
                cause instanceof Error
                  ? cause.message
                  : "The release submission could not be discarded.",
            }));
          }
        },
        submitAssets: (intent, files) => {
          if (
            intent.account !== account ||
            current.current ||
            saved.raw ||
            saved.error ||
            busy.current?.current()
          )
            return Promise.resolve(undefined);
          current.current = intent;
          setSaved({ intent, raw: null, error: undefined });
          setConfirmed(null);
          return sendAssets(intent, files);
        },
        retryAssets: reselectAssets,
        cancelAssets,
        submitEdit: (intent) => {
          if (
            intent.account !== account ||
            current.current ||
            saved.raw ||
            saved.error ||
            busy.current?.current()
          )
            return Promise.resolve(undefined);
          current.current = intent;
          setSaved({ intent, raw: null, error: undefined });
          setConfirmed(null);
          return sendEdit(intent);
        },
        submit: (intent) => {
          if (
            intent.account !== account ||
            current.current ||
            saved.raw ||
            saved.error ||
            busy.current?.current()
          )
            return Promise.resolve(undefined);
          current.current = intent;
          setSaved({ intent, raw: null, error: undefined });
          setConfirmed(null);
          return send(intent);
        },
      }}
    >
      {children}
    </Context>
  );
}
export function useReleaseCommands() {
  const value = useContext(Context);
  if (!value) throw new Error("Release recovery provider is missing");
  return value;
}
export function ReleaseRecovery({
  repositories,
}: {
  repositories: Repository[];
}) {
  const account = useContext(RequestIdentity);
  const commands = useReleaseCommands();
  const session = useContext(RequestSession);
  const selectionOwner = JSON.stringify([account, session?.key]);
  const selection = useRef({ owner: selectionOwner, files: [] as File[] });
  if (selection.current.owner !== selectionOwner)
    selection.current = { owner: selectionOwner, files: [] };
  const [volatile, setVolatile] = useState<
    (ReleaseDraftCheckpoint & {
      owner: object;
      record: ReleaseEditDraftRecord;
    })[]
  >([]);
  const [, refresh] = useState(0);
  const [error, setError] = useState<string>();
  const [discard, setDiscard] = useState<string | null>(null);
  useEffect(() => {
    const changed = (event: Event) => {
      const detail = (event as CustomEvent<ReleaseEditDraftChange>).detail;
      if (detail)
        setVolatile((old) => {
          // Replace failed keystrokes only for their exact ephemeral editor owner;
          // another editor's retained original remains independently exportable.
          const rest = old.filter(
            (row) =>
              row.key !== detail.key ||
              (row.content !== detail.content &&
                (!detail.owner || row.owner !== detail.owner)),
          );
          return detail.volatile && detail.owner && detail.record
            ? [
                ...rest,
                {
                  key: detail.key,
                  content: detail.content,
                  owner: detail.owner,
                  record: detail.record,
                },
              ]
            : rest;
        });
      refresh((value) => value + 1);
    };
    window.addEventListener(releaseDraftEvent, changed);
    return () => window.removeEventListener(releaseDraftEvent, changed);
  }, []);
  useEffect(() => {
    if (!volatile.length) return;
    const preserve = (event: BeforeUnloadEvent) => event.preventDefault();
    window.addEventListener("beforeunload", preserve);
    return () => window.removeEventListener("beforeunload", preserve);
  }, [volatile.length]);
  if (!account) return null;
  let drafts: ReturnType<typeof listReleaseDrafts> = [];
  let storageError: string | undefined;
  try {
    drafts = listReleaseDrafts(account);
  } catch {
    storageError =
      "Release draft storage is unavailable. Allow browser storage and retry.";
  }
  const visibleDrafts = [
    ...drafts.map((row) => ({
      ...row,
      volatile: false,
      owner: undefined as object | undefined,
    })),
    ...volatile
      .filter((row) => row.record.account === account)
      .map((row) => ({ ...row, volatile: true })),
  ];
  if (
    !visibleDrafts.length &&
    !commands.raw &&
    !commands.error &&
    !commands.confirmed &&
    !error &&
    !storageError
  )
    return null;
  const failure = storageError || error || commands.error;
  return (
    <RecoveryPanel
      title="Saved release work"
      label="Release work"
      icon={<TagIcon size={14} aria-hidden="true" />}
      alert={!!failure || visibleDrafts.some((draft) => draft.volatile)}
      description="Saved in this tab. Opening or retrying a release requires current repository access."
    >
      {failure && (
        <div className="grid gap-2 px-4 py-3">
          <Alert variant="destructive">
            <AlertDescription className="wrap-anywhere">
              {failure}
            </AlertDescription>
          </Alert>
          {(storageError || !commands.intent) && (
            <Button
              className="w-fit"
              size="sm"
              variant="outline"
              disabled={commands.pending}
              onClick={() => {
                commands.reload();
                setError(undefined);
                refresh((value) => value + 1);
              }}
            >
              Retry release storage
            </Button>
          )}
        </div>
      )}
      {commands.confirmed && (
        <div
          className="flex flex-wrap items-center gap-2 px-4 py-3"
          role="status"
        >
          <Badge variant="success">Confirmed</Badge>
          <span className="wrap-anywhere">
            Release #{commands.confirmed.number} · {commands.confirmed.tag_name}
          </span>
          <Button asChild size="sm" variant="ghost">
            <a
              download="crab-release-result.json"
              href={`data:application/json;charset=utf-8,${encodeURIComponent(JSON.stringify(commands.confirmed))}`}
            >
              Export confirmed release result
            </a>
          </Button>
        </div>
      )}
      {commands.raw && (
        <div className="grid gap-2 px-4 py-3">
          <div className="flex min-w-0 flex-wrap items-center gap-2">
            <strong className="font-medium wrap-anywhere">
              {commands.intent
                ? isAssetIntent(commands.intent)
                  ? `Release #${commands.intent.release} · ${commands.intent.files.length} asset(s)`
                  : isEditIntent(commands.intent)
                    ? `Release #${commands.intent.release} · edit at version ${commands.intent.body.version}`
                    : commands.intent.body.tag_name
                : "Unreadable release submission"}
            </strong>
            {commands.intent && (
              <span className="text-muted-foreground wrap-anywhere">
                {commands.intent.repo.owner}/{commands.intent.repo.name}
              </span>
            )}
            <Badge variant="warning">
              {commands.unsent ? "Unsent" : "Outcome unknown"}
            </Badge>
          </div>
          <p className="max-w-prose text-muted-foreground">
            {commands.unsent
              ? "Crab couldn’t save the recovery record. Export your input before leaving."
              : commands.intent && isAssetIntent(commands.intent)
                ? "An upload may already have attached. Reselect the original files and explicitly retry, or cancel or remove the saved request IDs. Access denials retain the manifest."
                : commands.intent && isEditIntent(commands.intent)
                  ? "The edit may already have committed. Compare current state with the original proposal; matching values cannot prove which request wrote them. The original is retained and is never replayed automatically."
                  : "The release or tag may already exist. Retry the saved submission to recover its outcome."}
          </p>
          <div className="flex flex-wrap items-center gap-2">
            {commands.intent && isEditIntent(commands.intent) ? (
              <ReleaseEditComparison
                intent={commands.intent}
                disabled={commands.pending}
              />
            ) : commands.intent && isAssetIntent(commands.intent) ? (
              <div className="grid gap-2">
                <p>
                  Reselect every original file in order. Name, type, size and
                  SHA256 must match before any retry. Current release changes do
                  not alter saved versions.
                </p>
                <Input
                  type="file"
                  multiple
                  aria-label="Reselect original release assets"
                  disabled={commands.pending}
                  onChange={(event) => {
                    const files = Array.from(event.currentTarget.files ?? []);
                    event.currentTarget.value = "";
                    selection.current.files = files;
                    refresh((value) => value + 1);
                  }}
                />
                <div className="flex flex-wrap gap-2">
                  <Button
                    size="sm"
                    disabled={
                      commands.pending || !selection.current.files.length
                    }
                    onClick={() =>
                      void commands.retryAssets(selection.current.files)
                    }
                  >
                    Retry original asset uploads
                  </Button>
                  <Button
                    size="sm"
                    variant="outline"
                    disabled={commands.pending}
                    onClick={() => void commands.cancelAssets()}
                  >
                    Cancel or remove saved asset requests
                  </Button>
                </div>
              </div>
            ) : (
              commands.intent && (
                <Button
                  size="sm"
                  disabled={commands.pending}
                  onClick={() => void commands.retry()}
                >
                  Retry saved release submission
                </Button>
              )
            )}
            <Button asChild size="sm" variant="ghost">
              <a
                download="crab-release-submission.json"
                href={`data:application/json;charset=utf-8,${encodeURIComponent(commands.raw)}`}
              >
                Export release submission
              </a>
            </Button>
            {discard !== commands.raw && (
              <Button
                size="sm"
                variant="ghost"
                disabled={commands.pending}
                onClick={() => setDiscard(commands.raw)}
              >
                Discard release submission
              </Button>
            )}
          </div>
          {commands.intent &&
            !isAssetIntent(commands.intent) &&
            !isEditIntent(commands.intent) && (
              <RecoveryDetails
                label="Submission details"
                values={[["Target commit", commands.intent.body.target_oid]]}
              />
            )}
          {discard === commands.raw && (
            <Alert variant="destructive">
              <AlertDescription>
                Discard removes local recovery only. It does not cancel an
                upload, release, tag or late edit. Inspect current server state
                before starting another edit; discarding cannot cancel an
                in-flight PATCH.
              </AlertDescription>
              <div className="mt-2 flex flex-wrap gap-2">
                <Button
                  size="sm"
                  variant="destructive"
                  disabled={commands.pending}
                  onClick={() => {
                    commands.discard(discard);
                    setDiscard(null);
                  }}
                >
                  Confirm discard release submission
                </Button>
                <Button
                  size="sm"
                  variant="outline"
                  onClick={() => setDiscard(null)}
                >
                  Keep release submission
                </Button>
              </div>
            </Alert>
          )}
        </div>
      )}
      {visibleDrafts.map((draft, index) => {
        const edit =
          draft.record && "kind" in draft.record ? draft.record : null;
        const repo =
          draft.record &&
          repositories.find((repo) => repo.id === draft.record?.repo.id);
        return (
          <div
            key={`${draft.key}:${draft.volatile ? "unsaved" : "saved"}:${index}`}
            className="flex flex-wrap items-center justify-between gap-2 px-4 py-3"
          >
            <div className="min-w-0">
              <p className="font-medium wrap-anywhere">
                {draft.record
                  ? draft.record.data.title || "Untitled release"
                  : "Unreadable release draft"}
              </p>
              {draft.volatile && (
                <p role="status">
                  Not saved. This proposal is available in memory only; export
                  it before reloading or closing this tab.
                </p>
              )}
              {edit && (
                <p>
                  Release edit #{edit.release} · original version{" "}
                  {edit.data.version}
                </p>
              )}
              {edit &&
                !(
                  commands.intent &&
                  isEditIntent(commands.intent) &&
                  commands.intent.repo.id === edit.repo.id &&
                  commands.intent.release === edit.release
                ) && (
                  <ReleaseEditComparison
                    intent={{
                      repo: edit.repo,
                      release: edit.release,
                      tag: edit.tag,
                      body: edit.data,
                      prepared: JSON.stringify(edit.data),
                    }}
                    disabled={commands.pending}
                  />
                )}
              {draft.record && (
                <p className="text-muted-foreground wrap-anywhere">
                  {draft.record.repo.owner}/{draft.record.repo.name}
                </p>
              )}
            </div>
            <div className="flex flex-wrap items-center gap-2">
              {repo && (
                <Button asChild size="sm" variant="outline">
                  <Link
                    href={repoHref(
                      repo,
                      edit
                        ? {
                            view: "releases",
                            release: edit.tag,
                            action: "edit",
                          }
                        : { view: "releases", action: "new" },
                    )}
                  >
                    Open saved release draft
                  </Link>
                </Button>
              )}
              <Button asChild size="sm" variant="ghost">
                <a
                  download="crab-release-draft.json"
                  href={`data:application/json;charset=utf-8,${encodeURIComponent(draft.content)}`}
                >
                  Export release draft
                </a>
              </Button>
              <Button
                size="sm"
                variant="ghost"
                disabled={commands.pending}
                onClick={() => {
                  try {
                    if (draft.volatile) {
                      setVolatile((old) =>
                        old.filter(
                          (row) =>
                            row.owner !== draft.owner ||
                            row.key !== draft.key ||
                            row.content !== draft.content,
                        ),
                      );
                    } else if (!clearReleaseDraft(draft))
                      throw new Error(
                        "The release draft changed. Review its latest copy before discarding.",
                      );
                    setError(undefined);
                  } catch (cause) {
                    setError(
                      cause instanceof Error
                        ? cause.message
                        : "The release draft could not be discarded.",
                    );
                  }
                }}
              >
                Discard release draft
              </Button>
            </div>
          </div>
        );
      })}
    </RecoveryPanel>
  );
}
