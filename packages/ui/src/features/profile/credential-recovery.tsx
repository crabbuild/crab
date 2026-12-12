import {
  createContext,
  useContext,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { useMutation } from "@/components/discussion/mutations";
import { KeyIcon } from "@primer/octicons-react";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import {
  RecoveryDetails,
  RecoveryPanel,
} from "@/components/request/recovery-panel";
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
  const token = family === "personal-access-tokens";
  const state = commands.status?.state;
  const closed = state === "cancelled" || state === "revoked";
  const guidance = commands.unsent
    ? "The checkpoint could not be saved; no issuance request was sent."
    : state === "active"
      ? "The secret can’t be retrieved. Revoke this credential if you didn’t save it."
      : state === "absent" || state === "pending"
        ? "Issuance can still complete later. Cancel this request before creating a replacement."
        : closed
          ? "This request is closed."
          : commands.intent
            ? "Inspect the original request before creating a replacement."
            : "Export the unreadable record before removing it from this tab.";
  return (
    <RecoveryPanel
      title={token ? "Saved token request" : "Saved S3 key request"}
      label={token ? "Token request" : "S3 key request"}
      icon={<KeyIcon size={14} aria-hidden="true" />}
      alert={!!commands.error}
      description="Recovery is available in this tab. Credential secrets aren’t stored here."
    >
      <div className="grid gap-3 px-4 py-3">
        {commands.error && (
          <Alert variant="destructive">
            <AlertDescription className="wrap-anywhere">
              {commands.error}
            </AlertDescription>
          </Alert>
        )}
        <div className="grid gap-1" role="status">
          <div className="flex flex-wrap items-center gap-2">
            {commands.intent && (
              <strong className="font-medium wrap-anywhere">
                {commands.intent.body.name}
              </strong>
            )}
            <Badge variant={closed ? "success" : "warning"}>
              {state
                ? `Original request: ${state}`
                : commands.unsent
                  ? "Unsent"
                  : "Outcome unknown"}
            </Badge>
          </div>
          <p className="max-w-prose text-muted-foreground">{guidance}</p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          {commands.intent && (
            <>
              <Button
                size="sm"
                variant={state ? "outline" : "default"}
                disabled={commands.pending}
                onClick={() => void commands.inspect()}
              >
                Inspect original credential request
              </Button>
              <Button
                size="sm"
                variant={state && !closed ? "default" : "outline"}
                disabled={commands.pending || closed}
                onClick={() => void commands.cancel()}
              >
                Cancel or revoke original credential
              </Button>
            </>
          )}
          {commands.raw && (
            <>
              <Button asChild size="sm" variant="ghost">
                <a
                  download="crab-credential-request.json"
                  href={`data:application/json;charset=utf-8,${encodeURIComponent(commands.raw)}`}
                >
                  Export credential request
                </a>
              </Button>
              {discard !== commands.raw && (
                <Button
                  size="sm"
                  variant="ghost"
                  disabled={commands.pending}
                  onClick={() => setDiscard(commands.raw)}
                >
                  Discard credential request
                </Button>
              )}
            </>
          )}
          {commands.error && !commands.intent && (
            <Button
              size="sm"
              variant="outline"
              disabled={commands.pending}
              onClick={commands.reload}
            >
              Reload credential recovery
            </Button>
          )}
        </div>
        {commands.intent && (
          <RecoveryDetails
            label="Request details"
            values={[
              ["Request ID", commands.intent.body.request_id],
              ...(commands.status
                ? [["Credential ID", commands.status.credential_id] as const]
                : []),
            ]}
          />
        )}
        {commands.raw && discard === commands.raw && (
          <Alert variant="destructive">
            <AlertDescription>
              Discard removes this tab’s copy only. Cancel or revoke the
              original request separately.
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
                Confirm discard credential request
              </Button>
              <Button
                size="sm"
                variant="outline"
                onClick={() => setDiscard(null)}
              >
                Keep credential request
              </Button>
            </div>
          </Alert>
        )}
      </div>
    </RecoveryPanel>
  );
}
