import { useCallback, useEffect, useRef, useState } from "react";
import { abortSharedRequests, privateRequest, useRequest } from "@/lib/api";
import type { Session } from "@/lib/contracts";

type AcceptedSession = { session: Session; generation: number };

function sameScope(first: Session, second: Session) {
  return (
    first.authenticated === second.authenticated &&
    first.mode === second.mode &&
    first.account === second.account &&
    first.csrf === second.csrf
  );
}

export function useSession() {
  const [revision, setRevision] = useState(0);
  const accepted = useRef<AcceptedSession>(undefined);
  const load = useCallback(async (url: string, signal: AbortSignal) => {
    const result = await privateRequest<Session>(url, signal);
    // An obsolete response must not revoke the current owner's reads or adopt
    // its session. Cancellation can race completed body parsing.
    if (signal.aborted) throw signal.reason;
    const previous = accepted.current;
    const changed = !previous || !sameScope(previous.session, result.data);
    if (changed) abortSharedRequests();
    const data = {
      session: result.data,
      generation: (previous?.generation ?? 0) + Number(changed),
    };
    accepted.current = data;
    return { ...result, data };
  }, []);
  useEffect(() => {
    const refresh = () => setRevision((value) => value + 1);
    window.addEventListener("crab-session-expired", refresh);
    return () => window.removeEventListener("crab-session-expired", refresh);
  }, []);
  // The accepted snapshot and generation travel together. An unchanged
  // session check keeps denied-view errors and unsaved controls in place.
  return useRequest<AcceptedSession>("/api/session", undefined, load, {
    revision,
  });
}
