import type { IssueType, RepositoryAssignee } from "@/lib/contracts";
import { type Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
export type Subject = { kind: "issue" | "pull"; number: number };
export type ProjectRepository = Pick<
  Repository,
  "id" | "owner" | "name" | "archived"
>;
export type ProjectTarget =
  | { repo: ProjectRepository }
  | { organization: string };
export function projectEndpoint(
  target: ProjectTarget,
  action = "",
  parameters: Record<string, string | undefined> = {},
) {
  const query = new URLSearchParams();
  for (const [key, value] of Object.entries(parameters))
    if (value !== undefined) query.set(key, value);
  const root =
    "repo" in target
      ? `/api/repos/${encodeURIComponent(target.repo.owner)}/${encodeURIComponent(target.repo.name)}`
      : `/api/organizations/${target.organization}`;
  return `${root}/projects${action ? `/${action}` : ""}?${query}`;
}
export interface Work {
  subject: Subject;
  title: string;
  state: "open" | "closed" | "merged";
}
export type Layout = "table" | "board" | "roadmap";
export type GroupBy = "status" | "issue_type" | `field:${string}`;
export type ProjectItemSelection =
  | Row
  | "new"
  | { draft: string }
  | { initialItem: Item; initialIssueType?: string | null };
export interface View {
  id: string;
  name: string;
  layout: Layout;
  query: string;
  status: string | null;
  priority?: number | null;
  hide_closed: boolean;
  show_issue_type?: boolean;
  issue_type_filter?: string | null;
  group_by?: GroupBy;
  column_limits?: Partial<Record<GroupBy, Record<string, number>>>;
}
export interface Field {
  id: string;
  name: string;
  definition:
    | { kind: "text" | "number" | "date" }
    | { kind: "select"; options: string[] };
}
export interface Definition {
  name: string;
  description: string;
  readme: string;
  statuses: string[];
  fields: Field[];
  views: View[];
  is_template: boolean;
}
export interface Project {
  id: string;
  definition: Definition;
  version: number;
  archived: boolean;
  created_at: number;
  updated_at: number;
}
export interface Item {
  id: string;
  subject: Subject | null;
  title: string;
  body: string;
  status: string;
  priority: number;
  start: string | null;
  end: string | null;
  values: Record<string, string>;
}
export interface Row {
  version: number;
  repository?: Pick<Repository, "id" | "owner" | "name"> | null;
  source_repository?: string | null;
  restricted?: boolean;
  blocked?: boolean;
  issue_type?: IssueType | null;
  issue_type_version?: number | null;
  issue_type_group?: string | null;
  item: Item;
  work: Work | null;
  assignees: RepositoryAssignee[];
  parent: Work | null;
  progress: { total: number; closed: number } | null;
  links: Work[];
  more_links: boolean;
}
export interface ItemPage {
  project: Project;
  revision: number;
  items: Row[];
  next: string | null;
  counts: Record<string, number>;
  issue_types?: IssueType[];
  type_cursor?: string | null;
  group_counts?: Record<string, number> | null;
  total: number;
}
export interface Listing {
  items: Project[];
  next: string | null;
  can_manage: boolean;
}
export interface Template {
  id: string;
  description: string;
  definition: Definition;
}
export type BulkField =
  | { field: "status"; value: string }
  | { field: "priority"; value: number }
  | { field: "start" | "end"; value: string | null }
  | { field: "custom"; id: string; value: string | null };
export type BulkEdit = { item: string; version: number; change: BulkField };
export type BulkCommand = {
  kind: "bulk_fields";
  project: string;
  items: BulkEdit[];
};

export type Command =
  | BulkCommand
  | { kind: "sub_issue"; parent: number; title: string; body: string }
  | {
      kind: "reorder_sub_issue";
      parent: number;
      child: number;
      sibling: number;
      position: "before" | "after";
      order_token: string;
    }
  | { kind: "create"; id: string; name: string; template: string }
  | { kind: "copy"; id: string; source: string; version: number; name: string }
  | {
      kind: "edit";
      project: string;
      version: number;
      definition: Definition;
      archived: boolean;
    }
  | {
      kind: "column_limit";
      project: string;
      version: number;
      column: {
        view: string;
        group_by: GroupBy;
        value: string;
        limit: number | null;
      };
    }
  | { kind: "reorder_views"; project: string; version: number; order: string[] }
  | { kind: "item"; project: string; version: number; item: Item }
  | {
      kind: "create_issue";
      project: string;
      version: number;
      item: Item;
      parent: number | null;
      type_id?: string;
    }
  | { kind: "remove"; project: string; version: number; item: string }
  | {
      kind: "parent";
      restore_priority?: number;
      child: number;
      parent: number | null;
      version: number;
    };
export type Outcome =
  | { outcome: "applied"; project: string | null; version: number }
  | { outcome: "issue_already_linked"; project: string; version: number }
  | { outcome: "cancelled" }
  | { outcome: "rejected"; reason: string }
  | {
      outcome: "item_conflict";
      project: string;
      item: string;
      version: number;
    };
export function projectHref(
  repo: Pick<Repository, "owner" | "name">,
  project?: string,
) {
  return repoHref(repo, { view: "projects", project });
}
export function workHref(
  repo: Pick<Repository, "owner" | "name">,
  subject: Subject,
) {
  return repoHref(repo, {
    view: subject.kind === "issue" ? "issues" : "pulls",
    issue: subject.kind === "issue" ? String(subject.number) : undefined,
    pull: subject.kind === "pull" ? String(subject.number) : undefined,
  });
}
export function blankItem(status: string): Item {
  return {
    id: crypto.randomUUID(),
    subject: null,
    title: "",
    body: "",
    status,
    priority: 0,
    start: null,
    end: null,
    values: {},
  };
}
export const priorities = ["No priority", "Urgent", "High", "Medium", "Low"];

export type StatusTone = { dot: string; fg: string };

export function statusTone(
  status: string,
  index: number,
  total: number,
): StatusTone {
  const lower = status.toLowerCase();
  if (/done|shipped|released|launched|fixed|complete/.test(lower))
    return { dot: "var(--done)", fg: "var(--foreground)" };
  if (/blocked|won|critical|bug/.test(lower))
    return {
      dot: "var(--destructive)",
      fg: "var(--destructive-muted-foreground)",
    };
  if (/review|improve|ready to release/.test(lower))
    return { dot: "var(--warning)", fg: "var(--warning-foreground)" };
  if (/progress|building|confirmed|active/.test(lower))
    return { dot: "var(--info)", fg: "var(--info-foreground)" };
  if (/ready|went well|action|planned/.test(lower))
    return { dot: "var(--success)", fg: "var(--success-foreground)" };
  if (total > 1 && index === total - 1)
    return { dot: "var(--done)", fg: "var(--foreground)" };
  return { dot: "var(--muted-foreground)", fg: "var(--foreground)" };
}
