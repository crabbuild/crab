import {
  useRequestLifetime,
  isStaleRequest,
  type RequestLifetime,
} from "@/lib/request-lifetime";
import { KeyIcon } from "@primer/octicons-react";
import { useContext, useEffect, useState } from "react";
import { RequestIdentity } from "@/lib/request-lifetime";
import { useCredentialRecovery } from "./credential-recovery";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { FieldSelect } from "@/components/ui/field-select";
import { Input } from "@/components/ui/input";
import { useRequest } from "@/lib/api";
import type {
  Session,
  S3KeySummary,
  CreatedS3Key,
  S3KeyCreateRequest,
  S3KeyInventory,
  S3KeyScope,
} from "@/lib/contracts";

const SCOPES = [
  { value: "read", label: "Read only" },
  { value: "write", label: "Read and write" },
];

const LIFETIMES = [
  { value: "7", label: "7 days" },
  { value: "30", label: "30 days" },
  { value: "60", label: "60 days" },
  { value: "90", label: "90 days" },
  { value: "366", label: "1 year" },
];

function day(seconds: number) {
  return new Date(seconds * 1000).toLocaleDateString(undefined, {
    year: "numeric",
    month: "short",
    day: "numeric",
  });
}

function scopeLabel(scope: S3KeyScope) {
  return scope === "write" ? "Read and write" : "Read only";
}

