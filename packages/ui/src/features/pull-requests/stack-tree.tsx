import { useCallback, useEffect, useMemo, useReducer, useState } from "react";
import {
  ArrowRight,
  ChevronDown,
  ChevronRight,
  GitBranch,
  ListFilter,
  RefreshCw,
} from "lucide-react";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import { Badge } from "@/components/ui/badge";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
import type { PullRequest } from "./model";
import type { BranchPreview } from "./branch-update";
import { AddToStack } from "./stack-switcher";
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

type Snapshot =
  | ReturnType<typeof requirements>
  | "Branch changed"
  | "Unavailable";

function StackRequirements({
  repo,
  item,
  report,
}: {
  repo: Repository;
  item: StackNode["pull"];
  report: (number: number, result: Snapshot) => void;
}) {
  const { data, error } = useRequest<PullRequest>(
    endpoint(repo, "pulls/" + item.number),
    repo.id,
  );
  useEffect(() => {
    if (error) report(item.number, "Unavailable");
    else if (data) {
      const changed =
        data.base_ref !== item.base_ref ||
        data.head_ref !== item.head_ref ||
        data.head_repository?.id !== item.head_repository?.id ||
        (item.rollup?.head_oid && data.head_oid !== item.rollup.head_oid);
      report(item.number, changed ? "Branch changed" : requirements(data));
    }
  }, [data, error, item, report]);
  return null;
}

function order(node: StackNode): StackNode[] {
  return [node, ...node.children.flatMap(order)];
}

interface StackProps {
  tab: string;
  repo: Repository;
  pull: PullRequest;
  comparison: BranchPreview;
  refresh: () => void;
  onMerge?: () => void;
}

