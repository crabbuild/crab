import { Button } from "@/components/ui/button";
import { useEffect, useState } from "react";
import {
  DropdownMenu,
  DropdownMenuTrigger,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuCheckboxItem,
} from "@/components/ui/dropdown-menu";
import { cn } from "@/lib/utils";
import { SmileyIcon } from "@primer/octicons-react";
import { endpoint, type Repository } from "@/lib/api";
import { useConversationLock } from "./conversation/lock";
import { useMutation } from "./mutations";

const kinds = [
  { kind: "thumbs_up", emoji: "👍", label: "Thumbs up" },
  { kind: "thumbs_down", emoji: "👎", label: "Thumbs down" },
  { kind: "laugh", emoji: "😄", label: "Laugh" },
  { kind: "hooray", emoji: "🎉", label: "Hooray" },
  { kind: "confused", emoji: "😕", label: "Confused" },
  { kind: "heart", emoji: "❤️", label: "Heart" },
  { kind: "rocket", emoji: "🚀", label: "Rocket" },
  { kind: "eyes", emoji: "👀", label: "Eyes" },
] as const;
type Kind = (typeof kinds)[number]["kind"];

export interface ReactionSummary {
  revision: number;
  groups: Record<Kind, { count: number; reacted: boolean }>;
}

export function Reactions({
  repo,
  target,
  summary,
  csrf,
}: {
  repo: Repository;
  target: string;
  summary: ReactionSummary;
  csrf: string;
}) {
  const lock = useConversationLock()?.lock;
  const readOnly = repo.public_read_only || repo.archived || lock?.locked;
  const [current, setCurrent] = useState(summary);
  const [open, setOpen] = useState(false);
  const mutation = useMutation(csrf, repo);
  // A delayed discussion refresh must not overwrite a newer completed reaction.
  // The server uses the native Cell receipt for both reads and writes.
  useEffect(() => {
    setCurrent((previous) =>
      summary.revision >= previous.revision ? summary : previous,
    );
  }, [summary]);
  async function select(kind: Kind) {
    if (readOnly) return;
    setOpen(false);
    const value = await mutation.run<ReactionSummary>(
      endpoint(repo, `reactions/${target}`),
      "PUT",
      {
        kind,
        active: !current.groups[kind].reacted,
      },
    );
    if (value)
      setCurrent((previous) =>
        value.revision >= previous.revision ? value : previous,
      );
  }
  const visible = kinds.filter(({ kind }) => current.groups[kind].count > 0);
  if (readOnly && !visible.length && !mutation.error) return null;
  return (
    <div className="reaction-bar" role="group" aria-label="Reactions">
      {!readOnly && (
        <DropdownMenu open={open} onOpenChange={setOpen}>
          <DropdownMenuTrigger asChild>
            <Button
              variant="outline"
              size="icon-sm"
              aria-label="Add reaction"
              title="Add reaction"
              disabled={mutation.pending}
            >
              <SmileyIcon data-icon="inline-start" />
            </Button>
          </DropdownMenuTrigger>
          <DropdownMenuContent className="w-auto p-1.5">
            <DropdownMenuGroup className="grid grid-cols-4 gap-1">
              {kinds.map(({ kind, emoji, label }) => (
                <DropdownMenuCheckboxItem
                  key={kind}
                  checked={current.groups[kind].reacted}
                  aria-label={label}
                  title={label}
                  className="size-8 justify-center rounded-md p-0 text-base data-[state=checked]:bg-accent data-[state=checked]:text-accent-foreground data-[state=checked]:ring-1 data-[state=checked]:ring-border [&_[data-slot=dropdown-menu-checkbox-item-indicator]]:hidden"
                  onCheckedChange={() => {
                    void select(kind);
                  }}
                >
                  <span aria-hidden="true" className="leading-none">
                    {emoji}
                  </span>
                </DropdownMenuCheckboxItem>
              ))}
            </DropdownMenuGroup>
          </DropdownMenuContent>
        </DropdownMenu>
      )}
      {visible.map(({ kind, emoji, label }) => {
        const group = current.groups[kind];
        return (
          <Button
            variant="outline"
            key={kind}
            size="sm"
            className={cn("reaction-chip", group.reacted && "reacted")}
            aria-pressed={group.reacted}
            aria-label={`${label}: ${group.count} ${group.count === 1 ? "reaction" : "reactions"}`}
            disabled={readOnly || mutation.pending}
            onClick={() => {
              void select(kind);
            }}
          >
            <span aria-hidden="true">{emoji}</span> {group.count}
          </Button>
        );
      })}
      {mutation.error && (
        <p className="notice error" role="alert">
          {mutation.error}
        </p>
      )}
    </div>
  );
}
