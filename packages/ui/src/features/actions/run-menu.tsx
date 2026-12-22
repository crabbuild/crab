import { useEffect, useState } from "react";
import {
  Check,
  Copy,
  Ellipsis,
  ChevronDown,
  History,
  FileCode2,
  GitCommitHorizontal,
  Link2,
  List,
} from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuTrigger,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
} from "@/components/ui/dropdown-menu";
import { Link } from "@/components/navigation/link";
import { encodePath, type Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";

export function useCopy() {
  const [feedback, setFeedback] = useState<string>();
  useEffect(() => {
    if (!feedback) return;
    const timer = window.setTimeout(() => setFeedback(undefined), 3000);
    return () => window.clearTimeout(timer);
  }, [feedback]);
  async function copy(value: string, success: string) {
    try {
      await navigator.clipboard.writeText(value);
      setFeedback(success);
    } catch {
      setFeedback("Copy failed. Check clipboard access.");
    }
  }
  return { copy, feedback };
}

export function AttemptMenu({
  attempt,
  disabled,
  select,
}: {
  attempt: number;
  disabled: boolean;
  select: (value: number) => void;
}) {
  const label = (
    <>
      <History data-icon="inline-start" aria-hidden />
      Attempt {attempt}
    </>
  );
  if (attempt === 1) return <Badge variant="secondary">{label}</Badge>;
  // The detail response only identifies the viewed attempt. Bound the menu
  // to recent predecessors and the original without requesting extra runs.
  const attempts = Array.from(
    { length: Math.min(attempt, 10) },
    (_, i) => attempt - i,
  );
  if (attempt > 10) attempts.push(1);
  return (
    <DropdownMenu modal={false}>
      <DropdownMenuTrigger asChild>
        <Button size="sm" variant="outline" disabled={disabled}>
          {label}
          <ChevronDown data-icon="inline-end" />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="min-w-40">
        <DropdownMenuRadioGroup
          value={String(attempt)}
          onValueChange={(value) => {
            if (Number(value) !== attempt) select(Number(value));
          }}
        >
          {attempts.map((value) => (
            <DropdownMenuRadioItem key={value} value={String(value)}>
              Attempt {value}
            </DropdownMenuRadioItem>
          ))}
        </DropdownMenuRadioGroup>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

export function RunMenu({
  repo,
  run,
  source,
  attempt,
}: {
  repo: Repository;
  run: string;
  source: { path: string; commit: string };
  attempt?: number;
}) {
  const { copy, feedback } = useCopy();
  const href = repoHref(repo, {
    view: "actions",
    run,
    attempt: attempt?.toString(),
  });
  const links = [
    {
      name: "Workflow runs",
      icon: List,
      href: repoHref(repo, { view: "actions", workflow: source.path }),
    },
    {
      name: "View workflow file",
      icon: FileCode2,
      href: repoHref(repo, {
        rev: source.commit,
        path: encodePath(source.path),
        kind: "Blob",
      }),
    },
    {
      name: "View commit",
      icon: GitCommitHorizontal,
      href: repoHref(repo, { view: "commit", rev: source.commit }),
    },
  ];
  return (
    <div className="relative shrink-0">
      <DropdownMenu modal={false}>
        <DropdownMenuTrigger asChild>
          <Button
            size="icon-sm"
            variant="ghost"
            aria-label="Run options"
            title="Run options"
          >
            <Ellipsis />
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end" className="min-w-48">
          <DropdownMenuGroup>
            <DropdownMenuItem
              onSelect={() =>
                copy(new URL(href, window.location.origin).href, "Link copied")
              }
            >
              <Link2 />
              Copy run link
            </DropdownMenuItem>
            <DropdownMenuItem
              onSelect={() => copy(source.commit, "SHA copied")}
            >
              <Copy />
              Copy commit SHA
            </DropdownMenuItem>
          </DropdownMenuGroup>
          <DropdownMenuSeparator />
          <DropdownMenuGroup>
            {links.map(({ name, href, icon: Icon }) => (
              <DropdownMenuItem asChild key={name}>
                <Link href={href}>
                  <Icon />
                  {name}
                </Link>
              </DropdownMenuItem>
            ))}
          </DropdownMenuGroup>
        </DropdownMenuContent>
      </DropdownMenu>
      {feedback && (
        <span
          role="status"
          className="absolute top-full right-0 z-10 flex w-max max-w-48 items-center gap-1 rounded-md border bg-popover px-2.5 py-1.5 text-xs text-popover-foreground shadow-md"
        >
          {feedback.endsWith("copied") && (
            <Check className="size-3 text-success" />
          )}
          {feedback}
        </span>
      )}
    </div>
  );
}
