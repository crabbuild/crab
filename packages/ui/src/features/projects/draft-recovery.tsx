import { useEffect, useState } from "react";
import { Link } from "@/components/navigation/link";
import { Button } from "@/components/ui/button";
import type { Repository } from "@/lib/api";
import { clearDraft, draftEvent, listAccountDrafts } from "./draft-storage";
import { workspaceHref } from "./workspace/model";
import { projectHref } from "./model";

export function ProjectDraftRecovery({
  account,
  repositories,
}: {
  account: string | null;
  repositories: Repository[];
}) {
  const [, refresh] = useState(0);
  const [error, setError] = useState("");
  useEffect(() => {
    const changed = () => refresh((value) => value + 1);
    window.addEventListener(draftEvent, changed);
    return () => window.removeEventListener(draftEvent, changed);
  }, []);
  if (!account) return null;
  let drafts: ReturnType<typeof listAccountDrafts> = [];
  let unavailable = false;
  try {
    drafts = listAccountDrafts(account);
  } catch {
    unavailable = true;
  }
  if (!drafts.length && !unavailable && !error) return null;
  return (
    <section
      aria-label="Saved project drafts"
      className="notice mx-auto max-w-6xl space-y-2"
    >
      <h2>Saved project drafts</h2>
      <p>
        Drafts retain their captured fields and revision in this tab. Opening a
        project requires current access.
      </p>
      {unavailable && (
        <p role="alert">
          Project draft storage could not be read. Allow browser storage, then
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
      {drafts.map((draft) => {
        const location = draft.location;
        const repo =
          location?.target === "repository"
            ? repositories.find((repo) => repo.id === location.id)
            : undefined;
        // Addresses are resolved only from the original UUID. Name reuse cannot
        // redirect a local draft into a replacement repository.
        const href =
          location?.target === "organization"
            ? workspaceHref(location.id, location.project ?? undefined)
            : repo
              ? projectHref(repo, location?.project ?? undefined)
              : undefined;
        return (
          <div key={draft.key} className="flex flex-wrap items-center gap-2">
            <span>
              {location
                ? `${location.data.kind} draft · ${location.id}`
                : "Unreadable project draft"}
            </span>
            {href && (
              <Button asChild variant="outline" size="sm">
                <Link href={href}>Open saved draft</Link>
              </Button>
            )}
            <Button asChild variant="ghost" size="sm">
              <a
                download="crab-project-draft.json"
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
                  if (!clearDraft(draft))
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
        );
      })}
    </section>
  );
}