export function S3AccessKeysSettingsPanel({ session }: { session: Session }) {
  const list = useRequest<S3KeyInventory>(
    session.user ? "/api/s3-access-keys" : null,
  );
  const [name, setName] = useState("S3 client");
  const [scope, setScope] = useState<S3KeyScope>("read");
  const [lifetimeDays, setLifetimeDays] = useState("30");
  const [created, setCreated] = useState<CreatedS3Key>();
  const [revealed, setRevealed] = useState(false);
  const [pending, setPending] = useState(false);
  const [message, setMessage] = useState<string>();
  const account = useContext(RequestIdentity);
  const recovery = useCredentialRecovery("s3-access-keys");
  const [createdCheckpoint, setCreatedCheckpoint] = useState<string>();
  const inventory = list.data?.state === "ready" ? list.data : undefined;
  const endpoint = inventory?.endpoint ?? "https://S3_ENDPOINT";
  const region = inventory?.region ?? "us-east-1";

  useEffect(() => {
    if (
      recovery.status &&
      ["cancelled", "revoked"].includes(recovery.status.state)
    )
      list.retry();
  }, [recovery.status, list.retry]);

  useEffect(() => {
    if (
      createdCheckpoint !== recovery.raw ||
      !recovery.status ||
      !["cancelled", "revoked"].includes(recovery.status.state)
    )
      return;
    setCreated(undefined);
    setCreatedCheckpoint(undefined);
    setRevealed(false);
  }, [createdCheckpoint, recovery.raw, recovery.status]);

  const capture = useRequestLifetime({
    route: true,
    reset: () => {
      setPending(false);
      setMessage(undefined);
      setCreated(undefined);
      setRevealed(false);
      setCreatedCheckpoint(undefined);
    },
  });

  async function send(lifetime: RequestLifetime, path: string) {
    const response = await lifetime.fetch(path, {
      method: "DELETE",
      headers: {
        "X-CSRF-Token": session.csrf ?? "",
        "Content-Type": "application/json",
      },
    });
    if (!response.ok) {
      throw new Error(
        "Could not cancel or revoke this request or credential. Reload and try again.",
      );
    }
    return response;
  }

  async function create() {
    if (
      !account ||
      !session.sign_in_id ||
      recovery.locked ||
      !list.data?.enabled
    )
      return;
    const lifetime = capture();
    const body: S3KeyCreateRequest = {
      name: name.trim(),
      scope,
      expires_in_days: Number(lifetimeDays),
      request_id: crypto.randomUUID(),
      expected_sign_in_id: session.sign_in_id,
    };
    const intent = {
      account,
      family: "s3-access-keys" as const,
      body,
      prepared: JSON.stringify(body),
    };
    setPending(true);
    setMessage(undefined);
    setCreated(undefined);
    setRevealed(false);
    try {
      const result = await recovery.issue(intent);
      lifetime.check();
      if (
        result?.state === "issued" &&
        "secret_access_key" in result.credential
      ) {
        setCreated(result.credential);
        setCreatedCheckpoint(JSON.stringify({ format: 1, intent }));
        list.retry();
      }
    } catch (error) {
      if (isStaleRequest(error) || !lifetime.current()) return;
      setMessage(error instanceof Error ? error.message : String(error));
    } finally {
      if (lifetime.current()) setPending(false);
    }
  }

  async function revoke(key: S3KeySummary, unfinished = false) {
    const lifetime = capture();
    setPending(true);
    setMessage(undefined);
    try {
      await send(lifetime, `/api/s3-access-keys/${key.access_key_id}`);
      lifetime.check();
      if (created?.access_key_id === key.access_key_id) {
        if (createdCheckpoint) recovery.discard(createdCheckpoint);
        setCreated(undefined);
        setCreatedCheckpoint(undefined);
      }
      setMessage(
        unfinished
          ? `Cancelled or revoked “${key.name}”.`
          : `Revoked “${key.name}”.`,
      );
      list.retry();
    } catch (error) {
      if (isStaleRequest(error) || !lifetime.current()) return;
      setMessage(error instanceof Error ? error.message : String(error));
    } finally {
      if (lifetime.current()) setPending(false);
    }
  }

  return (
    <section className="grid min-w-0 gap-6">
      <div className="border-b pb-4">
        <h1 className="mb-3 text-2xl font-semibold tracking-tight">
          S3 access keys
        </h1>
        <p className="m-0 text-sm text-muted-foreground">
          Use a key with the AWS CLI, SDKs, and other S3 clients. A bucket is a
          user or organization, and keys look like{" "}
          <code>repository/branch/path</code>. A key acts as your account, up to
          its scope.
        </p>
      </div>

      {!session.user ? (
        <p className="m-0 rounded-lg border border-border bg-card p-4 text-sm text-muted-foreground">
          Local sessions do not issue S3 access keys.
        </p>
      ) : (
        <>
          {list.data?.enabled === false && (
            <p className="m-0 rounded-lg border border-border bg-card p-4 text-sm text-muted-foreground">
              S3 access is not enabled on this server. You can still inspect,
              cancel or revoke existing requests and credentials.
            </p>
          )}
          <form
            className="grid gap-4 rounded-lg border border-border bg-card p-4"
            onSubmit={(event) => {
              event.preventDefault();
              void create();
            }}
          >
            <div className="flex items-center gap-2">
              <KeyIcon size={16} className="text-muted-foreground" />
              <h2 className="m-0 text-base font-semibold">New key</h2>
            </div>
            <div className="grid gap-3 sm:grid-cols-3">
              <div className="grid gap-1.5 text-sm font-medium">
                <label htmlFor="s3-key-name">Note</label>
                <Input
                  id="s3-key-name"
                  value={name}
                  maxLength={100}
                  required
                  onChange={(event) => setName(event.target.value)}
                />
              </div>
              <div className="grid gap-1.5 text-sm font-medium">
                <label htmlFor="s3-key-scope">Access</label>
                <FieldSelect
                  id="s3-key-scope"
                  label="Access"
                  value={scope}
                  onValueChange={(value) => setScope(value as S3KeyScope)}
                  options={SCOPES}
                />
              </div>
              <div className="grid gap-1.5 text-sm font-medium">
                <label htmlFor="s3-key-lifetime">Expiration</label>
                <FieldSelect
                  id="s3-key-lifetime"
                  label="Expiration"
                  value={lifetimeDays}
                  onValueChange={setLifetimeDays}
                  options={LIFETIMES}
                />
              </div>
            </div>
            <p className="m-0 text-xs text-muted-foreground">
              Read-only keys never write, whatever your role. Writes become
              commits under your name and follow each branch&apos;s rules.
            </p>
            <div>
              <Button
                type="submit"
                disabled={
                  pending ||
                  recovery.locked ||
                  !list.data?.enabled ||
                  !session.sign_in_id ||
                  !name.trim()
                }
              >
                Generate key
              </Button>
            </div>
          </form>

          {!session.sign_in_id && (
            <p role="alert">
              A current browser sign-in is required to issue credentials.
            </p>
          )}

          {/* Recovery tools live behind the header chip, so this page reports
              the saved request's failure and lock itself. */}
          {recovery.error && <p role="alert">{recovery.error}</p>}
          {recovery.locked && !recovery.pending && !created && (
            <p className="m-0 text-sm text-muted-foreground">
              Resolve the original request in Saved S3 key request before
              generating another key.
            </p>
          )}

          {created && (
            <div className="grid gap-3 rounded-lg border border-border bg-muted/40 p-4">
              <p className="m-0 text-sm font-medium">
                Copy the secret for “{created.name}” now. It will not be shown
                again.
              </p>
              <div className="grid gap-1.5 text-sm">
                <label htmlFor="s3-created-access-key-id">Access key ID</label>
                <Input
                  id="s3-created-access-key-id"
                  readOnly
                  value={created.access_key_id}
                  className="font-mono text-xs"
                />
              </div>
              <div className="grid gap-1.5 text-sm">
                <label htmlFor="s3-created-secret">Secret access key</label>
                <div className="flex flex-wrap gap-2">
                  <Input
                    id="s3-created-secret"
                    type={revealed ? "text" : "password"}
                    readOnly
                    value={created.secret_access_key}
                    className="min-w-0 flex-1 font-mono text-xs"
                  />
                  <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    onClick={() => setRevealed((value) => !value)}
                  >
                    {revealed ? "Hide" : "Reveal"}
                  </Button>
                  <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    onClick={() =>
                      void navigator.clipboard?.writeText(
                        created.secret_access_key,
                      )
                    }
                  >
                    Copy
                  </Button>
                </div>
              </div>
              <p className="m-0 text-xs text-muted-foreground">
                Add a profile to <code>~/.aws/config</code>, then list a bucket:
              </p>
              <code className="block whitespace-pre-wrap rounded-md border border-border bg-background p-2 text-xs">
                {`[profile crab]\naws_access_key_id = ${created.access_key_id}\naws_secret_access_key = <secret access key>\nregion = ${region}\nendpoint_url = ${endpoint}\n\naws --profile crab s3 ls s3://OWNER/`}
              </code>
            </div>
          )}

          {created && createdCheckpoint && (
            <Button
              variant="outline"
              onClick={() => {
                if (recovery.discard(createdCheckpoint)) {
                  setCreated(undefined);
                  setCreatedCheckpoint(undefined);
                  setRevealed(false);
                }
              }}
            >
              Done saving key
            </Button>
          )}

          <div className="grid gap-2">
            <h2 className="m-0 text-base font-semibold">Your keys</h2>
            {list.loading ? (
              <p className="m-0 text-sm text-muted-foreground">Loading…</p>
            ) : list.error ? (
              <p className="m-0 text-sm text-destructive">
                Keys could not be loaded.
              </p>
            ) : list.data?.state === "missing" ? (
              <p className="m-0 text-sm text-muted-foreground">
                The key inventory is not initialized. This is not a confirmed
                empty inventory.
              </p>
            ) : !inventory ? (
              <p role="alert">Key inventory is unavailable.</p>
            ) : !inventory.keys.length ? (
              <p className="m-0 text-sm text-muted-foreground">
                You have no S3 access keys.
              </p>
            ) : (
              <ul className="m-0 grid list-none divide-y divide-border rounded-lg border border-border p-0">
                {inventory.keys.map((key) => (
                  <li
                    key={key.access_key_id}
                    className="flex flex-wrap items-center justify-between gap-3 p-3"
                  >
                    <div className="grid gap-1">
                      <span className="text-sm font-medium">
                        {key.name}{" "}
                        {key.expired && (
                          <Badge variant="outline">Expired</Badge>
                        )}
                      </span>
                      <span className="text-xs text-muted-foreground">
                        <code>{key.access_key_id}</code> ·{" "}
                        {scopeLabel(key.scope)} · Created {day(key.created_at)}{" "}
                        · {key.expired ? "Expired" : "Expires"}{" "}
                        {day(key.expires_at)}
                      </span>
                    </div>
                    <Button
                      type="button"
                      variant="outline"
                      size="sm"
                      disabled={pending}
                      onClick={() => void revoke(key)}
                    >
                      Revoke
                    </Button>
                  </li>
                ))}
              </ul>
            )}
          </div>

          {inventory && inventory.pending.length > 0 && (
            <section
              aria-label="Unfinished S3 key requests"
              className="grid gap-2"
            >
              <h2 className="m-0 text-base font-semibold">
                Unfinished S3 key requests
              </h2>
              <p className="m-0 text-sm text-muted-foreground">
                These requests have not completed issuance. No usable key or
                secret can be recovered here. Cancel or revoke a request before
                replacing it; issuance may finish while you review this list.
              </p>
              <ul className="m-0 grid list-none divide-y divide-border rounded-lg border border-border p-0">
                {inventory.pending.map((key) => (
                  <li
                    key={key.access_key_id}
                    className="flex flex-wrap items-center justify-between gap-3 p-3"
                  >
                    <div className="grid gap-1">
                      <span className="text-sm font-medium">
                        {key.name}{" "}
                        <Badge variant="outline">Unfinished issuance</Badge>
                      </span>
                      <code className="text-xs">{key.access_key_id}</code>
                      <span className="text-xs text-muted-foreground">
                        {scopeLabel(key.scope)} · Requested{" "}
                        {day(key.created_at)} · Requested expiry{" "}
                        {day(key.expires_at)}
                      </span>
                    </div>
                    <Button
                      type="button"
                      variant="outline"
                      size="sm"
                      disabled={pending}
                      onClick={() => void revoke(key, true)}
                    >
                      Cancel or revoke
                    </Button>
                  </li>
                ))}
              </ul>
            </section>
          )}

          {message && (
            <p role="status" className="m-0 text-sm text-muted-foreground">
              {message}
            </p>
          )}
        </>
      )}
    </section>
  );
}
