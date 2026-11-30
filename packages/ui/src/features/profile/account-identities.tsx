import { useCallback, useEffect, useRef, useState } from "react";
import { useMutation } from "@/components/discussion/mutations";
import { Result } from "@/components/request/result";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { FieldSelect } from "@/components/ui/field-select";
import { privateRequest, useLocation, useRequest } from "@/lib/api";
import type {
  AccountIdentities,
  AccountIdentity,
  AuthChoices,
  LinkFailure,
  LinkRequest,
  LinkStarted,
  LinkStatus,
  Session,
} from "@/lib/contracts";

const path = "/api/account/identities";

// A successful null body is not an identity list or status. Keep that guard
// while the canonical private loader owns transport, errors and session refresh.
async function loadAccountView<T>(url: string, signal: AbortSignal) {
  const result = await privateRequest<T>(url, signal);
  if (result.data === null)
    throw new Error("The server returned an invalid identity response.");
  return result;
}

export function AccountIdentitiesSettings({ session }: { session: Session }) {
  if (session.mode === "local") {
    return (
      <div className="grid gap-3 rounded-lg border border-border bg-card p-4">
        <h2 className="m-0 text-base font-semibold">
          Connected sign-in identities
        </h2>
        <p className="m-0 text-sm text-muted-foreground">
          Local installation access does not use connected sign-in identities.
        </p>
      </div>
    );
  }
  return <IdentityList key={session.account} session={session} />;
}

function IdentityList({ session }: { session: Session }) {
  const [after, setAfter] = useState<string | null>(null);
  const [previous, setPrevious] = useState<AccountIdentity[]>([]);
  const state = useRequest<AccountIdentities>(
    after ? `${path}?${new URLSearchParams({ after })}` : path,
    undefined,
    loadAccountView<AccountIdentities>,
    { revision: session.csrf ?? undefined },
  );
  const reload = useCallback(() => {
    setAfter(null);
    setPrevious([]);
    state.retry();
  }, [state.retry]);
  const location = useLocation();
  const requestId = new URL(location, window.location.origin).searchParams.get(
    "identity_link",
  );
  return (
    <section
      className="grid gap-3 rounded-lg border border-border bg-card p-4"
      aria-labelledby="account-identities-title"
    >
      <h2 id="account-identities-title" className="m-0 text-base font-semibold">
        Connected sign-in identities
      </h2>
      <p className="m-0 text-sm text-muted-foreground">
        These sign-in methods belong to your account. Matching names or email
        addresses never connect accounts automatically.
      </p>
      {requestId ? (
        <IdentityLinkResult
          key={requestId}
          requestId={requestId}
          csrf={session.csrf ?? ""}
          onLinked={reload}
        />
      ) : null}
      <Result state={state} timingLabel="Connected sign-in identities">
        {(page) => {
          const items = [...previous, ...page.items];
          return (
            <>
              {items.length ? (
                <ul
                  className="m-0 grid list-none gap-3 p-0"
                  aria-label="Your sign-in identities"
                >
                  {items.map((identity) => (
                    <li
                      key={identity.id}
                      className="flex min-w-0 flex-wrap items-start justify-between gap-3 rounded-md border border-border p-3"
                    >
                      <div className="min-w-0">
                        <p className="m-0 break-words text-sm font-medium">
                          {identity.connection.name}
                        </p>
                        <p className="m-0 mt-1 text-xs text-muted-foreground">
                          {identity.connection.protocol === "github"
                            ? "GitHub"
                            : "OpenID Connect"}
                        </p>
                      </div>
                      <div className="flex flex-wrap gap-2">
                        {identity.current ? (
                          <Badge variant="secondary">Current sign-in</Badge>
                        ) : null}
                        {!identity.active ? (
                          <Badge variant="outline">Retired identity</Badge>
                        ) : !identity.connection.active ? (
                          <Badge variant="outline">
                            Connection unavailable
                          </Badge>
                        ) : (
                          <Badge variant="outline">Available</Badge>
                        )}
                      </div>
                    </li>
                  ))}
                </ul>
              ) : page.next === null ? (
                <p role="status" className="m-0 text-sm text-muted-foreground">
                  No platform sign-in identities are connected to this account.
                </p>
              ) : null}
              {page.next ? (
                <Button
                  type="button"
                  variant="outline"
                  onClick={() => {
                    setPrevious(items);
                    setAfter(page.next);
                  }}
                >
                  Load more identities
                </Button>
              ) : null}
              <Button type="button" variant="outline" onClick={reload}>
                Refresh identities
              </Button>
              {page.next === null ? (
                <IdentityLinkForm
                  identities={items}
                  csrf={session.csrf ?? ""}
                />
              ) : (
                <p className="m-0 text-sm text-muted-foreground">
                  Load the remaining identities to review all account
                  confirmation methods.
                </p>
              )}
            </>
          );
        }}
      </Result>
    </section>
  );
}

