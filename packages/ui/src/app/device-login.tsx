import { TerminalIcon } from "@primer/octicons-react";
import { useState } from "react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { useRequest } from "@/lib/api";
import type { Session } from "@/lib/contracts";
import { useRequestLifetime } from "@/lib/request-lifetime";

type Preview = {
  origin: string;
  account: string;
  scopes: string[];
  expires_in_days: number;
  confirmation: string;
};

export function DeviceLogin() {
  const session = useRequest<Session>("/api/session");
  return (
    <main className="mx-auto flex min-h-dvh max-w-md flex-col justify-center gap-5 px-6 py-12">
      <div className="flex items-center gap-2 font-semibold">
        <TerminalIcon size={20} /> Crab CLI
      </div>
      <h1 className="text-2xl font-semibold tracking-tight">
        Connect your terminal
      </h1>
      {session.error ? (
        <p role="alert">Could not verify your session. Reload this page.</p>
      ) : !session.data ? (
        <p role="status">Checking your session…</p>
      ) : session.data.mode === "local" ? (
        <p>Browser approval requires a server with account sign-in enabled.</p>
      ) : !session.data.authenticated || !session.data.csrf ? (
        <Button asChild>
          <a href="/auth/login?return_to=%2F-%2Flogin%2Fdevice">
            Sign in to Crab
          </a>
        </Button>
      ) : (
        <Consent key={session.data.sign_in_id} csrf={session.data.csrf} />
      )}
    </main>
  );
}

function Consent({ csrf }: { csrf: string }) {
  const [code, setCode] = useState("");
  const [preview, setPreview] = useState<Preview>();
  const [result, setResult] = useState<string>();
  const [error, setError] = useState<string>();
  const [busy, setBusy] = useState(false);
  const capture = useRequestLifetime({ route: true });

  async function submit(approve?: boolean) {
    if (busy) return;
    const lifetime = capture();
    setBusy(true);
    setError(undefined);
    try {
      const action = approve === undefined ? "preview" : "decision";
      const response = await lifetime.fetch(`/api/cli/device/${action}`, {
        method: "POST",
        headers: { "Content-Type": "application/json", "X-CSRF-Token": csrf },
        body: JSON.stringify({
          user_code: code.trim(),
          confirmation: preview?.confirmation,
          approve,
        }),
      });
      lifetime.check();
      if (!response.ok) {
        setError(
          response.status === 429
            ? "Too many attempts. Try again later."
            : action === "decision"
              ? "Could not confirm the decision. Check your terminal and personal access tokens before trying again."
              : "Check the code and make sure it has not expired. Reload if your sign-in changed.",
        );
        return;
      }
      if (approve === undefined) {
        const data: Preview = await response.json();
        lifetime.check();
        if (data.origin !== location.origin || !data.confirmation)
          throw new Error();
        setPreview(data);
      } else {
        setPreview(undefined);
        setCode("");
        setResult(
          approve
            ? "Approved. Return to your terminal to finish signing in."
            : "Access denied. You can close this tab.",
        );
      }
    } catch {
      if (lifetime.current())
        setError(
          "Connection interrupted. Check the terminal before trying again.",
        );
    } finally {
      if (lifetime.current()) setBusy(false);
    }
  }

  if (result)
    return (
      <>
        <p role="status">{result}</p>
        <a className="underline" href="/-/settings/tokens">
          Manage personal access tokens
        </a>
      </>
    );

  return (
    <>
      <p className="text-sm text-muted-foreground">
        Only enter a code from a terminal you control. Never use a code someone
        sent you.
      </p>
      {preview ? (
        <section className="flex flex-col gap-4 rounded-lg border p-5">
          <p>
            Allow Crab CLI to act as <strong>{preview.account}</strong> on{" "}
            <strong>{preview.origin}</strong>?
          </p>
          <p className="font-mono text-lg tracking-widest">{code}</p>
          <p className="text-sm">
            For {preview.expires_in_days} day, the CLI can read and write
            repositories within your role and read organization membership.
          </p>
          <code className="text-sm">{preview.scopes.join(" · ")}</code>
          <div className="flex gap-2">
            <Button disabled={busy} onClick={() => submit(true)}>
              Approve sign-in
            </Button>
            <Button
              variant="outline"
              disabled={busy}
              onClick={() => submit(false)}
            >
              Deny
            </Button>
          </div>
        </section>
      ) : (
        <form
          className="flex flex-col gap-3"
          onSubmit={(event) => {
            event.preventDefault();
            void submit();
          }}
        >
          <label htmlFor="device-code" className="text-sm font-medium">
            Code from your terminal
          </label>
          <Input
            id="device-code"
            autoComplete="off"
            spellCheck={false}
            required
            maxLength={11}
            className="font-mono tracking-widest"
            placeholder="XXXXX-XXXXX"
            disabled={busy}
            value={code}
            onChange={(event) => setCode(event.target.value.toUpperCase())}
          />
          <Button type="submit" disabled={busy || !code.trim()}>
            Review access
          </Button>
        </form>
      )}
      {error && (
        <p className="text-sm text-destructive" role="alert">
          {error}
        </p>
      )}
    </>
  );
}
