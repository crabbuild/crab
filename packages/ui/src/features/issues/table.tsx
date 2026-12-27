import { Children, useState, type ReactNode } from "react";
import { Columns3 } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuCheckboxItem,
  DropdownMenuContent,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { FieldSelect } from "@/components/ui/field-select";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";
import { Author } from "@/components/discussion/author";
import { IssueTypeBadge } from "@/components/discussion/issue-type-badge";
import { RelativeTime } from "@/components/discussion/time";
import { LabelBadges } from "@/features/labels/selection";
import { Link } from "@/components/navigation/link";
import type { Repository } from "@/lib/api";
import { useBrowserPreference } from "@/lib/browser-preference";
import { repoHref } from "@/lib/repository-route";
import type { IssueListItem } from "./model";

const columns = [
  "State",
  "Assignees",
  "Labels",
  "Type",
  "Parent",
  "Progress",
  "Author",
  "Opened",
  "Comments",
] as const;
type Column = (typeof columns)[number];
const grouping = [
  "None",
  "State",
  "Type",
  "Parent",
  "Author",
  "Assignees",
  "Labels",
] as const;
const columnKey = "crab-issue-hidden-columns";

function hiddenColumns(): Column[] {
  try {
    const saved: unknown = JSON.parse(
      localStorage.getItem(columnKey) ?? "null",
    );
    if (Array.isArray(saved))
      return columns.filter((name) => saved.includes(name));
  } catch {
    // Storage can be unavailable in privacy mode. Keep the controls usable in memory.
  }
  return ["Author", "Opened"];
}

function groupName(item: IssueListItem, column: string) {
  switch (column) {
    case "State":
      return item.blocked
        ? "Blocked"
        : item.state === "open"
          ? "Open"
          : "Closed";
    case "Type":
      return item.issue_type?.name ?? "No type";
    case "Parent":
      return item.hierarchy?.parent ? `#${item.hierarchy.parent}` : "No parent";
    case "Author":
      return item.author.profile?.handle ?? item.author.name;
    case "Assignees":
      return (
        item.assignees
          .map((a) => a.profile?.handle ?? a.name)
          .sort()
          .join(", ") || "Unassigned"
      );
    case "Labels":
      return (
        item.labels
          .map((label) => label.name)
          .sort()
          .join(", ") || "No labels"
      );
    default:
      return "";
  }
}

const modes = ["tree", "list", "table", "board", "timeline"] as const;
export type Layout = {
  mode: (typeof modes)[number];
  group: (typeof grouping)[number];
  hidden: Column[];
};
export function useIssueWorkspace(saved?: { id: string; layout?: Layout }) {
  const [mode, setMode] = useBrowserPreference("crab-issue-layout", modes);
  const [group, setGroup] = useBrowserPreference("crab-issue-group", grouping);
  const [hidden, setHidden] = useState(hiddenColumns);
  const [override, setOverride] = useState<{ id: string; value: Layout }>();
  if (override && override.id !== saved?.id) setOverride(undefined);
  const defaults = { mode, group, hidden };
  const value =
    override && override.id === saved?.id
      ? override.value
      : (saved?.layout ?? defaults);
  function change(patch: Partial<Layout>) {
    // A shared view is a snapshot. Exploring another layout must not overwrite
    // the user's defaults or a teammate's saved configuration.
    if (saved) {
      setOverride({ id: saved.id, value: { ...value, ...patch } });
      return;
    }
    if (patch.mode) setMode(patch.mode);
    if (patch.group) setGroup(patch.group);
    if (patch.hidden) {
      setHidden(patch.hidden);
      try {
        localStorage.setItem(columnKey, JSON.stringify(patch.hidden));
      } catch {
        /* Browser policy may disable storage. */
      }
    }
  }
  return { value, change };
}
export type Workspace = ReturnType<typeof useIssueWorkspace>;

