import { IssueSource } from "@/features/issues/source";
import { useRequestLifetime } from "@/lib/request-lifetime";
import { RepositoryStar } from "./star";
import { RepositoryWatch } from "@/features/notifications/preferences";
import { PaneResizer } from "@/components/layout/pane-resizer";
import { useWorkspaceHeight } from "@/components/layout/use-workspace-height";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { DiscussionWorkspace } from "@/components/discussion/workspace";
import type { OrganizationView, Session } from "@/lib/contracts";
import type { Release, ReleasePage } from "@/features/releases/api";
import { relativeDate } from "@/lib/format";
import { GitImport } from "@/features/imports";
import {
  displayHex,
  endpoint,
  navigate,
  parentHex,
  useRequest,
  type Entry,
  type Ref,
  type Refs,
  type Repository,
} from "@/lib/api";
import { type CodeThemes } from "@/lib/code-theme";
import { useMediaQuery } from "@/lib/media-query";
import {
  type RepositoryRoute,
  repoHref,
  repositoryRef,
  repositoryRoute,
  revisionAddress,
} from "@/lib/repository-route";
import {
  ArchiveIcon,
  GitBranchIcon,
  HistoryIcon,
  IssueOpenedIcon,
  LawIcon,
  LinkIcon,
  SidebarCollapseIcon,
  TagIcon,
  RepoForkedIcon,
  RepoIcon,
  SearchIcon,
} from "@primer/octicons-react";
import {
  Suspense,
  lazy,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type CSSProperties,
  type MouseEvent,
} from "react";
import { EmptyRepository } from "./empty";
import { UNBORN_HEAD } from "./files/draft";
import { CreateFile, DeleteFile, EditFile, UploadFiles } from "./files/editor";
import { FileNavigation, FileTreePane } from "./files/navigation";
import { ItemPane, ItemTitle, useOpenItems } from "./open-items";
import { RepositoryTabs } from "./tabs";
import { TreeSlot, TreeWorkspace } from "./tree/workspace";
import { LatestCommit } from "./latest-commit";
import { ForkSync } from "./fork-sync";
import {
  EditAboutDialog,
  formatHomepageLabel,
} from "@/features/settings/attributes";
import { RepositoryRefControls, RepositoryToolbar } from "./toolbar";
import { TopicLinks } from "./topic-links";
import { RecentPushes } from "@/features/pull-requests/recent-pushes";

const IssueViews = lazy(() =>
  import("@/features/issues/views").then((module) => ({
    default: module.IssueViews,
  })),
);
const RepositoryTree = lazy(() =>
  import("./tree").then((module) => ({ default: module.RepositoryTree })),
);
const Directory = lazy(() =>
  import("./browse").then((module) => ({ default: module.Directory })),
);
const FileView = lazy(() =>
  import("./files").then((module) => ({ default: module.FileView })),
);
const History = lazy(() =>
  import("./browse").then((module) => ({ default: module.History })),
);
const CommitView = lazy(() =>
  import("./commits/detail").then((module) => ({ default: module.CommitView })),
);
const Issues = lazy(() =>
  import("@/features/issues").then((module) => ({ default: module.Issues })),
);
const PullRequests = lazy(() =>
  import("@/features/pull-requests").then((module) => ({
    default: module.PullRequests,
  })),
);
const Agents = lazy(() => import("@/features/agents"));
const Actions = lazy(() => import("@/features/actions"));
const ProjectsPage = lazy(() => import("@/features/projects"));
const MilestonesPage = lazy(() => import("@/features/milestones"));
const LabelsPage = lazy(() =>
  import("@/features/labels").then((module) => ({
    default: module.LabelsPage,
  })),
);
const RefsPage = lazy(() =>
  import("./refs").then((module) => ({ default: module.RefsPage })),
);
const Releases = lazy(() =>
  import("@/features/releases").then((module) => ({
    default: module.Releases,
  })),
);
const RepositoryRulesets = lazy(() =>
  import("@/features/settings/rulesets").then((module) => ({
    default: module.RepositoryRulesets,
  })),
);
const Settings = lazy(() =>
  import("@/features/settings").then((module) => ({
    default: module.Settings,
  })),
);
const RepositoryCodeSearch = lazy(() => import("./code-search"));
const RepositoryDatasets = lazy(() => import("./datasets"));
const RepositoryTables = lazy(() => import("./tables"));
const ForkComparison = lazy(() => import("./fork-compare"));
const BrowseRepositories = lazy(() =>
  import("./catalog-browse").then((module) => ({
    default: module.BrowseRepositories,
  })),
);
const DEFAULT_TREE_PANE_WIDTH = 320;
const MIN_TREE_PANE_WIDTH = 240;
const MAX_TREE_PANE_WIDTH = 640;
const TREE_PANE_KEYBOARD_STEP = 24;

function clampTreePaneWidth(width: number, max = MAX_TREE_PANE_WIDTH) {
  return Math.min(max, Math.max(MIN_TREE_PANE_WIDTH, Math.round(width)));
}

type PageProps = {
  repo: Repository;
  ownership?: OrganizationView;
  url: URL;
  theme: "light" | "dark";
  codeThemes: CodeThemes;
  csrf: string;
  identity: Session["user"];
  account: string | null;
  onRepositoryChanged: () => void;
};

