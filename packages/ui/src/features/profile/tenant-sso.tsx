import { useCallback, useEffect, useRef, useState } from "react";
import { useMutation } from "@/components/discussion/mutations";
import { Result } from "@/components/request/result";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { FieldSelect } from "@/components/ui/field-select";
import { Input } from "@/components/ui/input";
import { privateRequest, useLocation, useRequest } from "@/lib/api";
import type {
  Session,
  TenantSsoAuthorization,
  TenantSsoConnections,
  TenantSsoRequest,
  TenantSsoRevoke,
  TenantSsoRevoked,
  TenantSsoSession,
  TenantSsoStarted,
  TenantSsoStatus,
} from "@/lib/contracts";

function uuid(value: string | null): value is string {
  return (
    value !== null &&
    value !== "00000000-0000-0000-0000-000000000000" &&
    /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(
      value,
    )
  );
}
async function load<T>(url: string, signal: AbortSignal) {
  const result = await privateRequest<T>(url, signal);
  if (result.data === null)
    throw new Error(
      "The server returned an invalid organization confirmation response.",
    );
  return result;
}

export function TenantSsoSettings({ session }: { session: Session }) {
  const location = useLocation();
  const query = new URL(location, window.location.origin).searchParams;
  const tenant = query.get("tenant");
  const request = query.get("tenant_sso");
  if (tenant === null && request === null) return null;
  let unavailable: string | undefined;
  if (!uuid(tenant))
    unavailable =
      "This organization confirmation link is incomplete or invalid. Ask your administrator for a new link.";
  else if (session.mode === "local")
    unavailable =
      "Local installation access does not use organization sign-in confirmation.";
  else if (!session.authenticated || !session.account || !session.csrf)
    unavailable =
      "Sign in to your Crab account before confirming organization sign-in.";
  if (unavailable || !uuid(tenant) || !session.csrf)
    return (
      <section
        className="grid gap-3 rounded-lg border border-border bg-card p-4"
        aria-label="Organization sign-in"
      >
        <h2 className="m-0 text-base font-semibold">Organization sign-in</h2>
        <p role="status" className="m-0 text-sm text-muted-foreground">
          {unavailable}
        </p>
      </section>
    );
  // A different parent of the same account must not inherit pending controls,
  // read results or navigation from an earlier confirmation attempt.
  return (
    <ScopedSso
      key={`${session.account}:${session.csrf}:${tenant}`}
      tenant={tenant}
      request={request}
      csrf={session.csrf}
    />
  );
}

