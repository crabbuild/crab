import { useState, type ReactNode } from "react";
import { IssueClosedIcon, IssueOpenedIcon } from "@primer/octicons-react";
import { ChevronDown, ChevronRight, CircleSlash } from "lucide-react";
import { TreeLines } from "@/components/discussion/tree";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import { workHref, type Work } from "@/features/projects/model";
import type { Issue, SubIssueProgress } from "./model";

export interface Tree {
  ancestors?: Work[];
  parent: Work | null;
  version: number;
  progress: SubIssueProgress;
  children: Work[];
  expandable?: number[];
  order_token?: string;
}

function TreeRow({
  repo,
  work,
  lines,
  expanded,
  current,
  children,
}: {
  repo: Repository;
  work: Work;
  lines: boolean[];
  expanded: boolean;
  current?: Issue;
  children?: ReactNode;
}) {
  const status =
    current?.state_reason === "not_planned" ? "not-planned" : work.state;
  const Icon =
    status === "open"
      ? IssueOpenedIcon
      : status === "not-planned"
        ? CircleSlash
        : IssueClosedIcon;
  return (
    <div className="issue-tree-row">
      <TreeLines lines={lines} expanded={expanded} />
      <span
        className={`issue-status-icon ${status}`}
        role="img"
        aria-label={status}
      >
        <Icon className="size-4" />
      </span>
      <Link
        href={workHref(repo, work.subject)}
        aria-current={current ? "page" : undefined}
        className="min-w-0 flex-1 font-medium text-foreground [overflow-wrap:anywhere] hover:underline"
      >
        {work.title}{" "}
        <span className="font-normal text-muted-foreground">
          #{work.subject.number}
        </span>
      </Link>
      {current && <Badge variant="info">Current</Badge>}
      {children}
    </div>
  );
}

export function IssuePath({
  repo,
  issue,
  tree,
}: {
  repo: Repository;
  issue: Issue;
  tree: Tree;
}) {
  const ancestors = tree.parent ? [...(tree.ancestors ?? []), tree.parent] : [];
  return (
    <>
      {ancestors.map((work, index) => (
        <TreeRow
          key={work.subject.number}
          repo={repo}
          work={work}
          expanded
          lines={Array<boolean>(Math.min(index, 4)).fill(false)}
        />
      ))}
      <TreeRow
        repo={repo}
        work={{
          subject: { kind: "issue", number: issue.number },
          title: issue.title,
          state: issue.state,
        }}
        current={issue}
        expanded={!!tree.children.length}
        lines={Array<boolean>(Math.min(ancestors.length, 4)).fill(false)}
      />
    </>
  );
}

export function SubIssue({
  repo,
  work,
  parent,
  tree,
  index,
  lines = Array<boolean>(
    Math.min((tree.ancestors?.length ?? 0) + (tree.parent ? 1 : 0), 3),
  ).fill(false),
  children,
}: {
  repo: Repository;
  work: Work;
  parent: number;
  tree: Tree;
  index: number;
  lines?: boolean[];
  children?: ReactNode;
}) {
  const [open, setOpen] = useState(false);
  const number = work.subject.number;
  const expandable = tree.expandable?.includes(number);
  const expanded = !!expandable && open;
  const guides = [...lines.slice(-3), index < tree.children.length - 1];
  return (
    <li data-sub-issue={number}>
      <TreeRow repo={repo} work={work} lines={guides} expanded={expanded}>
        {expandable && (
          <Button
            size="icon-sm"
            variant="ghost"
            aria-label={`Sub-issues of #${number}`}
            aria-expanded={expanded}
            onClick={() => setOpen(!open)}
          >
            {expanded ? <ChevronDown /> : <ChevronRight />}
          </Button>
        )}
        {children}
      </TreeRow>
      {expanded && (
        <Branch repo={repo} parent={parent} number={number} guides={guides} />
      )}
    </li>
  );
}

// Mount a request only for an expanded branch. Wide trees can contain a
// hundred leaves, none of which need request state or lifecycle effects.
function Branch({
  repo,
  number,
  parent,
  guides,
}: {
  repo: Repository;
  number: number;
  parent: number;
  guides: boolean[];
}) {
  const branch = useRequest<{ hierarchy: Tree }>(
    endpoint(repo, `issues/${number}/hierarchy`, { limit: "100" }),
    repo.id,
  );
  return (
    <Result state={branch} timingLabel="Sub-issues">
      {({ hierarchy }) =>
        hierarchy.parent?.subject.number !== parent ? (
          <p role="status" className="p-3 text-sm text-muted-foreground">
            Issue #{number} moved. Refresh the issue to see its new location.
          </p>
        ) : hierarchy.children.length ? (
          <ul aria-label={`Sub-issues of #${number}`}>
            {hierarchy.children.map((child, i) => (
              <SubIssue
                key={child.subject.number}
                repo={repo}
                parent={number}
                work={child}
                tree={hierarchy}
                index={i}
                lines={guides}
              />
            ))}
          </ul>
        ) : (
          <p className="p-3 text-xs text-muted-foreground">
            No sub-issues remain.
          </p>
        )
      }
    </Result>
  );
}