export function issueTable(items: IssueListItem[], workspace: Workspace) {
  const {
    value: { mode, hidden },
    change,
  } = workspace;
  const board = mode === "board",
    timeline = mode === "timeline";
  const group =
    board && workspace.value.group === "None" ? "State" : workspace.value.group;
  const shown = columns.filter((name) => !hidden.includes(name));
  const headings = new Map<number, string>();
  // Group by the entire assignee or label set. Duplicating multi-value
  // rows would break range selection and keyboard navigation.
  const groups = new Map<string, IssueListItem[]>();
  const ordered = timeline
    ? [...items].sort((a, b) => a.created_at - b.created_at)
    : items;
  const dates = timeline
    ? new Intl.DateTimeFormat(undefined, {
        month: "long",
        year: "numeric",
      })
    : undefined;
  for (const item of ordered) {
    const name = dates ? dates.format(item.created_at) : groupName(item, group);
    const existing = groups.get(name);
    if (existing) existing.push(item);
    else groups.set(name, [item]);
  }
  const visible = Array.from(groups, ([name, rows]) => {
    if (name) headings.set(rows[0].number, `${name} · ${rows.length}`);
    return rows;
  }).flat();
  const start = ordered[0]?.created_at ?? 0;
  const end = timeline
    ? Math.max(
        start + 1,
        ...ordered.map((item) => item.closed_at ?? Date.now()),
      )
    : start;
  const controls = timeline ? (
    <span>
      Opened to closed or today · {new Date(start).toLocaleDateString()} –{" "}
      {new Date(end).toLocaleDateString()}
    </span>
  ) : (
    <>
      <FieldSelect
        className="h-7 w-fit"
        label="Group issues by"
        value={group}
        options={grouping
          .filter((g) => !board || g !== "None")
          .map((value) => ({
            value,
            label:
              value === "None"
                ? "No grouping"
                : `Group by ${value.toLowerCase()}`,
          }))}
        onValueChange={(value) => {
          const choice = grouping.find((name) => name === value);
          if (choice) change({ group: choice });
        }}
      />
      {!board && (
        <DropdownMenu>
          <DropdownMenuTrigger asChild>
            <Button size="sm" variant="outline">
              <Columns3 /> Columns
            </Button>
          </DropdownMenuTrigger>
          <DropdownMenuContent align="start" aria-label="Visible columns">
            {columns.map((name) => (
              <DropdownMenuCheckboxItem
                key={name}
                checked={!hidden.includes(name)}
                onSelect={(event) => event.preventDefault()}
                onCheckedChange={(checked) => {
                  const next = checked
                    ? hidden.filter((key) => key !== name)
                    : [...hidden, name];
                  change({ hidden: next });
                }}
              >
                {name}
              </DropdownMenuCheckboxItem>
            ))}
          </DropdownMenuContent>
        </DropdownMenu>
      )}
    </>
  );
  return { visible, controls, shown, headings, mode, groups, start, end };
}

export type TableLayout = Pick<
  ReturnType<typeof issueTable>,
  "shown" | "headings" | "mode" | "groups" | "start" | "end"
>;

export function IssueTable({
  layout,
  children,
}: {
  layout: TableLayout;
  children: ReactNode;
}) {
  if (layout.mode === "board" || layout.mode === "timeline") {
    const board = layout.mode === "board";
    const cards = Children.toArray(children);
    let offset = 0;
    return (
      <div
        aria-label={board ? "Issue board" : "Issue timeline"}
        role="region"
        className={
          board
            ? "flex gap-3 overflow-x-auto bg-muted/30 p-3"
            : "grid gap-5 p-4"
        }
      >
        {Array.from(layout.groups, ([name, items]) => {
          const rows = cards.slice(offset, offset + items.length);
          offset += items.length;
          return (
            <section
              key={name}
              className={board ? "w-72 max-w-full shrink-0" : "min-w-0"}
            >
              <h3 className="mb-2 break-words text-sm font-semibold">
                {name}{" "}
                <span className="text-muted-foreground">{items.length}</span>
              </h3>
              <ul className="grid gap-2">{rows}</ul>
            </section>
          );
        })}
      </div>
    );
  }
  return (
    <Table aria-label="Issues on this page">
      <TableHeader>
        <TableRow>
          <TableHead>Issue</TableHead>
          {layout.shown.map((name) => (
            <TableHead key={name}>{name}</TableHead>
          ))}
        </TableRow>
      </TableHeader>
      <TableBody>{children}</TableBody>
    </Table>
  );
}