function ScopedSso({
  tenant,
  request,
  csrf,
}: {
  tenant: string;
  request: string | null;
  csrf: string;
}) {
  const root = `/api/tenants/${encodeURIComponent(tenant)}/sso`;
  const current = useRequest<TenantSsoSession>(
    `${root}/session`,
    undefined,
    load<TenantSsoSession>,
    { revision: csrf },
  );
  const [historyRevision, setHistoryRevision] = useState(0);
  const refresh = useCallback(() => {
    current.retry();
    setHistoryRevision((value) => value + 1);
  }, [current.retry]);
  const expires = current.data?.authorization?.expires_at;
  useEffect(() => {
    if (!expires) return;
    const timer = window.setTimeout(
      current.retry,
      Math.min(2_147_000_000, Math.max(0, expires * 1000 - Date.now()) + 100),
    );
    return () => window.clearTimeout(timer);
  }, [expires, current.retry]);
  return (
    <section
      className="grid gap-4 rounded-lg border border-border bg-card p-4"
      aria-labelledby="tenant-sso-title"
    >
      <div className="grid gap-2">
        <h2 id="tenant-sso-title" className="m-0 text-base font-semibold">
          Organization sign-in
        </h2>
        <p className="m-0 text-sm text-muted-foreground">
          Confirm your organization identity for this browser session. Existing
          repository permissions still apply.
        </p>
        <p className="m-0 break-all font-mono text-xs text-muted-foreground">
          Organization ID: {tenant}
        </p>
      </div>
      <Result state={current} timingLabel="Current organization confirmation">
        {({ authorization }) => (
          <div className="grid gap-3">
            {authorization ? (
              <>
                <div className="flex flex-wrap items-center gap-2">
                  <Badge variant="secondary">
                    Confirmation available for this browser session
                  </Badge>
                  <span className="text-xs text-muted-foreground">
                    Expires{" "}
                    {new Date(authorization.expires_at * 1000).toLocaleString()}
                  </span>
                </div>
                <Removal
                  key={`${authorization.authorization}:${authorization.revocation_revision}`}
                  root={root}
                  csrf={csrf}
                  authorization={authorization}
                  label="Remove current confirmation"
                  onChanged={refresh}
                />
              </>
            ) : (
              <p role="status" className="m-0 text-sm text-muted-foreground">
                No current organization confirmation for this browser session.
              </p>
            )}
          </div>
        )}
      </Result>
      <div>
        <Button
          type="button"
          variant="outline"
          size="sm"
          onClick={current.retry}
        >
          Refresh current confirmation
        </Button>
      </div>
      {request !== null ? (
        <Outcome
          key={request}
          root={root}
          request={request}
          csrf={csrf}
          revision={historyRevision}
          onCurrentChanged={current.retry}
          onChanged={refresh}
        />
      ) : null}
      <Start root={root} csrf={csrf} />
    </section>
  );
}

function Start({ root, csrf }: { root: string; csrf: string }) {
  const [after, setAfter] = useState<string | null>(null);
  const [previous, setPrevious] = useState<TenantSsoConnections["items"]>([]);
  const choices = useRequest<TenantSsoConnections>(
    after
      ? `${root}/connections?${new URLSearchParams({ after })}`
      : `${root}/connections`,
    undefined,
    load<TenantSsoConnections>,
  );
  const [binding, setBinding] = useState("");
  const captured = useRef<TenantSsoRequest>(undefined);
  const [intent, setIntent] = useState<TenantSsoRequest>();
  const [navigationError, setNavigationError] = useState<string>();
  const mutation = useMutation(csrf, null);
  async function start() {
    if (!binding) return;
    const input = captured.current ?? {
      request_id: crypto.randomUUID(),
      binding,
    };
    captured.current = input;
    setIntent(input);
    setNavigationError(undefined);
    const result = await mutation.run<TenantSsoStarted>(
      `${root}/requests`,
      "POST",
      input,
    );
    if (!result) return;
    try {
      const url = new URL(result.authorization_url);
      if (
        result.request_id !== input.request_id ||
        !["http:", "https:"].includes(url.protocol)
      )
        throw new Error("Invalid confirmation destination");
      window.location.assign(url.href);
    } catch {
      setNavigationError(
        "The server returned an invalid confirmation destination. Retry the same request or contact your administrator.",
      );
    }
  }
  return (
    <div className="grid gap-3 border-t border-border pt-4">
      <h3 className="m-0 text-sm font-semibold">
        Confirm organization sign-in
      </h3>
      <Result
        state={choices}
        timingLabel="Approved organization sign-in methods"
      >
        {(page) => {
          const items = [...previous, ...page.items];
          const selected = items.some((item) => item.id === binding);
          return (
            <form
              className="grid gap-3"
              onSubmit={(event) => {
                event.preventDefault();
                if (selected) void start();
              }}
            >
              {items.length ? (
                <div className="grid gap-1.5">
                  <label
                    htmlFor="tenant-sso-method"
                    className="text-sm font-medium"
                  >
                    Organization sign-in method
                  </label>
                  <FieldSelect
                    id="tenant-sso-method"
                    value={binding}
                    onValueChange={setBinding}
                    disabled={mutation.pending || !!intent}
                    options={[
                      { value: "", label: "Choose an approved sign-in method" },
                      ...items.map((item) => ({
                        value: item.id,
                        label: item.name,
                      })),
                    ]}
                  />
                </div>
              ) : page.next === null ? (
                <p role="status" className="m-0 text-sm text-muted-foreground">
                  No approved organization sign-in method is linked to this
                  account. Contact your administrator.
                </p>
              ) : null}
              <div className="flex flex-wrap gap-2">
                {page.next ? (
                  <Button
                    type="button"
                    variant="outline"
                    disabled={mutation.pending || !!intent}
                    onClick={() => {
                      setPrevious(items);
                      setAfter(page.next);
                    }}
                  >
                    Load more organization methods
                  </Button>
                ) : null}
                <Button type="submit" disabled={!selected || mutation.pending}>
                  {mutation.pending
                    ? "Starting confirmation…"
                    : intent
                      ? "Retry organization confirmation"
                      : "Confirm organization sign-in"}
                </Button>
                {intent ? (
                  <Button
                    type="button"
                    variant="outline"
                    disabled={mutation.pending}
                    onClick={() => {
                      captured.current = undefined;
                      setIntent(undefined);
                      setNavigationError(undefined);
                      mutation.reset();
                    }}
                  >
                    Start a new confirmation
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
                    Refresh methods
                  </Button>
                )}
              </div>
              {mutation.error || navigationError ? (
                <p role="alert" className="m-0 text-sm">
                  {mutation.error ?? navigationError}
                </p>
              ) : null}
              {intent && mutation.error ? (
                <p className="m-0 text-sm text-muted-foreground">
                  Retry keeps the same request and method. A new request does
                  not cancel a previous attempt.
                </p>
              ) : null}
            </form>
          );
        }}
      </Result>
    </div>
  );
}

