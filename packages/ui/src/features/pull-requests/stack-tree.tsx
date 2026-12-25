import { useMemo } from "react";
import { ArrowRight, Layers } from "lucide-react";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { Badge } from "@/components/ui/badge";
import { Disclosure } from "@/components/ui/collapsible";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
import type { PullListItem, PullRequest } from "./model";
import { branch, pullIcons, pullStatus } from "./presentation";
import { localHead, stackLoader, stacks, type StackNode } from "./stack";

function StackTree({
  repo,
  roots,
  current,
}: {
  repo: Repository;
  roots: StackNode[];
  current?: number;
}) {
  function row({ pull, children }: StackNode) {
    const status = pullStatus(pull);
    const Icon = pullIcons[status];
    const selected = current === pull.number;
    const source = pull.head_repository;
    return (
      <li key={pull.number}>
        <Link
          href={repoHref(repo, {
            view: "pulls",
            pull: String(pull.number),
            stack: "1",
          })}
          aria-current={selected ? "page" : undefined}
        >
          <span className={`pull-status-icon ${status}`}>
            <Icon aria-label={status} />
          </span>
          <span className="flex min-w-0 flex-1 flex-wrap items-center justify-between gap-x-4 gap-y-0.5">
            <span className="flex flex-wrap items-center gap-x-2 gap-y-1">
              <span className="font-medium [overflow-wrap:anywhere]">
                {pull.title}
              </span>
              <span className="text-muted-foreground">#{pull.number}</span>
              {pull.draft && <Badge variant="secondary">Draft</Badge>}
              {selected && <Badge variant="info">Current</Badge>}
            </span>
            <span className="flex min-w-0 flex-wrap items-center gap-x-1.5 text-xs text-muted-foreground [overflow-wrap:anywhere]">
              <code>
                {source && `${source.owner}/${source.name}:`}
                {branch(pull.head_ref)}
              </code>
              <ArrowRight className="size-3" aria-hidden="true" />
              <span className="sr-only">into</span>
              <code>{branch(pull.base_ref)}</code>
            </span>
          </span>
        </Link>
        {children.length > 0 && <ul>{children.map(row)}</ul>}
      </li>
    );
  }
  return (
    <nav aria-label="Pull request stack" className="pull-stack">
      <ul>{roots.map(row)}</ul>
    </nav>
  );
}

export function PageStacks({
  repo,
  pulls,
}: {
  repo: Repository;
  pulls: PullListItem[];
}) {
  const roots = stacks(pulls);
  if (!roots.length) return null;
  return (
    <Disclosure
      expanded
      className="border-b"
      summaryClassName="w-full px-4 py-2.5 text-sm font-medium"
      summary={
        <>
          <Layers className="size-4" aria-hidden="true" />
          Stacked pull requests
          <span className="ml-auto text-xs font-normal text-muted-foreground">
            On this page
          </span>
        </>
      }
    >
      <StackTree repo={repo} roots={roots} />
    </Disclosure>
  );
}

function contains(node: StackNode, number: number): boolean {
  return (
    node.pull.number === number ||
    node.children.some((child) => contains(child, number))
  );
}

export function PullStack({
  repo,
  pull,
}: {
  repo: Repository;
  pull: PullRequest;
}) {
  const head = localHead(pull);
  const load = useMemo(
    () => stackLoader(pull.base_ref, head),
    [pull.base_ref, head],
  );
  const state = useRequest(endpoint(repo, "pulls"), repo.id, load);
  return (
    <div className="mt-3 rounded-lg border">
      <Result state={state} timingLabel="Pull request stack">
        {({ items, partial }) => {
          const others = items.filter((item) => item.number !== pull.number);
          const roots = stacks([pull, ...others]).filter((node) =>
            contains(node, pull.number),
          );
          return (
            <>
              {roots.length > 0 ? (
                <StackTree repo={repo} roots={roots} current={pull.number} />
              ) : (
                <p className="p-3 text-sm text-muted-foreground">
                  {partial
                    ? "Could not load the full stack."
                    : others.length
                      ? "These branches form a cycle or have more than one possible parent."
                      : "No related open pull requests found."}
                </p>
              )}
              {partial && roots.length > 0 && (
                <p className="border-t px-4 py-2 text-sm text-muted-foreground">
                  Partial stack. Open a nearby pull request to explore further.
                </p>
              )}
            </>
          );
        }}
      </Result>
    </div>
  );
}
