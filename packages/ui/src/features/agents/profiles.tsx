import { useState } from "react";
import { Settings2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import type { AgentProfileSelection } from "@/lib/contracts";
import { useRequestLifetime } from "@/lib/request-lifetime";

export function ProfileSettings({
  repo,
  csrf,
  refresh,
}: {
  repo: Repository;
  csrf: string;
  refresh: () => void;
}) {
  const [open, setOpen] = useState(false);
  const url = endpoint(repo, "agents/admin/profiles");
  const { data, error, retry } = useRequest<AgentProfileSelection>(
    open ? url : null,
    repo.id,
  );
  const capture = useRequestLifetime({ scope: repo.id, route: true });
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState("");
  const [pending, setPending] = useState<string>();

  async function save(form?: HTMLFormElement) {
    if (busy || !data) return;
    const lifetime = capture();
    const headers = {
      "X-CSRF-Token": csrf,
      "X-Crab-Repository-Id": repo.id,
      "Content-Type": "application/json",
    };
    const requestId = pending ?? crypto.randomUUID();
    setBusy(true);
    setNotice("");
    try {
      if (form && !pending) {
        const selected = new FormData(form).getAll("profile");
        if (
          data.selected.some((id) => !selected.includes(id)) &&
          !window.confirm(
            "Stop sessions using the removed profiles? Authors will lose access to those conversations. Recorded charges remain.",
          )
        )
          return;
        const response = await lifetime.fetch(url, {
          method: "POST",
          headers,
          body: JSON.stringify({
            request_id: requestId,
            revision: data.revision,
            catalog: data.catalog,
            selected,
          }),
        });
        if (response.status === 409) {
          setNotice(
            "Could not save. Review the current settings and resolve any pending publication before trying again.",
          );
          retry();
          return;
        }
        if (response.status === 403 || response.status === 404) {
          setNotice(
            "Profile settings are no longer available. Check your access.",
          );
          retry();
          return;
        }
        if (response.status !== 204) throw new Error();
      } else {
        // A lost response can follow a committed revocation. Only read
        // the current policy here, never resend a destructive selection.
        const response = await lifetime.fetch(url, { headers });
        if (!response.ok) throw new Error();
        const saved = await lifetime.read<AgentProfileSelection>(() =>
          response.json(),
        );
        if (saved.revision !== requestId) {
          setPending(undefined);
          setNotice(
            "The current selection differs from this request. Review the saved profiles.",
          );
          retry();
          return;
        }
      }
      setPending(undefined);
      setOpen(false);
      refresh();
    } catch {
      if (!lifetime.current()) return;
      setPending(requestId);
      setNotice(
        "Save unconfirmed. Check the saved profiles before making another change.",
      );
    } finally {
      if (lifetime.current()) setBusy(false);
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (busy) return;
        setOpen(next);
        if (!next) {
          setNotice("");
          if (pending) {
            setPending(undefined);
            refresh();
          }
        }
      }}
    >
      <DialogTrigger asChild>
        <Button variant="outline" size="sm" className="mt-4">
          <Settings2 />
          Agent profiles
        </Button>
      </DialogTrigger>
      <DialogContent className="max-h-[85dvh] overflow-y-auto sm:max-w-lg">
        <DialogTitle>Agent profiles</DialogTitle>
        <DialogDescription>
          Choose which operator-approved profiles writers can use in this
          repository. Saving pins these versions. New or changed profiles need
          approval here.
        </DialogDescription>
        {notice && <p role="alert">{notice}</p>}
        {error ? (
          <div>
            <p role="alert">{error}</p>
            <Button variant="outline" onClick={retry}>
              Reload profiles
            </Button>
          </div>
        ) : !data ? (
          <p role="status">Loading profiles…</p>
        ) : (
          <form
            key={data.revision ?? data.catalog}
            className="grid min-w-0 gap-4"
            onSubmit={(e) => {
              e.preventDefault();
              void save(e.currentTarget);
            }}
          >
            <fieldset
              className="grid min-w-0 gap-2"
              disabled={busy || !!pending}
            >
              <legend className="sr-only">Allowed profiles</legend>
              {data.profiles.map((p) => (
                <label
                  key={p.id}
                  className="flex min-w-0 items-start gap-3 rounded-lg border p-3"
                >
                  <input
                    type="checkbox"
                    className="mt-1"
                    name="profile"
                    value={p.id}
                    aria-label={p.id}
                    defaultChecked={data.selected.includes(p.id)}
                  />
                  <span className="grid min-w-0 gap-1 [overflow-wrap:anywhere]">
                    <strong>{p.id}</strong>
                    {p.model_execution ? (
                      <>
                        <span>
                          {p.model} · $
                          {(p.limits.spend_microusd / 1e6).toFixed(6)} per
                          session
                        </span>
                        {p.limits.command_seconds != null && (
                          <span>
                            Up to {p.limits.command_seconds} seconds per offline
                            command
                          </span>
                        )}
                        <span>{p.destination}</span>
                        <span>{p.retention}</span>
                      </>
                    ) : (
                      <span>Source preview only</span>
                    )}
                    <span className="text-xs text-muted-foreground">
                      {p.tools.join(", ")}
                    </span>
                  </span>
                </label>
              ))}
            </fieldset>
            <p className="text-muted-foreground">
              Clear all profiles to disable Crab Agent. Removing a profile stops
              its sessions and closes access to their history.
            </p>
            {pending ? (
              <Button type="button" disabled={busy} onClick={() => void save()}>
                Check saved profiles
              </Button>
            ) : (
              <Button type="submit" disabled={busy}>
                Save profiles
              </Button>
            )}
          </form>
        )}
      </DialogContent>
    </Dialog>
  );
}
