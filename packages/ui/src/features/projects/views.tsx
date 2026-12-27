import { AssigneeAvatars } from "@/components/discussion/metadata";
import { BlockedBadge } from "@/components/discussion/blocked-badge";
import { IssueTypeBadge } from "@/components/discussion/issue-type-badge";
import { useState, type ReactNode } from "react";
import {
  CircleDotIcon,
  FileTextIcon,
  GitPullRequestIcon,
  GitMergeIcon,
  ListTreeIcon,
  ChevronLeftIcon,
  ChevronRightIcon,
  PencilIcon,
  PlusIcon,
  LockKeyholeIcon,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Badge } from "@/components/ui/badge";
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import {
  Table,
  TableHeader,
  TableHead,
  TableBody,
  TableFooter,
  TableCell,
  TableRow,
} from "@/components/ui/table";
import { repoHref } from "@/lib/repository-route";
import { Link } from "@/components/navigation/link";
import { cn } from "@/lib/utils";
import type { Repository } from "@/lib/api";
import {
  priorities,
  statusTone,
  workHref,
  type Row,
  type ItemPage,
  type GroupBy,
  type ProjectTarget,
} from "./model";
import { ProjectBulkEditor, useProjectSelection } from "./bulk";
import { ProjectIssueType } from "./issue-type";
import {
  projectGroups,
  AddToProjectGroup,
  type AddProjectGroupItem,
  type ChangeProjectItem,
  ProjectGroupMoveFailure,
  useProjectGroupMove,
} from "./grouping";
export function WorkIcon({ row }: { row: Row }) {
  const Icon = row.restricted
    ? LockKeyholeIcon
    : !row.work
      ? FileTextIcon
      : row.work.subject.kind === "issue"
        ? CircleDotIcon
        : row.work.state === "merged"
          ? GitMergeIcon
          : GitPullRequestIcon;
  return (
    <Icon
      className={cn(
        "project-work-icon",
        row.work && `project-state-${row.work.state}`,
      )}
      aria-hidden="true"
    />
  );
}
export function ItemTitle({
  repo,
  row,
  showIssueType,
}: {
  repo?: Pick<Repository, "owner" | "name">;
  row: Row;
  showIssueType?: boolean;
}) {
  const source = row.repository ?? repo;
  return (
    <div className="project-item-title">
      <WorkIcon row={row} />
      <div>
        {row.work && source ? (
          <Link href={workHref(source, row.work.subject)}>
            {row.work.title}
          </Link>
        ) : (
          <strong>{row.item.title}</strong>
        )}
        <div className="project-item-meta">
          {row.work ? (
            <span>
              {row.repository &&
                `${row.repository.owner}/${row.repository.name} `}
              #{row.work.subject.number} · {row.work.state}
            </span>
          ) : (
            <span>
              {row.restricted ? "Repository access required" : "Draft note"}
            </span>
          )}
          {row.blocked && !row.restricted && <BlockedBadge />}
          {showIssueType && !row.restricted && row.issue_type && (
            <IssueTypeBadge type={row.issue_type} />
          )}
          {row.parent && source && (
            <Link href={workHref(source, row.parent.subject)}>
              Sub-issue of #{row.parent.subject.number}
            </Link>
          )}
          {!!row.progress?.total &&
            !row.restricted &&
            source &&
            row.work?.subject.kind === "issue" && (
              <Link
                href={repoHref(source, {
                  view: "issues",
                  q: `is:issue descendant-of:${row.work.subject.number}`,
                  repository_id: row.repository?.id,
                })}
                aria-label={`View descendants of #${row.work.subject.number}, ${row.progress.closed} of ${row.progress.total} sub-issues closed`}
              >
                <ListTreeIcon aria-hidden="true" />
                {row.progress.closed}/{row.progress.total}
              </Link>
            )}
        </div>
      </div>
    </div>
  );
}
export function LinkedItems({
  repo,
  row,
}: {
  repo?: Pick<Repository, "owner" | "name">;
  row: Row;
}) {
  const source = row.repository ?? repo;
  if (!source) return null;
  return (
    <div className="project-linked-items">
      {row.links.map((link) => (
        <Link
          key={`${link.subject.kind}:${link.subject.number}`}
          href={workHref(source, link.subject)}
          title={link.title}
        >
          {link.subject.kind === "pull" ? (
            <GitPullRequestIcon aria-hidden="true" />
          ) : (
            <CircleDotIcon aria-hidden="true" />
          )}
          #{link.subject.number}
        </Link>
      ))}
      {row.more_links && row.work && (
        <Link href={workHref(source, row.work.subject)}>More…</Link>
      )}
    </div>
  );
}
function ProjectGroupLabel({
  name,
  count,
  dotColor,
}: {
  name: string;
  count: number;
  dotColor?: string;
}) {
  return (
    <span className="inline-flex items-center gap-2">
      {dotColor && (
        <span
          className="size-2 shrink-0 rounded-full"
          style={{ backgroundColor: dotColor }}
          aria-hidden="true"
        />
      )}
      <span className="max-w-[min(36ch,65vw)] truncate" title={name}>
        {name}
      </span>
      <Badge variant="outline">
        {count}
        <span className="sr-only">{count === 1 ? " item" : " items"}</span>
      </Badge>
    </span>
  );
}

