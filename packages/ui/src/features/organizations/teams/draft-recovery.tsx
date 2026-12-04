import { useEffect, useState } from "react";
import { Link } from "@/components/navigation/link";
import { Button } from "@/components/ui/button";
import { clearTeamDraft, listTeamDrafts, teamDraftEvent } from "./draft";
import { teamHref } from "./model";

export function TeamDraftRecovery({ account }: { account: string | null }) {
  const [, refresh] = useState(0);
  const [error, setError] = useState("");
  useEffect(() => {
    const changed = () => refresh((value) => value + 1);
    window.addEventListener(teamDraftEvent, changed);
    return () => window.removeEventListener(teamDraftEvent, changed);
  }, []);
  if (!account) return null;
  let drafts: ReturnType<typeof listTeamDrafts> = [];
  let unavailable = false;
  try {
    drafts = listTeamDrafts(account);
  } catch {
    unavailable = true;
  }
  if (!drafts.length && !unavailable && !error) return null;
  return (
    <section
      aria-label="Saved team drafts"
      className="notice mx-auto max-w-6xl space-y-2"
    >
      <h2>Saved team drafts</h2>
      <p>
        Drafts retain their original revision in this tab. Current access is
        required to edit or submit.
      </p>
      {unavailable && (
        <p role="alert">
          Team draft storage could not be read. Allow browser storage, then
          retry.
        </p>
      )}
      {(unavailable || error) && (
        <Button
          variant="outline"
          onClick={() => {
            setError("");
            refresh((value) => value + 1);
          }}
        >
          Retry saved drafts
        </Button>
      )}
      {error && <p role="alert">{error}</p>}
      {drafts.map((draft) => (
        <div key={draft.key} className="flex flex-wrap items-center gap-2">
          <span>
            {draft.location
              ? "group" in draft.location.data
                ? "Identity group draft"
                : draft.location.data.draft.name || "Unnamed team draft"
              : "Unreadable team draft"}
          </span>
          {draft.location && (
            <Button asChild variant="outline" size="sm">
              <Link
                href={teamHref(
                  draft.location.organization,
                  draft.location.team ?? undefined,
                  draft.location.team ? "settings" : undefined,
                )}
              >
                Open saved draft
              </Link>
            </Button>
          )}
          <Button asChild variant="ghost" size="sm">
            <a
              download="crab-team-draft.json"
              href={`data:application/json;charset=utf-8,${encodeURIComponent(draft.content)}`}
            >
              Export saved draft
            </a>
          </Button>
          <Button
            variant="ghost"
            size="sm"
            onClick={() => {
              try {
                if (!clearTeamDraft(draft))
                  throw new Error(
                    "The draft changed. Review its latest copy before discarding.",
                  );
                setError("");
              } catch (cause) {
                setError(
                  cause instanceof Error
                    ? cause.message
                    : "The draft could not be discarded.",
                );
              }
            }}
          >
            Discard saved draft
          </Button>
        </div>
      ))}
    </section>
  );
}
