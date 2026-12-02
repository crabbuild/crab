import {
  ChevronRightIcon,
  LockIcon,
  OrganizationIcon,
  PersonIcon,
  RepoIcon,
  SearchIcon,
} from "@primer/octicons-react";
import { useEffect, useState, type ReactNode } from "react";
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
import {
  Empty,
  EmptyContent,
  EmptyDescription,
  EmptyHeader,
  EmptyMedia,
  EmptyTitle,
} from "@/components/ui/empty";
import {
  Item,
  ItemActions,
  ItemContent,
  ItemDescription,
  ItemGroup,
  ItemMedia,
  ItemTitle,
} from "@/components/ui/item";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { OrganizationAvatar } from "@/components/ui/user-avatar";
import { CreateIssueModal } from "@/features/issues/create-modal";
import { OrganizationChoices } from "@/features/organizations/choices";
import { useOrganizationDirectory } from "@/features/organizations/directory";
import { CreateProject } from "@/features/projects/create";
import { NewProject } from "@/features/projects/workspace/forms";
import { useRequest, type Repository } from "@/lib/api";
import type { CodeThemes } from "@/lib/code-theme";
import type { Organization } from "@/lib/contracts";

type RepositoryScope = "all" | "personal" | "organization";

function RepositoryRow({
  entry,
  isCurrent,
  onSelect,
}: {
  entry: Repository;
  isCurrent: boolean;
  onSelect: (repo: Repository) => void;
}) {
  const Icon = entry.visibility === "private" ? LockIcon : RepoIcon;
  return (
    <div role="listitem">
      <Item asChild variant="outline" size="sm" className="bg-card">
        <button type="button" onClick={() => onSelect(entry)}>
          <ItemMedia variant="icon" className="text-muted-foreground">
            <Icon aria-hidden="true" />
          </ItemMedia>
          <ItemContent className="min-w-0 gap-0.5">
            <ItemTitle className="line-clamp-none w-full flex-wrap gap-1.5">
              <span className="min-w-0 truncate">
                <span className="font-normal text-muted-foreground">
                  {entry.owner} /{" "}
                </span>
                <span className="font-semibold text-foreground">
                  {entry.name}
                </span>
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
            </ItemTitle>
            {entry.description && (
              <ItemDescription className="line-clamp-1 text-xs">
                {entry.description}
              </ItemDescription>
            )}
          </ItemContent>
          <ItemActions>
            <ChevronRightIcon
              size={16}
              className="text-muted-foreground transition-transform group-hover/item:translate-x-0.5"
              aria-hidden="true"
            />
          </ItemActions>
        </button>
      </Item>
    </div>
  );
}

function RepositoryGroup({
  heading,
  icon,
  count,
  items,
  currentRepoId,
  onSelect,
}: {
  heading: string;
  icon: ReactNode;
  count: number;
  items: Repository[];
  currentRepoId?: string;
  onSelect: (repo: Repository) => void;
}) {
  return (
    <section className="flex flex-col gap-1.5" aria-label={heading}>
      <div className="flex items-center justify-between gap-2 px-1">
        <span className="inline-flex min-w-0 items-center gap-1.5 text-xs font-semibold text-muted-foreground">
          {icon}
          <span className="truncate">{heading}</span>
        </span>
        <span className="shrink-0 text-[11px] text-muted-foreground tabular-nums">
          {count}
        </span>
      </div>
      <ItemGroup aria-label={heading} className="gap-1.5">
        {items.map((entry) => (
          <RepositoryRow
            key={entry.id}
            entry={entry}
            isCurrent={entry.id === currentRepoId}
            onSelect={onSelect}
          />
        ))}
      </ItemGroup>
    </section>
  );
}

