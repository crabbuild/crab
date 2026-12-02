import { OrganizationIcon, RepoIcon, SearchIcon } from "@primer/octicons-react";
import { useEffect, useState } from "react";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import {
  InputGroup,
  InputGroupAddon,
  InputGroupInput,
} from "@/components/ui/input-group";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { OrganizationChoices } from "@/features/organizations/choices";
import { CreateProject } from "@/features/projects/create";
import { NewProject } from "@/features/projects/workspace/forms";
import { navigate, useRequest, type Repository } from "@/lib/api";
import type { Organization } from "@/lib/contracts";
import { repoHref } from "@/lib/repository-route";

function RepositoryChooser({
  open,
  search,
  onSearchChange,
  currentRepo,
  catalogRepositories,
  eligible,
  emptyTitle,
  emptyDescription,
  onCloseDialog,
  onSelect,
}: {
  open: boolean;
  search: string;
  onSearchChange: (value: string) => void;
  currentRepo?: Repository;
  catalogRepositories: Repository[];
  eligible: (repo: Repository) => boolean;
  emptyTitle: string;
  emptyDescription: string;
  onCloseDialog: () => void;
  onSelect: (repo: Repository) => void;
}) {
  const trimmed = search.trim();
  const needle = trimmed.toLowerCase();
  const query = new URLSearchParams({ limit: "50" });
  if (trimmed) query.set("q", trimmed);
  const catalog = useRequest<{ repositories: Repository[] }>(
    open ? `/api/repos?${query}` : null,
  );

  function renderList(source: Repository[]) {
    const matches = (entry: Repository) =>
      eligible(entry) &&
      (!needle ||
        `${entry.owner}/${entry.name}`.toLowerCase().includes(needle));
    const ordered: Repository[] = [];
    if (currentRepo && matches(currentRepo)) {
      ordered.push(currentRepo);
    }
    for (const entry of source) {
      if (entry.id === currentRepo?.id) continue;
      if (matches(entry)) ordered.push(entry);
    }
    if (ordered.length === 0) {
      return (
        <div
          className="flex flex-col items-center gap-2 rounded-lg border border-dashed bg-muted/20 px-4 py-6 text-center text-sm text-muted-foreground"
          role="status"
        >
          <RepoIcon size={20} aria-hidden="true" />
          <p className="m-0 font-medium text-foreground">{emptyTitle}</p>
          <p className="m-0 text-xs">{emptyDescription}</p>
          <Button
            asChild
            variant="outline"
            size="sm"
            className="mt-1"
            onClick={onCloseDialog}
          >
            <Link href="/-/new">New repository</Link>
          </Button>
        </div>
      );
    }
    return (
      <ul
        aria-label="Eligible repositories"
        className="m-0 max-h-[40dvh] list-none divide-y overflow-auto rounded-lg border bg-card p-0"
      >
        {ordered.map((entry) => {
          const isCurrent = currentRepo?.id === entry.id;
          return (
            <li key={entry.id}>
              <Button
                type="button"
                variant="ghost"
                className="h-auto w-full items-center justify-start gap-2.5 rounded-none px-3 py-2.5 text-start whitespace-normal wrap-anywhere"
                onClick={() => onSelect(entry)}
              >
                <RepoIcon
                  size={16}
                  className="shrink-0 text-muted-foreground"
                  aria-hidden="true"
                />
                <span className="grid min-w-0 flex-1 gap-0.5">
                  <span className="flex flex-wrap items-center gap-1.5">
                    <span className="font-medium text-foreground">
                      {entry.owner}/{entry.name}
                    </span>
                    {isCurrent && (
                      <Badge
                        variant="secondary"
                        className="px-1.5 py-0 text-[11px] font-medium"
                      >
                        Current
                      </Badge>
                    )}
                    {entry.visibility === "public" && (
                      <Badge
                        variant="outline"
                        className="px-1.5 py-0 text-[11px] font-normal"
                      >
                        Public
                      </Badge>
                    )}
                  </span>
                  {entry.description && (
                    <span className="truncate text-xs text-muted-foreground">
                      {entry.description}
                    </span>
                  )}
                </span>
              </Button>
            </li>
          );
        })}
      </ul>
    );
  }

  return (
    <div className="flex flex-col gap-3">
      <InputGroup>
        <InputGroupAddon>
          <SearchIcon size={14} aria-hidden="true" />
        </InputGroupAddon>
        <InputGroupInput
          autoFocus
          type="search"
          aria-label="Filter repositories"
          placeholder="Find a repository…"
          value={search}
          onChange={(event) => onSearchChange(event.target.value)}
        />
      </InputGroup>
      {catalog.data ? (
        renderList(catalog.data.repositories)
      ) : catalogRepositories.length > 0 && !catalog.error ? (
        renderList(catalogRepositories)
      ) : (
        <Result state={catalog} timingLabel="Eligible repositories">
          {({ repositories }) => renderList(repositories)}
        </Result>
      )}
    </div>
  );
}

