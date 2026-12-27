import { useState, type ReactNode } from "react";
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

export function useIssueTable(items: IssueListItem[]) {
  const [group, setGroup] = useBrowserPreference("crab-issue-group", grouping);
  const [hidden, setHidden] = useState(hiddenColumns);
  const shown = columns.filter((name) => !hidden.includes(name));
  const headings = new Map<number, string>();
  // Group by the entire assignee or label set. Duplicating multi-value
  // rows would break range selection and keyboard navigation.
  const groups = new Map<string, IssueListItem[]>();
  for (const item of items) {
    const name = groupName(item, group);
    const existing = groups.get(name);
    if (existing) existing.push(item);
    else groups.set(name, [item]);
  }
  const visible = Array.from(groups, ([name, rows]) => {
    if (name) headings.set(rows[0].number, `${name} · ${rows.length}`);
    return rows;
  }).flat();
  const controls = (
    <>
      <FieldSelect
        className="h-7 w-fit"
        label="Group issues by"
        value={group}
        options={grouping.map((value) => ({
          value,
          label:
            value === "None"
              ? "No grouping"
              : `Group by ${value.toLowerCase()}`,
        }))}
        onValueChange={(value) => {
          const choice = grouping.find((name) => name === value);
          if (choice) setGroup(choice);
        }}
      />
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
                setHidden(next);
                try {
                  localStorage.setItem(columnKey, JSON.stringify(next));
                } catch {
                  /* Keep the current tab preference when storage is disabled. */
                }
              }}
            >
              {name}
            </DropdownMenuCheckboxItem>
          ))}
        </DropdownMenuContent>
      </DropdownMenu>
    </>
  );
  return { visible, controls, shown, headings };
}

export type TableLayout = Pick<
  ReturnType<typeof useIssueTable>,
  "shown" | "headings"
>;

export function IssueTable({
  layout,
  children,
}: {
  layout: TableLayout;
  children: ReactNode;
}) {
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
  layout,
  children,
}: {
  item: IssueListItem;
  repo: Repository;
  layout: TableLayout;
  children: ReactNode;
}) {
  const heading = layout.headings.get(item.number);
  const parent = item.hierarchy?.parent;
  const progress = item.hierarchy?.progress;
  function cell(column: Column) {
    switch (column) {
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
