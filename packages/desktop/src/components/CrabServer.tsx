import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import { ArrowUpRight, FileDown } from "lucide-react";
import {
  repositoryPages, serverOrigin, serverPages, serverRemote, validRepository,
  type ServerAccount, type ServerCatalog, type ServerCommand, type ServerTarget,
} from "../../electron/crab-server";
import { Button } from "./ui/button";
import { Input } from "./ui/input";
import { requestConfirmation } from "../lib/application-dialogs";

const LAST_SERVER = "crab.lastServer";
const listeners = new Set<() => void>();

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

function remember(origin: string) {
  localStorage.setItem(LAST_SERVER, origin);
  localStorage.setItem("crab.server:" + origin, "1");
  listeners.forEach(listener => listener());
}

// The HTTPS URL shape alone cannot distinguish a Crab Server from another forge.
function knownRemote(remote: string) {
  const parsed = serverRemote(remote);
  return parsed && localStorage.getItem("crab.server:" + parsed.origin) ? parsed : undefined;
}

const message = (error: unknown) => error instanceof Error ? error.message : String(error);

interface Props {
  remote?: string;
  onClone?: (url: string) => void;
  onSelect?: (url: string) => void;
}

export function ServerPanel({ remote, onClone, onSelect }: Props) {
  const previous = localStorage.getItem(LAST_SERVER) ?? "";
  const current = remote ? (onSelect ? serverRemote(remote) : knownRemote(remote)) : undefined;
  const [address, setAddress] = useState(current?.origin ?? previous);
  const [repository, setRepository] = useState(current?.repository ?? "");
  const [account, setAccount] = useState<ServerAccount>();
  const [owner, setOwner] = useState("");
  const [catalog, setCatalog] = useState<ServerCatalog>();
  const [busy, setBusy] = useState<ServerCommand["action"]>();
  const [code, setCode] = useState("");
  const [error, setError] = useState("");
  const loggingIn = useRef(false);
  useEffect(() => () => {
    if (loggingIn.current) void window.crab.server.command(null);
  }, []);

  let origin = "";
  try { origin = serverOrigin(address); } catch { /* The field remains editable while incomplete. */ }
  const valid = !!origin && validRepository(repository);
  const cloneURL = valid ? origin + "/" + repository + ".git" : "";
  useEffect(() => { onSelect?.(cloneURL); }, [cloneURL, onSelect]);

  async function show(page: ServerTarget["page"]) {
    setError("");
    try {
      await window.crab.server.open({ origin, repository, page });
      remember(origin);
    } catch (err) { setError(message(err)); }
  }

  async function run(action: ServerCommand["action"], after?: string) {
    if (action === "logout" && !await requestConfirmation(
      "Remove all local Crab CLI accounts and the CLI’s Git helper for " + origin + "? Server windows stay signed in."
    )) return;
    setError("");
    setBusy(action);
    loggingIn.current = action === "login";
    const stop = loggingIn.current ? window.crab.server.onCode(setCode) : undefined;
    try {
      const result = await window.crab.server.command(action === "list"
        ? { action, origin, owner: owner.trim(), after } : { action, origin });
      if (!result) return;
      remember(origin);
      if ("items" in result) {
        setCatalog(result);
      } else {
        setAccount(action === "logout" ? undefined : result);
        setCatalog(undefined);
      }
    } catch (err) {
      setError(message(err));
      if (action === "status") setAccount(undefined);
    } finally {
      loggingIn.current = false;
      stop?.();
      setCode("");
      setBusy(undefined);
    }
  }

  function changeAddress(value: string) {
    const parsed = value.endsWith(".git") ? serverRemote(value) : undefined;
    setAddress(parsed?.origin ?? value);
    setRepository(parsed?.repository ?? "");
    setError("");
    setAccount(undefined);
    setCatalog(undefined);
    setOwner("");
  }

  const shortcut = (page: ServerTarget["page"], label: string, enabled: boolean) => (
    <Button key={page} type="button" size="compact" variant="ghost" disabled={!enabled}
      className="justify-between text-xs" onClick={() => void show(page)}>
      {label} <ArrowUpRight size={12} className="text-muted-foreground" />
    </Button>
  );
  return (
    <div className="space-y-3 text-xs">
      <label className="block space-y-1">Server address
        <Input className="block w-full" aria-label="Server address" placeholder="https://git.example.com" value={address} disabled={!!busy}
          onChange={event => changeAddress(event.target.value)} />
      </label>
      {address && !origin && <p role="alert">Enter an HTTPS address or a local loopback server.</p>}
      {!onSelect && <div className="grid grid-cols-3 gap-1">
        {Object.entries(serverPages).map(([page, [label]]) => page === "device" ? null :
          shortcut(page as keyof typeof serverPages, label, !!origin))}
      </div>}
      <div className="space-y-2 border-t border-border pt-3">
        <p className="font-medium">Repository</p>
        <div className="flex gap-2">
          <Input className="flex-1" aria-label="Server repository" placeholder="owner/repository" value={repository}
            onChange={event => setRepository(event.target.value)} />
          {onClone && <Button variant="outline" disabled={!valid} onClick={() => { remember(origin); onClone(cloneURL); }}>
            <FileDown size={14} /> Clone
          </Button>}
        </div>
        {!onSelect && <div className="grid grid-cols-3 gap-1">
          {Object.entries(repositoryPages).map(([page, [label]]) =>
            shortcut(page as keyof typeof repositoryPages, label, valid))}
        </div>}
      </div>
      {!origin.startsWith("http:") && <div className="space-y-2 border-t border-border pt-3">
        <div className="flex flex-wrap items-center gap-2">
          <strong className="mr-auto">Git access{account && " · " + account.login}</strong>
          <Button variant="outline" size="compact" disabled={!origin || !!busy} onClick={() => void run("status")}>Check account</Button>
          {account && <Button variant="outline" size="compact" disabled={!!busy} onClick={() => void run("logout")}>Sign out</Button>}
          {busy === "login"
            ? <Button variant="outline" size="compact" onClick={() => void window.crab.server.command(null)}>Cancel sign-in</Button>
            : <Button size="compact" disabled={!origin || !!busy} onClick={() => void run("login")}>Sign in for Git</Button>}
        </div>
        <p className="text-muted-foreground">Git uses the Crab CLI account on this device. Server screens use their own sign-in.</p>
        {busy && <div role="status">{code ?
          <div className="flex items-center gap-2">Enter <strong className="select-text font-mono">{code}</strong> on {origin}.
            <Button size="compact" onClick={() => void show("device")}>Authorize Git</Button>
          </div> : "Contacting Crab Server…"}</div>}
        <div className="flex gap-2">
          <Input className="flex-1" aria-label="Repository owner" placeholder="Account or organization (defaults to you)" value={owner}
            disabled={!!busy} onChange={event => { setOwner(event.target.value); setCatalog(undefined); }} />
          <Button variant="outline" disabled={!origin || !!busy} onClick={() => void run("list")}>List repositories</Button>
        </div>
        {catalog && <div className="max-h-40 overflow-auto rounded border border-border p-1">
          {!catalog.items.length && <p className="p-2">No repositories on this page.</p>}
          {catalog.items.map(item => <Button key={item.nameWithOwner} variant="ghost" size="compact"
            className="flex w-full justify-between text-xs" onClick={() => { setRepository(item.nameWithOwner); setCatalog(undefined); }}>
            {item.nameWithOwner}<span className="text-muted-foreground">{item.isArchived ? "Archived" : item.visibility}</span>
          </Button>)}
          {catalog.next && <Button variant="outline" size="compact" disabled={!!busy} onClick={() => void run("list", catalog.next ?? undefined)}>Next page</Button>}
        </div>}
      </div>}
      {error && <p role="alert" className="text-destructive">{error}</p>}
    </div>
  );
}

export function rememberServerClone(url: string) {
  const remote = serverRemote(url);
  if (remote) remember(remote.origin);
}

export function ServerPullRequests({ remote }: { remote: string }) {
  const known = useSyncExternalStore(subscribe, () => !!knownRemote(remote));
  const [error, setError] = useState("");
  const target = known && serverRemote(remote);
  if (!target) return null;
  return (
    <>
      <Button variant="ghost" size="compact" className="text-xs" onClick={() => {
        setError("");
        void window.crab.server.open({ ...target, page: "pulls" }).catch(err => setError(message(err)));
      }}>
        Pull Requests <ArrowUpRight size={12} />
      </Button>
      {error && <span role="alert" className="text-xs text-destructive">{error}</span>}
    </>
  );
}
