import {
  CodeIcon,
  OrganizationIcon,
  RepoCloneIcon,
  RepoForkedIcon,
  RepoIcon,
  SearchIcon,
} from "@primer/octicons-react";
import {
  ArrowRightIcon,
  ChevronDownIcon,
  ListTodoIcon,
  PlusIcon,
  SendHorizontalIcon,
} from "lucide-react";
import { useState, type FormEvent } from "react";
import { RelativeTime } from "@/components/discussion/time";
import { Link } from "@/components/navigation/link";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Spinner } from "@/components/ui/spinner";
import { reasons, type Reason } from "@/features/notifications/filters";
import type { OrganizationMembershipEntry } from "@/features/organizations/choices";
import { useOrganizationDirectory } from "@/features/organizations/directory";
import { navigate, useRequest, type Repository } from "@/lib/api";
import { useMediaQuery } from "@/lib/media-query";
import type { AvatarConfig, OwnProfile, Session } from "@/lib/contracts";
import { repoHref } from "@/lib/repository-route";
import { cn } from "@/lib/utils";
import crabMark from "../../../../web/crab.optimized.svg";
import { Playground, type PlaygroundInfo } from "./playground";
import { useGuideVisibility } from "./playground-progress";
import { HomeRail } from "./rail";
import {
  HomeSidebar,
  HomeTopRepositories,
  type HomeContext,
  type HomeTab,
} from "./sidebar";
import { HomeWorkSection } from "./work-section";

const PINNED_TAB_KEY = "crab-home-pinned-tab";

type SearchMode = "code" | "discussions" | "repositories";

type FeedNotice = {
  id: string;
  repository: { id: string; owner: string; name: string };
  title: string;
  href: string;
  sender: string;
  reason: Reason;
  read: boolean;
  updated: { id: string; created_at_ms: number };
};

type CatalogPage = {
  repositories: (Repository & {
    fork?: boolean;
    created_at_ms?: number;
    metadata_updated_at_ms?: number;
  })[];
  next: string | null;
};

function greetingForNow() {
  const hour = new Date().getHours();
  if (hour < 12) return "Good morning";
  if (hour < 18) return "Good afternoon";
  return "Good evening";
}

function readPinnedTab(): HomeTab {
  try {
    return localStorage.getItem(PINNED_TAB_KEY) === "feed" ? "feed" : "home";
  } catch {
    return "home";
  }
}

