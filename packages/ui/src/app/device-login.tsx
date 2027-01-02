import { TerminalIcon } from "@primer/octicons-react";
import crabMark from "../../../web/crab.optimized.svg";
import "@/features/auth/sign-in.css";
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
    <main className="sign-in-page">
      <title>Connect your terminal · Crab</title>
      <div className="sign-in-main flex min-w-0 flex-col gap-5 p-6 sm:p-8 [&_button]:min-h-11">
        <header className="flex flex-col items-start gap-4">
          <img
            className="brand-mark"
            src={crabMark}
            width={56}
            height={56}
            alt="Crab"
          />
          <h1 className="text-[1.75rem] leading-tight font-semibold tracking-tight">
            Connect your terminal
          </h1>
        </header>
        {session.error ? (
          <>
            <p role="alert">Could not verify your session.</p>
            <Button variant="outline" onClick={session.retry}>
              Try again
            </Button>
          </>
        ) : !session.data ? (
          <p role="status">Checking your session…</p>
        ) : session.data.mode === "local" ? (
          <p>
            Browser approval requires a server with account sign-in enabled.
          </p>
        ) : !session.data.authenticated || !session.data.csrf ? (
          <Button className="sign-in-action" asChild>
            <a href="/auth/login?return_to=%2F-%2Flogin%2Fdevice">
              Sign in to Crab
            </a>
          </Button>
        ) : (
          <Consent key={session.data.sign_in_id} csrf={session.data.csrf} />
        )}
      </div>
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
      <p className="text-sm leading-relaxed text-pretty text-muted-foreground">
        Only enter a code from a terminal you control. Never use a code someone
        sent you.
      </p>
      {preview ? (
        <section className="flex flex-col gap-4 border-t pt-4 [overflow-wrap:anywhere]">
          <p>
            Allow Crab CLI to act as <strong>{preview.account}</strong> on{" "}
            <strong>{preview.origin}</strong>?
          </p>
          <p className="font-mono text-lg tracking-widest">{code}</p>
          <p className="text-sm">
            For {preview.expires_in_days}{" "}
            {preview.expires_in_days === 1 ? "day" : "days"}, the CLI can read
            and write repositories within your role and read organization
            membership.
          </p>
          <code className="text-sm">{preview.scopes.join(" · ")}</code>
          <div className="flex flex-wrap gap-2">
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
          <label
            htmlFor="device-code"
            className="flex items-center gap-2 text-sm font-medium"
          >
            <TerminalIcon aria-hidden="true" /> Code from your terminal
          </label>
          <Input
            id="device-code"
            autoComplete="off"
            spellCheck={false}
            required
            maxLength={11}
            className="h-14 bg-muted text-center font-mono text-xl tracking-widest md:text-xl"
            aria-invalid={!!error}
            aria-describedby={error ? "device-error" : undefined}
            placeholder="XXXXX-XXXXX"
            disabled={busy}
            value={code}
            onChange={(event) => {
              setError(undefined);
              setCode(event.target.value.toUpperCase());
            }}
          />
          <Button
            className="sign-in-action"
            type="submit"
            disabled={busy || !code.trim()}
          >
            {busy ? "Checking code…" : "Review access"}
          </Button>
        </form>
      )}
      {error && (
        <p id="device-error" className="text-sm text-destructive" role="alert">
          {error}
        </p>
      )}
    </>
  );
}
