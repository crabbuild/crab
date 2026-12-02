import {
  useRequestLifetime,
  isStaleRequest,
  type RequestLifetime,
} from "@/lib/request-lifetime";
import { KeyIcon } from "@primer/octicons-react";
import { useState } from "react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { FieldSelect } from "@/components/ui/field-select";
import { Input } from "@/components/ui/input";
import { useRequest } from "@/lib/api";
import type { Session } from "@/lib/contracts";

type Scope = "read" | "write";

interface KeySummary {
  access_key_id: string;
  name: string;
  scope: Scope;
  created_at: number;
  expires_at: number;
  expired: boolean;
}

interface KeyList {
  endpoint: string | null;
  region: string;
  keys: KeySummary[];
}

interface CreatedKey extends KeySummary {
  secret_access_key: string;
}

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

function scopeLabel(scope: Scope) {
  return scope === "write" ? "Read and write" : "Read only";
}

export function S3AccessKeysSettingsPanel({ session }: { session: Session }) {
  const list = useRequest<KeyList>(session.user ? "/api/s3-access-keys" : null);
  const [name, setName] = useState("S3 client");
  const [scope, setScope] = useState<Scope>("read");
  const [lifetimeDays, setLifetimeDays] = useState("30");
  const [created, setCreated] = useState<CreatedKey>();
  const [revealed, setRevealed] = useState(false);
  const [pending, setPending] = useState(false);
  const [message, setMessage] = useState<string>();
  const endpoint = list.data?.endpoint ?? "https://S3_ENDPOINT";
  const region = list.data?.region ?? "us-east-1";

  const capture = useRequestLifetime({
    route: true,
    reset: () => {
      setPending(false);
      setMessage(undefined);
      setCreated(undefined);
      setRevealed(false);
    },
  });

  async function send(
    lifetime: RequestLifetime,
    method: "POST" | "DELETE",
    path: string,
    body?: object,
  ) {
    const response = await lifetime.fetch(path, {
      method,
      headers: {
        "X-CSRF-Token": session.csrf ?? "",
        "Content-Type": "application/json",
      },
      body: body ? JSON.stringify(body) : undefined,
    });
    if (!response.ok) {
      throw new Error(
        method === "POST"
          ? "Could not create the key. Check the note, then try again."
          : "Could not revoke the key. Reload and try again.",
      );
    }
    return response;
  }

  async function create() {
    const lifetime = capture();
    setPending(true);
    setMessage(undefined);
    setCreated(undefined);
    setRevealed(false);
    try {
      const response = await send(lifetime, "POST", "/api/s3-access-keys", {
        name: name.trim(),
        scope,
        expires_in_days: Number(lifetimeDays),
      });
      const issued = (await lifetime.read(() => response.json())) as CreatedKey;
      lifetime.check();
      setCreated(issued);
      list.retry();
    } catch (error) {
      if (isStaleRequest(error) || !lifetime.current()) return;
      setMessage(error instanceof Error ? error.message : String(error));
    } finally {
      if (lifetime.current()) setPending(false);
    }
  }

  async function revoke(key: KeySummary) {
    const lifetime = capture();
    setPending(true);
    setMessage(undefined);
    try {
      await send(
        lifetime,
        "DELETE",
        `/api/s3-access-keys/${key.access_key_id}`,
      );
      lifetime.check();
      if (created?.access_key_id === key.access_key_id) setCreated(undefined);
      setMessage(`Revoked “${key.name}”.`);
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
      ) : list.unavailable ? (
        <p className="m-0 rounded-lg border border-border bg-card p-4 text-sm text-muted-foreground">
          S3 access is not enabled on this server.
        </p>
      ) : (
        <>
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
                  onValueChange={(value) => setScope(value as Scope)}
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
              <Button type="submit" disabled={pending || !name.trim()}>
                Generate key
              </Button>
            </div>
          </form>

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

          <div className="grid gap-2">
            <h2 className="m-0 text-base font-semibold">Your keys</h2>
            {list.loading ? (
              <p className="m-0 text-sm text-muted-foreground">Loading…</p>
            ) : list.error ? (
              <p className="m-0 text-sm text-destructive">
                Keys could not be loaded.
              </p>
            ) : !list.data?.keys.length ? (
              <p className="m-0 text-sm text-muted-foreground">
                You have no S3 access keys.
              </p>
            ) : (
              <ul className="m-0 grid list-none divide-y divide-border rounded-lg border border-border p-0">
                {list.data.keys.map((key) => (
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
