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
import { Checkbox } from "@/components/ui/checkbox";
import { FieldSelect } from "@/components/ui/field-select";
import { Input } from "@/components/ui/input";
import { useRequest } from "@/lib/api";
import type {
  Session,
  PersonalTokenSummary,
  CreatedPersonalToken,
  PersonalTokenCreateRequest,
  PersonalTokenInventory,
} from "@/lib/contracts";

// GitHub CLI asks for repo, read:org, and gist; Crab grants nothing for gist
// or workflow but accepts them so gh's scope check passes.
const SCOPES = [
  {
    scope: "repo",
    label: "repo",
    description:
      "Repositories you can access, up to your own role. Without it, public repositories are read-only.",
  },
  {
    scope: "read:org",
    label: "read:org",
    description: "Organization and team memberships.",
  },
  {
    scope: "delete_repo",
    label: "delete_repo",
    description: "Delete repositories you administer.",
  },
  {
    scope: "gist",
    label: "gist",
    description: "Accepted for GitHub CLI; Crab has no gists.",
  },
  {
    scope: "workflow",
    label: "workflow",
    description: "Accepted for GitHub CLI; grants no extra access.",
  },
] as const;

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

export function PersonalAccessTokensSettingsPanel({
  session,
}: {
  session: Session;
}) {
  const tokens = useRequest<PersonalTokenInventory>(
    session.user ? "/api/personal-access-tokens" : null,
  );
  const [name, setName] = useState("GitHub CLI");
  const [lifetimeDays, setLifetimeDays] = useState("30");
  const [scopes, setScopes] = useState<string[]>(["repo", "read:org", "gist"]);
  const [created, setCreated] = useState<CreatedPersonalToken>();
  const [revealed, setRevealed] = useState(false);
  const [pending, setPending] = useState(false);
  const [message, setMessage] = useState<string>();
  const host = window.location.host;
  const account = useContext(RequestIdentity);
  const recovery = useCredentialRecovery("personal-access-tokens");
  const [createdCheckpoint, setCreatedCheckpoint] = useState<string>();

  useEffect(() => {
    if (
      recovery.status &&
      ["cancelled", "revoked"].includes(recovery.status.state)
    )
      tokens.retry();
  }, [recovery.status, tokens.retry]);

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
    if (!account || !session.sign_in_id || recovery.locked) return;
    const lifetime = capture();
    const body: PersonalTokenCreateRequest = {
      name: name.trim(),
      scopes,
      expires_in_days: Number(lifetimeDays),
      request_id: crypto.randomUUID(),
      expected_sign_in_id: session.sign_in_id,
    };
    const intent = {
      account,
      family: "personal-access-tokens" as const,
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
      if (result?.state === "issued" && "token" in result.credential) {
        setCreated(result.credential);
        setCreatedCheckpoint(JSON.stringify({ format: 1, intent }));
        tokens.retry();
      }
    } catch (error) {
      if (isStaleRequest(error) || !lifetime.current()) return;
      setMessage(error instanceof Error ? error.message : String(error));
    } finally {
      if (lifetime.current()) setPending(false);
    }
  }

  async function revoke(token: PersonalTokenSummary, unfinished = false) {
    const lifetime = capture();
    setPending(true);
    setMessage(undefined);
    try {
      await send(lifetime, `/api/personal-access-tokens/${token.id}`);
      lifetime.check();
      if (created?.id === token.id) {
        if (createdCheckpoint) recovery.discard(createdCheckpoint);
        setCreated(undefined);
        setCreatedCheckpoint(undefined);
      }
      setMessage(
        unfinished
          ? `Cancelled or revoked “${token.name}”.`
          : `Revoked “${token.name}”.`,
      );
      tokens.retry();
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
          Personal access tokens
        </h1>
        <p className="m-0 text-sm text-muted-foreground">
          Use a token with the GitHub CLI and other GitHub-compatible tools.
          Tokens act as your account for the GitHub API and HTTPS Git, never for
          this browser interface.
        </p>
      </div>

      {!session.user ? (
        <p className="m-0 rounded-lg border border-border bg-card p-4 text-sm text-muted-foreground">
          Local sessions do not issue personal access tokens.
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
              <h2 className="m-0 text-base font-semibold">New token</h2>
            </div>
            <div className="grid gap-3 sm:grid-cols-2">
              <div className="grid gap-1.5 text-sm font-medium">
                <label htmlFor="personal-token-name">Note</label>
                <Input
                  id="personal-token-name"
                  value={name}
                  maxLength={100}
                  required
                  onChange={(event) => setName(event.target.value)}
                />
              </div>
              <div className="grid gap-1.5 text-sm font-medium">
                <label htmlFor="personal-token-lifetime">Expiration</label>
                <FieldSelect
                  id="personal-token-lifetime"
                  label="Expiration"
                  value={lifetimeDays}
                  onValueChange={setLifetimeDays}
                  options={LIFETIMES}
                />
              </div>
            </div>
            <fieldset className="m-0 grid gap-2 border-0 p-0">
              <legend className="mb-1 text-sm font-medium">Scopes</legend>
              {SCOPES.map((option) => (
                <label
                  key={option.scope}
                  className="flex items-start gap-2 text-sm"
                >
                  <Checkbox
                    className="mt-0.5"
                    checked={scopes.includes(option.scope)}
                    onCheckedChange={(checked) =>
                      setScopes((current) =>
                        checked === true
                          ? [...current, option.scope]
                          : current.filter((scope) => scope !== option.scope),
                      )
                    }
                  />
                  <span>
                    <code>{option.label}</code>
                    <span className="block text-xs text-muted-foreground">
                      {option.description}
                    </span>
                  </span>
                </label>
              ))}
            </fieldset>
            <div>
              <Button
                type="submit"
                disabled={
                  pending ||
                  recovery.locked ||
                  !session.sign_in_id ||
                  !name.trim()
                }
              >
                Generate token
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
              Resolve the original request in Saved token request before
              generating another token.
            </p>
          )}

          {created && (
            <div className="grid gap-3 rounded-lg border border-border bg-muted/40 p-4">
              <p className="m-0 text-sm font-medium">
                Copy “{created.name}” now. It will not be shown again.
              </p>
              <div className="flex flex-wrap gap-2">
                <Input
                  aria-label="Personal access token"
                  type={revealed ? "text" : "password"}
                  readOnly
                  value={created.token}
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
                    void navigator.clipboard?.writeText(created.token)
                  }
                >
                  Copy
                </Button>
              </div>
              <p className="m-0 text-xs text-muted-foreground">
                Sign in with the GitHub CLI, then let it answer Git credential
                prompts for this host:
              </p>
              <code className="block whitespace-pre-wrap rounded-md border border-border bg-background p-2 text-xs">
                {`gh auth login --hostname ${host} --with-token < token.txt\ngh auth setup-git --hostname ${host}`}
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
              Done saving token
            </Button>
          )}

          <div className="grid gap-2">
            <h2 className="m-0 text-base font-semibold">Your tokens</h2>
            {tokens.loading ? (
              <p className="m-0 text-sm text-muted-foreground">Loading…</p>
            ) : tokens.error ? (
              <p className="m-0 text-sm text-destructive">
                Tokens could not be loaded.
              </p>
            ) : tokens.data?.state === "missing" ? (
              <p className="m-0 text-sm text-muted-foreground">
                The token inventory is not initialized. This is not a confirmed
                empty inventory.
              </p>
            ) : tokens.data?.state !== "ready" ? (
              <p role="alert">Token inventory is unavailable.</p>
            ) : !tokens.data.items.length ? (
              <p className="m-0 text-sm text-muted-foreground">
                You have no personal access tokens.
              </p>
            ) : (
              <ul className="m-0 grid list-none divide-y divide-border rounded-lg border border-border p-0">
                {tokens.data.items.map((token) => (
                  <li
                    key={token.id}
                    className="flex flex-wrap items-center justify-between gap-3 p-3"
                  >
                    <div className="grid gap-1">
                      <span className="text-sm font-medium">
                        {token.name}{" "}
                        {token.expired && (
                          <Badge variant="outline">Expired</Badge>
                        )}
                      </span>
                      <span className="text-xs text-muted-foreground">
                        {token.scopes.length
                          ? token.scopes.join(", ")
                          : "No scopes"}{" "}
                        · Created {day(token.created_at)} ·{" "}
                        {token.expired ? "Expired" : "Expires"}{" "}
                        {day(token.expires_at)}
                      </span>
                    </div>
                    <Button
                      type="button"
                      variant="outline"
                      size="sm"
                      disabled={pending}
                      onClick={() => void revoke(token)}
                    >
                      Revoke
                    </Button>
                  </li>
                ))}
              </ul>
            )}
          </div>

          {tokens.data?.state === "ready" && tokens.data.pending.length > 0 && (
            <section
              aria-label="Unfinished token requests"
              className="grid gap-2"
            >
              <h2 className="m-0 text-base font-semibold">
                Unfinished token requests
              </h2>
              <p className="m-0 text-sm text-muted-foreground">
                These requests have not completed issuance. No usable token or
                secret can be recovered here. Cancel or revoke a request before
                replacing it; issuance may finish while you review this list.
              </p>
              <ul className="m-0 grid list-none divide-y divide-border rounded-lg border border-border p-0">
                {tokens.data.pending.map((token) => (
                  <li
                    key={token.id}
                    className="flex flex-wrap items-center justify-between gap-3 p-3"
                  >
                    <div className="grid gap-1">
                      <span className="text-sm font-medium">
                        {token.name}{" "}
                        <Badge variant="outline">Unfinished issuance</Badge>
                      </span>
                      <code className="text-xs">{token.id}</code>
                      <span className="text-xs text-muted-foreground">
                        {token.scopes.length
                          ? token.scopes.join(", ")
                          : "No scopes"}{" "}
                        · Requested {day(token.created_at)} · Requested expiry{" "}
                        {day(token.expires_at)}
                      </span>
                    </div>
                    <Button
                      type="button"
                      variant="outline"
                      size="sm"
                      disabled={pending}
                      onClick={() => void revoke(token, true)}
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
