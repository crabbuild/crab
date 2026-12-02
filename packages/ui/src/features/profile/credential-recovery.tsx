import {
  createContext,
  useContext,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { useMutation } from "@/components/discussion/mutations";
import { Button } from "@/components/ui/button";
import type {
  AccountCredentialRequestStatus,
  PersonalTokenCreation,
  S3KeyCreation,
  Session,
} from "@/lib/contracts";
import { useRequestLifetime } from "@/lib/request-lifetime";
import {
  credentialJournal,
  saveCredentialIntent,
  matchesCredentialStatus,
  type CredentialIntent,
  type CredentialFamily,
} from "./credential-recovery-storage";

function load(account: string | null, family: CredentialFamily) {
  const journal = credentialJournal(family);
  let raw: string | null = null;
  try {
    raw = account ? journal.raw(account) : null;
    return {
      raw,
      intent: account ? journal.read(account) : null,
      error: undefined as string | undefined,
    };
  } catch (cause) {
    return {
      raw,
      intent: null,
      error:
        cause instanceof Error
          ? cause.message
          : "Credential recovery storage is unavailable.",
    };
  }
}
type Creation = PersonalTokenCreation | S3KeyCreation;
interface Commands {
  locked: boolean;
  pending: boolean;
  raw: string | null;
  intent: CredentialIntent | null;
  status: AccountCredentialRequestStatus | null;
  error?: string;
  unsent: boolean;
  issue: (intent: CredentialIntent) => Promise<Creation | undefined>;
  inspect: () => Promise<void>;
  cancel: () => Promise<void>;
  reload: () => void;
  discard: (raw: string) => boolean;
}
const Context = createContext<Record<CredentialFamily, Commands> | null>(null);
function useFamilyRecovery(
  family: CredentialFamily,
  account: string | null,
  session: Session,
): Commands {
  const journal = credentialJournal(family);
  const mutation = useMutation(session.csrf ?? "", null);
  const [saved, setSaved] = useState(() => load(account, family));
  const [status, setStatus] = useState<AccountCredentialRequestStatus | null>(
    null,
  );
  const current = useRef(saved.intent);
  const capture = useRequestLifetime();
  const busy = useRef<ReturnType<typeof capture> | null>(null);
  function reload() {
    const next = load(account, family);
    current.current = next.intent;
    setSaved(next);
    setStatus(null);
    mutation.reset();
  }
  async function resolve(action: "status" | "cancel") {
    const intent = current.current;
    if (
      !intent ||
      !session.user ||
      !session.sign_in_id ||
      busy.current?.current()
    )
      return;
    const operation = capture();
    busy.current = operation;
    try {
      const result = await mutation.run<AccountCredentialRequestStatus>(
        `/api/${intent.family}/requests/${action}`,
        "POST",
        intent.body,
        null,
        {
          prepared: intent.prepared,
          save: () => {},
          current: operation.current,
        },
      );
      if (!operation.current() || !result) return;
      if (!matchesCredentialStatus(result, intent))
        throw new Error(
          "The reply did not identify the original credential request. Keep its recovery record.",
        );
      setStatus(result);
    } catch (cause) {
      if (operation.current())
        setSaved((old) => ({
          ...old,
          error:
            cause instanceof Error
              ? cause.message
              : "The credential request could not be inspected.",
        }));
    } finally {
      if (busy.current === operation) busy.current = null;
    }
  }
  const raw =
    saved.raw ??
    (saved.intent ? JSON.stringify({ format: 1, intent: saved.intent }) : null);
  const lostReply =
    mutation.error && mutation.status === undefined && saved.raw !== null;
  const requestError = lostReply
    ? "The issuance outcome is uncertain. Inspect the original credential request, then cancel or revoke it if its secret was not saved. Do not submit issuance again."
    : mutation.error;
  return {
    locked:
      !!saved.raw || !!current.current || !!saved.error || mutation.pending,
    pending: mutation.pending,
    raw,
    intent: saved.intent,
    status,
    error: saved.error ?? requestError,
    unsent: !!saved.intent && saved.raw === null,
    reload,
    inspect: () => resolve("status"),
    cancel: () => resolve("cancel"),
    discard: (content) => {
      if (!account || busy.current?.current()) return false;
      try {
        if (saved.raw === null && saved.intent) {
          if (journal.raw(account) !== null || content !== raw)
            throw new Error(
              "The credential request changed. Reload before discarding it.",
            );
        } else journal.discardRaw(account, content);
        current.current = null;
        setSaved({ intent: null, raw: null, error: undefined });
        setStatus(null);
        mutation.reset();
        return true;
      } catch (cause) {
        setSaved((old) => ({
          ...old,
          error:
            cause instanceof Error
              ? cause.message
              : "The recovery record could not be cleared.",
        }));
        return false;
      }
    },
    issue: async (intent) => {
      if (
        !session.user ||
        !session.sign_in_id ||
        intent.account !== account ||
        intent.family !== family ||
        intent.body.expected_sign_in_id !== session.sign_in_id ||
        current.current ||
        saved.raw ||
        saved.error ||
        busy.current?.current()
      )
        return;
      const operation = capture();
      busy.current = operation;
      current.current = intent;
      setSaved({ intent, raw: null, error: undefined });
      setStatus(null);
      try {
        const result = await mutation.run<Creation>(
          `/api/${intent.family}`,
          "POST",
          intent.body,
          null,
          {
            prepared: intent.prepared,
            current: operation.current,
            save: () => {
              saveCredentialIntent(intent);
              setSaved({
                intent,
                raw: journal.raw(intent.account),
                error: undefined,
              });
            },
          },
        );
        if (!operation.current() || !result) return;
        if (result.state === "existing") {
          if (!matchesCredentialStatus(result.request, intent))
            throw new Error(
              "The reply did not identify the original credential request.",
            );
          setStatus(result.request);
        }
        // Decoding a secret is not proof the mounted form displayed it. Keep
        // the public request until explicit Done/discard, even after issuance.
        return result;
      } catch (cause) {
        if (operation.current())
          setSaved((old) => ({
            ...old,
            error:
              cause instanceof Error
                ? cause.message
                : "The credential request remains uncertain.",
          }));
      } finally {
        if (busy.current === operation) busy.current = null;
      }
    },
  };
}
export function CredentialRecoveryProvider({
  account,
  session,
  children,
}: {
  account: string | null;
  session: Session;
  children: ReactNode;
}) {
  const personal = useFamilyRecovery(
    "personal-access-tokens",
    account,
    session,
  );
  const s3 = useFamilyRecovery("s3-access-keys", account, session);
  return (
    <Context
      value={{ "personal-access-tokens": personal, "s3-access-keys": s3 }}
    >
      {children}
    </Context>
  );
}
export function useCredentialRecovery(family: CredentialFamily) {
  const value = useContext(Context);
  if (!value) throw new Error("Credential recovery provider is missing");
  return value[family];
}
export function CredentialRecovery() {
  return (
    <>
      <FamilyRecovery family="personal-access-tokens" />
      <FamilyRecovery family="s3-access-keys" />
    </>
  );
}
function FamilyRecovery({ family }: { family: CredentialFamily }) {
  const commands = useCredentialRecovery(family);
  const [discard, setDiscard] = useState<string | null>(null);
  if (!commands.raw && !commands.error) return null;
  const state = commands.status?.state;
  return (
    <section
      aria-label={
        family === "personal-access-tokens"
          ? "Saved token request"
          : "Saved S3 key request"
      }
      className="notice mx-auto max-w-6xl space-y-2"
    >
      <h2>Saved credential request</h2>
      <p>
        Saved in this tab for this account. Closing the tab ends local recovery.
        Secrets are never saved or returned again.
      </p>
      {commands.error && <p role="alert">{commands.error}</p>}
      {commands.intent && (
        <p>
          {commands.intent.family === "personal-access-tokens"
            ? "Personal access token"
            : "S3 access key"}{" "}
          · {commands.intent.body.name} · {commands.intent.body.request_id}
        </p>
      )}
      <p>
        {commands.unsent
          ? "The checkpoint could not be saved; no issuance request was sent."
          : "A lost reply may hide an issued credential. Inspect the original request, then cancel or revoke it before starting a new request. Creation is never retried automatically."}
      </p>
      {commands.status && (
        <p role="status">
          Original request: {state}. Credential ID:{" "}
          <code>{commands.status.credential_id}</code>.{" "}
          {state === "absent"
            ? "Absent does not fence a delayed issuance. Cancel this request to prevent it arriving later."
            : state === "active"
              ? "The secret cannot be retrieved. Cancel or revoke this exact credential if it was not saved."
              : state === "pending"
                ? "Issuance is unfinished. Cancel this exact request before creating a replacement."
                : "This request cannot issue a new credential."}
        </p>
      )}
      {commands.intent && (
        <div className="flex flex-wrap gap-2">
          <Button
            disabled={commands.pending}
            onClick={() => void commands.inspect()}
          >
            Inspect original credential request
          </Button>
          <Button
            variant="outline"
            disabled={
              commands.pending || state === "cancelled" || state === "revoked"
            }
            onClick={() => void commands.cancel()}
          >
            Cancel or revoke original credential
          </Button>
        </div>
      )}
      {commands.raw && (
        <div className="flex flex-wrap items-center gap-2">
          <Button asChild variant="ghost">
            <a
              download="crab-credential-request.json"
              href={`data:application/json;charset=utf-8,${encodeURIComponent(commands.raw)}`}
            >
              Export credential request
            </a>
          </Button>
          {discard === commands.raw ? (
            <>
              <p>
                Discard removes local recovery only. It does not cancel a
                delayed request or revoke a credential. Export first if the
                outcome is unknown.
              </p>
              <Button
                variant="destructive"
                disabled={commands.pending}
                onClick={() => {
                  if (discard !== null) commands.discard(discard);
                  setDiscard(null);
                }}
              >
                Confirm discard credential request
              </Button>
              <Button variant="ghost" onClick={() => setDiscard(null)}>
                Keep credential request
              </Button>
            </>
          ) : (
            <Button
              variant="outline"
              disabled={commands.pending}
              onClick={() => setDiscard(commands.raw)}
            >
              Discard credential request
            </Button>
          )}
        </div>
      )}
      <Button
        variant="outline"
        disabled={commands.pending}
        onClick={commands.reload}
      >
        Reload credential recovery
      </Button>
    </section>
  );
}
