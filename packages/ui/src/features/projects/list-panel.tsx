import type { ReactNode } from "react";
import {
  ChevronDownIcon,
  RefreshCwIcon,
  SearchIcon,
  XIcon,
} from "lucide-react";
import { Link } from "@/components/navigation/link";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import {
  InputGroup,
  InputGroupAddon,
  InputGroupButton,
  InputGroupInput,
} from "@/components/ui/input-group";
import { cn } from "@/lib/utils";
import type { Project } from "./model";

export type ProjectSortKey =
  | "updated-desc"
  | "updated-asc"
  | "created-desc"
  | "created-asc"
  | "name-asc"
  | "name-desc"
  | "target-asc";

const SORT_LABELS: Record<ProjectSortKey, string> = {
  "updated-desc": "Recently updated",
  "updated-asc": "Least recently updated",
  "created-desc": "Newest",
  "created-asc": "Oldest",
  "name-asc": "Alphabetical (A–Z)",
  "name-desc": "Reverse alphabetical (Z–A)",
  "target-asc": "Target date",
};

export function sortProjects<
  T extends Project & { properties?: { target: string | null } },
>(items: readonly T[], sort: ProjectSortKey): T[] {
  const list = [...items];
  list.sort((a, b) => {
    switch (sort) {
      case "updated-desc":
        return b.updated_at - a.updated_at;
      case "updated-asc":
        return a.updated_at - b.updated_at;
      case "created-desc":
        return b.created_at - a.created_at;
      case "created-asc":
        return a.created_at - b.created_at;
      case "name-asc":
        return a.definition.name.localeCompare(b.definition.name);
      case "name-desc":
        return b.definition.name.localeCompare(a.definition.name);
      case "target-asc": {
        const at = a.properties?.target ?? "";
        const bt = b.properties?.target ?? "";
        if (at && bt && at !== bt) return at.localeCompare(bt);
        if (at !== bt) return at ? -1 : 1;
        return b.updated_at - a.updated_at;
      }
    }
  });
  return list;
}

export function ProjectSearchBar({
  value,
  onChange,
  ariaLabel,
  placeholder = "Search by name…",
  maxLength = 100,
}: {
  value: string;
  onChange: (value: string) => void;
  ariaLabel: string;
  placeholder?: string;
  maxLength?: number;
}) {
  return (
    <InputGroup className="project-search-bar">
      <InputGroupAddon>
        <SearchIcon aria-hidden="true" />
      </InputGroupAddon>
      <InputGroupInput
        type="search"
        aria-label={ariaLabel}
        placeholder={placeholder}
        maxLength={maxLength}
        value={value}
        onChange={(event) => onChange(event.target.value)}
      />
      {value && (
        <InputGroupAddon align="inline-end">
          <InputGroupButton
            size="icon-xs"
            aria-label="Clear search input"
            onClick={() => onChange("")}
          >
            <XIcon aria-hidden="true" />
          </InputGroupButton>
        </InputGroupAddon>
      )}
    </InputGroup>
  );
}

export function ProjectListPanel({
  archived,
  openHref,
  closedHref,
  openCount,
  closedCount,
  onStateChange,
  sort,
  onSortChange,
  includeTargetDate = false,
  onRefresh,
  children,
}: {
  archived: boolean;
  openHref: string;
  closedHref: string;
  openCount?: string;
  closedCount?: string;
  onStateChange?: () => void;
  sort: ProjectSortKey;
  onSortChange: (sort: ProjectSortKey) => void;
  includeTargetDate?: boolean;
  onRefresh?: () => void;
  children: ReactNode;
}) {
  const sortKeys: ProjectSortKey[] = [
    "updated-desc",
    "updated-asc",
    "created-desc",
    "created-asc",
    "name-asc",
    "name-desc",
    ...(includeTargetDate ? (["target-asc"] as const) : []),
  ];
  return (
    <div className="panel project-list-panel">
      <div className="project-list-toolbar">
        <nav aria-label="Project state" className="project-list-state-nav">
          <Link
            href={openHref}
            aria-current={!archived ? "page" : undefined}
            className={cn("project-list-state-link", !archived && "active")}
            onClick={onStateChange}
          >
            <span>Open</span>
            {openCount !== undefined && (
              <span className="discussion-state-count">{openCount}</span>
            )}
          </Link>
          <Link
            href={closedHref}
            aria-current={archived ? "page" : undefined}
            className={cn("project-list-state-link", archived && "active")}
            onClick={onStateChange}
          >
            <span>Closed</span>
            {closedCount !== undefined && (
              <span className="discussion-state-count">{closedCount}</span>
            )}
          </Link>
        </nav>
        <div className="flex items-center gap-1">
          <DropdownMenu modal={false}>
            <DropdownMenuTrigger asChild>
              <Button
                type="button"
                variant="ghost"
                size="sm"
                aria-label="Sort projects"
                title={`Sort projects · ${SORT_LABELS[sort]}`}
              >
                <span>Sort</span>
                <ChevronDownIcon data-icon="inline-end" aria-hidden="true" />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end" className="w-52">
              <DropdownMenuLabel>Sort by</DropdownMenuLabel>
              <DropdownMenuRadioGroup
                value={sort}
                onValueChange={(value) => onSortChange(value as ProjectSortKey)}
              >
                {sortKeys.map((key) => (
                  <DropdownMenuRadioItem key={key} value={key}>
                    {SORT_LABELS[key]}
                  </DropdownMenuRadioItem>
                ))}
              </DropdownMenuRadioGroup>
            </DropdownMenuContent>
          </DropdownMenu>
          {onRefresh && (
            <Button
              type="button"
              size="icon-sm"
              variant="ghost"
              aria-label="Refresh projects"
              onClick={onRefresh}
            >
              <RefreshCwIcon aria-hidden="true" />
            </Button>
          )}
        </div>
      </div>
      {children}
    </div>
  );
}
