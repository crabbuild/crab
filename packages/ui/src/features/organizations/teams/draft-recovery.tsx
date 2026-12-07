import { useContext, useEffect, useState } from "react";
import { PeopleIcon } from "@primer/octicons-react";
import { Link } from "@/components/navigation/link";
import { RecoveryPanel } from "@/components/request/recovery-panel";
import { Button } from "@/components/ui/button";
import { RequestIdentity } from "@/lib/request-lifetime";
import { clearTeamDraft, listTeamDrafts, teamDraftEvent } from "./draft";
import { teamHref } from "./model";

export function TeamDraftRecovery() {
  const account = useContext(RequestIdentity);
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
    <RecoveryPanel
      title="Saved team drafts"
      label="Team drafts"
      icon={<PeopleIcon size={14} aria-hidden="true" />}
      count={drafts.length || undefined}
      alert={unavailable || !!error}
      description="Drafts retain their original revision in this tab. Current access is required to edit or submit."
    >
      {(unavailable || error) && (
        <div className="grid gap-2 px-4 py-3">
          {unavailable && (
            <p role="alert" className="text-destructive">
              Team draft storage could not be read. Allow browser storage, then
              retry.
            </p>
          )}
          {error && (
            <p role="alert" className="text-destructive">
              {error}
            </p>
          )}
          <Button
            className="w-fit"
            size="sm"
            variant="outline"
            onClick={() => {
              setError("");
              refresh((value) => value + 1);
            }}
          >
            Retry saved drafts
          </Button>
        </div>
      )}
      {drafts.map((draft) => (
        <div key={draft.key} className="grid gap-2 px-4 py-3">
          <p className="font-medium wrap-anywhere">
            {draft.location
              ? "group" in draft.location.data
                ? "Identity group draft"
                : draft.location.data.draft.name || "Unnamed team draft"
              : "Unreadable team draft"}
          </p>
          <div className="flex flex-wrap gap-2">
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
        </div>
      ))}
    </RecoveryPanel>
  );
}