export function NewIssueDialog({
  open,
  onOpenChange,
  currentRepo,
  catalogRepositories,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  currentRepo?: Repository;
  catalogRepositories: Repository[];
}) {
  const [search, setSearch] = useState("");
  useEffect(() => {
    if (!open) setSearch("");
  }, [open]);

  function handleOpenChange(next: boolean) {
    if (!next) setSearch("");
    onOpenChange(next);
  }

  return (
    <Dialog open={open} onOpenChange={handleOpenChange}>
      <DialogContent className="gap-4 sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>New issue</DialogTitle>
          <DialogDescription>
            Choose a repository where you want to open an issue.
          </DialogDescription>
        </DialogHeader>
        <RepositoryChooser
          open={open}
          search={search}
          onSearchChange={setSearch}
          currentRepo={currentRepo}
          catalogRepositories={catalogRepositories}
          eligible={(entry) => !entry.archived && !entry.public_read_only}
          emptyTitle="No matching repositories"
          emptyDescription="Repositories where issues can be created will appear here."
          onCloseDialog={() => handleOpenChange(false)}
          onSelect={(entry) => {
            handleOpenChange(false);
            navigate(repoHref(entry, { view: "issues", issue: "new" }));
          }}
        />
      </DialogContent>
    </Dialog>
  );
}

type ProjectLevel = "repository" | "organization";
type SelectedProjectTarget =
  | { kind: "repository"; repo: Repository }
  | { kind: "organization"; organization: Organization };

export function NewProjectDialog({
  open,
  onOpenChange,
  currentRepo,
  currentOrganization,
  catalogRepositories,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  currentRepo?: Repository;
  currentOrganization?: Organization;
  catalogRepositories: Repository[];
}) {
  const defaultLevel: ProjectLevel =
    currentOrganization && !currentRepo ? "organization" : "repository";
  const [level, setLevel] = useState<ProjectLevel>(defaultLevel);
  const [search, setSearch] = useState("");
  const [selectedTarget, setSelectedTarget] =
    useState<SelectedProjectTarget | null>(null);

  useEffect(() => {
    if (open) {
      setLevel(defaultLevel);
      setSearch("");
      setSelectedTarget(null);
    }
  }, [open, defaultLevel]);

  function closeAll() {
    setSearch("");
    setSelectedTarget(null);
    onOpenChange(false);
  }

  if (open && selectedTarget?.kind === "repository") {
    return (
      <CreateProject
        key={selectedTarget.repo.id}
        repo={selectedTarget.repo}
        open
        onOpenChange={(next) => {
          if (!next) closeAll();
        }}
        trigger={false}
      />
    );
  }

  if (open && selectedTarget?.kind === "organization") {
    return (
      <NewProject
        key={selectedTarget.organization.id}
        organization={selectedTarget.organization.id}
        organizationName={selectedTarget.organization.name}
        onClose={closeAll}
      />
    );
  }

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next) closeAll();
      }}
    >
      <DialogContent className="gap-4 sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>New project</DialogTitle>
          <DialogDescription>
            Choose whether to create a repository or organization project.
          </DialogDescription>
        </DialogHeader>
        <Tabs
          value={level}
          onValueChange={(value) =>
            setLevel(value === "organization" ? "organization" : "repository")
          }
          className="flex flex-col gap-3"
        >
          <TabsList className="grid w-full grid-cols-2">
            <TabsTrigger value="repository">
              <RepoIcon size={14} aria-hidden="true" />
              Repository
            </TabsTrigger>
            <TabsTrigger value="organization">
              <OrganizationIcon size={14} aria-hidden="true" />
              Organization
            </TabsTrigger>
          </TabsList>
          <TabsContent value="repository" className="flex flex-col gap-3">
            <p className="m-0 text-xs text-muted-foreground">
              Track issues and pull requests inside a single writable
              repository.
            </p>
            <RepositoryChooser
              open={open && level === "repository" && !selectedTarget}
              search={search}
              onSearchChange={setSearch}
              currentRepo={currentRepo}
              catalogRepositories={catalogRepositories}
              eligible={(entry) => !entry.archived && entry.access === "write"}
              emptyTitle="No writable repositories"
              emptyDescription="Repositories where you have write access will appear here."
              onCloseDialog={closeAll}
              onSelect={(entry) =>
                setSelectedTarget({ kind: "repository", repo: entry })
              }
            />
          </TabsContent>
          <TabsContent value="organization" className="flex flex-col gap-3">
            <p className="m-0 text-xs text-muted-foreground">
              Plan work across multiple repositories in an organization.
            </p>
            {open && level === "organization" && !selectedTarget && (
              <OrganizationChoices
                eligible={() => true}
                selectedId={currentOrganization?.id}
                emptyDescription="Organizations you belong to will appear here."
                select={(entry) =>
                  setSelectedTarget({
                    kind: "organization",
                    organization: entry.organization,
                  })
                }
              />
            )}
            <div className="flex justify-end">
              <Button asChild variant="ghost" size="sm" onClick={closeAll}>
                <Link href="/-/organizations/new">New organization</Link>
              </Button>
            </div>
          </TabsContent>
        </Tabs>
      </DialogContent>
    </Dialog>
  );
}