export function HomeDashboard({
  session,
  avatar,
  url,
}: {
  session: Session;
  avatar?: AvatarConfig | null;
  url: URL;
}) {
  const [pinnedTab, setPinnedTab] = useState<HomeTab>(readPinnedTab);
  const tabParam = url.searchParams.get("tab");
  const activeTab: HomeTab =
    tabParam === "feed" ? "feed" : tabParam === "home" ? "home" : pinnedTab;

  const [context, setContext] = useState<HomeContext>({ kind: "personal" });
  const compact = useMediaQuery("(max-width: 900px)");
  const newRepository = () =>
    navigate(
      context.kind === "organization" && context.entry.can_create
        ? `/-/repositories/new?${new URLSearchParams({ organization: context.entry.organization.id })}`
        : "/-/repositories/new",
    );
  const importHref =
    context.kind === "organization" && context.entry.can_create
      ? `/-/repositories/import?${new URLSearchParams({ organization: context.entry.organization.id })}`
      : "/-/repositories/import";

  const ownProfile = useRequest<OwnProfile>(
    session.authenticated ? "/api/profile" : null,
  );
  const organizationDirectory = useOrganizationDirectory(
    undefined,
    session.authenticated,
  );
  const organizations: OrganizationMembershipEntry[] = (
    organizationDirectory.data?.items ?? []
  ).filter(
    (entry): entry is OrganizationMembershipEntry => entry.kind === "member",
  );

  const repoParams = new URLSearchParams({ limit: "32" });
  if (context.kind === "organization") {
    repoParams.set("organization", context.entry.organization.id);
  }
  const repositoryCatalog = useRequest<CatalogPage>(`/api/repos?${repoParams}`);
  const repositories = repositoryCatalog.data?.repositories ?? [];

  const local =
    session.mode === "local" &&
    context.kind === "personal" &&
    activeTab === "home";
  const playground = useRequest<PlaygroundInfo>(
    local ? "/-/playground.json" : null,
  );
  // Replays add owners. Keep the current walkthrough reachable even when
  // older repositories fill the dashboard's first catalog page.
  const owner = playground.data?.owner;
  const paged = owner && repositoryCatalog.data?.next;
  const samplePage = useRequest<CatalogPage>(
    paged
      ? "/api/repos?q=" + encodeURIComponent(owner + "/") + "&limit=4"
      : null,
  );
  const samples = (samplePage.data?.repositories ?? repositories).filter(
    (r) => !r.archived && r.owner === playground.data?.owner,
  );
  const hello = samples.find((r) => r.name === "hello");
  const datasets = samples.find((r) => r.name === "datasets");
  const { visible, toggle } = useGuideVisibility(hello?.id);
  const guiding = !!(
    local &&
    visible &&
    datasets &&
    repositoryCatalog.data &&
    !repositoryCatalog.error &&
    !playground.loading
  );
  const accountName =
    ownProfile.data?.profile?.name ?? session.user?.name ?? "Developer";
  const accountHandle = ownProfile.data?.profile?.handle;
  const greetingName = accountHandle || accountName;

  const selectTab = (tab: HomeTab) => {
    navigate(tab === "feed" ? "/?tab=feed" : "/");
  };

  const pinTab = (tab: HomeTab) => {
    setPinnedTab(tab);
    try {
      localStorage.setItem(PINNED_TAB_KEY, tab);
    } catch {
      // Ignore storage failures.
    }
    selectTab(tab);
  };

  const scopeOwner =
    context.kind === "organization"
      ? context.entry.organization.handle
      : undefined;

  const topRepositories = (
    <HomeTopRepositories
      repositories={repositories}
      repositoriesLoading={repositoryCatalog.loading}
      repositoriesError={repositoryCatalog.error}
      hasMoreRepositories={Boolean(repositoryCatalog.data?.next)}
      onRetryRepositories={repositoryCatalog.retry}
      onNewRepository={newRepository}
      variant="card"
    />
  );

  return (
    <div className="home-shell">
      <HomeSidebar
        showPinTip={!hello || !datasets}
        accountName={accountName}
        accountHandle={accountHandle}
        accountAvatar={
          avatar ??
          ownProfile.data?.avatar ??
          ownProfile.data?.profile?.avatar ??
          null
        }
        activeTab={activeTab}
        pinnedTab={pinnedTab}
        onSelectTab={selectTab}
        onPinTab={pinTab}
        context={context}
        onSelectContext={setContext}
        organizations={organizations}
        repositories={repositories}
        repositoriesLoading={repositoryCatalog.loading}
        repositoriesError={repositoryCatalog.error}
        hasMoreRepositories={Boolean(repositoryCatalog.data?.next)}
        onRetryRepositories={repositoryCatalog.retry}
        onNewRepository={newRepository}
        compact={compact}
        showRepositories={!compact}
      />

      <div
        className="home-content"
        style={
          guiding ? { gridTemplateColumns: "minmax(0, 820px)" } : undefined
        }
      >
        <div className="home-main">
          {activeTab === "home" ? (
            <>
              {local &&
                repositoryCatalog.data &&
                !repositoryCatalog.error &&
                !playground.loading &&
                (playground.data && hello && datasets ? (
                  <Playground
                    key={hello.id}
                    info={playground.data}
                    dismissed={!guiding}
                    toggle={toggle}
                    hello={hello}
                    datasets={datasets}
                    samples={samples}
                  />
                ) : (
                  <LocalGuide
                    repo={repositories.find((repo) => !repo.archived)}
                  />
                ))}
              {!guiding && (
                <>
                  <HomeCommandHero
                    greetingName={greetingName}
                    repositories={repositories}
                    organization={
                      context.kind === "organization"
                        ? context.entry.organization
                        : undefined
                    }
                    onNewRepository={newRepository}
                    importHref={importHref}
                  />
                  {compact && topRepositories}
                  <HomeWorkSection kind="pull" scopeOwner={scopeOwner} />
                  <HomeWorkSection kind="issue" scopeOwner={scopeOwner} />
                </>
              )}
            </>
          ) : (
            <>
              <HomeFeed repositories={repositories} />
              {compact && topRepositories}
            </>
          )}
        </div>

        {!guiding && <HomeRail organizations={organizations} />}
      </div>
    </div>
  );
}