export function IssueTableRow({
  item,
  repo,
  stateAction,
  layout,
  children,
}: {
  item: IssueListItem;
  stateAction?: ReactNode;
  repo: Repository;
  layout: TableLayout;
  children: ReactNode;
}) {
  const heading = layout.headings.get(item.number);
  const parent = item.hierarchy?.parent;
  const progress = item.hierarchy?.progress;
  if (layout.mode === "board" || layout.mode === "timeline") {
    const timeline = layout.mode === "timeline";
    const scale = 100 / (layout.end - layout.start);
    return (
      <li className="group/row min-w-0 rounded-lg border bg-background p-2 shadow-xs focus-within:border-primary">
        <div className="flex flex-wrap items-center gap-1 text-sm">
          <div className="flex min-w-0 w-full items-center gap-1 [overflow-wrap:anywhere]">
            {children}
          </div>
          <span className="text-xs text-muted-foreground">
            {groupName(item, "State")} · {groupName(item, "Assignees")}
            {parent ? " · Parent #" + parent : ""}
            {progress?.total
              ? " · " + progress.closed + "/" + progress.total + " closed"
              : ""}
          </span>
          {stateAction}
          {item.labels.length > 0 && <LabelBadges labels={item.labels} />}
        </div>
        {timeline && (
          <div className="mt-2 text-xs text-muted-foreground">
            {new Date(item.created_at).toLocaleDateString()} –{" "}
            {item.closed_at
              ? new Date(item.closed_at).toLocaleDateString()
              : "Today"}
            <div
              aria-hidden="true"
              className="mt-1 h-1.5 overflow-hidden rounded-full bg-muted"
            >
              <div
                className={
                  item.closed_at
                    ? "h-full rounded-full bg-done"
                    : "h-full rounded-full bg-primary"
                }
                style={{
                  marginLeft: (item.created_at - layout.start) * scale + "%",
                  width:
                    Math.max(
                      0,
                      (item.closed_at ?? layout.end) - item.created_at,
                    ) *
                      scale +
                    "%",
                  minWidth: 3,
                }}
              />
            </div>
          </div>
        )}
      </li>
    );
  }
  function cell(column: Column) {
    switch (column) {
      case "State":
        return (
          <span className="inline-flex items-center gap-2">
            {groupName(item, column)}
            {stateAction}
          </span>
        );
      case "Type":
        return item.issue_type ? (
          <IssueTypeBadge type={item.issue_type} />
        ) : (
          "—"
        );
      case "Labels":
        return item.labels.length ? <LabelBadges labels={item.labels} /> : "—";
      case "Parent":
        return parent ? (
          <Link
            href={repoHref(repo, { view: "issues", issue: String(parent) })}
          >
            #{parent}
          </Link>
        ) : (
          "—"
        );
      case "Progress":
        return progress?.total
          ? `${progress.closed}/${progress.total} closed`
          : "—";
      case "Author":
        return <Author author={item.author} />;
      case "Opened":
        return <RelativeTime value={item.created_at} />;
      case "Comments":
        return item.comment_count;
      default:
        return groupName(item, column);
    }
  }
  return (
    <>
      {heading && (
        <TableRow className="bg-muted/60">
          <TableHead colSpan={layout.shown.length + 1} className="text-xs">
            {heading}
          </TableHead>
        </TableRow>
      )}
      <TableRow className="group/row focus-within:bg-muted/50">
        <TableCell className="min-w-72 max-w-md whitespace-normal">
          <div className="flex items-center gap-2">{children}</div>
        </TableCell>
        {layout.shown.map((name) => (
          <TableCell key={name} className="max-w-56 truncate text-xs">
            {cell(name)}
          </TableCell>
        ))}
      </TableRow>
    </>
  );
}
