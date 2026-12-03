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
import { RequestIdentity, useRequestLifetime } from "@/lib/request-lifetime";
import { repoHref } from "@/lib/repository-route";
import type { Release } from "./api";
import {
  clearReleaseDraft,
  listReleaseDrafts,
  matchesReleaseReceipt,
  releaseDraftEvent,
  releaseJournal,
  type ReleaseIntent,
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
  submit: (intent: ReleaseIntent) => Promise<Release | undefined>;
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
  const capture = useRequestLifetime();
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
  async function send(intent: ReleaseIntent) {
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
  return (
    <Context
      value={{
        locked:
          !!current.current || !!saved.raw || !!saved.error || mutation.pending,
        pending: mutation.pending,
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
          current.current ? send(current.current) : Promise.resolve(undefined),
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
  const [, refresh] = useState(0);
  const [error, setError] = useState<string>();
  const [discard, setDiscard] = useState<string | null>(null);
  useEffect(() => {
    const changed = () => refresh((value) => value + 1);
    window.addEventListener(releaseDraftEvent, changed);
    return () => window.removeEventListener(releaseDraftEvent, changed);
  }, []);
  if (!account) return null;
  let drafts: ReturnType<typeof listReleaseDrafts> = [];
  let storageError: string | undefined;
  try {
    drafts = listReleaseDrafts(account);
  } catch {
    storageError =
      "Release draft storage is unavailable. Allow browser storage and retry.";
  }
  if (
    !drafts.length &&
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
      icon={<TagIcon aria-hidden="true" />}
      description="Saved in this tab. Opening or retrying a release requires current repository access."
    >
      {failure && (
        <div className="grid gap-2 border-b px-4 py-3">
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
              {commands.intent?.body.tag_name ??
                "Unreadable release submission"}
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
              : "The release or tag may already exist. Retry the saved submission to recover its outcome."}
          </p>
          <div className="flex flex-wrap items-center gap-2">
            {commands.intent && (
              <Button
                size="sm"
                disabled={commands.pending}
                onClick={() => void commands.retry()}
              >
                Retry saved release submission
              </Button>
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
          {commands.intent && (
            <RecoveryDetails
              label="Submission details"
              values={[["Target commit", commands.intent.body.target_oid]]}
            />
          )}
          {discard === commands.raw && (
            <Alert variant="destructive">
              <AlertDescription>
                Discard removes this tab’s copy only. Check whether the release
                or tag already exists before submitting again.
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
      {drafts.map((draft) => {
        const repo =
          draft.record &&
          repositories.find((repo) => repo.id === draft.record?.repo.id);
        return (
          <div
            key={draft.key}
            className="flex flex-wrap items-center justify-between gap-2 border-t px-4 py-3"
          >
            <div className="min-w-0">
              <p className="font-medium wrap-anywhere">
                {draft.record
                  ? draft.record.data.title || "Untitled release"
                  : "Unreadable release draft"}
              </p>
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
                    href={repoHref(repo, { view: "releases", action: "new" })}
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
                    if (!clearReleaseDraft(draft))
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