function IdentityLinkForm({
  identities,
  csrf,
}: {
  identities: AccountIdentity[];
  csrf: string;
}) {
  const sources = identities.filter(
    (identity) =>
      identity.active &&
      identity.connection.active &&
      identity.connection.protocol === "oidc",
  );
  if (sources.length === 0) {
    return (
      <p className="m-0 text-sm text-muted-foreground">
        Linking identities requires recent authentication with an existing
        OpenID Connect sign-in method. Contact your server administrator for
        audited account recovery.
      </p>
    );
  }
  return <LinkChoices sources={sources} csrf={csrf} />;
}

function LinkChoices({
  sources,
  csrf,
}: {
  sources: AccountIdentity[];
  csrf: string;
}) {
  const [after, setAfter] = useState<string | null>(null);
  const [previous, setPrevious] = useState<AuthChoices["items"]>([]);
  const choices = useRequest<AuthChoices>(
    after
      ? `/auth/connections?${new URLSearchParams({ after })}`
      : "/auth/connections",
    undefined,
    loadAccountView<AuthChoices>,
  );
  const [source, setSource] = useState("");
  const [target, setTarget] = useState("");
  const [request, setRequest] = useState<LinkRequest>();
  const captured = useRef<LinkRequest>(undefined);
  const [navigationError, setNavigationError] = useState<string>();
  const mutation = useMutation(csrf, null);

  async function start() {
    if (!source || !target) return;
    // Capture before rendering: repeated submits must keep the same intent,
    // including when the first start response is lost.
    const intent = captured.current ?? {
      request_id: crypto.randomUUID(),
      source_binding: source,
      target_connection: target,
    };
    captured.current = intent;
    setRequest(intent);
    setNavigationError(undefined);
    const result = await mutation.run<LinkStarted>(path, "POST", intent);
    if (!result) return;
    try {
      const destination = new URL(result.authorization_url);
      if (
        result.request_id !== intent.request_id ||
        !["https:", "http:"].includes(destination.protocol)
      )
        throw new Error("Invalid confirmation response");
      window.location.assign(destination.href);
    } catch {
      setNavigationError(
        "The server returned an invalid confirmation destination. Retry the same request or contact your administrator.",
      );
    }
  }

  return (
    <div className="grid gap-3 border-t border-border pt-4">
      <h3 className="m-0 text-sm font-semibold">
        Connect another sign-in identity
      </h3>
      <p className="m-0 text-sm text-muted-foreground">
        First authenticate with an existing OpenID Connect identity, then verify
        the identity you want to connect. Your current Crab account and session
        stay the same.
      </p>
      <Result state={choices} timingLabel="Available sign-in connections">
        {(page) => {
          const items = [...previous, ...page.items];
          const selected =
            items.some((choice) => choice.id === target) &&
            sources.some((identity) => identity.id === source);
          return (
            <form
              className="grid gap-3"
              onSubmit={(event) => {
                event.preventDefault();
                if (selected) void start();
              }}
            >
              <div className="grid gap-1.5">
                <label
                  htmlFor="identity-link-source"
                  className="text-sm font-medium"
                >
                  Confirm your existing account with
                </label>
                <FieldSelect
                  id="identity-link-source"
                  value={source}
                  onValueChange={setSource}
                  disabled={mutation.pending || !!request}
                  options={[
                    {
                      value: "",
                      label: "Choose a connected OpenID Connect identity",
                    },
                    ...sources.map((identity) => ({
                      value: identity.id,
                      label: `${identity.connection.name}${identity.current ? " (current sign-in)" : ""} · ${identity.id.slice(-8)}`,
                    })),
                  ]}
                />
              </div>
              <div className="grid gap-1.5">
                <label
                  htmlFor="identity-link-target"
                  className="text-sm font-medium"
                >
                  Connect an identity from
                </label>
                <FieldSelect
                  id="identity-link-target"
                  value={target}
                  onValueChange={setTarget}
                  disabled={mutation.pending || !!request}
                  options={[
                    { value: "", label: "Choose a sign-in connection" },
                    ...items.map((choice) => ({
                      value: choice.id,
                      label: choice.name,
                    })),
                  ]}
                />
              </div>
              {page.next ? (
                <Button
                  type="button"
                  variant="outline"
                  disabled={mutation.pending || !!request}
                  onClick={() => {
                    setPrevious(items);
                    setAfter(page.next);
                  }}
                >
                  Load more connections
                </Button>
              ) : items.length === 0 ? (
                <p role="status">
                  No sign-in connections are available. Contact your
                  administrator or reload the options.
                </p>
              ) : null}
              <div className="flex flex-wrap gap-2">
                <Button type="submit" disabled={!selected || mutation.pending}>
                  {mutation.pending
                    ? "Starting confirmation…"
                    : request
                      ? "Retry confirmation"
                      : "Confirm and connect identity"}
                </Button>
                {request ? (
                  <Button
                    type="button"
                    variant="outline"
                    disabled={mutation.pending}
                    onClick={() => {
                      captured.current = undefined;
                      setRequest(undefined);
                      setNavigationError(undefined);
                      mutation.reset();
                    }}
                  >
                    Start a new request
                  </Button>
                ) : (
                  <Button
                    type="button"
                    variant="outline"
                    onClick={() => {
                      setAfter(null);
                      setPrevious([]);
                      choices.retry();
                    }}
                  >
                    Refresh connections
                  </Button>
                )}
              </div>
              {mutation.error ? (
                <p role="alert" className="m-0 text-sm">
                  {mutation.error}
                </p>
              ) : null}
              {navigationError ? (
                <p role="alert" className="m-0 text-sm">
                  {navigationError}
                </p>
              ) : null}
              {request && mutation.error ? (
                <p className="m-0 text-sm text-muted-foreground">
                  Retry keeps this request and its selected identities. Starting
                  a new request does not complete the previous one.
                </p>
              ) : null}
            </form>
          );
        }}
      </Result>
    </div>
  );
}

