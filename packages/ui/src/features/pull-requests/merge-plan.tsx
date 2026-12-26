import { useState, type ReactNode } from "react";
import {
  ChevronDown,
  ChevronRight,
  FileDiff,
  GitCommitHorizontal,
} from "lucide-react";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { endpoint, useRequest, type Commit, type Repository } from "@/lib/api";
import { short } from "@/lib/format";
import { repoHref } from "@/lib/repository-route";
import { mergeMethod, mergeMethods } from "./merge-methods";
import type { MergeMethod, Page, PullRequest } from "./model";
import { branch } from "./presentation";

// These are examples of the history shapes, not a prediction of commit IDs.
function HistoryShape({ method }: { method: MergeMethod }) {
  const merge = method === "merge_commit";
  const forward = method === "fast_forward";
  return (
    <svg
      aria-hidden="true"
      viewBox={forward ? "0 10 104 44" : "0 0 104 44"}
      className="h-auto! w-20! shrink-0 sm:w-26!"
      fill="var(--background)"
      strokeWidth="2"
      stroke="var(--muted-foreground)"
    >
      <path d="M8 32H96" fill="none" />

      {!forward && (
        <>
          <path
            d={
              merge
                ? "M8 32C28 32 18 10 36 10H68C86 10 76 32 96 32"
                : "M8 32C28 32 18 10 36 10H68"
            }
            fill="none"
            stroke="var(--info)"
          />
          <circle cx="36" cy="10" r="4" stroke="var(--info)" />
          <circle cx="68" cy="10" r="4" stroke="var(--info)" />
          <circle cx={method === "rebase" ? 36 : 52} cy="32" r="4" />
        </>
      )}
      {method === "squash" && (
        <path
          d="M73 11Q84 12 93 27"
          stroke="var(--muted-foreground)"
          strokeDasharray="3 3"
          fill="none"
        />
      )}
      {forward && (
        <g stroke="var(--info)">
          <circle cx="37" cy="32" r="4" />
          <circle cx="66" cy="32" r="4" />
        </g>
      )}
      {method === "rebase" && (
        <>
          <path
            d="M40 13L63 29M72 13L92 29"
            strokeDasharray="3 3"
            fill="none"
          />
          <circle cx="68" cy="32" r="4" stroke="var(--success)" />
        </>
      )}
      <circle cx="8" cy="32" r="4" />
      <circle
        cx="96"
        cy="32"
        r="5"
        fill={method === "fast_forward" ? "var(--info)" : "var(--success)"}
        stroke="none"
      />
    </svg>
  );
}

export function MergeStrategy({
  method,
  methods,
  select,
  behind,
}: {
  method: MergeMethod;
  methods: MergeMethod[];
  select: (method: MergeMethod) => void;
  behind: boolean;
}) {
  return (
    <MergePreview method={method}>
      {methods.length > 1 && (
        <DropdownMenu modal={false}>
          <DropdownMenuTrigger asChild>
            <Button
              variant="outline"
              size="sm"
              aria-label="Select merge method"
            >
              Compare methods <ChevronDown data-icon="inline-end" />
            </Button>
          </DropdownMenuTrigger>
          <DropdownMenuContent
            align="end"
            className="w-[min(27rem,calc(100vw-2rem))]"
          >
            <DropdownMenuRadioGroup
              value={method}
              onValueChange={(value) => {
                const choice = methods.find((option) => option === value);
                if (choice) select(choice);
              }}
            >
              {mergeMethods
                .filter(({ value }) => methods.includes(value))
                .map(({ value, label, description }) => {
                  const unavailable = value === "fast_forward" && behind;
                  return (
                    <DropdownMenuRadioItem
                      key={value}
                      value={value}
                      className="gap-3 py-2"
                      disabled={unavailable}
                    >
                      <HistoryShape method={value} />
                      <span className="min-w-0">
                        <span className="block font-medium">{label}</span>
                        <span className="block text-xs text-muted-foreground">
                          {unavailable
                            ? "Update the source branch first."
                            : description}
                        </span>
                      </span>
                    </DropdownMenuRadioItem>
                  );
                })}
            </DropdownMenuRadioGroup>
          </DropdownMenuContent>
        </DropdownMenu>
      )}
    </MergePreview>
  );
}