export function RepositoryPage({
  route,
  signInId,
  ...props
}: PageProps & { route: RepositoryRoute; signInId: string | null }) {
  const { repo, url } = props;
  const { view } = route;
  const scope = JSON.stringify([props.account, signInId, repo.id]);
  const open = useOpenItems(route, url, scope);
  // Restored tabs are just links until opened. Loading every pane on refresh
  // would read unrelated manifests and start background editors.
  const panes = open.items.filter((item) => !item.dormant);
  const refs = useRepositoryRefs(
    repo,
    view,
    panes.some((item) => item.view !== "issues"),
  );
  // Hidden panes stop listening for resizes. Share the current layout so
  // waking a pane cannot briefly rebuild the tree at its old row height.
  const compactFiles = useMediaQuery("(max-width: 640px)");
  const shared = {
    ...refs,
    compactFiles,
    scope,
    resolveSplit: open.resolveSplit,
  };
  const current = resolveRevision(url, refs.visibleRefState.data);
  const treeRevisions = new Set<string>();
  if (current.rev && ["code", "blame", "create"].includes(view))
    treeRevisions.add(current.rev);
  const issuesView = isIssueView(view);
  // Keep Activity boundaries in mount order. Moving an active boundary can
  // reconnect its effects and re-fetch the file just to reorder the strip.
  const views = panes
    .sort((a, b) => a.key - b.key)
    .map((item) => {
      const active = item.id === open.selected;
      const location = active
        ? current
        : resolveRevision(item.url, refs.visibleRefState.data);
      if (location.rev && ["code", "blame", "edit"].includes(item.view))
        treeRevisions.add(location.rev);
      return (
        <ItemPane
          key={item.key}
          item={item}
          markEdited={open.markEdited}
          active={active}
        >
          <RepositoryPane
            {...props}
            url={item.url}
            shared={shared}
            location={location}
          />
        </ItemPane>
      );
    });
  return (
    <>
      <RepositoryTabs
        repo={repo}
        route={route}
        url={url}
        revision={current.navigationRevision}
        issuesView={issuesView}
        open={open}
      />
      <TreeWorkspace revisions={treeRevisions}>
        {!open.selected && (
          <RepositoryPane {...props} shared={shared} location={current} />
        )}
        <ItemTitle value={open.reportTitle}>{views}</ItemTitle>
      </TreeWorkspace>
    </>
  );
}

function isIssueView(view: string) {
  return (
    view === "issues" ||
    view === "issue-views" ||
    view === "labels" ||
    view === "milestones"
  );
}

function useRepositoryRefs(repo: Repository, view: string, needed: boolean) {
  const refs = useRequest<Refs>(
    !needed && (isIssueView(view) || view === "projects" || view === "forks")
      ? null
      : endpoint(repo, "refs"),
  );
  const [createdRefs, setCreatedRefs] = useState<Ref[]>([]);
  const [deletedRefs, setDeletedRefs] = useState<string[]>([]);
  useEffect(() => {
    if (!refs.data) return;
    setDeletedRefs((current) =>
      current.filter((name) =>
        refs.data?.refs.some((reference) => reference.name === name),
      ),
    );
  }, [refs.data]);
  const visibleRefs = refs.data
    ? {
        ...refs.data,
        refs: [
          ...createdRefs,
          ...refs.data.refs.filter(
            (ref) =>
              !deletedRefs.includes(ref.name) &&
              !createdRefs.some((created) => created.name === ref.name),
          ),
        ],
      }
    : undefined;
  const visibleRefState = { ...refs, data: visibleRefs };
  return { visibleRefState, setCreatedRefs, setDeletedRefs };
}

function resolveRevision(url: URL, visibleRefs: Refs | undefined) {
  const resolvedRoute = repositoryRoute(url, visibleRefs);
  const requestedRevision =
    resolvedRoute?.rev === "HEAD" ? undefined : resolvedRoute?.rev;
  const revision =
    requestedRevision ?? visibleRefs?.head?.name ?? visibleRefs?.refs[0]?.name;
  const selected = repositoryRef(visibleRefs, revision);
  const rev = selected?.peeled ?? selected?.oid ?? revision;
  const navigationRevision =
    selected && visibleRefs
      ? revisionAddress(visibleRefs, selected.name)
      : revision;
  return { resolvedRoute, revision, selected, rev, navigationRevision };
}

