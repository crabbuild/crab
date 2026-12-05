import { useEffect, useRef, useState } from "react";
import {
  EllipsisIcon,
  FolderKanbanIcon,
  Link2Icon,
  PlusIcon,
} from "lucide-react";
import { ProjectIcon } from "@primer/octicons-react";
import { navigate, useRequest } from "@/lib/api";
import { Link } from "@/components/navigation/link";
import { RelativeTime } from "@/components/discussion/time";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import { Badge } from "@/components/ui/badge";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import {
  Empty,
  EmptyHeader,
  EmptyMedia,
  EmptyTitle,
  EmptyDescription,
} from "@/components/ui/empty";
import { useProjectCommands } from "../commands";
import { projectEndpoint } from "../model";
import {
  ProjectListPanel,
  ProjectSearchBar,
  sortProjects,
  type ProjectSortKey,
} from "../list-panel";
import { NewProject } from "./forms";
import { DraftRecovery } from "../drafts";
import { LinkProject } from "./link-project";
import {
  statuses,
  health,
  workspaceHref,
  type ProjectAssociation,
  type WorkspaceListing,
} from "./model";

export function ProjectLibrary({
  organization,
  url,
  scope,
  embedded = false,
}: {
  organization: string;
  url: URL;
  scope?: { target: ProjectAssociation; canLink: boolean };
  embedded?: boolean;
}) {
  const [creating, setCreating] = useState(false);
  const [linking, setLinking] = useState(false);
  const [after, setAfter] = useState<string>();
  const [revision, setRevision] = useState<string>();
  const [search, setSearch] = useState("");
  const [query, setQuery] = useState("");
  const [sort, setSort] = useState<ProjectSortKey>("updated-desc");
  const archived = url.searchParams.get("archived") === "true";
  const countKey = `${query}:${scope ? ("team" in scope.target ? `t:${scope.target.team}` : `r:${scope.target.repository}`) : "org"}`;
  const [cachedCounts, setCachedCounts] = useState<{
    key: string;
    open?: string;
    closed?: string;
  }>({ key: countKey });
  const resource = useRequest<WorkspaceListing>(
    projectEndpoint({ organization }, "", {
      archived: String(archived),
      search: query,
      after,
      revision,
      ...scope?.target,
    }),
  );
  const commands = useProjectCommands();
  const generation = useRef(commands.generation);
  useEffect(() => {
    const timer = setTimeout(() => {
      setQuery(search);
      setAfter(undefined);
      setRevision(undefined);
    }, 180);
    return () => clearTimeout(timer);
  }, [search]);
  useEffect(() => {
    if (generation.current !== commands.generation) {
      generation.current = commands.generation;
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

  function stateHref(nextArchived: boolean) {
    const next = new URL(url);
    if (nextArchived) next.searchParams.set("archived", "true");
    else next.searchParams.delete("archived");
    return next.pathname + next.search;
  }

  const activeCounts = cachedCounts.key === countKey ? cachedCounts : undefined;
  const visibleItems = resource.data
    ? sortProjects(resource.data.items, sort)
    : [];

  return (
    <section className="workspace-project-library">
      {!embedded && (
        <header className="project-library-header">
          <div>
            {scope ? (
              "team" in scope.target ? (
                <h3 className="text-lg font-semibold">Team projects</h3>
              ) : (
                <h1>Linked projects</h1>
              )
            ) : (
              <h1>Projects</h1>
            )}
          </div>
          {scope?.canLink && !archived && (
            <Button
              type="button"
              variant="outline"
              size="sm"
              onClick={() => setLinking(true)}
              disabled={commands.locked}
            >
              <Link2Icon data-icon="inline-start" aria-hidden="true" />
              Link a project
            </Button>
          )}
          {!scope && resource.data?.can_create && (
            <Button
              onClick={() => setCreating(true)}
              disabled={commands.locked}
            >
              <PlusIcon data-icon="inline-start" />
              New project
            </Button>
          )}
        </header>
      )}
      {!scope && (
        <DraftRecovery
          scope={{ target: { organization }, project: null }}
          disabled={!resource.data?.can_create}
          onResume={() => setCreating(true)}
        />
      )}
      <div className="project-library-search">
        <ProjectSearchBar
          ariaLabel="Search projects"
          placeholder="Search by name…"
          value={search}
          onChange={setSearch}
        />
      </div>
      {resource.error && after && (
        <Button
          variant="outline"
          onClick={() => {
            setAfter(undefined);
            setRevision(undefined);
          }}
        >
          Return to first page
        </Button>
      )}
      <ProjectListPanel
        archived={archived}
        openHref={stateHref(false)}
        closedHref={stateHref(true)}
        openCount={activeCounts?.open}
        closedCount={activeCounts?.closed}
        onStateChange={() => {
          setAfter(undefined);
          setRevision(undefined);
        }}
        sort={sort}
        onSortChange={setSort}
        includeTargetDate
        onRefresh={resource.retry}
      >
        <Result state={resource} timingLabel="Projects">
          {(data) =>
            visibleItems.length ? (
              <>
                <div className="project-list-rows">
                  {visibleItems.map((project) => {
                    const href = workspaceHref(organization, project.id);
                    return (
                      <article key={project.id} className="project-list-row">
                        <div className="project-list-main">
                          <div className="project-list-title-row">
                            <ProjectIcon
                              size={16}
                              className="project-list-icon"
                              aria-hidden="true"
                            />
                            <h2 className="project-list-heading">
                              <Link href={href} className="project-list-title">
                                {project.definition.name}
                              </Link>
                            </h2>
                            {project.archived && (
                              <Badge variant="outline">Closed</Badge>
                            )}
                          </div>
                          <div className="project-list-meta">
                            {project.definition.description && (
                              <span className="project-list-description">
                                {project.definition.description}
                              </span>
                            )}
                            <span>
                              Updated{" "}
                              <RelativeTime value={project.updated_at} />
                            </span>
                          </div>
                        </div>
                        <div className="project-list-right">
                          <div className="project-list-properties">
                            <Badge variant="secondary">
                              {statuses[project.properties.status]}
                            </Badge>
                            <Badge
                              variant={
                                project.properties.health === "on_track"
                                  ? "outline"
                                  : "warning"
                              }
                            >
                              {health[project.properties.health]}
                            </Badge>
                            {project.properties.target && (
                              <span className="text-xs text-muted-foreground">
                                {project.properties.target}
                              </span>
                            )}
                          </div>
                          <DropdownMenu modal={false}>
                            <DropdownMenuTrigger asChild>
                              <Button
                                type="button"
                                variant="ghost"
                                size="icon-sm"
                                aria-label={`Project actions for ${project.definition.name}`}
                              >
                                <EllipsisIcon aria-hidden="true" />
                              </Button>
                            </DropdownMenuTrigger>
                            <DropdownMenuContent align="end" className="w-44">
                              <DropdownMenuItem onSelect={() => navigate(href)}>
                                Open project
                              </DropdownMenuItem>
                              <DropdownMenuItem
                                onSelect={() => {
                                  const fullUrl =
                                    typeof window === "undefined"
                                      ? href
                                      : new URL(href, window.location.origin)
                                          .href;
                                  void navigator.clipboard?.writeText(fullUrl);
                                }}
                              >
                                Copy project link
                              </DropdownMenuItem>
                            </DropdownMenuContent>
                          </DropdownMenu>
                        </div>
                      </article>
                    );
                  })}
                </div>
                {(after || data.next) && (
                  <div className="project-list-pagination">
                    {after && (
                      <Button
                        variant="outline"
                        size="sm"
                        onClick={() => {
                          setAfter(undefined);
                          setRevision(undefined);
                        }}
                      >
                        First page
                      </Button>
                    )}
                    {data.next && (
                      <Button
                        variant="outline"
                        size="sm"
                        onClick={() => {
                          setAfter(data.next!);
                          setRevision(String(data.revision));
                        }}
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
                    {archived
                      ? "No closed projects"
                      : query
                        ? "No matching projects"
                        : scope
                          ? "No linked projects"
                          : "Plan your next project"}
                  </EmptyTitle>
                  {(query || !scope) && (
                    <EmptyDescription>
                      {query
                        ? "Try another project name."
                        : "Create a project, link repositories, and bring the work together."}
                    </EmptyDescription>
                  )}
                </EmptyHeader>
                {query && (
                  <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    onClick={() => {
                      setSearch("");
                      setQuery("");
                    }}
                  >
                    Clear search
                  </Button>
                )}
              </Empty>
            )
          }
        </Result>
      </ProjectListPanel>
      {creating && (
        <NewProject
          organization={organization}
          onClose={() => setCreating(false)}
        />
      )}
      {scope && !embedded && linking && (
        <LinkProject
          organization={organization}
          target={scope.target}
          onClose={() => setLinking(false)}
          onLinked={() => {
            setLinking(false);
            setSearch("");
            setQuery("");
          }}
        />
      )}
    </section>
  );
}