export function MergePreview({
  method,
  base,
  children,
}: {
  method: MergeMethod;
  base?: string;
  children?: ReactNode;
}) {
  return (
    <div className="merge-strategy">
      <HistoryShape method={method} />
      <div className="min-w-0 flex-1 basis-44">
        <strong>
          {base ? (
            <>
              {method === "merge_commit"
                ? "Create a merge commit on"
                : method === "fast_forward"
                  ? "Fast-forward"
                  : `${mergeMethod(method).label} into`}{" "}
              <code>{branch(base)}</code>
            </>
          ) : (
            mergeMethod(method).label
          )}
        </strong>
        <p className="text-sm">
          {mergeMethod(method).description}
          {base && " Crab will recheck both branches before merging."}
        </p>
      </div>
      {children}
    </div>
  );
}

export function MergeContents({
  repo,
  pull,
}: {
  repo: Repository;
  pull: PullRequest;
}) {
  const [expanded, setExpanded] = useState(false);
  const source = pull.head_repository ?? repo;
  const route = { view: "pulls", pull: String(pull.number) };
  // Only fetch the first page on demand. Scope it to the same pair of tips
  // as the merge form, including the upstream base for a fork.
  const commits = useRequest<Page<Commit, string>>(
    expanded
      ? endpoint(source, "commits", {
          rev: pull.head_oid,
          base: pull.base_oid,
          upstream: pull.head_repository ? repo.id : undefined,
          limit: "5",
        })
      : null,
    source.id,
  );
  return (
    <div className="border-t px-4 py-2 text-sm [overflow-wrap:anywhere]">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <Button
          className="-ms-2"
          variant="ghost"
          size="sm"
          aria-expanded={expanded}
          onClick={() => setExpanded(!expanded)}
        >
          {expanded ? <ChevronDown /> : <ChevronRight />} Inspect commits
        </Button>
        <Button variant="ghost" size="sm" asChild>
          <Link href={repoHref(repo, { ...route, pull_tab: "files" })}>
            <FileDiff />
            Review diff
          </Link>
        </Button>
      </div>
      {expanded && (
        <Result state={commits} timingLabel="Commits to review">
          {({ items, next }) => (
            <div className="pb-2 pt-1">
              <div className="mb-2 flex flex-wrap items-center justify-between gap-1 text-xs text-muted-foreground">
                <span>
                  {next
                    ? `Latest ${items.length} commits`
                    : `${items.length} ${items.length === 1 ? "commit" : "commits"}`}{" "}
                  on <code>{branch(pull.head_ref)}</code>
                </span>
                <Link
                  className="underline underline-offset-4"
                  href={repoHref(repo, { ...route, pull_tab: "commits" })}
                >
                  View all commits
                </Link>
              </div>
              <ol className="divide-y rounded-md border">
                {items.map((commit) => (
                  <li key={commit.oid}>
                    <Link
                      className="flex items-center gap-2 px-3 py-2 hover:bg-muted"
                      href={repoHref(source, {
                        view: "commit",
                        rev: commit.oid,
                        repository_id: pull.head_repository?.id,
                      })}
                    >
                      <GitCommitHorizontal className="size-4 shrink-0 text-muted-foreground" />
                      <span className="line-clamp-2 min-w-0 flex-1 text-foreground">
                        {commit.message.split("\n", 1)[0].trim() ||
                          "Untitled commit"}
                      </span>
                      <code title={commit.oid}>{short(commit.oid)}</code>
                    </Link>
                  </li>
                ))}
              </ol>
            </div>
          )}
        </Result>
      )}
    </div>
  );
}
