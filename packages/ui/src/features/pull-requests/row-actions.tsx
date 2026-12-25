import { Eye, FileDiff } from "lucide-react";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
import { useBranchPreview } from "./branch-update";
import { mergeStatusSummary } from "./merge";
import { PullOverviewCard } from "./overview-card";
import type { PullRequest } from "./model";
import { branch } from "./presentation";

type Props = { repo: Repository; number: number };

export function PullRowActions({ repo, number }: Props) {
  const label = `Preview pull request #${number}`;
  return (
    <div className="pull-row-actions">
      {!repo.public_read_only && (
        <Popover>
          <PopoverTrigger asChild>
            <Button
              variant="ghost"
              size="icon-sm"
              aria-label={label}
              title="Preview pull request"
            >
              <Eye />
            </Button>
          </PopoverTrigger>
          {/* Allow the loaded card to flip away from the shorter side of
              the trigger, then scroll within the available space. */}
          <PopoverContent
            align="end"
            collisionPadding={12}
            aria-label={label}
            className="w-[min(28rem,calc(100vw-1.5rem))] max-h-[max(40dvh,var(--radix-popover-content-available-height))] overflow-auto overscroll-contain p-4 [&>*]:shrink-0"
          >
            <PullPreview repo={repo} number={number} />
          </PopoverContent>
        </Popover>
      )}
      <Button asChild variant="outline" size="sm">
        <Link
          href={repoHref(repo, {
            view: "pulls",
            pull: String(number),
            pull_tab: "files",
          })}
          aria-label={`Files changed in pull request #${number}`}
          title="Files changed"
        >
          <FileDiff />
          <span>Files</span>
        </Link>
      </Button>
    </div>
  );
}

// Mount only on explicit preview. Comparing branch tips for every list row
// would turn one page read into a separate merge calculation for every PR.
function PullPreview({ repo, number }: Props) {
  const state = useRequest<PullRequest>(
    endpoint(repo, `pulls/${number}`),
    repo.id,
  );
  const comparison = useBranchPreview(repo, state.data);
  const conflicts =
    comparison.conflict === "conflict"
      ? comparison.preview.data?.conflicts
      : undefined;
  const route = { view: "pulls", pull: String(number) };
  return (
    <Result state={state} timingLabel="Pull request preview">
      {(pull) => (
        <>
          <Link
            href={repoHref(repo, route)}
            className="font-semibold text-foreground [overflow-wrap:anywhere]"
          >
            {pull.title}{" "}
            <span className="font-normal text-muted-foreground">#{number}</span>
          </Link>
          <div className="pull-branches mb-3 text-xs [overflow-wrap:anywhere]">
            <code>
              {pull.head_repository &&
                `${pull.head_repository.owner}/${pull.head_repository.name}:`}
              {branch(pull.head_ref)}
            </code>{" "}
            into <code>{branch(pull.base_ref)}</code>
          </div>
          {!!conflicts?.length && (
            <p className="text-xs text-destructive [overflow-wrap:anywhere]">
              Conflict in <code>{conflicts[0].path}</code>
              {conflicts.length > 1 && ` and ${conflicts.length - 1} more`}
            </p>
          )}
          {comparison.checkingBase ? (
            <p role="status">Checking base branch…</p>
          ) : (
            <PullOverviewCard
              repo={repo}
              pull={pull}
              status={mergeStatusSummary(pull, repo, comparison)}
            />
          )}
          <div className="flex flex-wrap gap-2">
            <Button asChild size="sm">
              <Link href={repoHref(repo, route)}>Open pull request</Link>
            </Button>
            <Button asChild size="sm" variant="outline">
              <Link href={repoHref(repo, { ...route, pull_tab: "commits" })}>
                Commits
              </Link>
            </Button>
          </div>
        </>
      )}
    </Result>
  );
}
