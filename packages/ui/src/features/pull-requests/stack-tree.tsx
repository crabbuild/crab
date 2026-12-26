import { useMemo, useState } from "react";
import { ArrowRight } from "lucide-react";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import { Badge } from "@/components/ui/badge";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
import type { PullRequest } from "./model";
import { checkFailed } from "./required-checks";
import { branch, pullIcons, pullStatus } from "./presentation";
import { localHead, stackLoader, stacks, type StackNode } from "./stack";

function requirements(pull: PullRequest) {
  if (pull.state !== "open") return "No longer open";
  if (!pull.branches_available) return "Missing branch";
  if (pull.draft) return "Draft";
  if (pull.merge_pending) return "Merge pending";
  if (pull.merge_queued) return "Queued";
  const req = pull.merge_requirements;
  if (req.checks.some(checkFailed)) return "Checks failed";
  if (req.changes_requested) return "Changes requested";
  if (req.unresolved_conversations) return "Open threads";
  if (req.head_up_to_date === false) return "Behind base";
  if (req.approvals < req.required_approvals) return "Needs approval";
  if (!req.checks_satisfied) return "Checks required";
  if (!req.satisfied) return "Blocked";
  return pull.merge_queue_required ? "Queue required" : "Requirements met";
}

function StackRequirements({
  repo,
  item,
}: {
  repo: Repository;
  item: StackNode["pull"];
}) {
  const { data, error } = useRequest<PullRequest>(
    endpoint(repo, "pulls/" + item.number),
    repo.id,
  );
  if (error) return <Badge variant="outline">Unavailable</Badge>;
  if (!data) return <Badge variant="outline">Checking…</Badge>;
  const changed =
    data.base_ref !== item.base_ref ||
    data.head_ref !== item.head_ref ||
    data.head_repository?.id !== item.head_repository?.id ||
    (item.rollup?.head_oid && data.head_oid !== item.rollup.head_oid);
  return (
    <Badge variant="outline">
      {changed ? "Branch changed" : requirements(data)}
    </Badge>
  );
}

function order(node: StackNode): number[] {
  return [node.pull.number, ...node.children.flatMap(order)];
}

function StackTree({
  repo,
  roots,
  partial,
  current,
}: {
  repo: Repository;
  roots: StackNode[];
  partial: boolean;
  current: PullRequest;
}) {
  const [checked, setChecked] = useState<number[]>([]);
  const next = roots
    .flatMap(order)
    .filter((number) => number !== current.number && !checked.includes(number))
    .slice(0, 4);
  const first = roots[0].pull;
  function row({ pull, children }: StackNode, parent?: number) {
    const status = pullStatus(pull);
    const Icon = pullIcons[status];
    const selected = current.number === pull.number;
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
              {parent && (
                <span className="text-xs text-muted-foreground">
                  After #{parent}
                </span>
              )}
              {selected ? (
                <Badge variant="outline">{requirements(current)}</Badge>
              ) : checked.includes(pull.number) ? (
                <StackRequirements repo={repo} item={pull} />
              ) : (
                pull.draft && <Badge variant="secondary">Draft</Badge>
              )}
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
        {children.length > 0 && (
          <ul>{children.map((child) => row(child, pull.number))}</ul>
        )}
      </li>
    );
  }
  return (
    <>
      <div className="flex flex-wrap items-center justify-between gap-2 border-b px-4 py-3 text-sm">
        <div className="min-w-0 flex-1 basis-64">
          <strong>Merge order</strong> ·{" "}
          {partial ? (
            "Partial stack"
          ) : current.number === first.number ? (
            "Review this PR first"
          ) : (
            <Link
              className="underline"
              href={
                repoHref(repo, {
                  view: "pulls",
                  pull: String(first.number),
                  stack: "1",
                }) + (repo.public_read_only ? "" : "#merge-requirements")
              }
            >
              Review #{first.number} first
            </Link>
          )}
          <p className="mt-1 text-muted-foreground">
            Merge parents first. Check each child’s base before rebasing or
            merging.
          </p>
        </div>
        {next.length > 0 && !repo.public_read_only && (
          <Button
            variant="outline"
            size="sm"
            onClick={() => setChecked([...checked, ...next])}
          >
            {checked.length ? "Check next" : "Check readiness"} ({next.length})
          </Button>
        )}
      </div>
      <nav aria-label="Pull request stack" className="pull-stack">
        <ul>{roots.map((root) => row(root))}</ul>
      </nav>
      {checked.length > 0 && (
        <p
          className="border-t px-4 py-2 text-xs text-muted-foreground"
          role="status"
        >
          Requirements snapshot · Open each PR to verify conflicts and the
          latest branch tips.
        </p>
      )}
    </>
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
                <StackTree
                  repo={repo}
                  roots={roots}
                  partial={partial}
                  key={pull.number + ":" + pull.base_ref + ":" + pull.head_ref}
                  current={pull}
                />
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
