import { RequestIdentity } from "@/lib/request-lifetime";
import {
  createContext,
  useContext,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { Button } from "@/components/ui/button";
import { RecoveryPanel } from "@/components/request/recovery-panel";
import { useMutation } from "@/components/discussion/mutations";
import { RepoForkedIcon } from "@primer/octicons-react";
import { endpoint, type Repository } from "@/lib/api";
import { forkJournal, type ForkIntent, type ForkUpdate } from "./fork-journal";

interface Commands {
  locked: boolean;
  pending: boolean;
  error?: string;
  intent: ForkIntent | null;
  raw: string | null;
  confirmed: boolean;
  unsent: boolean;
  unreadable: boolean;
  discardUnreadable: (content: string) => void;
  retry: () => Promise<boolean>;
  retryStorage: () => void;
  submit: (
    repo: Repository,
    body: Omit<ForkUpdate, "request_id">,
    current: () => boolean,
  ) => Promise<boolean>;
}
const Context = createContext<Commands | null>(null);
export function ForkCommandsProvider({
  account,
  csrf,
  children,
}: {
  account: string | null;
  csrf: string;
  children: ReactNode;
}) {
  const mutation = useMutation(csrf, null);
  const [intent, setIntent] = useState<ForkIntent | null>(null);
  const [storageError, setStorageError] = useState<string>();
  const [raw, setRaw] = useState<string | null>(null);
  const [unsaved, setUnsaved] = useState<ForkIntent | null>(null);
  const [unreadable, setUnreadable] = useState(false);
  const [confirmed, setConfirmed] = useState(false);
  const active = useRef(true);
  const identity = useRef(account);
  identity.current = account;
  useLayoutEffect(() => {
    active.current = true;
    return () => {
      active.current = false;
    };
  }, []);
  function load() {
    if (!account) return;
    let content: string | null = null;
    try {
      content = forkJournal.raw(account);
      setRaw(content);
      setIntent(forkJournal.read(account));
      setUnreadable(false);
      setStorageError(undefined);
    } catch (cause) {
      setUnreadable(content !== null);
      setStorageError(
        cause instanceof Error
          ? cause.message
          : "Fork recovery storage is unavailable.",
      );
    }
  }
  useEffect(load, [account]);
  async function send(
    captured: ForkIntent,
    ownerCurrent: () => boolean = () => true,
  ) {
    const current = () =>
      active.current && identity.current === captured.account && ownerCurrent();
    if (!current()) return false;
    setStorageError(undefined);
    setConfirmed(false);
    const result = await mutation.run<{ branch: string; commit: string }>(
      endpoint(captured.repo, "fork-sync"),
      "POST",
      captured.body,
      captured.repo,
      {
        prepared: JSON.stringify(captured.body),
        current,
        save: () => {
          forkJournal.save(captured);
          setIntent(captured);
          setRaw(forkJournal.raw(captured.account));
          setUnsaved(null);
        },
      },
    );
    if (!current() || !result) return false;
    if (
      result.branch !== captured.body.branch ||
      result.commit !== captured.body.upstream_oid
    ) {
      setStorageError(
        "The result did not match the saved branch and commit. Retain the original submission and retry recovery.",
      );
      return false;
    }
    setConfirmed(true);
    try {
      forkJournal.remove(captured);
      setIntent(null);
      setRaw(null);
    } catch (cause) {
      setStorageError(
        cause instanceof Error
          ? cause.message
          : "The confirmed fork result could not be cleared.",
      );
    }
    return true;
  }
  return (
    <Context
      value={{
        unsent: !!unsaved && !intent,
        unreadable: unreadable && !intent,
        discardUnreadable: (content) => {
          if (!unreadable || intent || !account || !active.current) return;
          try {
            forkJournal.discardRaw(account, content);
            setUnreadable(false);
            setRaw(null);
            setUnsaved(null);
            setStorageError(undefined);
            mutation.reset();
          } catch (cause) {
            setStorageError(
              cause instanceof Error
                ? cause.message
                : "The saved record could not be discarded.",
            );
          }
        },
        intent,
        raw:
          raw ??
          (unsaved ? JSON.stringify({ format: 1, intent: unsaved }) : null),
        confirmed,
        error: storageError ?? mutation.error,
        pending: mutation.pending,
        locked: !!intent || !!storageError || mutation.pending,
        retryStorage: load,
        retry: () => (intent ? send(intent) : Promise.resolve(false)),
        submit: async (repo, body, current) => {
          if (!account || intent || storageError || mutation.pending)
            return false;
          const captured = {
            account,
            repo: { id: repo.id, owner: repo.owner, name: repo.name },
            body: { ...body, request_id: crypto.randomUUID() },
          };
          setUnsaved(captured);
          return send(captured, current);
        },
      }}
    >
      {children}
    </Context>
  );
}
export function useForkCommands() {
  const commands = useContext(Context);
  if (!commands) throw new Error("Fork command provider is missing");
  const account = useContext(RequestIdentity);
  const identity = useRef(account);
  identity.current = account;
  const mounted = useRef(true);
  // A transition can resolve an old reply before passive disposal runs.
  useLayoutEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  return {
    ...commands,
    current: () => mounted.current && identity.current === account,
    submit: async (repo: Repository, body: Omit<ForkUpdate, "request_id">) => {
      const captured = account;
      const result = await commands.submit(
        repo,
        body,
        () => mounted.current && identity.current === captured,
      );
      // The root command outlives route editors. A recovered result must not close
      // or refresh an editor that unmounted or now belongs to another account.
      return result && mounted.current && identity.current === captured;
    },
  };
}
export function ForkRecovery() {
  const [discard, setDiscard] = useState<string | null>(null);
  const commands = useContext(Context);
  if (!commands || (commands.raw === null && !commands.error)) return null;
  return (
    <RecoveryPanel
      title="Saved fork submission"
      label="Fork submission"
      icon={<RepoForkedIcon size={14} aria-hidden="true" />}
      alert={!!commands.error}
    >
      <div className="grid gap-2.5 px-4 py-3">
        {commands.intent && (
          <p className="font-medium wrap-anywhere">
            {commands.intent.repo.owner}/{commands.intent.repo.name} ·{" "}
            {commands.intent.body.branch} ·{" "}
            {commands.intent.body.fork_oid ?? "absent"} →{" "}
            {commands.intent.body.upstream_oid} · upstream{" "}
            {commands.intent.body.upstream_repository_id}
          </p>
        )}
        <p className="text-muted-foreground">
          {commands.unsent
            ? "No fork request was sent: its checkpoint could not be saved. The captured input remains available for export."
            : commands.confirmed
              ? "The branch result was confirmed. Its checkpoint is retained until cleanup succeeds."
              : "A missing reply does not prove the branch was unchanged. Recover the original submission manually; access and lineage must still match."}
        </p>
        {commands.error && (
          <p role="alert" className="text-destructive">
            {commands.error}
          </p>
        )}
        <div className="flex flex-wrap gap-2">
          {commands.intent ? (
            <Button
              size="sm"
              disabled={commands.pending}
              onClick={() => void commands.retry()}
            >
              Retry saved fork submission
            </Button>
          ) : (
            <Button size="sm" onClick={commands.retryStorage}>
              Retry fork recovery storage
            </Button>
          )}
          {commands.raw !== null && (
            <Button asChild size="sm" variant="ghost">
              <a
                download="crab-fork-submission.json"
                href={`data:application/json;charset=utf-8,${encodeURIComponent(commands.raw)}`}
              >
                Export fork submission
              </a>
            </Button>
          )}
        </div>
        {commands.unreadable && commands.raw !== null && (
          <div className="grid gap-2">
            <p>
              An earlier command may already have committed. Export this
              unreadable record and inspect the server before starting another
              command. Discard removes only local recovery; it cannot undo
              branch changes.
            </p>
            <div className="flex flex-wrap gap-2">
              {discard !== null ? (
                <>
                  <Button
                    size="sm"
                    variant="destructive"
                    onClick={() => {
                      commands.discardUnreadable(discard);
                      setDiscard(null);
                    }}
                  >
                    Confirm discard unreadable fork record
                  </Button>
                  <Button
                    size="sm"
                    variant="ghost"
                    onClick={() => setDiscard(null)}
                  >
                    Keep fork record
                  </Button>
                </>
              ) : (
                <Button
                  size="sm"
                  variant="outline"
                  onClick={() => setDiscard(commands.raw)}
                >
                  Discard unreadable fork record
                </Button>
              )}
            </div>
          </div>
        )}
      </div>
    </RecoveryPanel>
  );
}
