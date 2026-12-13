import { useId, useState, type ReactNode } from "react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";

interface Ticket {
  ticket: string;
  state: string;
}
export type AuthorizeNetlify = <T>(input: object) => Promise<T | undefined>;

export function NetlifyAccess({
  authorize,
  change,
  children,
}: {
  authorize: AuthorizeNetlify;
  change: (waiting: boolean) => void;
  children: ReactNode;
}) {
  const clientField = useId();
  const [oauth, setOauth] = useState(false);
  const [client, setClient] = useState("");
  const [ticket, setTicket] = useState<Ticket>();
  const [grant, setGrant] = useState<string>();
  function reset() {
    change(!oauth);
    setGrant(undefined);
    setTicket(undefined);
    setOauth(!oauth);
  }
  async function start() {
    const result = await authorize<Ticket>({ client_id: client.trim() });
    if (result) setTicket(result);
  }
  async function finish() {
    if (!ticket) return;
    const result = await authorize<{ grant: string }>({ state: ticket.state });
    if (result) {
      change(false);
      setGrant(result.grant);
      setTicket(undefined);
    }
  }
  return (
    <div className="grid gap-2">
      {!oauth ? (
        children
      ) : grant ? (
        <div role="status" className="text-sm">
          Netlify authorized. Save within 10 minutes.
          <input type="hidden" name="secret" value={grant} />
        </div>
      ) : (
        <div className="grid gap-2 rounded-lg border p-3 text-sm">
          {ticket ? (
            <>
              <a
                className="w-fit text-primary underline"
                href={`https://app.netlify.com/authorize?response_type=ticket&ticket=${encodeURIComponent(ticket.ticket)}`}
                target="_blank"
                rel="noreferrer"
              >
                Approve on Netlify ↗
              </a>
              <p className="text-muted-foreground">
                Check the app name and permissions in Netlify. Return here after
                approval.
              </p>
              <Button
                type="button"
                className="w-fit"
                size="sm"
                onClick={finish}
              >
                Finish authorization
              </Button>
            </>
          ) : (
            <>
              <label htmlFor={clientField}>Netlify OAuth client ID</label>
              <Input
                id={clientField}
                value={client}
                autoComplete="off"
                onChange={(e) => setClient(e.target.value)}
              />
              <p className="text-muted-foreground">
                Use the public client ID of your organization's Netlify OAuth
                app. Keep the client secret private.
              </p>
              <Button
                type="button"
                className="w-fit"
                size="sm"
                disabled={!client.trim()}
                onClick={start}
              >
                Start authorization
              </Button>
            </>
          )}
        </div>
      )}
      <button
        className="w-fit cursor-pointer text-sm underline underline-offset-4"
        type="button"
        onClick={reset}
      >
        {oauth ? "Use an access token" : "Authorize with Netlify"}
      </button>
    </div>
  );
}