function LocalGuide({ repo }: { repo?: Repository }) {
  return (
    <details
      open
      className="rounded-lg border border-border bg-card p-4 text-sm"
    >
      <summary className="cursor-pointer font-semibold">
        Try Crab Server locally
      </summary>
      <p className="mt-2 text-muted-foreground">
        This server trusts local requests. Keep it on loopback and use test
        data.
      </p>
      <ol className="mt-3 list-decimal space-y-2 pl-5 marker:text-muted-foreground [&_a]:underline">
        <li>
          {repo ? (
            <>
              Open{" "}
              <Link href={repoHref(repo)}>
                {repo.owner}/{repo.name}
              </Link>{" "}
              or{" "}
            </>
          ) : null}
          <Link href="/-/repositories/new">
            {repo ? "create another repository" : "Create a repository"}
          </Link>{" "}
          with <strong>Add README</strong> enabled.
        </li>
        <li>
          Use <strong>Code</strong> to clone it. Push a change on a new branch
          and check the commit in History.
        </li>
        <li>
          Track a file with Git LFS. Push it, then compare the downloaded file
          with the original in a fresh clone.
        </li>
        <li>
          {repo ? (
            <>
              Open an{" "}
              <Link href={repoHref(repo, { view: "issues" })}>issue</Link> and
              review a{" "}
              <Link href={repoHref(repo, { view: "pulls" })}>pull request</Link>
              .
            </>
          ) : (
            "Open an issue and review a pull request."
          )}{" "}
          Merge the branch and pull the change locally.
        </li>
        <li>
          Restart the server with the same storage. Check the issue and commit
          again.
        </li>
      </ol>
    </details>
  );
}