function ProjectFieldCell({
  label,
  children,
}: {
  label: string;
  children: ReactNode;
}) {
  return (
    <TableCell role="cell">
      <span className="project-field-label" aria-hidden="true">
        {label}
      </span>
      {children}
    </TableCell>
  );
}

export function ProjectTable({
  repo,
  page,
  editable,
  onEdit,
  onAddItem,
  groupBy,
  onChangeItem,
  onAddGroupItem,
  onAddGroupIssue,
  showIssueType,
  onIssueTypeChange,
  bulkTarget,
}: {
  repo?: Pick<Repository, "id" | "owner" | "name">;
  page: ItemPage;
  editable: boolean;
  onEdit: (row: Row) => void;
  onAddItem?: () => void;
  groupBy?: GroupBy;
  onChangeItem: ChangeProjectItem;
  onAddGroupItem?: AddProjectGroupItem;
  onAddGroupIssue?: (typeId: string | null) => void;
  showIssueType?: boolean;
  onIssueTypeChange?: () => void;
  bulkTarget?: ProjectTarget;
}) {
  const selection = useProjectSelection(page);
  const groups = groupBy ? projectGroups(page, groupBy) : undefined;
  const showType = groupBy === "issue_type" || showIssueType;
  const fields = page.project.definition.fields;
  const types = page.issue_types ?? [];
  const columns =
    6 +
    fields.length +
    Number(!!showType) +
    Number(editable) +
    Number(!!bulkTarget);
  const { draggable, dropTarget, over, error, reload } = useProjectGroupMove(
    groupBy,
    repo,
    onIssueTypeChange,
    editable ? onChangeItem : undefined,
  );
  const renderRow = (row: Row) => (
    <TableRow
      key={row.item.id}
      role="row"
      className="project-item-row"
      data-state={selection.checked(row) ? "selected" : undefined}
      {...draggable(row)}
    >
      {bulkTarget && (
        <TableCell role="cell" className="project-table-select w-px">
          {!row.restricted && (
            <Checkbox
              aria-label={`Select ${row.work?.title ?? row.item.title}`}
              checked={selection.checked(row)}
              disabled={!editable}
              onCheckedChange={(checked) =>
                selection.toggle(row, checked === true)
              }
            />
          )}
        </TableCell>
      )}
      <TableCell role="cell" className="project-table-title">
        <ItemTitle repo={repo} row={row} />
      </TableCell>
      {showType && (
        <ProjectFieldCell label="Type">
          <ProjectIssueType
            row={row}
            repo={repo}
            options={types}
            onChange={onIssueTypeChange}
          />
        </ProjectFieldCell>
      )}
      <ProjectFieldCell label="Assignees">
        {row.assignees.length ? (
          <AssigneeAvatars assignees={row.assignees} />
        ) : (
          <span className="muted">Unassigned</span>
        )}
      </ProjectFieldCell>
      <ProjectFieldCell label="Status">
        {editable && !row.restricted ? (
          <Select
            value={row.item.status}
            onValueChange={(status) =>
              onChangeItem(row, (item) => ({ ...item, status }))
            }
          >
            <SelectTrigger
              aria-label={`Status for ${row.work?.title ?? row.item.title}`}
            >
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectGroup>
                {page.project.definition.statuses.map((status) => (
                  <SelectItem key={status} value={status}>
                    {status}
                  </SelectItem>
                ))}
              </SelectGroup>
            </SelectContent>
          </Select>
        ) : (
          <Badge variant="secondary" className="gap-1.5">
            <span
              className="size-1.5 shrink-0 rounded-full"
              style={{
                backgroundColor: statusTone(
                  row.item.status,
                  Math.max(
                    0,
                    page.project.definition.statuses.indexOf(row.item.status),
                  ),
                  page.project.definition.statuses.length,
                ).dot,
              }}
              aria-hidden="true"
            />
            {row.item.status}
          </Badge>
        )}
      </ProjectFieldCell>
      <ProjectFieldCell label="Priority">
        {priorities[row.item.priority]}
      </ProjectFieldCell>
      <ProjectFieldCell label="Target date">
        {row.item.end ?? "—"}
      </ProjectFieldCell>
      {fields.map((f) => (
        <ProjectFieldCell label={f.name} key={f.id}>
          {row.item.values[f.id] ?? "—"}
        </ProjectFieldCell>
      ))}
      <ProjectFieldCell label="Linked work">
        <LinkedItems repo={repo} row={row} />
      </ProjectFieldCell>
      {editable && (
        <TableCell role="cell" className="project-table-edit">
          <Button
            size="icon-sm"
            variant="ghost"
            aria-label={`Edit ${row.work?.title ?? row.item.title}`}
            onClick={() => onEdit(row)}
          >
            <PencilIcon />
          </Button>
        </TableCell>
      )}
    </TableRow>
  );

  return (
    <>
      <ProjectGroupMoveFailure error={error} reload={reload} />
      {bulkTarget && (
        <ProjectBulkEditor
          target={bulkTarget}
          project={page.project}
          selection={selection}
          disabled={!editable}
        />
      )}
      <div className="project-table-shell">
        <Table
          role="table"
          aria-label="Project items"
          className="project-table"
        >
          <TableHeader role="rowgroup">
            <TableRow role="row">
              {bulkTarget && (
                <TableHead
                  role="columnheader"
                  className="project-table-select-all w-px"
                >
                  <Checkbox
                    aria-label="Select all Project items on this page"
                    checked={selection.all}
                    disabled={!editable || selection.empty}
                    onCheckedChange={(checked) =>
                      selection.toggleAll(checked === true)
                    }
                  />
                  <span className="project-field-label" aria-hidden="true">
                    Select all
                  </span>
                </TableHead>
              )}
              <TableHead role="columnheader">Title</TableHead>
              {showType && <TableHead role="columnheader">Type</TableHead>}
              <TableHead role="columnheader">Assignees</TableHead>
              <TableHead role="columnheader">Status</TableHead>
              <TableHead role="columnheader">Priority</TableHead>
              <TableHead role="columnheader">Target date</TableHead>
              {fields.map((f) => (
                <TableHead role="columnheader" key={f.id}>
                  {f.name}
                </TableHead>
              ))}
              <TableHead role="columnheader">Linked work</TableHead>
              {editable && (
                <TableHead role="columnheader">
                  <span className="sr-only">Actions</span>
                </TableHead>
              )}
            </TableRow>
          </TableHeader>
          {groups ? (
            groups.map(({ key, name, count, rows }, groupIndex) => (
              <TableBody
                key={key}
                role="rowgroup"
                aria-label={name}
                className={cn(over === key && "project-group-drop")}
                {...dropTarget(key)}
              >
                <TableRow role="row">
                  <TableHead
                    scope="rowgroup"
                    role="rowheader"
                    colSpan={columns}
                    className="project-group-heading"
                  >
                    <div className="flex items-center gap-2">
                      <ProjectGroupLabel
                        name={name}
                        count={count}
                        dotColor={
                          groupBy === "status"
                            ? statusTone(name, groupIndex, groups.length).dot
                            : undefined
                        }
                      />
                      <AddToProjectGroup
                        grouping={groupBy}
                        value={key}
                        name={name}
                        onAdd={editable ? onAddGroupItem : undefined}
                        onCreateIssue={editable ? onAddGroupIssue : undefined}
                      />
                    </div>
                  </TableHead>
                </TableRow>
                {rows.map(renderRow)}
              </TableBody>
            ))
          ) : (
            <TableBody role="rowgroup">{page.items.map(renderRow)}</TableBody>
          )}
          {editable && onAddItem && (
            <TableFooter role="rowgroup" className="project-table-add-row">
              <TableRow role="row">
                <TableCell role="cell" colSpan={columns}>
                  <Button
                    type="button"
                    variant="ghost"
                    size="sm"
                    aria-label="Add item to project table"
                    onClick={onAddItem}
                  >
                    <PlusIcon data-icon="inline-start" aria-hidden="true" />
                    Add item
                  </Button>
                </TableCell>
              </TableRow>
            </TableFooter>
          )}
        </Table>
      </div>
    </>
  );
}
const day = 86400000;
function date(value: string) {
  return Date.parse(`${value}T00:00:00Z`);
}
export function ProjectRoadmap({
  repo,
  page,
  editable,
  onEdit,
  groupBy,
  onAddGroupItem,
  onAddGroupIssue,
  showIssueType,
  onIssueTypeChange,
}: {
  repo?: Pick<Repository, "id" | "owner" | "name">;
  page: ItemPage;
  editable: boolean;
  onEdit: (row: Row) => void;
  groupBy?: GroupBy;
  onAddGroupItem?: AddProjectGroupItem;
  onAddGroupIssue?: (typeId: string | null) => void;
  showIssueType?: boolean;
  onIssueTypeChange?: () => void;
}) {
  const [offset, setOffset] = useState(0);
  const today = new Date();
  const start = Date.UTC(
    today.getUTCFullYear(),
    today.getUTCMonth() + offset,
    1,
  );
  const end = Date.UTC(
    today.getUTCFullYear(),
    today.getUTCMonth() + offset + 3,
    1,
  );
  const days = (end - start) / day;
  const todayStart = Date.UTC(
    today.getUTCFullYear(),
    today.getUTCMonth(),
    today.getUTCDate(),
  );
  const todayOffset = ((todayStart - start) / day / days) * 100;
  const showToday = todayOffset >= 0 && todayOffset <= 100;
  const months = [0, 1, 2].map(
    (i) =>
      new Date(
        Date.UTC(today.getUTCFullYear(), today.getUTCMonth() + offset + i, 1),
      ),
  );
  const groups = groupBy ? projectGroups(page, groupBy) : undefined;
  const byType = groupBy === "issue_type";
  const types = page.issue_types ?? [];
  const renderRow = (row: Row) => {
    const from = row.item.start
      ? date(row.item.start)
      : row.item.end
        ? date(row.item.end)
        : null;
    const to = row.item.end
      ? date(row.item.end) + day
      : from === null
        ? null
        : from + day;
    const visible = from !== null && to !== null && to > start && from < end;
    const left =
      from === null ? 0 : Math.max(0, ((from - start) / day / days) * 100);
    const right =
      to === null ? 0 : Math.min(100, ((to - start) / day / days) * 100);
    const statusIndex = Math.max(
      0,
      page.project.definition.statuses.indexOf(row.item.status),
    );
    const tone = statusTone(
      row.item.status,
      statusIndex,
      page.project.definition.statuses.length,
    );
    return (
      <div className="project-roadmap-row" role="row" key={row.item.id}>
        <div role="cell">
          <ItemTitle
            repo={repo}
            row={row}
            showIssueType={!byType && showIssueType}
          />
          {byType && onIssueTypeChange && row.issue_type_version != null && (
            <ProjectIssueType
              row={row}
              repo={repo}
              options={types}
              onChange={onIssueTypeChange}
            />
          )}
        </div>
        <div
          className="project-roadmap-track"
          role="cell"
          style={{ backgroundSize: `${100 / days}% 100%` }}
        >
          {showToday && (
            <span
              className="project-roadmap-today"
              style={{ left: `${todayOffset}%` }}
              aria-hidden="true"
            />
          )}
          {visible ? (
            <Button
              className="project-roadmap-bar"
              variant="secondary"
              style={{
                left: `${left}%`,
                width: `${Math.max(right - left, 1)}%`,
                borderInlineStart: `3px solid ${tone.dot}`,
              }}
              disabled={!editable}
              aria-label={`Schedule ${row.work?.title ?? row.item.title}: ${row.item.start ?? row.item.end} to ${row.item.end ?? row.item.start}`}
              onClick={() => onEdit(row)}
            >
              {row.item.status}
            </Button>
          ) : (
            <Button
              size="sm"
              variant="ghost"
              disabled={!editable}
              onClick={() => onEdit(row)}
            >
              {from === null
                ? "Set dates"
                : `${row.item.start ?? row.item.end} · outside this quarter`}
            </Button>
          )}
        </div>
      </div>
    );
  };
  return (
    <div className="project-roadmap">
      <div className="project-roadmap-controls">
        <strong>
          {months[0].toLocaleDateString(undefined, {
            month: "long",
            year: "numeric",
            timeZone: "UTC",
          })}{" "}
          –{" "}
          {months[2].toLocaleDateString(undefined, {
            month: "long",
            timeZone: "UTC",
          })}
        </strong>
        <div className="flex gap-1">
          <Button variant="outline" size="sm" onClick={() => setOffset(0)}>
            Today
          </Button>
          <Button
            variant="outline"
            size="icon-sm"
            aria-label="Previous quarter"
            onClick={() => setOffset((n) => n - 3)}
          >
            <ChevronLeftIcon />
          </Button>
          <Button
            variant="outline"
            size="icon-sm"
            aria-label="Next quarter"
            onClick={() => setOffset((n) => n + 3)}
          >
            <ChevronRightIcon />
          </Button>
        </div>
      </div>
      <div className="project-roadmap-scroll">
        <div
          className="project-roadmap-grid"
          role="table"
          aria-label="Project roadmap"
        >
          <div className="project-roadmap-heading" role="row">
            <div role="columnheader">Work item</div>
            <div
              className="project-roadmap-months"
              role="columnheader"
              style={{
                gridTemplateColumns: months
                  .map(
                    (month) =>
                      `${(Date.UTC(month.getUTCFullYear(), month.getUTCMonth() + 1, 1) - month.getTime()) / day}fr`,
                  )
                  .join(" "),
              }}
            >
              {months.map((month) => (
                <span key={month.toISOString()}>
                  {month.toLocaleDateString(undefined, {
                    month: "long",
                    timeZone: "UTC",
                  })}
                </span>
              ))}
            </div>
          </div>
          {groups
            ? groups
                .filter(
                  ({ count }) =>
                    count > 0 ||
                    (!page.items.length &&
                      editable &&
                      (byType ? !!onAddGroupIssue : !!onAddGroupItem)),
                )
                .map(({ key, name, count, rows }) => (
                  <div key={key} role="rowgroup" aria-label={name}>
                    <div
                      className="project-group-heading project-roadmap-group"
                      role="row"
                    >
                      <div role="cell" aria-colspan={2}>
                        <div className="flex items-center gap-2">
                          <ProjectGroupLabel name={name} count={count} />
                          <AddToProjectGroup
                            grouping={groupBy}
                            value={key}
                            name={name}
                            onAdd={editable ? onAddGroupItem : undefined}
                            onCreateIssue={
                              editable ? onAddGroupIssue : undefined
                            }
                          />
                        </div>
                      </div>
                    </div>
                    {rows.map(renderRow)}
                  </div>
                ))
            : page.items.map(renderRow)}
        </div>
      </div>
    </div>
  );
}