function StackTree({
  repo,
  tab,
  nodes,
  partial,
  pull: current,
  comparison,
  refresh,
  onMerge,
}: StackProps & { nodes: StackNode[]; partial: boolean }) {
  const [snapshots, setSnapshots] = useState<
    Record<number, Snapshot | "Checking…">
  >({});
  const [folded, setFolded] = useState<number[]>([]);
  const [filter, setFilter] = useState(false);
  const report = useCallback((number: number, result: Snapshot) => {
    setSnapshots((previous) => ({ ...previous, [number]: result }));
  }, []);
  const root = nodes[0];
  const selected = nodes.find((node) => node.pull.number === current.number)!;
  const first = root.pull.number;
  const publicReader = repo.public_read_only;
  const relatives = nodes.filter((node) => node !== selected);
  const next = relatives
    .filter(({ pull }) => !snapshots[pull.number])
    .slice(0, 4);
  const checking = relatives.filter(
    ({ pull }) => snapshots[pull.number] === "Checking…",
  );
  const {
    update,
    preview,
    changed,
    conflict,
    parent,
    baseError,
    checkingBase,
  } = comparison;

  function status(node: StackNode) {
    if (publicReader) return node.pull.draft ? "Draft" : undefined;
    if (node === selected) {
      if (parent) return "Check target";
      if (conflict === "conflict") return "Conflicts";
      if (changed || conflict === "changed") return "Branch changed";
      if (baseError || conflict === "unknown") return "Unavailable";
      if (checkingBase || conflict === "checking") return "Checking…";
      return requirements(current);
    }
    return (
      snapshots[node.pull.number] ?? (node.pull.draft ? "Draft" : undefined)
    );
  }
  const met = nodes.filter(
    (node) => status(node) === "Requirements met",
  ).length;
  const attention = nodes.filter((node) => {
    const value = status(node);
    return value && value !== "Requirements met" && value !== "Checking…";
  });
  const unchecked = nodes.length - met - attention.length;
  const outdated = attention.some(
    (node) =>
      status(node) === "Branch changed" || status(node) === "No longer open",
  );
  const children = selected.children.map((node) => node.pull.number);
  const filtered = filter && attention.length > 0;
  // Keep the path to every issue, even if its parent was folded.
  const visible = new Set(attention);
  if (filtered) {
    for (const node of nodes.slice().reverse()) {
      if (node.children.some((child) => visible.has(child))) visible.add(node);
    }
  }
  function href(number: number, pull_tab = tab) {
    return repoHref(repo, {
      view: "pulls",
      pull: String(number),
      pull_tab,
      stack: "1",
    });
  }
  function row(node: StackNode, parentNumber?: number) {
    const { pull, children } = node;
    const state = pullStatus(pull);
    const Icon = pullIcons[state];
    const source = pull.head_repository;
    const value = status(node);
    const expanded = filtered || !folded.includes(pull.number);
    const descendants = filtered
      ? children.filter((child) => visible.has(child))
      : children;
    return (
      <li key={pull.number}>
        <div className="pull-stack-row">
          {descendants.length > 0 && !filtered && (
            <Button
              size="icon-xs"
              variant="ghost"
              className="mt-2"
              aria-label={`Dependents of #${pull.number}`}
              aria-expanded={expanded}
              onClick={() =>
                setFolded(
                  expanded
                    ? [...folded, pull.number]
                    : folded.filter((id) => id !== pull.number),
                )
              }
            >
              {expanded ? <ChevronDown /> : <ChevronRight />}
            </Button>
          )}
          <Link
            href={href(pull.number)}
            aria-current={node === selected ? "page" : undefined}
          >
            <span className={`pull-status-icon ${state}`}>
              <Icon aria-label={state} />
            </span>
            <span className="flex min-w-0 flex-1 flex-wrap items-center justify-between gap-x-3 gap-y-1">
              <span className="grid min-w-0 gap-1">
                <span className="flex flex-wrap items-center gap-x-2 gap-y-1">
                  <span className="font-medium [overflow-wrap:anywhere]">
                    {pull.title}
                  </span>
                  <span className="text-muted-foreground">#{pull.number}</span>
                  {node === selected && <Badge variant="info">Current</Badge>}
                  {!expanded && (
                    <Badge variant="secondary">+{order(node).length - 1}</Badge>
                  )}
                </span>
                <span className="flex min-w-0 flex-wrap items-center gap-x-1.5 text-xs text-muted-foreground [overflow-wrap:anywhere]">
                  {parentNumber && <span>After #{parentNumber}</span>}
                  <code>
                    {source && `${source.owner}/${source.name}:`}
                    {branch(pull.head_ref)}
                  </code>
                  <ArrowRight className="size-3" aria-hidden="true" />
                  <span className="sr-only">into</span>
                  <code>{branch(pull.base_ref)}</code>
                </span>
              </span>
              {value && (
                <Badge
                  variant={
                    value === "Requirements met"
                      ? "success"
                      : value === "Checking…"
                        ? "outline"
                        : "warning"
                  }
                >
                  {value}
                </Badge>
              )}
            </span>
          </Link>
        </div>
        {expanded && descendants.length > 0 && (
          <ul>{descendants.map((child) => row(child, pull.number))}</ul>
        )}
      </li>
    );
  }
  const canRebase =
    !outdated &&
    current.can_update_branch &&
    update &&
    !changed &&
    !conflict &&
    !preview.error &&
    !preview.loading &&
    !preview.data?.rebase_blocked &&
    !parent &&
    !baseError &&
    !checkingBase &&
    !current.merge_queued &&
    !current.merge_pending;
  return (
    <>
      {checking.map(({ pull }) => (
        <StackRequirements
          key={pull.number}
          item={pull}
          repo={repo}
          report={report}
        />
      ))}
      <div className="flex flex-wrap items-center justify-between gap-3 border-b px-4 py-3 text-sm">
        <div className="grid min-w-0 gap-2">
          <div className="flex flex-wrap items-center gap-2">
            <GitBranch className="size-4" aria-hidden="true" />
            <strong>{partial ? "Partial stack" : "Stack overview"}</strong>
            <Badge variant="secondary">{nodes.length} PRs</Badge>
            <span className="min-w-0 text-xs text-muted-foreground wrap-anywhere">
              Base <code>{branch(root.pull.base_ref)}</code>
            </span>
          </div>
          {!publicReader && (
            <div
              role="status"
              className="flex max-w-64 flex-wrap gap-x-3 text-xs text-muted-foreground"
            >
              <div
                aria-hidden="true"
                className="mb-1.5 flex h-1.5 w-full gap-px overflow-hidden rounded-full"
              >
                {met > 0 && (
                  <span className="bg-success" style={{ flex: met }} />
                )}
                {attention.length > 0 && (
                  <span
                    className="bg-warning"
                    style={{ flex: attention.length }}
                  />
                )}
                {unchecked > 0 && (
                  <span className="bg-border" style={{ flex: unchecked }} />
                )}
              </div>
              <span className="text-success-foreground">{met} met</span>
              <span className="text-warning-foreground">
                {attention.length} {attention.length === 1 ? "needs" : "need"}{" "}
                attention
              </span>
              <span>{unchecked} unchecked</span>
            </div>
          )}
        </div>
        <div className="flex flex-wrap items-center gap-2">
          {!publicReader && (
            <>
              <Button
                variant={filtered ? "secondary" : "ghost"}
                size="sm"
                aria-pressed={filtered}
                disabled={!attention.length}
                onClick={() => setFilter(!filtered)}
              >
                <ListFilter />
                Needs attention
              </Button>
              {next.length > 0 && (
                <Button
                  variant="outline"
                  size="sm"
                  disabled={!!checking.length}
                  onClick={() => {
                    const batch = { ...snapshots };
                    for (const { pull } of next)
                      batch[pull.number] = "Checking…";
                    setSnapshots(batch);
                  }}
                >
                  {Object.keys(snapshots).length
                    ? "Check next"
                    : "Check readiness"}{" "}
                  ({next.length})
                </Button>
              )}
            </>
          )}
          <AddToStack repo={repo} pull={current} />
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label="Refresh stack"
            title="Refresh stack"
            onClick={refresh}
          >
            <RefreshCw />
          </Button>
        </div>
      </div>
      <nav
        aria-label="Pull request stack"
        className="pull-stack"
        data-filtered={filtered || undefined}
      >
        <ul>{row(root)}</ul>
      </nav>
      <div className="flex flex-wrap items-center justify-between gap-2 rounded-b-lg border-t bg-muted/40 px-4 py-3 text-sm">
        <div className="min-w-0 flex-1 basis-64 [overflow-wrap:anywhere]">
          <strong>Merge order</strong> ·{" "}
          {outdated ? (
            "Branches changed. Refresh the stack before continuing."
          ) : partial ? (
            "Partial stack. Open a nearby PR to explore further."
          ) : parent ? (
            <>
              #{parent.pull} merged into <code>{branch(parent.base_ref)}</code>.
              Check the base before continuing.
            </>
          ) : current.number === first ? (
            "Review this PR first"
          ) : (
            <Link
              className="underline"
              href={
                href(first, "conversation") +
                (publicReader ? "" : "#merge-requirements")
              }
            >
              Review #{first} first
            </Link>
          )}
          {!outdated && (
            <p className="mt-1 text-xs text-muted-foreground">
              {canRebase && !publicReader ? (
                <>
                  Rebase <code>{branch(current.head_ref)}</code> onto{" "}
                  <code>{branch(current.base_ref)}</code> to include the latest
                  changes.{" "}
                </>
              ) : null}
              {children.length > 0 ? (
                <>
                  After merging, verify the base of{" "}
                  {children.map((number) => "#" + number).join(", ")}.
                </>
              ) : (
                "Verify the target branch before merging."
              )}
            </p>
          )}
        </div>
        {!publicReader && onMerge && (
          <div className="flex flex-wrap gap-2">
            {canRebase && (
              <Button
                variant="outline"
                size="sm"
                onClick={(event) =>
                  comparison.reviewRebase.current?.(
                    event.currentTarget,
                    children,
                  )
                }
              >
                Review rebase
              </Button>
            )}
            <Button variant="outline" size="sm" onClick={onMerge}>
              {conflict === "conflict"
                ? "Review conflicts"
                : `Requirements for #${current.number}`}
            </Button>
          </div>
        )}
      </div>
      {Object.keys(snapshots).length > 0 && (
        <p className="border-t px-4 py-2 text-xs text-muted-foreground">
          Requirements snapshot · Open each PR to verify conflicts and the
          latest branch tips.
        </p>
      )}
    </>
  );
}

export function usePullStack(repo: Repository, pull?: PullRequest) {
  const base = pull?.base_ref ?? "";
  const head = pull ? localHead(pull) : "";
  const load = useMemo(() => stackLoader(base, head), [base, head]);
  const [attempt, refresh] = useReducer((value: number) => value + 1, 0);
  const revision =
    pull &&
    JSON.stringify([
      pull.number,
      base,
      head,
      pull.head_repository?.id,
      pull.base_oid,
      pull.head_oid,
      attempt,
    ]);
  const result = useRequest(
    pull ? endpoint(repo, "pulls") : null,
    repo.id,
    load,
    { revision },
  );
  // Never suggest a merge order from the previous pair of tips.
  const state =
    result.revision === revision
      ? result
      : { loading: true, retry: result.retry, data: undefined };
  const others =
    state.data?.items.filter((item) => item.number !== pull?.number) ?? [];
  const nodes = pull
    ? (stacks([pull, ...others])
        .map(order)
        .find((group) =>
          group.some((node) => node.pull.number === pull.number),
        ) ?? [])
    : [];
  const parent = !state.data?.partial
    ? nodes.find((node) =>
        node.children.some((child) => child.pull.number === pull?.number),
      )?.pull.number
    : undefined;
  return { state, nodes, parent, refresh, ambiguous: others.length > 0 };
}

export function PullStack({
  stack,
  ...props
}: StackProps & { stack: ReturnType<typeof usePullStack> }) {
  const { comparison, repo, pull } = props;
  const { parent } = comparison;
  function refresh() {
    stack.refresh();
    props.refresh();
    comparison.preview.retry();
    comparison.checkBase();
  }
  return (
    <div className="mt-3 rounded-lg border">
      <Result state={stack.state} timingLabel="Pull request stack">
        {({ partial }) =>
          stack.nodes.length ? (
            <StackTree
              {...props}
              nodes={stack.nodes}
              partial={partial}
              refresh={refresh}
            />
          ) : (
            <div className="flex flex-wrap items-center justify-between gap-2 p-3 text-sm text-muted-foreground">
              {partial ? (
                "Could not load the full stack."
              ) : stack.ambiguous ? (
                "These branches form a cycle or have more than one possible parent."
              ) : parent ? (
                <span className="min-w-0 wrap-anywhere">
                  <Link
                    className="underline"
                    href={repoHref(repo, {
                      view: "pulls",
                      pull: String(parent.pull),
                    })}
                  >
                    #{parent.pull}
                  </Link>{" "}
                  merged into <code>{branch(parent.base_ref)}</code>. Check the
                  base before continuing.
                </span>
              ) : (
                "No related open pull requests found."
              )}
              {!partial && !stack.ambiguous && (
                <AddToStack repo={repo} pull={pull} />
              )}
            </div>
          )
        }
      </Result>
    </div>
  );
}