function HomeCommandHero({
  greetingName,
  repositories,
  organization,
  onNewRepository,
  importHref,
}: {
  greetingName: string;
  repositories: Repository[];
  organization?: { id: string; handle: string; name: string };
  onNewRepository: () => void;
  importHref: string;
}) {
  const [query, setQuery] = useState("");
  const [mode, setMode] = useState<SearchMode>("code");
  const [selectedRepo, setSelectedRepo] = useState<Repository>();
  const [codeKind, setCodeKind] = useState<
    "any" | "content" | "path" | "symbol"
  >("any");

  const modeLabels: Record<SearchMode, string> = {
    code: "Code",
    discussions: "Issues & PRs",
    repositories: "Repositories",
  };

  const codeKindLabels = {
    any: "Contents & paths",
    content: "File contents",
    path: "File paths",
    symbol: "Symbols",
  } as const;

  const submit = (event?: FormEvent) => {
    event?.preventDefault();
    const trimmed = query.trim();
    if (mode === "code") {
      if (selectedRepo) {
        const params = new URLSearchParams();
        if (trimmed) params.set("q", trimmed);
        if (codeKind !== "any") params.set("kind", codeKind);
        navigate(
          `${repoHref(selectedRepo)}/code-search${params.size ? `?${params}` : ""}`,
        );
        return;
      }
      const params = new URLSearchParams();
      if (trimmed) params.set("q", trimmed);
      if (organization) params.set("organization", organization.id);
      if (codeKind !== "any") params.set("kind", codeKind);
      navigate(`/-/code-search${params.size ? `?${params}` : ""}`);
      return;
    }
    if (mode === "discussions") {
      const params = new URLSearchParams();
      if (trimmed) params.set("q", trimmed);
      if (selectedRepo) {
        params.set("scope", `${selectedRepo.owner}/${selectedRepo.name}`);
      } else if (organization) {
        params.set("scope", organization.handle);
      }
      navigate(`/-/discussion-search${params.size ? `?${params}` : ""}`);
      return;
    }
    const params = new URLSearchParams();
    if (trimmed) params.set("q", trimmed);
    navigate(`/-/repositories${params.size ? `?${params}` : ""}`);
  };

  const scopeLabel = selectedRepo
    ? `${selectedRepo.owner}/${selectedRepo.name}`
    : organization
      ? organization.name
      : "All repositories";

  return (
    <section aria-labelledby="home-greeting-heading" className="grid gap-3.5">
      <div className="flex items-center justify-between gap-2">
        <div className="flex min-w-0 flex-1 items-center gap-2.5">
          <img
            src={crabMark}
            alt=""
            className="size-6 shrink-0 object-contain"
          />
          <h1
            id="home-greeting-heading"
            className="m-0 truncate text-lg font-semibold tracking-tight text-foreground sm:text-2xl"
          >
            {greetingForNow()}, {greetingName}!
          </h1>
        </div>
        <span className="inline-flex shrink-0 items-center rounded-full border border-(--success)/40 bg-(--success)/10 px-2.5 py-0.5 text-xs font-medium text-(--success)">
          Dashboard
        </span>
      </div>

      <form
        role="search"
        aria-label="Workspace quick search"
        onSubmit={submit}
        className="home-composer overflow-hidden rounded-xl border border-border bg-card shadow-xs transition-colors"
      >
        <div className="px-4 pt-3.5 pb-1.5">
          <textarea
            data-slot="home-composer-input"
            rows={2}
            value={query}
            onChange={(event) => setQuery(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter" && !event.shiftKey) {
                event.preventDefault();
                submit();
              }
            }}
            placeholder={
              mode === "code"
                ? "Search code across repositories, or press / to jump anywhere"
                : mode === "discussions"
                  ? "Search issues and pull requests (e.g. is:open label:bug)"
                  : "Find repositories by name, topic, or description"
            }
            aria-label="Workspace search query"
            className="block w-full resize-none border-0 bg-transparent p-0 text-sm leading-relaxed text-foreground shadow-none outline-none placeholder:text-muted-foreground"
          />
        </div>
        <div className="flex flex-wrap items-center justify-between gap-2 px-3 pt-1.5 pb-2.5">
          <div className="flex flex-wrap items-center gap-1.5">
            <DropdownMenu modal={false}>
              <DropdownMenuTrigger asChild>
                <Button
                  type="button"
                  variant="outline"
                  size="xs"
                  className="h-7 gap-1.5 bg-background/80 px-2.5 text-xs font-medium"
                >
                  <SearchIcon size={13} aria-hidden="true" />
                  <span>{modeLabels[mode]}</span>
                  <ChevronDownIcon className="size-3 opacity-60" />
                </Button>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="start" className="w-44">
                <DropdownMenuLabel>Search target</DropdownMenuLabel>
                <DropdownMenuSeparator />
                {(["code", "discussions", "repositories"] as const).map(
                  (choice) => (
                    <DropdownMenuItem
                      key={choice}
                      onSelect={() => setMode(choice)}
                    >
                      {modeLabels[choice]}
                    </DropdownMenuItem>
                  ),
                )}
              </DropdownMenuContent>
            </DropdownMenu>

            {mode !== "repositories" && (
              <DropdownMenu modal={false}>
                <DropdownMenuTrigger asChild>
                  <Button
                    type="button"
                    variant="outline"
                    size="xs"
                    className="h-7 max-w-[160px] gap-1.5 bg-background/80 px-2.5 text-xs font-medium sm:max-w-52"
                  >
                    <RepoIcon size={13} aria-hidden="true" />
                    <span className="truncate">{scopeLabel}</span>
                    <ChevronDownIcon className="size-3 shrink-0 opacity-60" />
                  </Button>
                </DropdownMenuTrigger>
                <DropdownMenuContent
                  align="start"
                  className="max-h-72 w-64 overflow-y-auto"
                >
                  <DropdownMenuLabel>Repository scope</DropdownMenuLabel>
                  <DropdownMenuSeparator />
                  <DropdownMenuItem onSelect={() => setSelectedRepo(undefined)}>
                    {organization ? organization.name : "All repositories"}
                  </DropdownMenuItem>
                  {repositories.length > 0 && <DropdownMenuSeparator />}
                  {repositories.slice(0, 15).map((repo) => (
                    <DropdownMenuItem
                      key={repo.id}
                      onSelect={() => setSelectedRepo(repo)}
                    >
                      <span className="truncate">
                        {repo.owner}/{repo.name}
                      </span>
                    </DropdownMenuItem>
                  ))}
                </DropdownMenuContent>
              </DropdownMenu>
            )}

            <Button
              type="button"
              variant="ghost"
              size="icon-xs"
              onClick={onNewRepository}
              aria-label="Create new repository"
              title="New repository"
              className="size-7 text-muted-foreground hover:text-foreground"
            >
              <PlusIcon className="size-3.5" aria-hidden="true" />
            </Button>
          </div>

          <div className="flex w-full items-center justify-between gap-2 sm:w-auto sm:justify-end">
            {mode === "code" && (
              <DropdownMenu modal={false}>
                <DropdownMenuTrigger asChild>
                  <Button
                    type="button"
                    variant="ghost"
                    size="xs"
                    className="h-7 min-w-0 max-w-full gap-1 px-2 text-xs text-muted-foreground hover:text-foreground"
                  >
                    <span className="truncate">
                      Search in: {codeKindLabels[codeKind]}
                    </span>
                    <ChevronDownIcon className="size-3 shrink-0 opacity-60" />
                  </Button>
                </DropdownMenuTrigger>
                <DropdownMenuContent align="end" className="w-44">
                  {(["any", "content", "path", "symbol"] as const).map(
                    (value) => (
                      <DropdownMenuItem
                        key={value}
                        onSelect={() => setCodeKind(value)}
                      >
                        {codeKindLabels[value]}
                      </DropdownMenuItem>
                    ),
                  )}
                </DropdownMenuContent>
              </DropdownMenu>
            )}

            <Button
              type="submit"
              variant="ghost"
              size="icon-xs"
              aria-label="Run workspace search"
              title="Run search"
              className={cn(
                "size-7 shrink-0 bg-muted/70 text-foreground hover:bg-accent",
                mode !== "code" && "ml-auto",
              )}
            >
              <SendHorizontalIcon className="size-4" aria-hidden="true" />
            </Button>
          </div>
        </div>
      </form>

      <div
        className="flex min-w-0 max-w-full flex-nowrap items-center gap-2 overflow-x-auto pb-0.5 sm:flex-wrap sm:justify-center sm:overflow-visible sm:pb-0"
        role="group"
        aria-label="Quick actions"
      >
        <Button
          asChild
          variant="outline"
          size="sm"
          className="h-8 shrink-0 rounded-lg bg-card px-3 text-xs font-medium"
        >
          <Link href="/-/code-search">
            <CodeIcon size={14} aria-hidden="true" />
            Search code
          </Link>
        </Button>
        <Button
          type="button"
          variant="outline"
          size="sm"
          onClick={onNewRepository}
          className="h-8 shrink-0 rounded-lg bg-card px-3 text-xs font-medium"
        >
          <RepoIcon size={14} aria-hidden="true" />
          New repository
        </Button>
        <Button
          asChild
          variant="outline"
          size="sm"
          className="h-8 shrink-0 rounded-lg bg-card px-3 text-xs font-medium"
        >
          <Link href={importHref}>
            <RepoCloneIcon size={14} aria-hidden="true" />
            Import repository
          </Link>
        </Button>
        <Button
          asChild
          variant="outline"
          size="sm"
          className="h-8 shrink-0 rounded-lg bg-card px-3 text-xs font-medium"
        >
          <Link href="/-/work">
            <ListTodoIcon className="size-3.5" aria-hidden="true" />
            My work
          </Link>
        </Button>
        <Button
          asChild
          variant="outline"
          size="sm"
          className="h-8 shrink-0 rounded-lg bg-card px-3 text-xs font-medium"
        >
          <Link href="/-/organizations">
            <OrganizationIcon size={14} aria-hidden="true" />
            Organizations
          </Link>
        </Button>
      </div>
    </section>
  );
}

