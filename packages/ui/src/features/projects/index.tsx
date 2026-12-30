import { useEffect, useRef, useState, type ReactNode } from "react";
import {
  EllipsisIcon,
  FolderKanbanIcon,
  InfoIcon,
  Link2Icon,
  PlusIcon,
  Settings2Icon,
  RefreshCwIcon,
  ArrowLeftIcon,
  SearchIcon,
} from "lucide-react";
import { ProjectIcon } from "@primer/octicons-react";
import { endpoint, navigate, useRequest, type Repository } from "@/lib/api";
import { Result } from "@/components/request/result";
import { Link } from "@/components/navigation/link";
import { RelativeTime } from "@/components/discussion/time";
import { Button } from "@/components/ui/button";
import { ButtonGroup } from "@/components/ui/button-group";
import { Badge } from "@/components/ui/badge";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Field, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import {
  InputGroup,
  InputGroupAddon,
  InputGroupInput,
} from "@/components/ui/input-group";
import { FieldSelect } from "@/components/ui/field-select";
import {
  Empty,
  EmptyHeader,
  EmptyMedia,
  EmptyTitle,
  EmptyDescription,
} from "@/components/ui/empty";
import { Tabs, TabsContent } from "@/components/ui/tabs";
import { DiscussionMarkdown } from "@/components/discussion/markdown";
import { CreateProject } from "./create";
import { ItemEditor } from "./item";
import { ProjectSettings } from "./settings";
import { ProjectTypeFilter } from "./issue-type";
import {
  ProjectItemPagination,
  ProjectItemSummary,
  ProjectPriorityFilter,
  ProjectStatusFilter,
} from "./project-items";
import {
  applyProjectGroup,
  ProjectGrouping,
  selectedGrouping,
  type AddProjectGroupItem,
} from "./grouping";
import type { IssueType } from "@/lib/contracts";
import { ProjectBoard } from "./board";
import { ProjectTable, ProjectRoadmap } from "./views";
import { CommandError, useProjectCommands } from "./commands";
import { ProjectHistory } from "./history";
import { ProjectViewTabs } from "./view-tabs";
import { ProjectLibrary as OrganizationProjectLibrary } from "./workspace/library";
import { LinkProject } from "./workspace/link-project";
import { DraftRecovery } from "./drafts";
import { checkpointDraft, itemDraft, readDraft } from "./draft-storage";
import {
  ProjectListPanel,
  ProjectSearchBar,
  sortProjects,
  type ProjectSortKey,
} from "./list-panel";
import {
  blankItem,
  projectHref,
  statusTone,
  type Listing,
  type Item,
  type ItemPage,
  type Project,
  type ProjectItemSelection,
  type Row,
} from "./model";
export default function Projects({
  repo,
  url,
  project,
}: {
  repo: Repository;
  url: URL;
  project?: string;
}) {
  const [linking, setLinking] = useState(false);
  const [links, setLinks] = useState(0);
  if (project)
    return <ProjectDetail key={project} repo={repo} url={url} id={project} />;
  const organization = repo.organization_id;
  const linked = Boolean(
    organization && url.searchParams.get("collection") === "linked",
  );
  const templatesOnly = !linked && url.searchParams.get("templates") === "true";
  const closed = url.searchParams.get("archived") === "true";

  const collectionNav = (
    <div className="flex flex-wrap items-center gap-2">
      <nav aria-label="Project collection">
        <ButtonGroup className="discussion-segments">
          <Button asChild variant="ghost" size="sm">
            <Link
              href={projectHref(repo)}
              aria-current={!templatesOnly && !linked ? "page" : undefined}
            >
              All
            </Link>
          </Button>
          <Button asChild variant="ghost" size="sm">
            <Link
              href={`${projectHref(repo)}?templates=true`}
              aria-current={templatesOnly && !linked ? "page" : undefined}
            >
              Templates
            </Link>
          </Button>
          {organization && (
            <Button asChild variant="ghost" size="sm">
              <Link
                href={`${projectHref(repo)}?collection=linked`}
                aria-current={linked ? "page" : undefined}
              >
                Linked
              </Link>
            </Button>
          )}
        </ButtonGroup>
      </nav>
      {organization && !repo.archived && !closed && (
        <Button
          type="button"
          variant="outline"
          size="sm"
          onClick={() => setLinking(true)}
        >
          <Link2Icon data-icon="inline-start" aria-hidden="true" />
          Link a project
        </Button>
      )}
    </div>
  );

  return (
    <section className="projects-page">
      {linked && organization ? (
        <>
          <header className="project-library-header">
            <h1>Projects</h1>
            {collectionNav}
          </header>
          <OrganizationProjectLibrary
            // Starts over after a link. The old search could hide the new project.
            key={links}
            organization={organization}
            url={url}
            scope={{ target: { repository: repo.id }, canLink: true }}
            embedded
          />
        </>
      ) : (
        <ProjectLibrary
          repo={repo}
          url={url}
          templatesOnly={templatesOnly}
          collectionNav={collectionNav}
        />
      )}
      {organization && linking && (
        <LinkProject
          organization={organization}
          target={{ repository: repo.id }}
          onClose={() => setLinking(false)}
          onLinked={() => {
            setLinking(false);
            setLinks((count) => count + 1);
            navigate(`${projectHref(repo)}?collection=linked`);
          }}
        />
      )}
    </section>
  );
}
function projectListHref(
  repo: Repository,
  options: { archived?: boolean; templatesOnly?: boolean },
) {
  const params = new URLSearchParams();
  if (options.templatesOnly) params.set("templates", "true");
  if (options.archived) params.set("archived", "true");
  const query = params.toString();
  return `${projectHref(repo)}${query ? `?${query}` : ""}`;
}
function ProjectLibrary({
  repo,
  url,
  templatesOnly,
  collectionNav,
}: {
  repo: Repository;
  url: URL;
  templatesOnly: boolean;
  collectionNav: ReactNode;
}) {
  const [after, setAfter] = useState<string>();
  const [search, setSearch] = useState("");
  const [sort, setSort] = useState<ProjectSortKey>("updated-desc");
  const [createOpen, setCreateOpen] = useState(false);
  const [settingsTarget, setSettingsTarget] = useState<Project>();
  const [copySource, setCopySource] = useState<Project>();
  const [copyName, setCopyName] = useState("");
  const archived = url.searchParams.get("archived") === "true";
  const countKey = templatesOnly ? "templates" : "all";
  const [cachedCounts, setCachedCounts] = useState<{
    key: string;
    open?: string;
    closed?: string;
  }>({ key: countKey });
  const resource = useRequest<Listing>(
    endpoint(repo, "projects", {
      archived: String(archived),
      templates: templatesOnly ? "true" : undefined,
      after,
    }),
  );
  const commands = useProjectCommands();
  const seen = useRef(commands.generation);
  useEffect(() => {
    if (seen.current !== commands.generation) {
      seen.current = commands.generation;
      setAfter(undefined);
      resource.retry();
    }
  }, [commands.generation, resource.retry]);
  useEffect(() => {
    if (!resource.data || after) return;
    const badge = `${resource.data.items.length}${resource.data.next ? "+" : ""}`;
    setCachedCounts((current) => {
      const base = current.key === countKey ? current : { key: countKey };
      return {
        ...base,
        [archived ? "closed" : "open"]: badge,
      };
    });
  }, [resource.data, archived, after, countKey]);

  const trimmed = search.trim().toLowerCase();
  const visibleItems = resource.data
    ? sortProjects(
        trimmed
          ? resource.data.items.filter((p) =>
              `${p.definition.name} ${p.definition.description}`
                .toLowerCase()
                .includes(trimmed),
            )
          : resource.data.items,
        sort,
      )
    : [];
  const activeCounts = cachedCounts.key === countKey ? cachedCounts : undefined;
  const visibilityLabel = repo.visibility === "public" ? "Public" : "Private";

  async function toggleArchived(project: Project) {
    if (commands.locked) return;
    await commands.submit(repo, {
      kind: "edit",
      project: project.id,
      version: project.version,
      definition: project.definition,
      archived: !project.archived,
    });
  }

  return (
    <>
      <header className="project-library-header">
        <h1>Projects</h1>
        <div className="flex flex-wrap items-center gap-2">
          {collectionNav}
          {!repo.archived && resource.data?.can_manage && (
            <CreateProject
              repo={repo}
              open={createOpen}
              onOpenChange={setCreateOpen}
              showDraftRecovery={false}
            />
          )}
        </div>
      </header>
      {!repo.archived && (
        <DraftRecovery
          scope={{ target: { repo }, project: null }}
          disabled={!resource.data?.can_manage}
          onResume={() => setCreateOpen(true)}
        />
      )}
      {!createOpen && !settingsTarget && !copySource && <CommandError />}
      <div className="project-library-search">
        <ProjectSearchBar
          ariaLabel="Search projects by name"
          placeholder="Search by name…"
          value={search}
          onChange={setSearch}
        />
      </div>
      <ProjectListPanel
        archived={archived}
        openHref={projectListHref(repo, { templatesOnly, archived: false })}
        closedHref={projectListHref(repo, { templatesOnly, archived: true })}
        openCount={activeCounts?.open}
        closedCount={activeCounts?.closed}
        onStateChange={() => setAfter(undefined)}
        sort={sort}
        onSortChange={setSort}
        onRefresh={resource.retry}
      >
        <Result state={resource} timingLabel="Projects">
          {(data) =>
            visibleItems.length ? (
              <>
                <div className="project-list-rows">
                  {visibleItems.map((p) => (
                    <article key={p.id} className="project-list-row">
                      <div className="project-list-main">
                        <div className="project-list-title-row">
                          <ProjectIcon
                            size={16}
                            className="project-list-icon"
                            aria-hidden="true"
                          />
                          <h2 className="project-list-heading">
                            <Link
                              href={projectHref(repo, p.id)}
                              className="project-list-title"
                            >
                              {p.definition.name}
                            </Link>
                          </h2>
                          <Badge variant="outline">{visibilityLabel}</Badge>
                          {p.definition.is_template && (
                            <Badge variant="secondary">Template</Badge>
                          )}
                          {p.archived && (
                            <Badge variant="outline">Closed</Badge>
                          )}
                        </div>
                        <div className="project-list-meta">
                          {p.definition.description && (
                            <span className="project-list-description">
                              {p.definition.description}
                            </span>
                          )}
                          <span>
                            Updated <RelativeTime value={p.updated_at} />
                          </span>
                          <span>
                            {p.definition.views.length}{" "}
                            {p.definition.views.length === 1 ? "view" : "views"}
                          </span>
                        </div>
                      </div>
                      <div className="project-list-right">
                        <DropdownMenu modal={false}>
                          <DropdownMenuTrigger asChild>
                            <Button
                              type="button"
                              variant="ghost"
                              size="icon-sm"
                              aria-label={`Project actions for ${p.definition.name}`}
                            >
                              <EllipsisIcon aria-hidden="true" />
                            </Button>
                          </DropdownMenuTrigger>
                          <DropdownMenuContent align="end" className="w-44">
                            <DropdownMenuItem
                              onSelect={() => navigate(projectHref(repo, p.id))}
                            >
                              Open project
                            </DropdownMenuItem>
                            {data.can_manage && !repo.archived && (
                              <>
                                <DropdownMenuItem
                                  disabled={commands.locked}
                                  onSelect={() => setSettingsTarget(p)}
                                >
                                  Settings
                                </DropdownMenuItem>
                                <DropdownMenuItem
                                  disabled={commands.locked}
                                  onSelect={() => {
                                    setCopySource(p);
                                    setCopyName(`Copy of ${p.definition.name}`);
                                  }}
                                >
                                  Make a copy
                                </DropdownMenuItem>
                                <DropdownMenuSeparator />
                                <DropdownMenuItem
                                  disabled={commands.locked}
                                  onSelect={() => void toggleArchived(p)}
                                >
                                  {p.archived
                                    ? "Reopen project"
                                    : "Close project"}
                                </DropdownMenuItem>
                              </>
                            )}
                          </DropdownMenuContent>
                        </DropdownMenu>
                      </div>
                    </article>
                  ))}
                </div>
                {(after || data.next) && (
                  <div className="project-list-pagination">
                    {after && (
                      <Button
                        variant="outline"
                        size="sm"
                        onClick={() => setAfter(undefined)}
                      >
                        First page
                      </Button>
                    )}
                    {data.next && (
                      <Button
                        variant="outline"
                        size="sm"
                        onClick={() => setAfter(data.next!)}
                      >
                        More projects
                      </Button>
                    )}
                  </div>
                )}
              </>
            ) : (
              <Empty className="py-12">
                <EmptyHeader>
                  <EmptyMedia variant="icon">
                    <FolderKanbanIcon />
                  </EmptyMedia>
                  <EmptyTitle>
                    {trimmed
                      ? "No matching projects"
                      : archived
                        ? "No closed projects"
                        : templatesOnly
                          ? "No project templates"
                          : "Make space for your next project"}
                  </EmptyTitle>
                  <EmptyDescription>
                    {trimmed
                      ? "Try a different project name or clear the search filter."
                      : archived
                        ? "Closed projects remain available here."
                        : templatesOnly
                          ? "Mark a project as a template in its settings to reuse its workflow and views."
                          : "Start with a template, bring in issues and PRs, and find a workflow that fits your team."}
                  </EmptyDescription>
                </EmptyHeader>
                {trimmed && (
                  <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    onClick={() => setSearch("")}
                  >
                    Clear search
                  </Button>
                )}
              </Empty>
            )
          }
        </Result>
      </ProjectListPanel>
      {settingsTarget && (
        <ProjectSettings
          target={{ repo }}
          project={settingsTarget}
          issueTypes={!!repo.organization_id}
          typeChoices={[]}
          onClose={() => setSettingsTarget(undefined)}
        />
      )}
      {copySource && (
        <Dialog
          open
          onOpenChange={(open) => {
            if (!open && !commands.locked) setCopySource(undefined);
          }}
        >
          <DialogContent>
            <DialogHeader>
              <DialogTitle>Make a copy</DialogTitle>
              <DialogDescription>
                Create a new project using {copySource.definition.name} as a
                template.
              </DialogDescription>
            </DialogHeader>
            <form
              className="grid gap-4"
              onSubmit={async (event) => {
                event.preventDefault();
                if (!copyName.trim() || commands.locked) return;
                const result = await commands.submit(repo, {
                  kind: "copy",
                  id: crypto.randomUUID(),
                  source: copySource.id,
                  version: copySource.version,
                  name: copyName.trim(),
                });
                if (result?.outcome === "applied" && result.project) {
                  setCopySource(undefined);
                  navigate(projectHref(repo, result.project));
                }
              }}
            >
              <FieldGroup>
                <Field>
                  <FieldLabel htmlFor="copy-project-name">
                    Project name
                  </FieldLabel>
                  <Input
                    id="copy-project-name"
                    required
                    maxLength={100}
                    value={copyName}
                    onChange={(event) => setCopyName(event.target.value)}
                    disabled={commands.locked}
                  />
                </Field>
              </FieldGroup>
              <CommandError />
              <DialogFooter>
                <Button
                  type="button"
                  variant="outline"
                  disabled={commands.locked}
                  onClick={() => setCopySource(undefined)}
                >
                  Cancel
                </Button>
                <Button
                  type="submit"
                  disabled={!copyName.trim() || commands.locked}
                >
                  {commands.locked ? "Creating…" : "Copy project"}
                </Button>
              </DialogFooter>
            </form>
          </DialogContent>
        </Dialog>
      )}
    </>
  );
}
function ProjectDetail({
  repo,
  url,
  id,
}: {
  repo: Repository;
  url: URL;
  id: string;
}) {
  const resource = useRequest<{
    project: Project;
    can_manage: boolean;
    issue_types?: IssueType[];
  }>(endpoint(repo, `projects/${id}`));
  return (
    <Result state={resource} timingLabel="Project settings">
      {(data) => (
        <ProjectWorkspace
          repo={repo}
          url={url}
          initial={data.project}
          canManage={data.can_manage}
          typeChoices={data.issue_types ?? []}
        />
      )}
    </Result>
  );
}
function ProjectWorkspace({
  repo,
  url,
  initial,
  canManage,
  typeChoices,
}: {
  repo: Repository;
  url: URL;
  initial: Project;
  canManage: boolean;
  typeChoices: IssueType[];
}) {
  const [project, setProject] = useState(initial);
  const [editing, setEditing] = useState<ProjectItemSelection>();
  const [settings, setSettings] = useState(false);
  const [detailsOpen, setDetailsOpen] = useState(false);
  const selected =
    project.definition.views.find((v) => v.id === url.searchParams.get("pv")) ??
    project.definition.views[0];
  const query = url.searchParams.get("q") ?? selected.query;
  const status = url.searchParams.get("status") ?? selected.status ?? "";
  const priority =
    url.searchParams.get("priority") ?? selected.priority?.toString() ?? "";
  const groupBy = selectedGrouping(
    selected.layout,
    project.definition.fields,
    !!repo.organization_id,
    url.searchParams.get("group_by") ?? selected.group_by,
  );
  const issueType = repo.organization_id
    ? (url.searchParams.get("issue_type") ?? selected.issue_type_filter ?? "")
    : "";
  const hidden = url.searchParams.has("hide_closed")
    ? url.searchParams.get("hide_closed") === "true"
    : selected.hide_closed;
  const [search, setSearch] = useState(query);
  useEffect(() => setSearch(query), [query]);
  const after = url.searchParams.get("after") ?? undefined;
  const resource = useRequest<{ page: ItemPage; can_manage: boolean }>(
    endpoint(repo, `projects/${project.id}/items`, {
      q: query,
      status: status || undefined,
      priority: priority || undefined,
      hide_closed: String(hidden),
      issue_type: issueType || undefined,
      group_by: groupBy,
      after,
      type_cursor: after
        ? (url.searchParams.get("type_cursor") ?? undefined)
        : undefined,
      revision: after
        ? (url.searchParams.get("revision") ?? undefined)
        : undefined,
    }),
  );
  const commands = useProjectCommands();
  const seen = useRef(commands.generation);
  function filters(values: Record<string, string | undefined>) {
    const next = new URL(url);
    for (const [key, value] of Object.entries(values)) {
      if (value === undefined) next.searchParams.delete(key);
      else next.searchParams.set(key, value);
    }
    next.searchParams.delete("after");
    next.searchParams.delete("revision");
    next.searchParams.delete("type_cursor");
    navigate(next.pathname + next.search);
  }
  const filtered = !!(query || status || priority || hidden || issueType);
  function resetFilters() {
    setSearch("");
    filters({
      q: "",
      status: "",
      priority: "",
      hide_closed: "false",
      issue_type: "",
    });
  }
  useEffect(() => {
    if (seen.current !== commands.generation) {
      seen.current = commands.generation;
      if (after) filters({});
      else resource.retry();
    }
  }, [commands.generation, resource.retry]);
  useEffect(() => {
    if (resource.data) setProject(resource.data.page.project);
  }, [resource.data]);
  function resetViewOverrides() {
    setSearch(selected.query);
    filters({
      q: undefined,
      status: undefined,
      priority: undefined,
      hide_closed: undefined,
      issue_type: undefined,
      group_by: undefined,
    });
  }
  const savedGroupBy = selectedGrouping(
    selected.layout,
    project.definition.fields,
    !!repo.organization_id,
    selected.group_by,
  );
  const activeView =
    url.searchParams.get("pv") === "history" ? "history" : selected.id;
  const viewDirty =
    activeView !== "history" &&
    (query !== selected.query ||
      status !== (selected.status ?? "") ||
      priority !== (selected.priority?.toString() ?? "") ||
      hidden !== selected.hide_closed ||
      (repo.organization_id
        ? issueType !== (selected.issue_type_filter ?? "")
        : false) ||
      groupBy !== savedGroupBy);
  async function saveViewChanges() {
    if (!editable) return;
    const result = await commands.submit(repo, {
      kind: "edit",
      project: project.id,
      version: project.version,
      archived: project.archived,
      definition: {
        ...project.definition,
        views: project.definition.views.map((view) =>
          view.id === selected.id
            ? {
                ...view,
                query,
                status: status || null,
                priority: priority ? Number(priority) : null,
                hide_closed: hidden,
                ...(repo.organization_id
                  ? { issue_type_filter: issueType || null }
                  : {}),
                group_by: groupBy,
              }
            : view,
        ),
      },
    });
    if (result?.outcome === "applied") {
      filters({
        pv: selected.id,
        q: undefined,
        status: undefined,
        priority: undefined,
        hide_closed: undefined,
        issue_type: undefined,
        group_by: undefined,
      });
    }
  }
  const manager = resource.data?.can_manage ?? canManage;
  const bulkTarget =
    manager && !repo.archived && !project.archived ? { repo } : undefined;
  const editable =
    manager && !repo.archived && !project.archived && !commands.locked;
  const onIssueTypeChange =
    repo.archived || project.archived
      ? undefined
      : () => (after ? filters({}) : resource.retry());
  async function changeItem(row: Row, edit: (item: Item) => Item) {
    if (!commands.account) return;
    const scope = { target: { repo }, project: project.id, item: row.item.id };
    const previous = readDraft(commands.account, scope, "item");
    if (previous?.kind === "item") {
      checkpointDraft(commands.account, scope, {
        ...previous,
        item: edit(previous.item),
      });
      setEditing(row);
      return;
    }
    const item = edit(row.item);
    const checkpoint = checkpointDraft(commands.account, scope, {
      ...itemDraft(project, row, repo.id),
      item,
    });
    await commands.submit(
      repo,
      {
        kind: "item",
        project: project.id,
        version: row.version,
        item,
      },
      checkpoint,
    );
  }
  const addGroupItem: AddProjectGroupItem = (group, key) => {
    const draft = blankItem(status || project.definition.statuses[0]);
    setEditing({ initialItem: applyProjectGroup(draft, group, key) });
  };
  const addGroupIssue = (typeId: string | null) =>
    setEditing({
      initialItem: blankItem(status || project.definition.statuses[0]),
      initialIssueType: typeId,
    });
  const createInGroup = editable && groupBy !== undefined;
  const showEmptyView = selected.layout === "board" || createInGroup;
  const newItem =
    typeof editing === "object" && "initialItem" in editing
      ? editing
      : undefined;
  const initialItem = newItem?.initialItem;
  const editingRow =
    typeof editing === "object" && "item" in editing ? editing : undefined;
  const draftItem =
    typeof editing === "object" && "draft" in editing
      ? editing.draft
      : undefined;
  const visibilityLabel = repo.visibility === "public" ? "Public" : "Private";
  const progressPage = resource.data?.page;
  const finalStatus = project.definition.statuses.at(-1);
  return (
    <section className="projects-page project-workspace">
      <Link href={projectHref(repo)} className="project-back">
        <ArrowLeftIcon aria-hidden="true" />
        Projects
      </Link>
      <header className="project-workspace-header">
        <div className="project-workspace-title">
          <div className="project-workspace-title-row">
            <h1>
              <ProjectIcon size={20} aria-hidden="true" />
              <span>{project.definition.name}</span>
            </h1>
            <Badge variant="outline">{visibilityLabel}</Badge>
            {project.definition.is_template && (
              <Badge variant="secondary">Template</Badge>
            )}
            {project.archived && <Badge variant="outline">Closed</Badge>}
          </div>
          {project.definition.description && (
            <p>{project.definition.description}</p>
          )}
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <Button
            type="button"
            variant={detailsOpen ? "secondary" : "outline"}
            size="sm"
            aria-label="Project details"
            aria-expanded={detailsOpen}
            onClick={() => setDetailsOpen((open) => !open)}
          >
            <InfoIcon data-icon="inline-start" aria-hidden="true" />
            Project details
          </Button>
          {manager && !repo.archived && (
            <Button
              variant="outline"
              size="sm"
              onClick={() => setSettings(true)}
              disabled={commands.locked}
            >
              <Settings2Icon data-icon="inline-start" />
              Settings
            </Button>
          )}
          {editable && (
            <Button size="sm" onClick={() => setEditing("new")}>
              <PlusIcon data-icon="inline-start" />
              Add item
            </Button>
          )}
        </div>
      </header>
      <DraftRecovery
        scope={{ target: { repo }, project: project.id }}
        disabled={!manager || repo.archived || project.archived}
        onResume={({ kind, item }) => {
          if (kind === "settings") setSettings(true);
          if (kind === "item") setEditing({ draft: item });
        }}
      />
      <div
        className={
          detailsOpen
            ? "project-workspace-shell has-details"
            : "project-workspace-shell"
        }
      >
        <div className="project-workspace-main">
          <Tabs
            value={activeView}
            onValueChange={(pv) =>
              filters({
                pv,
                q: undefined,
                status: undefined,
                priority: undefined,
                hide_closed: undefined,
                issue_type: undefined,
                group_by: undefined,
              })
            }
          >
            <ProjectViewTabs
              project={project}
              active={activeView}
              target={bulkTarget}
              editable={editable}
              issueTypes={!!repo.organization_id}
              onSelectView={(pv) =>
                filters({
                  pv,
                  q: undefined,
                  status: undefined,
                  priority: undefined,
                  hide_closed: undefined,
                  issue_type: undefined,
                  group_by: undefined,
                })
              }
              preserveSelection={() => {
                if (
                  activeView !== "history" &&
                  url.searchParams.get("pv") !== activeView
                )
                  filters({ pv: activeView });
              }}
            />
            <TabsContent value="history">
              <ProjectHistory
                target={{ repo }}
                project={project.id}
                definition={project.definition}
              />
            </TabsContent>
            <TabsContent value={selected.id}>
              <form
                aria-label="Project item filters"
                className="project-filter-bar"
                onSubmit={(e) => {
                  e.preventDefault();
                  filters({ q: search });
                }}
              >
                <InputGroup>
                  <InputGroupAddon>
                    <SearchIcon />
                  </InputGroupAddon>
                  <InputGroupInput
                    aria-label="Filter project items"
                    value={search}
                    maxLength={256}
                    placeholder="Filter by keyword or title…"
                    onChange={(e) => setSearch(e.target.value)}
                  />
                </InputGroup>
                <ProjectStatusFilter
                  statuses={project.definition.statuses}
                  value={status}
                  onChange={(value) => filters({ status: value })}
                />
                <FieldSelect
                  label="Filter work state"
                  value={String(hidden)}
                  onValueChange={(value) => filters({ hide_closed: value })}
                  options={{ false: "All work", true: "Open work" }}
                />
                <ProjectPriorityFilter
                  value={priority}
                  onChange={(value) => filters({ priority: value })}
                />
                {repo.organization_id && (
                  <ProjectTypeFilter
                    types={typeChoices}
                    value={issueType}
                    onChange={(value) => filters({ issue_type: value })}
                  />
                )}
                <ProjectGrouping
                  layout={selected.layout}
                  fields={project.definition.fields}
                  issueTypes={!!repo.organization_id}
                  groupBy={groupBy}
                  onChange={(value) => filters({ group_by: value })}
                />
                <Button variant="outline" size="sm" type="submit">
                  Apply
                </Button>
                {(filtered || search) && (
                  <Button
                    variant="ghost"
                    size="sm"
                    type="button"
                    onClick={resetFilters}
                  >
                    Reset filters
                  </Button>
                )}
                {viewDirty && editable && (
                  <>
                    <Button
                      variant="secondary"
                      size="sm"
                      type="button"
                      disabled={commands.locked}
                      onClick={() => void saveViewChanges()}
                    >
                      Save changes
                    </Button>
                    <Button
                      variant="ghost"
                      size="sm"
                      type="button"
                      disabled={commands.locked}
                      onClick={resetViewOverrides}
                    >
                      Discard
                    </Button>
                  </>
                )}
                <Button
                  variant="ghost"
                  size="icon-sm"
                  type="button"
                  aria-label="Refresh project"
                  onClick={() => {
                    if (after) filters({});
                    else resource.retry();
                  }}
                >
                  <RefreshCwIcon />
                </Button>
              </form>
              <Result state={resource} timingLabel="Project items">
                {({ page, can_manage }) => (
                  <>
                    <ProjectItemSummary
                      page={page}
                      showNoMatches={filtered && showEmptyView}
                    />
                    {page.items.length || showEmptyView ? (
                      selected.layout === "board" ? (
                        <ProjectBoard
                          repo={repo}
                          page={page}
                          viewId={selected.id}
                          editable={editable && can_manage}
                          bulkTarget={bulkTarget}
                          onEdit={setEditing}
                          onAddGroupItem={addGroupItem}
                          onAddGroupIssue={addGroupIssue}
                          groupBy={groupBy}
                          onChangeItem={changeItem}
                          showIssueType={selected.show_issue_type}
                          onIssueTypeChange={onIssueTypeChange}
                        />
                      ) : selected.layout === "roadmap" ? (
                        <ProjectRoadmap
                          repo={repo}
                          groupBy={groupBy}
                          page={page}
                          editable={editable && can_manage}
                          onEdit={setEditing}
                          onAddGroupItem={addGroupItem}
                          onAddGroupIssue={addGroupIssue}
                          showIssueType={selected.show_issue_type}
                          onIssueTypeChange={onIssueTypeChange}
                        />
                      ) : (
                        <ProjectTable
                          repo={repo}
                          page={page}
                          editable={editable && can_manage}
                          bulkTarget={bulkTarget}
                          onEdit={setEditing}
                          onAddItem={
                            editable ? () => setEditing("new") : undefined
                          }
                          onAddGroupItem={addGroupItem}
                          onAddGroupIssue={addGroupIssue}
                          groupBy={groupBy}
                          onChangeItem={changeItem}
                          showIssueType={selected.show_issue_type}
                          onIssueTypeChange={onIssueTypeChange}
                        />
                      )
                    ) : (
                      <Empty>
                        <EmptyHeader>
                          <EmptyMedia variant="icon">
                            <FolderKanbanIcon />
                          </EmptyMedia>
                          <EmptyTitle>
                            {page.total
                              ? "No items on this page"
                              : filtered
                                ? "No work matches this view"
                                : "Your project starts here"}
                          </EmptyTitle>
                          <EmptyDescription>
                            {page.total
                              ? "Return to the first page to see matching work."
                              : filtered
                                ? "Change the filters to see more work."
                                : "Add an issue or pull request, create an issue, or capture a draft note."}
                          </EmptyDescription>
                        </EmptyHeader>
                        {editable && !filtered && !page.total && (
                          <Button
                            variant="outline"
                            onClick={() => setEditing("new")}
                          >
                            <PlusIcon data-icon="inline-start" />
                            Add your first item
                          </Button>
                        )}
                      </Empty>
                    )}
                  </>
                )}
              </Result>
              {!resource.loading && (
                <ProjectItemPagination
                  url={url}
                  page={resource.data?.page}
                  revisionKey="revision"
                />
              )}
            </TabsContent>
            {project.definition.views
              .filter((view) => view.id !== selected.id)
              .map((view) => (
                <TabsContent key={view.id} value={view.id} />
              ))}
          </Tabs>
        </div>
        {detailsOpen && (
          <aside
            className="project-details-pane panel"
            aria-label="Project overview and insights"
          >
            <header className="project-details-header">
              <h2>About this project</h2>
              {manager && !repo.archived && (
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  onClick={() => setSettings(true)}
                >
                  Edit
                </Button>
              )}
            </header>
            {project.definition.readme ? (
              <div className="project-details-readme">
                <DiscussionMarkdown>
                  {project.definition.readme}
                </DiscussionMarkdown>
              </div>
            ) : (
              <p className="text-sm text-muted-foreground">
                Add a README and description in project settings to share
                context with your team.
              </p>
            )}
            {progressPage && finalStatus && (
              <section
                className="workspace-project-progress"
                aria-label="Workflow progress"
              >
                <h3>Workflow progress</h3>
                <div
                  className="workspace-progress-track"
                  role="img"
                  aria-label={project.definition.statuses
                    .map((s) => `${s}: ${progressPage.counts[s] ?? 0}`)
                    .join(", ")}
                >
                  <span
                    className="workspace-progress-final"
                    style={{
                      width: `${progressPage.total ? ((progressPage.counts[finalStatus] ?? 0) / progressPage.total) * 100 : 0}%`,
                    }}
                  />
                </div>
                <p className="text-xs text-muted-foreground">
                  {progressPage.counts[finalStatus] ?? 0} of{" "}
                  {progressPage.total} items in {finalStatus}
                </p>
                <dl>
                  {project.definition.statuses.map((s, index) => {
                    const tone = statusTone(
                      s,
                      index,
                      project.definition.statuses.length,
                    );
                    return (
                      <div key={s}>
                        <dt className="flex items-center gap-2">
                          <span
                            className="size-2 shrink-0 rounded-full"
                            style={{ backgroundColor: tone.dot }}
                            aria-hidden="true"
                          />
                          <span>{s}</span>
                        </dt>
                        <dd>{progressPage.counts[s] ?? 0}</dd>
                      </div>
                    );
                  })}
                </dl>
              </section>
            )}
          </aside>
        )}
      </div>
      {editing && (
        <ItemEditor
          key={draftItem ?? editingRow?.item.id ?? initialItem?.id ?? "new"}
          repo={repo}
          project={project}
          row={editingRow}
          draftItem={draftItem}
          initialItem={initialItem}
          initialIssueType={newItem?.initialIssueType}
          typeChoices={resource.data?.page.issue_types ?? typeChoices}
          onClose={() => setEditing(undefined)}
        />
      )}
      {settings && (
        <ProjectSettings
          target={{ repo }}
          project={project}
          issueTypes={!!repo.organization_id}
          typeChoices={typeChoices}
          onClose={() => setSettings(false)}
        />
      )}
    </section>
  );
}