function RepositoryChooser({
  open,
  search,
  onSearchChange,
  currentRepo,
  currentOrganization,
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
  currentOrganization?: Organization;
  catalogRepositories: Repository[];
  eligible: (repo: Repository) => boolean;
  emptyTitle: string;
  emptyDescription: string;
  onCloseDialog: () => void;
  onSelect: (repo: Repository) => void;
}) {
  const [scope, setScope] = useState<RepositoryScope>("all");
  useEffect(() => {
    if (!open) setScope("all");
  }, [open]);

  const trimmed = search.trim();
  const needle = trimmed.toLowerCase();
  const query = new URLSearchParams({ limit: "50" });
  if (trimmed) query.set("q", trimmed);
  const catalog = useRequest<{ repositories: Repository[] }>(
    open ? `/api/repos?${query}` : null,
  );
  const organizations = useOrganizationDirectory(undefined, open);

  const orgById = new Map<string, Organization>();
  if (currentOrganization)
    orgById.set(currentOrganization.id, currentOrganization);
  for (const entry of organizations.data?.items ?? []) {
    orgById.set(entry.organization.id, entry.organization);
  }

  function renderList(source: Repository[]) {
    const baseEligible: Repository[] = [];
    const seen = new Set<string>();
    for (const entry of [...(currentRepo ? [currentRepo] : []), ...source]) {
      if (seen.has(entry.id)) continue;
      seen.add(entry.id);
      if (!eligible(entry)) continue;
      if (
        needle &&
        !`${entry.owner}/${entry.name}`.toLowerCase().includes(needle)
      ) {
        continue;
      }
      baseEligible.push(entry);
    }

    const hasPersonal = baseEligible.some((entry) => !entry.organization_id);
    const hasOrg = baseEligible.some((entry) => Boolean(entry.organization_id));
    const showScopeTabs = hasPersonal && hasOrg;
    const effectiveScope = showScopeTabs ? scope : "all";

    const filtered = baseEligible.filter((entry) => {
      if (effectiveScope === "personal") return !entry.organization_id;
      if (effectiveScope === "organization")
        return Boolean(entry.organization_id);
      return true;
    });

    const current =
      currentRepo && filtered.some((entry) => entry.id === currentRepo.id)
        ? currentRepo
        : undefined;
    const personalRepos = filtered.filter(
      (entry) => entry.id !== current?.id && !entry.organization_id,
    );
    const orgBuckets = new Map<
      string,
      { label: string; organization?: Organization; items: Repository[] }
    >();
    for (const entry of filtered) {
      if (entry.id === current?.id || !entry.organization_id) continue;
      const org = orgById.get(entry.organization_id);
      const existing = orgBuckets.get(entry.organization_id);
      if (existing) {
        existing.items.push(entry);
      } else {
        orgBuckets.set(entry.organization_id, {
          label: org?.name ?? entry.owner,
          organization: org,
          items: [entry],
        });
      }
    }

    return (
      <>
        {showScopeTabs && (
          <ToggleGroup
            type="single"
            variant="outline"
            size="sm"
            spacing={0}
            value={effectiveScope}
            onValueChange={(value) => {
              if (
                value === "all" ||
                value === "personal" ||
                value === "organization"
              ) {
                setScope(value);
              }
            }}
            aria-label="Repository ownership scope"
          >
            <ToggleGroupItem value="all">All</ToggleGroupItem>
            <ToggleGroupItem value="personal">Personal</ToggleGroupItem>
            <ToggleGroupItem value="organization">
              Organizations
            </ToggleGroupItem>
          </ToggleGroup>
        )}
        {filtered.length === 0 ? (
          <Empty className="border bg-muted/20 py-6" role="status">
            <EmptyHeader>
              <EmptyMedia variant="icon">
                <RepoIcon aria-hidden="true" />
              </EmptyMedia>
              <EmptyTitle>{emptyTitle}</EmptyTitle>
              <EmptyDescription>{emptyDescription}</EmptyDescription>
            </EmptyHeader>
            <EmptyContent>
              <Button
                asChild
                variant="outline"
                size="sm"
                onClick={onCloseDialog}
              >
                <Link href="/-/repositories/new">New repository</Link>
              </Button>
            </EmptyContent>
          </Empty>
        ) : (
          <div className="flex max-h-[42dvh] flex-col gap-3 overflow-y-auto pr-0.5">
            {current && (
              <RepositoryGroup
                heading="Current repository"
                icon={<RepoIcon size={14} aria-hidden="true" />}
                count={1}
                items={[current]}
                currentRepoId={current.id}
                onSelect={onSelect}
              />
            )}
            {personalRepos.length > 0 && (
              <RepositoryGroup
                heading="Your repositories"
                icon={<PersonIcon size={14} aria-hidden="true" />}
                count={personalRepos.length}
                items={personalRepos}
                currentRepoId={current?.id}
                onSelect={onSelect}
              />
            )}
            {[...orgBuckets.entries()].map(
              ([orgId, { label, organization, items }]) => (
                <RepositoryGroup
                  key={orgId}
                  heading={label}
                  icon={
                    organization ? (
                      <OrganizationAvatar
                        id={organization.id}
                        avatar={organization.avatar}
                        size={16}
                        className="rounded-sm"
                      />
                    ) : (
                      <OrganizationIcon size={14} aria-hidden="true" />
                    )
                  }
                  count={items.length}
                  items={items}
                  currentRepoId={current?.id}
                  onSelect={onSelect}
                />
              ),
            )}
          </div>
        )}
      </>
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
  csrf,
  codeTheme,
  currentRepo,
  currentOrganization,
  catalogRepositories,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  csrf: string;
  codeTheme: { theme: "light" | "dark"; codeThemes: CodeThemes };
  currentRepo?: Repository;
  currentOrganization?: Organization;
  catalogRepositories: Repository[];
}) {
  const [search, setSearch] = useState("");
  const eligibleCurrent =
    currentRepo && !currentRepo.archived && !currentRepo.public_read_only
      ? currentRepo
      : null;
  const [selectedRepo, setSelectedRepo] = useState<Repository | null>(
    eligibleCurrent,
  );

  useEffect(() => {
    if (open) {
      setSearch("");
      setSelectedRepo(eligibleCurrent);
    }
  }, [open, eligibleCurrent?.id]);

  function closeAll() {
    setSearch("");
    setSelectedRepo(null);
    onOpenChange(false);
  }

  if (open && selectedRepo) {
    return (
      <CreateIssueModal
        key={selectedRepo.id}
        repo={selectedRepo}
        csrf={csrf}
        codeTheme={codeTheme}
        onChangeRepository={() => setSelectedRepo(null)}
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
          <DialogTitle>New issue</DialogTitle>
          <DialogDescription>
            Choose a personal or organization repository to create an issue in.
          </DialogDescription>
        </DialogHeader>
        <RepositoryChooser
          open={open && !selectedRepo}
          search={search}
          onSearchChange={setSearch}
          currentRepo={currentRepo}
          currentOrganization={currentOrganization}
          catalogRepositories={catalogRepositories}
          eligible={(entry) => !entry.archived && !entry.public_read_only}
          emptyTitle="No matching repositories"
          emptyDescription="Repositories where issues can be created will appear here."
          onCloseDialog={closeAll}
          onSelect={(entry) => setSelectedRepo(entry)}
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
              currentOrganization={currentOrganization}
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