function HomeFeed({ repositories }: { repositories: Repository[] }) {
  const [filter, setFilter] = useState<"all" | "unread" | Reason>("all");
  const params = new URLSearchParams({
    unread: String(filter === "unread"),
    limit: "15",
  });
  if (filter !== "all" && filter !== "unread") {
    params.set("reason", filter);
  }
  const feed = useRequest<{ items: FeedNotice[]; next: string | null }>(
    `/api/notifications?${params}`,
  );

  const filterChips: { id: "all" | "unread" | Reason; label: string }[] = [
    { id: "all", label: "All activity" },
    { id: "unread", label: "Unread" },
    { id: "review_requested", label: "Review requests" },
    { id: "mention", label: "Mentions" },
    { id: "release", label: "Releases" },
  ];

  return (
    <div className="grid gap-6">
      <section aria-labelledby="home-feed-heading" className="grid gap-3">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <h1
            id="home-feed-heading"
            className="m-0 text-xl font-semibold tracking-tight"
          >
            Feed
          </h1>
          <Link
            href="/-/notifications"
            className="inline-flex items-center gap-1 text-xs font-medium text-(--info) hover:underline"
          >
            <span>Open inbox</span>
            <ArrowRightIcon className="size-3" aria-hidden="true" />
          </Link>
        </div>

        <div
          className="flex flex-wrap gap-1.5"
          role="group"
          aria-label="Feed filters"
        >
          {filterChips.map((chip) => (
            <Button
              key={chip.id}
              type="button"
              size="xs"
              variant={filter === chip.id ? "secondary" : "outline"}
              onClick={() => setFilter(chip.id)}
              aria-pressed={filter === chip.id}
            >
              {chip.label}
            </Button>
          ))}
        </div>

        <div className="overflow-hidden rounded-lg border border-border bg-card">
          {feed.loading && !feed.data ? (
            <div
              role="status"
              className="flex items-center gap-2 px-4 py-6 text-sm text-muted-foreground"
            >
              <Spinner /> Loading feed…
            </div>
          ) : feed.error ? (
            <div
              role="alert"
              className="flex items-center justify-between gap-2 px-4 py-4 text-sm text-muted-foreground"
            >
              <span>{feed.error}</span>
              <Button variant="outline" size="xs" onClick={feed.retry}>
                Retry
              </Button>
            </div>
          ) : feed.data && feed.data.items.length > 0 ? (
            <ul
              className="m-0 list-none divide-y divide-border p-0"
              aria-label="Recent feed activity"
            >
              {feed.data.items.map((notice) => {
                const reasonMeta = reasons[notice.reason];
                const ReasonIcon = reasonMeta?.icon;
                return (
                  <li
                    key={notice.id}
                    className="flex items-start gap-3 px-4 py-3.5 hover:bg-muted/50"
                  >
                    <span
                      className={cn(
                        "mt-0.5 grid size-7 shrink-0 place-items-center rounded-full border border-border bg-muted text-muted-foreground",
                        !notice.read && "border-(--info)/40 text-(--info)",
                      )}
                      aria-hidden="true"
                    >
                      {ReasonIcon ? (
                        <ReasonIcon className="size-3.5" />
                      ) : (
                        <RepoIcon size={14} />
                      )}
                    </span>
                    <div className="min-w-0 flex-1">
                      <p className="m-0 text-xs text-muted-foreground">
                        <strong className="font-medium text-foreground">
                          {notice.sender}
                        </strong>{" "}
                        · {reasonMeta?.summary ?? "Update"} in{" "}
                        <Link
                          href={repoHref(notice.repository)}
                          className="font-medium text-foreground hover:text-(--info) hover:underline"
                        >
                          {notice.repository.owner}/{notice.repository.name}
                        </Link>{" "}
                        · <RelativeTime value={notice.updated.created_at_ms} />
                      </p>
                      <Link
                        href={notice.href}
                        className="mt-1 block text-sm font-semibold text-foreground hover:text-(--info) hover:underline"
                      >
                        {notice.title}
                      </Link>
                    </div>
                    {!notice.read && (
                      <Badge
                        variant="secondary"
                        className="shrink-0 text-[10px]"
                      >
                        Unread
                      </Badge>
                    )}
                  </li>
                );
              })}
            </ul>
          ) : (
            <div className="px-4 py-6 text-sm text-muted-foreground">
              No feed updates yet. Watch repositories or participate in issues
              and pull requests to populate your feed.
            </div>
          )}
        </div>
      </section>

      {repositories.length > 0 && (
        <section
          aria-labelledby="home-feed-repos-heading"
          className="grid gap-2.5"
        >
          <div className="flex items-center justify-between gap-2">
            <h2
              id="home-feed-repos-heading"
              className="m-0 text-sm font-semibold"
            >
              Active repositories
            </h2>
            <Link
              href="/-/repositories"
              className="text-xs font-medium text-(--info) hover:underline"
            >
              View all
            </Link>
          </div>
          <ul className="m-0 grid list-none gap-2.5 p-0 sm:grid-cols-2">
            {repositories.slice(0, 6).map((repo) => (
              <li
                key={repo.id}
                className="flex flex-col justify-between gap-2 rounded-lg border border-border bg-card p-3.5 transition-colors hover:border-input-hover"
              >
                <div className="min-w-0">
                  <div className="flex items-center gap-1.5">
                    {repo.fork ? (
                      <RepoForkedIcon
                        size={14}
                        className="shrink-0 text-muted-foreground"
                        aria-hidden="true"
                      />
                    ) : (
                      <RepoIcon
                        size={14}
                        className="shrink-0 text-muted-foreground"
                        aria-hidden="true"
                      />
                    )}
                    <Link
                      href={repoHref(repo)}
                      className="truncate text-sm font-semibold text-foreground hover:text-(--info) hover:underline"
                    >
                      {repo.owner}/{repo.name}
                    </Link>
                  </div>
                  {repo.description && (
                    <p
                      dir="auto"
                      className="m-0 mt-1 line-clamp-2 text-xs text-muted-foreground"
                    >
                      {repo.description}
                    </p>
                  )}
                </div>
                <div className="flex items-center gap-2">
                  {repo.visibility && (
                    <Badge variant="outline" className="text-[10px]">
                      {repo.visibility === "public" ? "Public" : "Private"}
                    </Badge>
                  )}
                  {repo.archived && (
                    <Badge variant="outline" className="text-[10px]">
                      Archived
                    </Badge>
                  )}
                </div>
              </li>
            ))}
          </ul>
        </section>
      )}
    </div>
  );
}
