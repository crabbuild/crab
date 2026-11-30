import { useEffect, useState } from "react";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import type { Draft } from "./model";
import type { TeamChoice } from "./hierarchy";

interface Data {
  draft: Draft;
  parent: TeamChoice | null;
}
export interface TeamDraftCheckpoint {
  key: string;
  content: string;
}
export const teamDraftEvent = "crab-team-drafts-changed";
const prefix = "crab.teams.draft.v1:";
export function teamDraftPrefix(account: string) {
  return `${prefix}${encodeURIComponent(account)}:`;
}
function object(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}
function data(value: unknown): value is Data {
  if (!object(value) || !object(value.draft)) return false;
  const { draft, parent } = value;
  return (
    typeof draft.name === "string" &&
    typeof draft.description === "string" &&
    ["secret", "closed"].includes(String(draft.visibility)) &&
    Number.isSafeInteger(draft.version) &&
    Number(draft.version) >= 0 &&
    (parent === null ||
      (object(parent) &&
        typeof parent.id === "string" &&
        typeof parent.name === "string" &&
        Number.isSafeInteger(parent.version) &&
        typeof parent.canManage === "boolean"))
  );
}
export function clearTeamDraft(checkpoint: TeamDraftCheckpoint) {
  // Clear only the draft captured before this write, including after a reload.
  if (sessionStorage.getItem(checkpoint.key) !== checkpoint.content)
    return false;
  sessionStorage.removeItem(checkpoint.key);
  window.dispatchEvent(
    new CustomEvent(teamDraftEvent, {
      detail: { ...checkpoint, removed: true },
    }),
  );
  return true;
}
export function useTeamDraft(
  account: string | null,
  organization: string,
  team: string | null,
  locked: boolean,
) {
  const key = `${teamDraftPrefix(account ?? "")}${organization}:${team ?? "new"}`;
  function load(): { value: Data | null; error?: string } {
    try {
      const raw = sessionStorage.getItem(key);
      if (raw === null) return { value: null };
      const saved: unknown = JSON.parse(raw);
      if (
        !object(saved) ||
        saved.format !== 1 ||
        saved.account !== account ||
        saved.organization !== organization ||
        saved.team !== team ||
        !data(saved.data)
      )
        throw new Error(
          "The saved team draft could not be read. Its recovery record has been retained.",
        );
      return { value: saved.data };
    } catch (error) {
      return {
        value: null,
        error:
          error instanceof Error
            ? error.message
            : "Team draft storage is unavailable.",
      };
    }
  }
  const [state, setState] = useState(load);
  const content = (value: Data) =>
    JSON.stringify({ format: 1, account, organization, team, data: value });
  let exported: string | null = null;
  try {
    exported = state.value ? content(state.value) : sessionStorage.getItem(key);
  } catch {
    // Current text stays exportable even when the saved record is unavailable.
  }
  function save(value: Data) {
    try {
      if (!account)
        throw new Error("Sign in with the account that started this draft.");
      const serialized = content(value);
      sessionStorage.setItem(key, serialized);
      setState({ value });
      window.dispatchEvent(new Event(teamDraftEvent));
      return { key, content: serialized };
    } catch {
      setState({
        value,
        error:
          "The browser could not save this team draft. Copy your text or allow site storage, then retry. No new changes were sent.",
      });
    }
  }
  function discard() {
    try {
      const saved = sessionStorage.getItem(key);
      if (saved !== null) clearTeamDraft({ key, content: saved });
      setState({ value: null });
    } catch {
      setState({
        ...state,
        error:
          "The draft could not be discarded. Allow browser storage and retry.",
      });
    }
  }
  useEffect(() => {
    const cleared = (event: Event) => {
      const checkpoint = (
        event as CustomEvent<TeamDraftCheckpoint & { removed: boolean }>
      ).detail;
      if (!checkpoint?.removed) return;
      setState((old) =>
        checkpoint.key === key &&
        old.value &&
        content(old.value) === checkpoint.content
          ? { value: null }
          : old,
      );
    };
    window.addEventListener(teamDraftEvent, cleared);
    return () => window.removeEventListener(teamDraftEvent, cleared);
  }, [key, account, organization, team]);
  useEffect(() => {
    if (!state.value && !state.error) return;
    const preserve = (event: BeforeUnloadEvent) => event.preventDefault();
    window.addEventListener("beforeunload", preserve);
    return () => window.removeEventListener("beforeunload", preserve);
  }, [state.value, state.error]);
  return {
    ...state,
    save,
    discard,
    checkpoint: () => (state.value ? save(state.value) : undefined),
    feedback:
      state.error || state.value ? (
        <Alert
          role={state.error ? "alert" : "status"}
          variant={state.error ? "destructive" : "default"}
        >
          <AlertTitle>
            {state.error
              ? "Team draft recovery is blocked"
              : "Team draft saved in this tab"}
          </AlertTitle>
          <AlertDescription>
            <p>
              {state.error ||
                "This draft belongs to your account and retains the original revision until submitted or discarded. Closing this tab ends its saved draft."}
            </p>
            {state.error && (
              <Button
                type="button"
                variant="outline"
                disabled={locked}
                onClick={() =>
                  state.value ? save(state.value) : setState(load())
                }
              >
                Retry draft storage
              </Button>
            )}
            {exported !== null && (
              <Button asChild variant="ghost">
                <a
                  download="crab-team-draft.json"
                  href={`data:application/json;charset=utf-8,${encodeURIComponent(exported)}`}
                >
                  Export team draft
                </a>
              </Button>
            )}
            <Button
              type="button"
              variant="ghost"
              disabled={locked}
              onClick={discard}
            >
              Discard team draft
            </Button>
          </AlertDescription>
        </Alert>
      ) : null,
  };
}

export function listTeamDrafts(account: string) {
  const prefix = teamDraftPrefix(account);
  return Array.from({ length: sessionStorage.length }, (_, index) =>
    sessionStorage.key(index),
  )
    .filter((key): key is string => key !== null && key.startsWith(prefix))
    .flatMap((key) => {
      const content = sessionStorage.getItem(key);
      if (content === null) return [];
      let location:
        | { organization: string; team: string | null; data: Data }
        | undefined;
      try {
        const saved: unknown = JSON.parse(content);
        const uuid = (value: unknown) =>
          typeof value === "string" &&
          /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(value);
        if (
          object(saved) &&
          saved.format === 1 &&
          saved.account === account &&
          uuid(saved.organization) &&
          (saved.team === null || uuid(saved.team)) &&
          data(saved.data) &&
          key === `${prefix}${saved.organization}:${saved.team ?? "new"}`
        )
          location = {
            organization: String(saved.organization),
            team: saved.team as string | null,
            data: saved.data,
          };
      } catch {
        /* Malformed records remain individually exportable. */
      }
      return [{ key, content, location }];
    });
}