const failureMessage: Record<LinkFailure, string> = {
  verification_failed:
    "The provider could not verify the sign-in identity. Start a new confirmation to try again.",
  account_changed:
    "Your account or sign-in authority changed. Sign in again before starting a new confirmation.",
  oidc_authentication_required:
    "Complete a fresh authentication with an existing OpenID Connect sign-in identity before connecting another identity.",
};

function IdentityLinkResult({
  requestId,
  csrf,
  onLinked,
}: {
  requestId: string;
  csrf: string;
  onLinked: () => void;
}) {
  const valid =
    /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(
      requestId,
    );
  const address = `${path}/requests/${encodeURIComponent(requestId)}`;
  const state = useRequest<LinkStatus>(
    valid ? address : null,
    undefined,
    loadAccountView<LinkStatus>,
  );
  const [recovered, setRecovered] = useState<LinkStatus>();
  const mutation = useMutation(csrf, null);
  const status = recovered ?? state.data;
  const linked = status?.state === "linked" ? status.identity : null;
  useEffect(() => {
    if (linked) onLinked();
  }, [linked, onLinked]);
  if (!valid)
    return (
      <p role="alert">
        The identity confirmation request is invalid. Start a new request.
      </p>
    );
  return (
    <div
      className="grid gap-3 rounded-md border border-border p-3"
      aria-label="Identity confirmation result"
    >
      <Result
        state={
          recovered
            ? { data: recovered, loading: false, retry: state.retry }
            : state
        }
        timingLabel="Identity confirmation"
      >
        {(result) => {
          let message: string;
          switch (result.state) {
            case "linked":
              message = "Sign-in identity connected to your account.";
              break;
            case "identity_unavailable":
              message =
                "This identity cannot be connected to this account. Contact your administrator if you need account recovery.";
              break;
            case "failed":
              message = failureMessage[result.reason];
              break;
            case "expired":
              message =
                "This identity confirmation expired. Start a new request.";
              break;
            case "awaiting_source":
              message =
                "Complete authentication with your existing OpenID Connect identity to continue.";
              break;
            case "awaiting_target":
              message =
                "Complete verification with the identity you want to connect.";
              break;
            case "verifying":
              message =
                "The provider response is being verified. Refresh the result shortly.";
              break;
            case "committing":
              message =
                "Your verified request is saved, but completion is not confirmed. Retry completion to recover the result.";
              break;
          }
          return (
            <>
              <p role="status" className="m-0 text-sm">
                {message}
              </p>
              {"expires_at" in result ? (
                <p className="m-0 text-xs text-muted-foreground">
                  Confirmation expires{" "}
                  <time
                    dateTime={new Date(result.expires_at * 1000).toISOString()}
                  >
                    {new Date(result.expires_at * 1000).toLocaleString()}
                  </time>
                  .
                </p>
              ) : null}
              <div className="flex flex-wrap gap-2">
                {result.state === "committing" ? (
                  <Button
                    type="button"
                    disabled={mutation.pending}
                    onClick={async () => {
                      const current = await mutation.run<LinkStatus>(
                        address,
                        "POST",
                        {},
                      );
                      if (current) setRecovered(current);
                    }}
                  >
                    {mutation.pending
                      ? "Recovering result…"
                      : "Retry completion"}
                  </Button>
                ) : null}
                <Button
                  type="button"
                  variant="outline"
                  disabled={mutation.pending}
                  onClick={() => {
                    setRecovered(undefined);
                    state.retry();
                  }}
                >
                  Refresh confirmation result
                </Button>
              </div>
              {mutation.error ? (
                <p role="alert" className="m-0 text-sm">
                  {mutation.error}
                </p>
              ) : null}
            </>
          );
        }}
      </Result>
    </div>
  );
}