function Outcome({
  root,
  request,
  csrf,
  revision,
  onCurrentChanged,
  onChanged,
}: {
  root: string;
  request: string;
  csrf: string;
  revision: number;
  onCurrentChanged: () => void;
  onChanged: () => void;
}) {
  const valid = uuid(request);
  const address = `${root}/requests/${encodeURIComponent(request)}`;
  const state = useRequest<TenantSsoStatus>(
    valid ? address : null,
    undefined,
    load<TenantSsoStatus>,
    { revision },
  );
  const [recovered, setRecovered] = useState<TenantSsoStatus>();
  const mutation = useMutation(csrf, null);
  const status = recovered ?? state.data;
  const recorded =
    status?.state === "recorded" ? status.authorization : undefined;
  useEffect(() => {
    if (recorded) onCurrentChanged();
  }, [recorded, onCurrentChanged]);
  useEffect(() => setRecovered(undefined), [revision]);
  const refresh = () => {
    setRecovered(undefined);
    state.retry();
    onCurrentChanged();
  };
  if (!valid)
    return (
      <p role="alert">
        This confirmation request is invalid. Start a new confirmation.
      </p>
    );
  return (
    <div
      className="grid gap-3 border-t border-border pt-4"
      aria-label="Organization confirmation result"
    >
      <h3 className="m-0 text-sm font-semibold">Confirmation request</h3>
      <Result
        state={
          recovered
            ? { data: recovered, loading: false, retry: refresh }
            : state
        }
        timingLabel="Organization confirmation request"
      >
        {(result) => {
          const message: Record<TenantSsoStatus["state"], string> = {
            not_found: "This request is not available to your account.",
            awaiting_provider:
              "Continue with your organization provider to finish this request.",
            verifying:
              "Provider verification is in progress. Refresh to check its outcome.",
            committing:
              "Provider verification finished. Retry completion to recover the saved request.",
            expired:
              "This request expired. Refresh to check for a recorded outcome or start a new confirmation.",
            failed:
              "The organization sign-in could not be confirmed. Start a new confirmation.",
            recorded:
              "This request was recorded. Current-session availability is checked separately above.",
          };
          return (
            <>
              <p role="status" className="m-0 text-sm">
                {message[result.state]}
              </p>
              {result.state === "recorded" ? (
                <div className="grid gap-3">
                  <p className="m-0 text-xs text-muted-foreground">
                    {result.revoked
                      ? "Recorded confirmation removed."
                      : `Recorded confirmation expires ${new Date(result.expires_at * 1000).toLocaleString()}.`}
                  </p>
                  {!result.revoked ? (
                    <Removal
                      key={`${result.authorization}:${result.revocation_revision}`}
                      root={root}
                      csrf={csrf}
                      authorization={{
                        authorization: result.authorization,
                        request_id: request,
                        revocation_revision: result.revocation_revision,
                      }}
                      label="Remove recorded confirmation"
                      onChanged={onChanged}
                    />
                  ) : null}
                </div>
              ) : null}
              <div className="flex flex-wrap gap-2">
                {result.state === "committing" ? (
                  <Button
                    type="button"
                    disabled={mutation.pending}
                    onClick={async () => {
                      const result = await mutation.run<TenantSsoStatus>(
                        address,
                        "POST",
                        {},
                      );
                      if (result) {
                        setRecovered(result);
                        onCurrentChanged();
                      }
                    }}
                  >
                    {mutation.pending
                      ? "Retrying completion…"
                      : "Retry completion"}
                  </Button>
                ) : null}
                <Button type="button" variant="outline" onClick={refresh}>
                  Refresh request status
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

function Removal({
  root,
  csrf,
  authorization,
  label,
  onChanged,
}: {
  root: string;
  csrf: string;
  authorization: Pick<
    TenantSsoAuthorization,
    "authorization" | "request_id" | "revocation_revision"
  >;
  label: string;
  onChanged: () => void;
}) {
  const [reason, setReason] = useState("Remove my organization confirmation");
  const [intent, setIntent] = useState<TenantSsoRevoke>();
  const captured = useRef<TenantSsoRevoke>(undefined);
  const mutation = useMutation(csrf, null);
  const [invalid, setInvalid] = useState<string>();
  const valid =
    reason.trim().length > 0 && Array.from(reason.trim()).length <= 512;
  return (
    <form
      className="grid gap-2"
      aria-label={label}
      onSubmit={async (event) => {
        event.preventDefault();
        if (!valid) return;
        const input = captured.current ?? {
          request_id: authorization.request_id,
          revocation_revision: authorization.revocation_revision,
          reason: reason.trim(),
        };
        captured.current = input;
        setIntent(input);
        setInvalid(undefined);
        const result = await mutation.run<TenantSsoRevoked>(
          `${root}/authorizations/${encodeURIComponent(authorization.authorization)}/revoke`,
          "POST",
          input,
        );
        if (!result) return;
        if (
          result.authorization !== authorization.authorization ||
          !result.revoked
        ) {
          setInvalid(
            "The removal response did not match this confirmation. Refresh its status before continuing.",
          );
          return;
        }
        onChanged();
      }}
    >
      <label className="grid gap-1.5 text-sm">
        Removal reason
        <Input
          value={reason}
          onChange={(event) => setReason(event.target.value)}
          maxLength={1024}
          disabled={mutation.pending || !!intent}
        />
      </label>
      {!valid ? (
        <p className="m-0 text-xs text-muted-foreground">
          Enter a reason of 1–512 characters.
        </p>
      ) : null}
      <div>
        <Button
          type="submit"
          variant="outline"
          size="sm"
          disabled={!valid || mutation.pending}
        >
          {mutation.pending
            ? "Removing confirmation…"
            : intent
              ? "Retry removal"
              : label}
        </Button>
      </div>
      {mutation.error || invalid ? (
        <p role="alert" className="m-0 text-sm">
          {mutation.error ?? invalid}
        </p>
      ) : null}
    </form>
  );
}
