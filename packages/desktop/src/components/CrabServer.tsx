import { useEffect, useRef, useState } from "react";
import { serverOrigin, serverRemote, type ServerAccount, type ServerCommand } from "../../services/crab-server";
import { requestConfirmation } from "../lib/application-dialogs";
import { Button } from "./ui/button";
import { Input } from "./ui/input";

const LAST_SERVER = "crab.lastServer";

interface Props {
  onSelect?: (url: string) => void;
  onBusy?: (busy: boolean) => void;
}

export function ServerConnection({ onSelect, onBusy }: Props) {
  const [address, setAddress] = useState(() => localStorage.getItem(LAST_SERVER) ?? "");
  const [account, setAccount] = useState<ServerAccount>();
  const [busy, setBusy] = useState<ServerCommand["action"]>();
  const [code, setCode] = useState("");
  const [error, setError] = useState("");
  const loggingIn = useRef(false);
  useEffect(() => () => {
    if (loggingIn.current) void window.crab.server.command(null);
  }, []);

  const remote = serverRemote(address.trim());
  let origin = remote?.origin ?? "";
  if (!remote && address) {
    try { origin = serverOrigin(address); } catch { /* The field is still being edited. */ }
  }
  const url = remote ? origin + "/" + remote.repository + ".git" : "";
  useEffect(() => { onSelect?.(url); }, [onSelect, url]);
  useEffect(() => { onBusy?.(!!busy); }, [onBusy, busy]);

  async function run(action: ServerCommand["action"]) {
    if (action === "logout" && !await requestConfirmation(
      "Remove all local Crab CLI accounts and the CLI’s Git helper for " + origin + "?"
    )) return;
    setError("");
    setBusy(action);
    loggingIn.current = action === "login";
    const stop = loggingIn.current ? window.crab.server.onCode(setCode) : undefined;
    try {
      const result = await window.crab.server.command({ action, origin });
      if (!result) return;
      localStorage.setItem(LAST_SERVER, origin);
      setAccount(action === "logout" ? undefined : result);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
      if (action === "status") setAccount(undefined);
    } finally {
      loggingIn.current = false;
      stop?.();
      setCode("");
      setBusy(undefined);
    }
  }

  return (
    <div className="space-y-2 text-xs">
      <label className="block text-muted-foreground">
        {onSelect ? "Repository URL" : "Server address"}
        <Input className="mt-1 block w-full font-mono" value={address} disabled={!!busy}
          placeholder={onSelect ? "https://git.example.com/team/project.git" : "https://git.example.com"}
          onChange={event => {
            const value = event.target.value;
            if (serverRemote(value.trim())?.origin !== origin) setAccount(undefined);
            setAddress(value);
            setError("");
          }} />
      </label>
      {address && !origin && <p role="alert">Enter an HTTPS address.</p>}
      {onSelect && origin && !url && <p>Include the owner and repository, e.g. {origin}/team/project.git</p>}
      <div className="flex flex-wrap items-center gap-2">
        <strong className="mr-auto">Git access{account && " · " + account.login}</strong>
        <Button variant="outline" size="compact" disabled={!origin || !!busy} onClick={() => void run("status")}>Check account</Button>
        {account && <Button variant="outline" size="compact" disabled={!!busy} onClick={() => void run("logout")}>Sign out</Button>}
        {!account && (busy === "login"
          ? <Button variant="outline" size="compact" onClick={() => void window.crab.server.command(null)}>Cancel sign-in</Button>
          : <Button size="compact" disabled={!origin || !!busy} onClick={() => void run("login")}>Sign in for Git</Button>)}
      </div>
      <p className="text-muted-foreground">Uses the Crab CLI account on this device for Git and Git LFS.</p>
      {busy && <div role="status">{code ?
        <div className="flex flex-wrap items-center gap-2">
          Enter <strong className="select-text font-mono">{code}</strong> on {origin}.
          <Button size="compact" onClick={() => void window.crab.openUrl(origin + "/-/login/device")
            .catch(() => setError("Open " + origin + "/-/login/device in your browser."))}>Authorize Git</Button>
        </div> : "Contacting Crab Server…"}</div>}
      {error && <p role="alert" className="text-destructive">{error}</p>}
    </div>
  );
}
