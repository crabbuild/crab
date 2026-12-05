import { RequestIdentity } from "@/lib/request-lifetime";
import { useContext, useEffect, useState } from "react";
import { AlertIcon, ProjectIcon, XIcon } from "@primer/octicons-react";
import { Link } from "@/components/navigation/link";
import { Button } from "@/components/ui/button";
import {
  Popover,
  PopoverContent,
  PopoverHeader,
  PopoverTitle,
  PopoverTrigger,
} from "@/components/ui/popover";
import type { Repository } from "@/lib/api";
import { clearDraft, draftEvent, listAccountDrafts } from "./draft-storage";
import { workspaceHref } from "./workspace/model";
import { projectHref } from "./model";

export function ProjectDraftRecovery({
  account: accountProp,
  repositories,
}: {
  account?: string | null;
  repositories: Repository[];
}) {
  const identityAccount = useContext(RequestIdentity);
  const account = accountProp !== undefined ? accountProp : identityAccount;
  const [, refresh] = useState(0);
  const [open, setOpen] = useState(false);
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
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        {unavailable ? (
          <Button
            variant="outline"
            size="sm"
            className="h-7 gap-1.5 border-destructive/40 bg-background/60 px-2 text-xs text-destructive"
            aria-label="Project draft storage is unavailable"
          >
            <AlertIcon size={14} aria-hidden="true" />
            <span className="hidden sm:inline">Project storage error</span>
          </Button>
        ) : (
          <Button
            variant="outline"
            size="sm"
            className="h-7 gap-1.5 bg-background/60 px-2 text-xs text-muted-foreground hover:text-foreground"
            aria-label={`Saved project drafts (${drafts.length})`}
          >
            <ProjectIcon size={14} aria-hidden="true" />
            <span className="hidden sm:inline">Project drafts</span>
            <span className="rounded-full bg-muted px-1.5 text-[11px] font-medium text-foreground">
              {drafts.length}
            </span>
          </Button>
        )}
      </PopoverTrigger>
      <PopoverContent
        align="end"
        sideOffset={8}
        collisionPadding={16}
        role="region"
        aria-label="Saved project drafts"
        className="max-h-[70vh] w-[min(30rem,calc(100vw-2rem))] overflow-y-auto p-0"
      >
        <PopoverHeader className="flex-row items-center justify-between border-b px-3.5 py-2.5">
          <PopoverTitle>Saved project drafts ({drafts.length})</PopoverTitle>
          <Button
            variant="ghost"
            size="icon-xs"
            aria-label="Close saved project drafts"
            onClick={() => setOpen(false)}
          >
            <XIcon />
          </Button>
        </PopoverHeader>
        <section className="space-y-2.5 p-3.5 text-sm">
          <p className="text-xs text-muted-foreground">
            Drafts retain their captured fields and revision in this tab.
            Opening a project requires current access.
          </p>
          {unavailable && (
            <p role="alert" className="text-xs text-destructive">
              Project draft storage could not be read. Allow browser storage,
              then retry.
            </p>
          )}
          {(unavailable || error) && (
            <Button
              variant="outline"
              size="sm"
              onClick={() => {
                setError("");
                refresh((value) => value + 1);
              }}
            >
              Retry saved drafts
            </Button>
          )}
          {error && (
            <p role="alert" className="text-xs text-destructive">
              {error}
            </p>
          )}
          {drafts.map((draft) => {
            const location = draft.location;
            const repo =
              location?.target === "repository"
                ? repositories.find((entry) => entry.id === location.id)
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
              <div
                key={draft.key}
                className="flex flex-col gap-2 rounded-md border p-2.5"
              >
                <span className="min-w-0 break-words text-xs font-medium">
                  {location
                    ? `${location.data.kind} draft · ${location.id}`
                    : "Unreadable project draft"}
                </span>
                <div className="flex flex-wrap items-center gap-1.5">
                  {href && (
                    <Button asChild variant="outline" size="sm">
                      <Link href={href} onClick={() => setOpen(false)}>
                        Open saved draft
                      </Link>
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
              </div>
            );
          })}
        </section>
      </PopoverContent>
    </Popover>
  );
}