function RepositoryPane({
  location: paneLocation,
  shared,
  repo,
  ownership,
  url,
  theme,
  codeThemes,
  csrf,
  identity,
  account,
  onRepositoryChanged,
}: PageProps & {
  location: ReturnType<typeof resolveRevision>;
  shared: ReturnType<typeof useRepositoryRefs> &
    Pick<ReturnType<typeof useOpenItems>, "resolveSplit"> & {
      compactFiles: boolean;
      scope: string;
    };
}) {
  const { visibleRefState, setCreatedRefs, setDeletedRefs, compactFiles } =
    shared;
  const visibleRefs = visibleRefState.data;
  const [syncedBranch, setSyncedBranch] = useState<string>();

  const capture = useRequestLifetime({ scope: repo.id, route: true });
  const {
    resolvedRoute: route,
    revision,
    selected,
    rev,
    navigationRevision,
  } = paneLocation;
  const view = route?.view ?? "code";
  const publicReader = repo.public_read_only === true;
  const publicView =
    [
      "code",
      "blame",
      "commit",
      "commits",
      "branches",
      "tags",
      "code-search",
      "datasets",
      "tables",
      "forks",
      "labels",
      "milestones",
      "issue-views",
    ].includes(view) ||
    (view === "issues" && route?.issue !== "new") ||
    (view === "pulls" && route?.pull !== "new" && !route?.action);
  const historyBase = route?.since;
  const canWrite = repo.access === "write" && !repo.archived;
  const organizationId = repo.organization_id;
  const forkSource = repo.forked_from;
  const forkNetwork = repo.fork
    ? forkSource
    : organizationId || repo.visibility === "public"
      ? repo
      : undefined;
  const canCreateFork = repo.can_fork && account && !repo.archived;
  const overviewReleases = useRequest<ReleasePage>(
    view === "code" && !route?.path && !publicReader
      ? endpoint(repo, "releases", { limit: "20" })
      : null,
    repo.id,
  );
  const path = route?.path ?? "";
  const kind = route?.kind ?? "Tree";
  const creatingFile = view === "create";
  const [showTree, setShowTree] = useState(creatingFile || Boolean(path));
  const [mobileTreeOpen, setMobileTreeOpen] = useState(false);
  const treeOpener = useRef<HTMLElement | null>(null);
  const [searchFocusRequest, setSearchFocusRequest] = useState(0);
  const [treePaneWidth, setTreePaneWidth] = useState(DEFAULT_TREE_PANE_WIDTH);
  const [treePaneMax, setTreePaneMax] = useState(MAX_TREE_PANE_WIDTH);
  const [fileLayout, setFileLayout] = useState<HTMLDivElement | null>(null);
  // Code and Blame share one file workspace. Changing presentation must not
  // reopen an explorer the reader just closed.
  const treeTarget = creatingFile ? "create" : path;
  const [previousTarget, setPreviousTarget] = useState(treeTarget);
  if (treeTarget !== previousTarget) {
    setPreviousTarget(treeTarget);
    setShowTree(Boolean(treeTarget));
  }
  useLayoutEffect(() => {
    const layout = fileLayout;
    if (!layout || !showTree || compactFiles) return;
    const updateLimit = () => {
      // Suspense can keep this workspace hidden while file tools load.
      // Its zero width must not overwrite the reader's explorer size.
      const width = layout.clientWidth;
      if (width === 0) return;
      const max = Math.max(
        MIN_TREE_PANE_WIDTH,
        Math.min(MAX_TREE_PANE_WIDTH, Math.floor(width / 2)),
      );
      setTreePaneMax(max);
      setTreePaneWidth((width) => clampTreePaneWidth(width, max));
    };
    updateLimit();
    const observer = new ResizeObserver(updateLimit);
    observer.observe(layout);
    return () => observer.disconnect();
  }, [fileLayout, showTree, compactFiles]);
  const dockTree = showTree && !compactFiles;
  const overview = view === "code" && !path && !dockTree;
  const fileWorkspace =
    (view === "code" || view === "blame" || view === "create") && !overview;
  useWorkspaceHeight(fileWorkspace && !compactFiles ? fileLayout : null);
  const issuesView = isIssueView(view);
  const discussionNavigation =
    view === "issue-views" ||
    view === "labels" ||
    view === "milestones" ||
    (view === "projects" && !route?.project) ||
    (view === "issues" && !route?.issue) ||
    (view === "pulls" && !route?.pull);
  const branch = selected?.name.startsWith("refs/heads/")
    ? selected
    : undefined;
  const canChangeFile = canWrite && branch && path && kind === "Blob";
  function changeMobileTree(open: boolean) {
    setMobileTreeOpen(open);
    if (!open) setSearchFocusRequest(0);
  }
  function selectEntry(entry: Entry) {
    if (compactFiles) changeMobileTree(false);
    navigate(
      repoHref(repo, {
        rev: navigationRevision,
        path: entry.path_hex,
        kind: entry.kind,
      }),
    );
  }
  function openFileAction(view: "create" | "upload") {
    if (!branch) return;
    if (compactFiles) changeMobileTree(false);
    navigate(
      repoHref(repo, {
        rev: branch.name,
        view,
        path: kind === "Tree" ? path : parentHex(path),
      }),
    );
  }
  function openFileTree(event?: MouseEvent<HTMLButtonElement>) {
    if (compactFiles) {
      // Touch Safari can dispatch a click without focusing its button.
      const focused = event?.currentTarget ?? document.activeElement;
      treeOpener.current = focused instanceof HTMLElement ? focused : null;
      setMobileTreeOpen(true);
    } else {
      setShowTree(true);
    }
  }
  function focusFileSearch(event?: MouseEvent<HTMLButtonElement>) {
    openFileTree(event);
    setSearchFocusRequest((request) => request + 1);
  }
  async function createBranch(name: string) {
    const lifetime = capture();
    if (!rev)
      throw new Error("Select a source commit before creating a branch");
    const response = await lifetime.fetch(endpoint(repo, "branches"), {
      method: "POST",
      headers: {
        Accept: "application/json",
        "Content-Type": "application/json",
        "X-CSRF-Token": csrf,
        "X-Crab-Repository-Id": repo.id,
      },
      body: JSON.stringify({ name, source_oid: rev }),
    });
    const body: unknown = await lifetime.read(() => response.json());
    lifetime.check();
    if (!response.ok) {
      const failure = body as { error?: { code?: string; message?: string } };
      if (failure.error?.code === "branch_changed") visibleRefState.retry();
      throw new Error(
        failure.error?.message ?? `Request failed (${response.status})`,
      );
    }
    const created = body as { branch: string; commit: string };
    setDeletedRefs((current) =>
      current.filter((ref) => ref !== created.branch),
    );
    setCreatedRefs((current) => [
      { name: created.branch, oid: created.commit },
      ...current.filter((ref) => ref.name !== created.branch),
    ]);
    navigate(
      repoHref(repo, {
        rev: created.branch,
        view,
        path: path || undefined,
        kind: path ? kind : undefined,
      }),
    );
  }
  async function deleteBranch(
    name: string,
    expectedOid: string,
    retarget: import("./refs").BranchRetarget | null,
    requestId: string,
  ) {
    const lifetime = capture();
    const path = retarget ? `pulls/${retarget.pull}/head-branch` : "branches";
    const response = await lifetime.fetch(endpoint(repo, path), {
      method: retarget ? "POST" : "DELETE",
      headers: {
        Accept: "application/json",
        "Content-Type": "application/json",
        "X-CSRF-Token": csrf,
        "X-Crab-Repository-Id": repo.id,
      },
      body: JSON.stringify(
        retarget
          ? {
              action: "delete",
              request_id: requestId,
              version: retarget.version,
              repository_id: repo.id,
              head_oid: expectedOid,
              retarget_token: retarget.token,
            }
          : {
              name: name.replace(/^refs\/heads\//, ""),
              expected_oid: expectedOid,
            },
      ),
    });
    const body: unknown = await lifetime.read(() => response.json());
    lifetime.check();
    if (!response.ok) {
      const failure = body as { error?: { message?: string } };
      throw new Error(
        failure.error?.message ?? `Request failed (${response.status})`,
      );
    }
    const deleted = body as { branch: string };
    setCreatedRefs((current) =>
      current.filter((ref) => ref.name !== deleted.branch),
    );
    setDeletedRefs((current) => [...new Set([...current, deleted.branch])]);
    visibleRefState.retry();
  }
  useEffect(() => {
    const focusSearch = (event: KeyboardEvent) => {
      const target = event.target;
      if (
        !["code", "blame"].includes(view) ||
        event.key.toLowerCase() !== "t" ||
        event.metaKey ||
        event.ctrlKey ||
        event.altKey ||
        (target instanceof HTMLElement &&
          (target.isContentEditable ||
            ["INPUT", "SELECT", "TEXTAREA"].includes(target.tagName)))
      )
        return;
      event.preventDefault();
      focusFileSearch();
    };
    window.addEventListener("keydown", focusSearch);
    return () => window.removeEventListener("keydown", focusSearch);
  });
  const fileNavigation = visibleRefs && rev && !overview && (
    <FileNavigation
      repo={repo}
      refs={visibleRefs}
      revision={selected?.name ?? revision ?? rev}
      archiveRevision={rev}
      rev={navigationRevision ?? rev}
      path={path}
      kind={kind}
      view={view}
      treeOpen={dockTree}
      onOpenTree={openFileTree}
      onSearch={focusFileSearch}
    />
  );
  const latestCommit = rev && (
    <LatestCommit
      revision={navigationRevision ?? rev}
      repo={repo}
      rev={rev}
      path={path}
      kind={kind}
    />
  );
  const showWatch = Boolean(account);
  const showCodeSearch = view !== "code-search";
  const showViewForks = Boolean(forkNetwork && view !== "forks");
  return (
    <IssueSource.Provider
      value={
        account && !publicReader && !repo.archived
          ? { repo, csrf, codeTheme: { theme, codeThemes } }
          : null
      }
    >
      {repo.fork && (
        <div className="flex flex-wrap items-center justify-between gap-2 px-4 py-2 text-sm text-muted-foreground">
          {forkSource ? (
            <span>
              Forked from{" "}
              <Link
                href={repoHref(forkSource)}
                className="underline underline-offset-4"
              >
                {forkSource.name}
              </Link>
            </span>
          ) : (
            <span>Private fork</span>
          )}
          {overview && forkSource && (
            <div className="flex flex-wrap items-center gap-2">
              <Button asChild variant="outline" size="sm">
                <Link
                  href={repoHref(repo, {
                    view: "fork-compare",
                    rev: branch?.name,
                  })}
                >
                  Compare with upstream
                </Link>
              </Button>
              {canWrite && branch && (
                <>
                  {syncedBranch === branch.name && (
                    <span role="status">Branch updated.</span>
                  )}
                  <ForkSync
                    key={`${repo.id}:${branch.name}`}
                    repo={repo}
                    branch={branch.name}
                    onUpdated={() => {
                      setSyncedBranch(branch.name);
                      setCreatedRefs((current) =>
                        current.filter((ref) => ref.name !== branch.name),
                      );
                      visibleRefState.retry();
                    }}
                  />
                </>
              )}
            </div>
          )}
        </div>
      )}
      {repo.archived && (
        <div className="archived-banner" role="status">
          <ArchiveIcon size={16} />
          <span>This repository was archived and is read-only.</span>
        </div>
      )}
      {!publicReader &&
        !repo.archived &&
        (!repo.fork || (forkSource && canWrite)) &&
        (overview || (view === "pulls" && !route?.pull && !route?.action)) && (
          <RecentPushes
            key={JSON.stringify([
              repo.id,
              view,
              identity?.issuer,
              identity?.subject,
            ])}
            repo={repo}
          />
        )}
      <div
        className={`repo-body${view === "projects" && route?.project ? " repo-project-workspace" : ""}${overview ? " repo-overview" : ""}${fileWorkspace ? " repo-file-workspace" : ""}${discussionNavigation || (view === "actions" && (!publicReader || publicView)) ? " repo-discussion-workspace" : ""}${(view === "releases" && route?.action !== "new" && route?.action !== "edit") || view === "tags" ? " repo-release-workspace" : ""}${view === "pulls" && route?.pull && route.pullTab === "files" ? " repo-pull-files-workspace" : ""}${view === "settings" ? " repo-settings-workspace" : ""}`}
      >
        {overview && !(publicReader && !publicView) && (
          <header className="repo-overview-header">
            <div className="repo-overview-identity">
              {repo.fork ? (
                <RepoForkedIcon size={18} aria-hidden="true" />
              ) : (
                <RepoIcon size={18} aria-hidden="true" />
              )}
              <h1 className="repo-overview-name">{repo.name}</h1>
              <Badge variant="outline">
                {repo.visibility === "public" ? "Public" : "Private"}
              </Badge>
              {repo.is_template && <Badge variant="secondary">Template</Badge>}
            </div>
            <div className="repo-header-actions flex min-w-0 max-w-full flex-wrap items-center justify-end gap-2">
              {showWatch && (
                <RepositoryWatch
                  key={`watch:${repo.id}:${account}`}
                  repo={repo}
                  csrf={csrf}
                />
              )}
              <RepositoryStar
                key={`star:${repo.id}:${account}`}
                repo={repo}
                csrf={csrf}
                signedIn={Boolean(account)}
              />
              {canCreateFork && account ? (
                <GitImport
                  key={`fork:${account}:${repo.id}`}
                  account={account}
                  organization={
                    organizationId
                      ? {
                          id: organizationId,
                          name: ownership?.organization.name ?? repo.owner,
                        }
                      : undefined
                  }
                  fork={repo}
                  csrf={csrf}
                  onImported={(repository) => {
                    onRepositoryChanged();
                    navigate(repoHref(repository));
                  }}
                />
              ) : (
                <Button
                  variant="outline"
                  size="sm"
                  aria-label="Fork repository"
                  disabled
                  title={
                    !account
                      ? "Sign in to fork this repository"
                      : repo.archived
                        ? "Archived repositories cannot be forked"
                        : "Forking is not enabled for this repository"
                  }
                >
                  <RepoForkedIcon data-icon="inline-start" /> Fork
                </Button>
              )}
              <div className="repo-search-actions flex shrink-0 items-center gap-2">
                {showCodeSearch && (
                  <Button
                    asChild
                    variant="outline"
                    size="sm"
                    className="shrink-0"
                  >
                    <Link
                      aria-label="Search code"
                      href={repoHref(repo, {
                        view: "code-search",
                        at: revision,
                      })}
                    >
                      <SearchIcon data-icon="inline-start" />
                      <span>Search code</span>
                    </Link>
                  </Button>
                )}
                {showViewForks && forkNetwork && (
                  <Button
                    asChild
                    variant="outline"
                    size="sm"
                    className="shrink-0"
                  >
                    <Link
                      aria-label="View forks"
                      href={repoHref(forkNetwork, { view: "forks" })}
                    >
                      <RepoForkedIcon data-icon="inline-start" />
                      <span>View forks</span>
                    </Link>
                  </Button>
                )}
              </div>
            </div>
          </header>
        )}
        {publicReader && !publicView ? (
          <div className="notice">
            <h2>Repository access required</h2>
            <Link href={repoHref(repo)}>Browse the public code</Link>
          </div>
        ) : view === "agents" ? (
          repo.agent_enabled && canWrite && account ? (
            <Suspense fallback={<p role="status">Loading Crab Agent…</p>}>
              <Agents
                key={JSON.stringify([shared.scope, route?.agent, url.search])}
                theme={theme}
                codeThemes={codeThemes}
                repo={repo}
                csrf={csrf}
                account={account}
                id={route?.agent}
                refs={visibleRefs}
                selection={url.searchParams}
              />
            </Suspense>
          ) : (
            <p className="notice" role="alert">
              Crab Agent is unavailable for this repository or account.
            </p>
          )
        ) : view === "actions" ? (
          <Suspense
            fallback={
              <div role="status" className="notice">
                Loading actions…
              </div>
            }
          >
            <Actions
              key={JSON.stringify([
                repo.id,
                route?.run,
                identity?.issuer,
                identity?.subject,
              ])}
              repo={repo}
              csrf={csrf}
              run={route?.run}
              before={url.searchParams.get("before") ?? undefined}
            />
          </Suspense>
        ) : view === "forks" ? (
          <section
            aria-labelledby="repository-forks"
            className="mx-auto grid w-full max-w-5xl gap-4"
          >
            <div className="flex flex-wrap items-center justify-between gap-2">
              <h2 id="repository-forks" className="text-xl font-semibold">
                Forks
              </h2>
              <Button asChild variant="outline" size="sm">
                <Link href={repoHref(repo)}>Back to code</Link>
              </Button>
            </div>
            <Suspense
              fallback={
                <p role="status" className="notice">
                  Loading forks…
                </p>
              }
            >
              <BrowseRepositories
                url={url}
                scope={{ kind: "forks", repository: repo }}
              />
            </Suspense>
          </section>
        ) : view === "fork-compare" ? (
          forkSource ? (
            <Result state={visibleRefState} timingLabel="Fork references">
              {(data) => (
                <Suspense
                  fallback={
                    <div className="notice" role="status">
                      <Spinner /> Loading comparison…
                    </div>
                  }
                >
                  <ForkComparison
                    key={`${repo.id}:${route?.head ?? ""}`}
                    repo={repo}
                    source={forkSource}
                    refs={data}
                    requestedHead={route?.head}
                    csrf={csrf}
                    url={url}
                    theme={theme}
                    codeThemes={codeThemes}
                  />
                </Suspense>
              )}
            </Result>
          ) : (
            <div className="notice error" role="alert">
              {repo.fork
                ? "Upstream repository access is required to compare forks."
                : "This repository has no upstream fork source."}
            </div>
          )
        ) : view === "projects" ? (
          <DiscussionWorkspace
            repo={repo}
            url={url}
            view="projects"
            showNavigation={discussionNavigation}
          >
            <Suspense
              fallback={
                <div className="notice" role="status">
                  <Spinner />
                  Loading projects…
                </div>
              }
            >
              <ProjectsPage repo={repo} url={url} project={route?.project} />
            </Suspense>
          </DiscussionWorkspace>
        ) : view === "rulesets" ? (
          <Suspense
            fallback={
              <div className="notice" role="status">
                <Spinner /> Loading rulesets…
              </div>
            }
          >
            <RepositoryRulesets key={repo.id} repo={repo} />
          </Suspense>
        ) : view === "settings" ? (
          !publicReader ? (
            <Result state={visibleRefState} timingLabel="Repository references">
              {(data) => (
                <Suspense
                  fallback={
                    <div className="notice" role="status">
                      <Spinner /> Loading settings…
                    </div>
                  }
                >
                  <Settings
                    repo={repo}
                    url={url}
                    ownership={ownership}
                    refs={data}
                    csrf={csrf}
                    section={
                      route?.section === "security" ||
                      route?.section === "activity" ||
                      route?.section === "branches" ||
                      route?.section === "properties" ||
                      route?.section === "members" ||
                      route?.section === "integrations" ||
                      route?.section === "webhooks" ||
                      route?.section === "deploy-tokens" ||
                      route?.section === "rulesets" ||
                      route?.section === "mentions" ||
                      route?.section === "team-access"
                        ? route.section
                        : "general"
                    }
                    identity={identity}
                    onDefaultChanged={visibleRefState.retry}
                    onRepositoryChanged={onRepositoryChanged}
                  />
                </Suspense>
              )}
            </Result>
          ) : (
            <div className="notice error" role="alert">
              Maintain access is required to view repository settings.
            </div>
          )
        ) : issuesView ? (
          <DiscussionWorkspace
            repo={repo}
            url={url}
            view={view}
            showNavigation={discussionNavigation}
          >
            {view === "issue-views" ? (
              <Suspense
                fallback={
                  <div className="notice" role="status">
                    <Spinner /> Loading views…
                  </div>
                }
              >
                <IssueViews
                  key={`${account}:${repo.id}:${url.searchParams.get("scope")}`}
                  repo={repo}
                  csrf={csrf}
                  account={account}
                  url={url}
                />
              </Suspense>
            ) : view === "milestones" ? (
              <Suspense
                fallback={
                  <div className="notice" role="status">
                    <Spinner /> Loading milestones…
                  </div>
                }
              >
                <MilestonesPage repo={repo} url={url} csrf={csrf} />
              </Suspense>
            ) : view === "labels" ? (
              <Suspense
                fallback={
                  <div className="notice" role="status">
                    <Spinner /> Loading labels…
                  </div>
                }
              >
                <LabelsPage repo={repo} csrf={csrf} />
              </Suspense>
            ) : (
              <Suspense
                fallback={
                  <div className="notice" role="status">
                    <Spinner /> Loading issues…
                  </div>
                }
              >
                <Issues repo={repo} url={url} csrf={csrf} account={account} />
              </Suspense>
            )}
          </DiscussionWorkspace>
        ) : view === "pulls" ? (
          <DiscussionWorkspace
            repo={repo}
            url={url}
            view="pulls"
            showNavigation={discussionNavigation}
          >
            <Result state={visibleRefState} timingLabel="Repository references">
              {(data) => (
                <Suspense
                  fallback={
                    <div className="notice" role="status">
                      <Spinner /> Loading pulls…
                    </div>
                  }
                >
                  <PullRequests
                    repo={repo}
                    refs={data}
                    url={url}
                    csrf={csrf}
                    account={account}
                    theme={theme}
                    codeThemes={codeThemes}
                  />
                </Suspense>
              )}
            </Result>
          </DiscussionWorkspace>
        ) : (
          <Result state={visibleRefState} timingLabel="Repository references">
            {(data) =>
              view === "tables" ? (
                <Suspense
                  fallback={<div className="notice">Loading tables…</div>}
                >
                  <RepositoryTables
                    repo={repo}
                    refs={data}
                    revision={selected?.name ?? revision}
                    url={url}
                    account={Boolean(account)}
                    csrf={csrf}
                  />
                </Suspense>
              ) : view === "datasets" ? (
                <Suspense
                  fallback={<div className="notice">Loading Data Studio…</div>}
                >
                  <RepositoryDatasets
                    resolveSplit={shared.resolveSplit}
                    theme={theme}
                    codeThemes={codeThemes}
                    account={account}
                    key={`${repo.id}:${rev ?? ""}`}
                    repo={repo}
                    refs={data}
                    revision={selected?.name ?? revision}
                    rev={rev}
                    url={url}
                    csrf={csrf}
                  />
                </Suspense>
              ) : view === "code-search" ? (
                <Suspense
                  fallback={
                    <div className="notice" role="status">
                      <Spinner /> Loading code search…
                    </div>
                  }
                >
                  <RepositoryCodeSearch repo={repo} refs={data} url={url} />
                </Suspense>
              ) : view === "releases" ? (
                <Suspense
                  fallback={
                    <div className="notice" role="status">
                      <Spinner /> Loading releases…
                    </div>
                  }
                >
                  <Releases
                    repo={repo}
                    refs={data}
                    url={url}
                    csrf={csrf}
                    onPublished={visibleRefState.retry}
                  />
                </Suspense>
              ) : view === "branches" || view === "tags" ? (
                <Suspense
                  fallback={
                    <div className="notice" role="status">
                      <Spinner /> Loading repository refs…
                    </div>
                  }
                >
                  <RefsPage
                    key={view}
                    repo={repo}
                    refs={data}
                    type={view === "branches" ? "branches" : "tags"}
                    onDeleteBranch={canWrite ? deleteBranch : undefined}
                    onBranchCopied={
                      canWrite ? visibleRefState.retry : undefined
                    }
                  />
                </Suspense>
              ) : !data.refs.length ? (
                canWrite &&
                data.unborn_head &&
                (view === "create" || view === "upload") &&
                !path &&
                revision === data.unborn_head.slice("refs/heads/".length) ? (
                  view === "create" ? (
                    <CreateFile
                      repo={repo}
                      branch={data.unborn_head}
                      expectedHead={UNBORN_HEAD}
                      directoryHex=""
                      theme={theme}
                      codeThemes={codeThemes}
                    />
                  ) : (
                    <UploadFiles
                      repo={repo}
                      branch={data.unborn_head}
                      expectedHead={UNBORN_HEAD}
                      directoryHex=""
                    />
                  )
                ) : (
                  <>
                    <EmptyRepository
                      repo={repo}
                      branch={data.unborn_head}
                      canWrite={canWrite}
                    />
                    {overview && <TopicLinks names={repo.topics} />}
                  </>
                )
              ) : rev ? (
                <>
                  <Suspense
                    fallback={
                      <div className="notice" role="status">
                        <Spinner /> Loading viewer…
                      </div>
                    }
                  >
                    {view === "upload" ? (
                      canWrite && branch ? (
                        <UploadFiles
                          repo={repo}
                          branch={branch.name}
                          expectedHead={branch.oid}
                          directoryHex={
                            kind === "Tree" ? path : parentHex(path)
                          }
                        />
                      ) : (
                        <div className="notice error" role="alert">
                          Write access to a branch is required to upload files.
                        </div>
                      )
                    ) : view === "edit" && canChangeFile ? (
                      <EditFile
                        repo={repo}
                        branch={branch.name}
                        expectedHead={branch.oid}
                        pathHex={path}
                        theme={theme}
                        codeThemes={codeThemes}
                      />
                    ) : view === "delete" && canChangeFile ? (
                      <DeleteFile
                        repo={repo}
                        branch={branch.name}
                        expectedHead={branch.oid}
                        pathHex={path}
                      />
                    ) : view === "edit" || view === "delete" ? (
                      <div className="notice error" role="alert">
                        Write access to a branch file is required for this
                        change.
                      </div>
                    ) : view === "commits" ? (
                      <>
                        <RepositoryToolbar
                          repo={repo}
                          refs={data}
                          revision={selected?.name ?? revision ?? rev}
                          archiveRevision={rev}
                          view={view}
                          path={path || undefined}
                          kind={path ? kind : undefined}
                          onRefresh={visibleRefState.retry}
                          onCreateBranch={canWrite ? createBranch : undefined}
                        />
                        <History
                          revision={navigationRevision ?? rev}
                          key={`${rev}:${path}:${historyBase ?? ""}`}
                          repo={repo}
                          rev={rev}
                          base={historyBase}
                          path={path}
                          kind={kind}
                        />
                      </>
                    ) : view === "commit" ? (
                      <>
                        <RepositoryToolbar
                          repo={repo}
                          refs={data}
                          revision={selected?.name ?? revision ?? rev}
                          archiveRevision={rev}
                          view={view}
                          onRefresh={visibleRefState.retry}
                          onCreateBranch={canWrite ? createBranch : undefined}
                        />
                        <CommitView
                          key={rev}
                          repo={repo}
                          rev={rev}
                          theme={theme}
                          codeThemes={codeThemes}
                        />
                      </>
                    ) : (
                      <>
                        {overview && (
                          <RepositoryToolbar
                            repo={repo}
                            refs={data}
                            revision={selected?.name ?? revision ?? rev}
                            archiveRevision={rev}
                            view={view}
                            onRefresh={visibleRefState.retry}
                            onCreateBranch={canWrite ? createBranch : undefined}
                            onBrowse={focusFileSearch}
                            onCreateFile={
                              canWrite && branch
                                ? () => openFileAction("create")
                                : undefined
                            }
                            onUploadFiles={
                              canWrite && branch
                                ? () => openFileAction("upload")
                                : undefined
                            }
                          />
                        )}
                        <div
                          ref={setFileLayout}
                          className={
                            overview
                              ? "code-layout overview-layout"
                              : dockTree
                                ? "code-layout"
                                : "code-layout no-sidebar"
                          }
                          style={
                            {
                              "--tree-pane-width": `${treePaneWidth}px`,
                            } as CSSProperties
                          }
                        >
                          {(compactFiles || dockTree) && (
                            <FileTreePane
                              compact={compactFiles}
                              open={mobileTreeOpen}
                              onOpenChange={changeMobileTree}
                              returnFocus={treeOpener}
                            >
                              <div className="tree-sidebar-controls">
                                <RepositoryRefControls
                                  repo={repo}
                                  refs={data}
                                  revision={selected?.name ?? revision ?? rev}
                                  onSelect={(name) =>
                                    navigate(
                                      repoHref(repo, {
                                        rev: revisionAddress(data, name),
                                        view,
                                        path,
                                        kind,
                                      }),
                                    )
                                  }
                                  compact
                                  onCreateBranch={
                                    canWrite ? createBranch : undefined
                                  }
                                  onCreateFile={
                                    canWrite && branch
                                      ? () => openFileAction("create")
                                      : undefined
                                  }
                                  onUploadFiles={
                                    canWrite && branch
                                      ? () => openFileAction("upload")
                                      : undefined
                                  }
                                  onSearch={() => {
                                    setSearchFocusRequest(
                                      (request) => request + 1,
                                    );
                                    document
                                      .getElementById("repository-tree-search")
                                      ?.focus();
                                  }}
                                />
                                {!compactFiles && (
                                  <Button
                                    size="icon-sm"
                                    onClick={() => setShowTree(false)}
                                    aria-label="Close file tree"
                                    aria-expanded={true}
                                    variant="outline"
                                  >
                                    <SidebarCollapseIcon data-icon="inline-start" />
                                  </Button>
                                )}
                              </div>
                              <TreeSlot key={rev} rev={rev}>
                                {/* The tree can mount after a resize while a file
                                  preview has active work. Keep its load local. */}
                                <Suspense
                                  fallback={
                                    <div className="notice" role="status">
                                      <Spinner /> Loading files…
                                    </div>
                                  }
                                >
                                  <RepositoryTree
                                    key={JSON.stringify([
                                      shared.scope,
                                      compactFiles,
                                    ])}
                                    storageKey={`crab.tree:${shared.scope}:${rev}`}
                                    repo={repo}
                                    rev={rev}
                                    activePath={
                                      path ? displayHex(path) : undefined
                                    }
                                    activePathHex={path || undefined}
                                    touchTargets={compactFiles}
                                    focusRequest={searchFocusRequest}
                                    onSelect={selectEntry}
                                  />
                                </Suspense>
                              </TreeSlot>
                            </FileTreePane>
                          )}
                          {dockTree && (
                            <PaneResizer
                              className="tree-resizer"
                              label="Resize file tree pane"
                              controls="repository-file-tree repository-file-content"
                              value={treePaneWidth}
                              min={MIN_TREE_PANE_WIDTH}
                              max={treePaneMax}
                              defaultValue={DEFAULT_TREE_PANE_WIDTH}
                              step={TREE_PANE_KEYBOARD_STEP}
                              unit="pixels"
                              valueText={`${treePaneWidth} pixels wide`}
                              onChange={setTreePaneWidth}
                            />
                          )}
                          <div
                            id="repository-file-content"
                            className={`code-main${kind === "Blob" ? " code-main-file" : ""}`}
                          >
                            {view === "create" ? (
                              canWrite && branch ? (
                                <CreateFile
                                  key={`${branch.name}:${path}`}
                                  repo={repo}
                                  branch={branch.name}
                                  expectedHead={branch.oid}
                                  directoryHex={
                                    kind === "Tree" ? path : parentHex(path)
                                  }
                                  theme={theme}
                                  codeThemes={codeThemes}
                                  onOpenTree={
                                    dockTree ? undefined : openFileTree
                                  }
                                />
                              ) : (
                                <div className="notice error" role="alert">
                                  Write access to a branch is required to create
                                  files.
                                </div>
                              )
                            ) : (
                              <>
                                {kind !== "Blob" && fileNavigation}
                                {kind === "Submodule" && latestCommit}
                                <Suspense
                                  fallback={
                                    <div className="notice" role="status">
                                      <Spinner /> Loading repository content…
                                    </div>
                                  }
                                >
                                  {kind === "Tree" ? (
                                    <Directory
                                      revision={navigationRevision ?? rev}
                                      key={`${rev}:${path}`}
                                      repo={repo}
                                      rev={rev}
                                      path={path}
                                      theme={theme}
                                      codeThemes={codeThemes}
                                      onEntry={selectEntry}
                                      header={latestCommit}
                                    />
                                  ) : kind === "Submodule" ? (
                                    <div className="notice">
                                      This entry points to a commit in a
                                      submodule.
                                    </div>
                                  ) : (
                                    <FileView
                                      reviewCsrf={
                                        account && !repo.archived
                                          ? csrf
                                          : undefined
                                      }
                                      key={`${rev}:${path}`}
                                      repo={repo}
                                      rev={rev}
                                      revision={navigationRevision ?? rev}
                                      blameView={view === "blame"}
                                      path={path}
                                      name={displayHex(path)}
                                      navigation={fileNavigation}
                                      header={latestCommit}
                                      theme={theme}
                                      codeThemes={codeThemes}
                                      write={
                                        canChangeFile
                                          ? {
                                              branch: branch.name,
                                            }
                                          : undefined
                                      }
                                    />
                                  )}
                                </Suspense>
                              </>
                            )}
                          </div>
                          {overview && (
                            <aside
                              className="repository-about"
                              aria-label="About this repository"
                            >
                              <div className="mb-3 flex items-center justify-between gap-2">
                                <h2 className="m-0!">About</h2>
                                {!publicReader &&
                                  (repo.can_admin || repo.can_maintain) &&
                                  !repo.archived && (
                                    <EditAboutDialog
                                      repo={repo}
                                      csrf={csrf}
                                      onRepositoryChanged={onRepositoryChanged}
                                    />
                                  )}
                              </div>
                              <p>
                                {repo.description || "No description provided."}
                              </p>
                              {repo.homepage && (
                                <div className="about-links mb-3">
                                  <a
                                    href={repo.homepage}
                                    target="_blank"
                                    rel="noopener noreferrer"
                                    className="font-medium text-foreground!"
                                  >
                                    <LinkIcon />
                                    <span className="truncate">
                                      {formatHomepageLabel(repo.homepage)}
                                    </span>
                                  </a>
                                </div>
                              )}
                              <TopicLinks names={repo.topics} />
                              {(repo.license || !publicReader) && (
                                <div className="about-links">
                                  {repo.license && (
                                    <span className="flex items-center gap-2 text-muted-foreground">
                                      <LawIcon /> {repo.license} license
                                    </span>
                                  )}
                                  {!publicReader && (
                                    <>
                                      <Link
                                        href={repoHref(repo, {
                                          view: "settings",
                                          section: "activity",
                                        })}
                                      >
                                        <HistoryIcon /> Activity
                                      </Link>
                                      <Link
                                        href={repoHref(repo, {
                                          view: "issues",
                                        })}
                                      >
                                        <IssueOpenedIcon /> Issues
                                      </Link>
                                    </>
                                  )}
                                </div>
                              )}
                              {!publicReader && (
                                <OverviewReleasesSection
                                  repo={repo}
                                  page={overviewReleases.data}
                                  canWrite={canWrite}
                                />
                              )}
                              {data.refs.some((ref) =>
                                ref.name.startsWith("refs/heads/"),
                              ) && (
                                <div className="about-section">
                                  <h3>Branches</h3>
                                  <div className="about-links">
                                    {data.refs
                                      .filter((ref) =>
                                        ref.name.startsWith("refs/heads/"),
                                      )
                                      .slice(0, 5)
                                      .map((ref) => (
                                        <Link
                                          key={ref.name}
                                          href={repoHref(repo, {
                                            rev: ref.name,
                                          })}
                                        >
                                          <GitBranchIcon />
                                          {ref.name.slice("refs/heads/".length)}
                                        </Link>
                                      ))}
                                  </div>
                                </div>
                              )}
                            </aside>
                          )}
                        </div>
                      </>
                    )}
                  </Suspense>
                </>
              ) : null
            }
          </Result>
        )}
      </div>
    </IssueSource.Provider>
  );
}

function OverviewReleasesSection({
  repo,
  page,
  canWrite,
}: {
  repo: Repository;
  page?: ReleasePage;
  canWrite: boolean;
}) {
  const items = page?.items ?? [];
  const latestPublished = items.find((item) => !item.draft && !item.prerelease);
  const featured: Release | undefined =
    latestPublished ?? items.find((item) => !item.draft) ?? items[0];
  const isLatest = Boolean(
    featured && latestPublished && featured.number === latestPublished.number,
  );
  const occurredAt = featured
    ? featured.draft
      ? featured.updated_at
      : (featured.published_at ?? featured.created_at)
    : 0;
  const remaining = featured ? Math.max(0, items.length - 1) : 0;

  return (
    <div className="about-section repo-about-releases">
      <h3 className="flex items-center gap-2">
        <Link href={repoHref(repo, { view: "releases" })}>Releases</Link>
        {items.length > 0 && (
          <span className="repo-about-count">
            {items.length}
            {page?.next ? "+" : ""}
          </span>
        )}
      </h3>
      {featured ? (
        <div className="grid gap-1.5 text-sm">
          <Link
            href={repoHref(repo, {
              view: "releases",
              release: featured.tag_name,
            })}
            className="flex items-start gap-2 font-medium text-foreground hover:text-primary"
          >
            <TagIcon className="mt-0.5 shrink-0 text-muted-foreground" />
            <span className="min-w-0 flex-1">
              <span className="flex flex-wrap items-center gap-1.5">
                <span className="truncate">
                  {featured.title || featured.tag_name}
                </span>
                {featured.draft ? (
                  <Badge variant="secondary">Draft</Badge>
                ) : isLatest ? (
                  <Badge className="release-badge-latest">Latest</Badge>
                ) : featured.prerelease ? (
                  <Badge variant="warning">Pre-release</Badge>
                ) : null}
              </span>
              <span className="block text-xs font-normal text-muted-foreground">
                {relativeDate(Math.floor(occurredAt / 1000))}
              </span>
            </span>
          </Link>
          {remaining > 0 && (
            <Link
              href={repoHref(repo, { view: "releases" })}
              className="text-xs text-muted-foreground hover:text-foreground"
            >
              + {remaining} release{remaining === 1 ? "" : "s"}
              {page?.next ? "+" : ""}
            </Link>
          )}
        </div>
      ) : (
        <div className="grid gap-1 text-xs text-muted-foreground">
          <span>No releases published</span>
          {canWrite && (
            <Link
              href={repoHref(repo, { view: "releases", action: "new" })}
              className="text-info hover:underline"
            >
              Create a new release
            </Link>
          )}
        </div>
      )}
    </div>
  );
}
