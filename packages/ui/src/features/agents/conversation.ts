import { useCallback, useLayoutEffect, useRef, useState } from "react";
import { endpoint, type Repository } from "@/lib/api";
import type { AgentEvent, AgentSessionView } from "@/lib/contracts";
import { useRequestLifetime } from "@/lib/request-lifetime";
import { readEvents, StreamGap } from "./stream";

type Detail =
  | AgentSessionView
  | { session_id: string; status: "starting"; model_execution: false };
const unavailable =
  "Conversation status is temporarily unavailable. Reconnect before sending another request.";
const expired = "This conversation expired or access was revoked.";
const changed = "Conversation changed. Reconnect to reload.";

function endsStream(event?: AgentEvent) {
  return (
    event?.type === "completed" ||
    event?.type === "interrupted" ||
    event?.type === "waiting"
  );
}

export function useConversation(repo: Repository, id: string | undefined) {
  const capture = useRequestLifetime({ scope: repo.id, route: true });
  const [snapshot, setSnapshot] = useState<Detail>();
  const [events, setEvents] = useState<AgentEvent[]>([]);
  const [error, setError] = useState("");
  const [retry, setRetry] = useState(0);
  const reconnect = useCallback(() => setRetry((v) => v + 1), []);
  const history = useRef<{
    owner: typeof capture;
    snapshot: AgentSessionView;
    events: AgentEvent[];
  } | null>(null);
  useLayoutEffect(() => {
    setSnapshot(undefined);
    setEvents([]);
    setError("");
    if (
      history.current?.owner !== capture ||
      history.current.snapshot.session_id !== id
    )
      history.current = null;
    if (!id) return;
    const controller = new AbortController();
    const { signal } = controller;
    const lifetime = capture(() => !signal.aborted);
    const path = "agents/sessions/" + id;
    let timer: number | undefined;
    let expiry: number | undefined;
    let failures = 0;
    let startDelay = 700;
    function fail(message: string) {
      if (!lifetime.current()) return;
      controller.abort();
      window.clearTimeout(timer);
      window.clearTimeout(expiry);
      history.current = null;
      setEvents([]);
      setSnapshot(undefined);
      setError(message);
    }
    function arm(deadline: number) {
      if (!Number.isSafeInteger(deadline) || deadline <= Date.now())
        throw new Error(expired);
      expiry ??= window.setTimeout(() => fail(expired), deadline - Date.now());
    }
    async function load() {
      const cached = history.current;
      if (cached) arm(cached.snapshot.expires_ms);
      const response = await lifetime.fetch(endpoint(repo, path), {
        signal,
        headers: { "X-Crab-Repository-Id": repo.id },
      });
      if (response.status === 503) throw new Error(unavailable);
      if (!response.ok) throw new Error(expired);
      const value: Detail = await lifetime.read(() => response.json());
      if (value.session_id !== id) throw new Error(changed);
      if (!value.model_execution) {
        if (cached || value.status !== "starting")
          throw new Error("Execution is unavailable for this conversation.");
        setSnapshot(value);
        return;
      }
      // Only an authorized snapshot of the same append-only journal can
      // revive a confirmed prefix. Never carry it across sign-ins or routes.
      if (
        cached &&
        (cached.snapshot.expires_ms !== value.expires_ms ||
          cached.snapshot.source.commit !== value.source.commit ||
          cached.snapshot.profile !== value.profile ||
          value.last_seq <
            Math.max(cached.events.length, cached.snapshot.last_seq))
      )
        throw new Error(changed);
      arm(value.expires_ms);
      const journal = {
        owner: capture,
        snapshot: value,
        events: cached?.events ?? [],
      };
      history.current = journal;
      setEvents(journal.events);
      setSnapshot(value);
      return journal;
    }
    async function connect() {
      let streaming = false;
      try {
        const journal = await load();
        if (journal) {
          const { snapshot } = journal;
          const append = (batch: AgentEvent[]) => {
            lifetime.check();
            arm(snapshot.expires_ms);
            journal.events = [...journal.events, ...batch];
            setEvents(journal.events);
          };
          const fetchEvents = (accept: string) => {
            const after = String(journal.events.length);
            return lifetime.fetch(endpoint(repo, path + "/events", { after }), {
              signal,
              headers: { "X-Crab-Repository-Id": repo.id, Accept: accept },
            });
          };
          // Replay saved history in bounded pages. Live events need a fresh
          // authorization per delivery, which is costly on long transcripts.
          while (journal.events.length < snapshot.last_seq) {
            const cursor = journal.events.length;
            const page = await fetchEvents("application/json");
            if (page.status === 503)
              throw new Error(
                "Private history is unavailable. Reconnect to verify the saved conversation.",
              );
            if (!page.ok) throw new Error(expired);
            const { events, next }: { events: AgentEvent[]; next: number } =
              await lifetime.read(() => page.json());
            if (
              !events.length ||
              next !== cursor + events.length ||
              events.some((event, i) => event.seq !== cursor + i + 1)
            )
              throw new Error(changed);
            append(events);
          }
          if (
            endsStream(journal.events.at(-1)) &&
            journal.events.length === snapshot.last_seq
          )
            return;
          streaming = true;
          const response = await fetchEvents("text/event-stream");
          if (response.status === 503) throw new Error(unavailable);
          if (!response.ok || !response.body) throw new Error(expired);
          await readEvents(response.body, journal.events.length, (event) =>
            append([event]),
          );
          streaming = false;
          lifetime.check();
          if (endsStream(journal.events.at(-1))) {
            const latest = await load();
            if (latest?.snapshot.last_seq === journal.events.length) return;
          }
          timer = window.setTimeout(connect, 700);
        } else {
          // Repository delivery can take several alarm attempts. Back off
          // only before the journal exists, never on a live stream handoff.
          timer = window.setTimeout(connect, startDelay);
          startDelay = Math.min(startDelay * 2, 15_000);
        }
      } catch (cause) {
        if (!lifetime.current()) return;
        // Only retry interrupted reads. A missing durable page or a denial
        // requires explicit recovery, never a replay of the original write.
        if (
          streaming &&
          (cause instanceof StreamGap || cause instanceof TypeError) &&
          failures < 2
        ) {
          setSnapshot(undefined);
          setEvents([]);
          timer = window.setTimeout(connect, 700 * ++failures);
          return;
        }
        fail(
          cause instanceof Error ? cause.message : "Connection interrupted.",
        );
      }
    }
    function revalidate() {
      if (!document.hidden) reconnect();
    }
    document.addEventListener("visibilitychange", revalidate);
    // A superseded activation must not start another history read.
    queueMicrotask(() => {
      if (lifetime.current()) void connect();
    });
    return () => {
      document.removeEventListener("visibilitychange", revalidate);
      window.clearTimeout(timer);
      window.clearTimeout(expiry);
      controller.abort();
    };
  }, [repo.id, repo.owner, repo.name, id, retry, capture, reconnect]);
  return {
    detail: snapshot?.model_execution ? snapshot : undefined,
    starting: snapshot?.status === "starting",
    events,
    error,
    reconnect,
  };
}
