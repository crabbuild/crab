import { PlaygroundTrail } from "@/features/home/playground-trail";
import { FileCommandsProvider } from "@/features/repository/files/commands";
import { CredentialRecoveryProvider } from "@/features/profile/credential-recovery";
import {
  RequestIdentity,
  RequestSession,
  useRequestSession,
  useRequestLifetime,
  isStaleRequest,
} from "@/lib/request-lifetime";
import { GlobeIcon, PersonIcon, RepoIcon } from "@primer/octicons-react";
import { ForkCommandsProvider } from "@/features/repository/fork-commands";
import { ReleaseRecoveryProvider } from "@/features/releases/recovery";
import { ProjectCommandsProvider } from "@/features/projects/commands";
import { OrganizationProjects } from "@/features/projects/workspace";
import { AppearanceControl } from "@/app/theme/control";
import { ThemeSettingsContext } from "@/app/theme/settings";
import { GlobalHeader } from "@/app/global-header";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { SignIn } from "@/features/auth/sign-in";
import { HomeDashboard } from "@/features/home";
import { NewRepository } from "@/features/repository/create";
import { ImportRepository } from "@/features/repository/import";
import { RepositoryOwnerActions } from "@/features/repository/owner-actions";
import { PersonalWork } from "@/features/personal-work";
import { Notifications } from "@/features/notifications";
import { DiscussionSubscriptions } from "@/features/notifications/subscriptions";
import { WatchedRepositories } from "@/features/notifications/watched";
import {
  OrganizationPage,
  OrganizationInvitation,
} from "@/features/organizations";
import { OrganizationDirectory } from "@/features/organizations/directory";
import { NewOrganization } from "@/features/organizations/new";
import {
  matchOrganizationHandleRoute,
  matchOrganizationRoute,
  organizationHref,
  profileHref,
} from "@/lib/organization-route";
import type {
  ActorProfile,
  AvatarConfig,
  OrganizationView,
  OwnProfile,
  Session,
} from "@/lib/contracts";
import {
  TeamFeedback,
  useTeamCommands,
} from "@/features/organizations/teams/commands";
import {
  ProfileSettings,
  UserProfile,
  type SettingsSection,
} from "@/features/profile";
import { RepositoryPage } from "@/features/repository/page";
import { TransferPage } from "@/features/settings/transfer";
import { BrowseRepositories } from "@/features/repository/catalog-browse";
import {
  DiscussionCodeTheme,
  DiscussionCsrf,
  DiscussionRepository,
} from "@/components/discussion/repository-context";
import { navigate, useLocation, useRequest, type Repository } from "@/lib/api";
import { useBrowserPreference } from "@/lib/browser-preference";
import {
  codeThemeChoices,
  codeThemeFrom,
  codeThemeNamesFor,
  type CodeTheme,
} from "@/lib/code-theme";
import { repoHref, repositoryRoute } from "@/lib/repository-route";
import { lazy, Suspense, useEffect, useLayoutEffect, useState } from "react";
import crabMark from "../../../web/crab.optimized.svg";

const WorkspaceCodeSearch = lazy(
  () => import("@/features/repository/workspace-code-search"),
);
const DatasetCatalog = lazy(
  () => import("@/features/repository/datasets/catalog"),
);
const WorkSearch = lazy(() => import("@/features/personal-work/search"));
const codeThemes = [
  codeThemeFrom(null),
  ...(Object.keys(codeThemeChoices) as CodeTheme[]),
] as const;

async function loadCodeTheme(theme: CodeTheme) {
  const { preloadHighlighter } = await import("@pierre/diffs");
  await preloadHighlighter({
    themes: codeThemeNamesFor(theme),
    preferredHighlighter: "highlights",
    langs: ["text"],
  });
}

export function App() {
  const location = useLocation();
  const [theme, setTheme] = useBrowserPreference("crab-theme", [
    "auto",
    "light",
    "dark",
  ]);
  const [codeTheme, setCodeTheme] = useBrowserPreference(
    "crab-code-theme",
    codeThemes,
  );
  const [systemDark, setSystemDark] = useState(
    () => matchMedia("(prefers-color-scheme: dark)").matches,
  );
  useEffect(() => {
    const media = matchMedia("(prefers-color-scheme: dark)");
    const update = () => setSystemDark(media.matches);
    media.addEventListener("change", update);
    return () => media.removeEventListener("change", update);
  }, []);
  const selectCodeTheme = (next: CodeTheme) => {
    void loadCodeTheme(next).then(() => setCodeTheme(next));
  };
  const resolved = theme === "auto" ? (systemDark ? "dark" : "light") : theme;
  useLayoutEffect(() => {
    const root = document.documentElement;
    root.style.colorScheme = resolved;
    root.classList.toggle("dark", resolved === "dark");
    const browserTheme = document.querySelector<HTMLMetaElement>(
      'meta[name="theme-color"]',
    );
    if (browserTheme)
      browserTheme.content = getComputedStyle(document.body).backgroundColor;
    root.dataset.codeTheme = codeTheme;
    root.dataset.themeChanging = "";
    let settledFrame: number | undefined;
    const paintedFrame = requestAnimationFrame(() => {
      settledFrame = requestAnimationFrame(() => {
        delete root.dataset.themeChanging;
      });
    });
    return () => {
      cancelAnimationFrame(paintedFrame);
      if (settledFrame !== undefined) cancelAnimationFrame(settledFrame);
      delete root.dataset.themeChanging;
    };
  }, [codeTheme, resolved]);
  const url = new URL(location, window.location.origin);
  const codeSearch = url.pathname === "/-/code-search";
  const myWork = url.pathname === "/-/work";
  const workSearch = url.pathname === "/-/discussion-search";
  const inbox = url.pathname === "/-/notifications";
  const watched = url.pathname === "/-/notifications/watched";
  const subscriptions = url.pathname === "/-/notifications/subscriptions";
  const notifications = inbox || watched || subscriptions;
  const settingsSection: SettingsSection | undefined =
    url.pathname === "/-/profile" ||
    url.pathname === "/-/settings" ||
    url.pathname === "/-/settings/profile"
      ? "profile"
      : url.pathname === "/-/settings/account"
        ? "account"
        : url.pathname === "/-/settings/appearance"
          ? "appearance"
          : url.pathname === "/-/settings/notifications"
            ? "notifications"
            : url.pathname === "/-/settings/git-access"
              ? "git-access"
              : url.pathname === "/-/settings/tokens"
                ? "tokens"
                : url.pathname === "/-/settings/s3-keys"
                  ? "s3-keys"
                  : url.pathname === "/-/settings/organizations"
                    ? "organizations"
                    : url.pathname === "/-/settings/repositories"
                      ? "repositories"
                      : url.pathname === "/-/settings/saved-replies"
                        ? "saved-replies"
                        : url.pathname === "/-/settings/review-availability"
                          ? "review-availability"
                          : undefined;
  const profileSettings = settingsSection !== undefined;
  const actorRoute =
    /^\/-\/users\/([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})(\/repositories)?$/i.exec(
      url.pathname,
    );
  const allRepositories = url.pathname === "/-/repositories";
  const personalRepositories = url.pathname === "/-/repositories/personal";
  const publicRepositories = url.pathname === "/-/public";
  const datasets = url.pathname === "/-/datasets";
  const organizations = url.pathname === "/-/organizations";
  const newOrganization = url.pathname === "/-/organizations/new";
  const newRepository =
    url.pathname === "/-/repositories/new" || url.pathname === "/-/new";
  const importRepository =
    url.pathname === "/-/repositories/import" || url.pathname === "/-/import";
  const homeDashboard =
    url.pathname === "/" &&
    !url.searchParams.has("q") &&
    !url.searchParams.has("after");
  const repositoryCatalogPage =
    allRepositories ||
    personalRepositories ||
    publicRepositories ||
    (url.pathname === "/" && !homeDashboard);
  const transferId = /^\/-\/repository-transfers\/([0-9a-f-]{36})$/i.exec(
    url.pathname,
  )?.[1];
  const organizationRoute = matchOrganizationRoute(url.pathname);
  const organizationHandle =
    !profileSettings &&
    !actorRoute &&
    !allRepositories &&
    !personalRepositories &&
    !publicRepositories &&
    !datasets &&
    !transferId &&
    !organizationRoute &&
    !organizations &&
    !newOrganization &&
    !newRepository &&
    !importRepository &&
    !notifications &&
    !myWork &&
    !workSearch &&
    !codeSearch &&
    !homeDashboard &&
    !repositoryCatalogPage
      ? matchOrganizationHandleRoute(url.pathname)
      : undefined;
  const route =
    profileSettings ||
    actorRoute ||
    allRepositories ||
    personalRepositories ||
    publicRepositories ||
    datasets ||
    transferId ||
    organizationRoute ||
    organizationHandle ||
    organizations ||
    newOrganization ||
    newRepository ||
    importRepository ||
    notifications ||
    myWork ||
    workSearch ||
    codeSearch
      ? undefined
      : repositoryRoute(url);
  // Warm the viewer alongside the repository reads. A cold highlighter
  // can replace the code scrollport after its saved position is restored.
  const inRepository = !!route;
  useEffect(() => {
    if (inRepository) void loadCodeTheme(codeTheme);
  }, [inRepository, codeTheme]);
  const projectWorkspace = organizationRoute?.[2]?.startsWith("/projects")
    ? organizationRoute[1]
    : undefined;
  // Revalidate in place so a 401 from an individual endpoint while the
  // session stays active shows the request error instead of remounting in a loop.
  const [sessionCheck, setSessionCheck] = useState(0);
  const session = useRequest<Session>("/api/session", undefined, undefined, {
    revision: sessionCheck,
  });
  const authenticated = session.data?.authenticated;
  const teamAccount = !session.data?.authenticated
    ? null
    : session.data.mode === "local"
      ? "local"
      : session.data.user
        ? JSON.stringify([session.data.user.issuer, session.data.user.subject])
        : null;
  const transportSession = useRequestSession(
    teamAccount,
    session.data?.sign_in_id ?? null,
  );
  const captureSession = useRequestLifetime({ session: transportSession });
  // The organization page and the global header share one read of the
  // organization, so the header can name it like GitHub's breadcrumb.
  const organizationPage =
    organizationRoute && !organizationRoute[2]
      ? organizationRoute[1]
      : undefined;
  const organizationEndpoint = organizationPage
    ? `/api/organizations/${organizationPage}`
    : organizationHandle
      ? `/api/organizations/by-handle/${encodeURIComponent(organizationHandle)}`
      : null;
  const organizationView = useRequest<OrganizationView>(
    authenticated && organizationEndpoint ? organizationEndpoint : null,
    undefined,
    undefined,
    { identity: teamAccount, session: transportSession },
  );
  const viewedOrganization = organizationView.data?.organization;
  const lookupHandleActor = Boolean(
    authenticated &&
    organizationHandle &&
    !organizationView.loading &&
    !organizationView.data &&
    organizationView.status === 404,
  );
  const handleActor = useRequest<ActorProfile>(
    lookupHandleActor && organizationHandle
      ? `/api/actors/by-handle/${encodeURIComponent(organizationHandle)}`
      : null,
    undefined,
    undefined,
    { identity: teamAccount, session: transportSession },
  );
  const lookupUnclaimedHandle = Boolean(
    lookupHandleActor &&
    !handleActor.loading &&
    !handleActor.data &&
    handleActor.status === 404,
  );
  const unclaimedOwnProfile = useRequest<OwnProfile>(
    lookupUnclaimedHandle ? "/api/profile" : null,
    undefined,
    undefined,
    { identity: teamAccount, session: transportSession },
  );
  const unclaimedHandleMatch = Boolean(
    lookupUnclaimedHandle &&
    organizationHandle &&
    unclaimedOwnProfile.data &&
    !unclaimedOwnProfile.data.profile &&
    unclaimedOwnProfile.data.suggested_handle === organizationHandle,
  );
  const viewedUserHandle =
    handleActor.data?.handle ??
    (unclaimedHandleMatch ? organizationHandle : undefined);
  useLayoutEffect(() => {
    // At the top of the page the content already starts in view. Scrolling to
    // more of it would hide the header, always so on a phone.
    if (document.activeElement === document.body)
      document
        .getElementById("main")
        ?.focus({ preventScroll: window.scrollY === 0 });
  }, [location, authenticated]);
  const importAccount = teamAccount ?? "local";
  const teamCommands = useTeamCommands(
    session.data?.csrf ?? "",
    teamAccount,
    transportSession,
  );
  const [signingOut, setSigningOut] = useState(false);
  const [sessionError, setSessionError] = useState<string>();
  const [avatarState, setAvatarState] = useState<{
    account: string | null;
    avatar: AvatarConfig | null;
    session: string;
  }>();
  const currentAvatar =
    avatarState &&
    avatarState.account === teamAccount &&
    avatarState.session === transportSession.key
      ? avatarState.avatar
      : (session.data?.avatar ?? null);
  useEffect(() => {
    const expired = () => setSessionCheck((value) => value + 1);
    window.addEventListener("crab-session-expired", expired);
    return () => window.removeEventListener("crab-session-expired", expired);
  }, []);
  const catalog = useRequest<{ repositories: Repository[] }>(
    session.data?.authenticated && (inbox || subscriptions)
      ? "/api/repos"
      : null,
    undefined,
    undefined,
    { identity: teamAccount, session: transportSession },
  );
  const [importedRepository, setImportedRepository] =
    useState<Pick<Repository, "owner" | "name">>();
  const requestedRepository = route ?? importedRepository;
  const repositoryCatalog = useRequest<{
    repositories: Repository[];
    redirect?: Pick<Repository, "id" | "owner" | "name">;
  }>(
    session.data && requestedRepository
      ? `/api/repos?${new URLSearchParams({ owner: requestedRepository.owner, name: requestedRepository.name })}`
      : null,
    undefined,
    undefined,
    { identity: teamAccount, session: transportSession },
  );
  async function signOut() {
    const lifetime = captureSession();
    setSigningOut(true);
    setSessionError(undefined);
    try {
      const response = await lifetime.fetch("/auth/logout", {
        method: "POST",
        headers: { "X-CSRF-Token": session.data?.csrf ?? "" },
      });
      if (!response.ok)
        throw new Error("Sign-out failed. Reload and try again.");
      lifetime.check();
      // A full reload disposes all repository content held by the previous session.
      window.location.assign("/");
    } catch (error) {
      if (isStaleRequest(error) || !lifetime.current()) return;
      setSessionError(
        error instanceof Error ? error.message : "Sign-out failed",
      );
      setSigningOut(false);
    }
  }
  const expectedRepository = url.searchParams.get("repository_id");
  const renamed = repositoryCatalog.data?.redirect;
  useEffect(() => {
    if (
      !renamed ||
      !route ||
      (expectedRepository !== null && expectedRepository !== renamed.id)
    )
      return;
    const remainder = url.pathname.split("/").slice(3).join("/");
    const path = repoHref(renamed) + (remainder ? `/${remainder}` : "");
    window.location.replace(path + url.search + url.hash);
  }, [renamed, route, expectedRepository, url.pathname, url.search, url.hash]);
  const repo = repositoryCatalog.data?.repositories.find(
    (repo) =>
      repo.owner === route?.owner &&
      repo.name === route.name &&
      (expectedRepository === null || expectedRepository === repo.id),
  );
  const repositoryOwnership = useRequest<OrganizationView>(
    authenticated && repo?.organization_id
      ? `/api/organizations/${encodeURIComponent(repo.organization_id)}`
      : null,
    undefined,
    undefined,
    { identity: teamAccount, session: transportSession },
  ).data;
  const repositoryOrganization = repositoryOwnership?.organization;
  const publicView =
    publicRepositories ||
    datasets ||
    repo?.visibility === "public" ||
    Boolean(route && (repositoryCatalog.loading || renamed));
  useEffect(() => {
    if (authenticated === false && !publicView) {
      document.title = "Sign in to Crab";
      return;
    }
    if (datasets) {
      document.title = "Datasets · Crab";
      return;
    }
    document.title = repo
      ? `${repositoryOrganization?.name ?? repo.owner}/${repo.name} · Crab`
      : viewedOrganization
        ? `${viewedOrganization.name} · Crab`
        : handleActor.data
          ? `${handleActor.data.name} (${handleActor.data.handle}) · Crab`
          : unclaimedHandleMatch && organizationHandle
            ? `${session.data?.user?.name || organizationHandle} (${organizationHandle}) · Crab`
            : newOrganization
              ? "New organization · Crab"
              : organizations
                ? "Your organizations · Crab"
                : homeDashboard
                  ? "Dashboard · Crab"
                  : newRepository
                    ? "New repository · Crab"
                    : importRepository
                      ? "Import a repository · Crab"
                      : profileSettings
                        ? "Settings · Crab"
                        : subscriptions
                          ? "Subscriptions · Crab"
                          : watched
                            ? "Watched repositories · Crab"
                            : inbox
                              ? "Notifications · Crab"
                              : transferId
                                ? "Repository transfer · Crab"
                                : projectWorkspace
                                  ? "Projects · Crab"
                                  : codeSearch
                                    ? "Search code · Crab"
                                    : myWork
                                      ? "My work · Crab"
                                      : workSearch
                                        ? "Search issues and pull requests · Crab"
                                        : "Repositories · Crab";
  }, [
    authenticated,
    publicView,
    datasets,
    repo,
    homeDashboard,
    newRepository,
    importRepository,
    profileSettings,
    repositoryOrganization,
    watched,
    inbox,
    subscriptions,
    projectWorkspace,
    transferId,
    codeSearch,
    myWork,
    workSearch,
    viewedOrganization,
    handleActor.data,
    unclaimedHandleMatch,
    organizationHandle,
    session.data?.user?.name,
    newOrganization,
    organizations,
  ]);
  useEffect(() => {
    if (!importedRepository || url.pathname !== "/") return;
    if (
      repositoryCatalog.data?.repositories.some(
        ({ owner, name }) =>
          owner === importedRepository.owner &&
          name === importedRepository.name,
      )
    ) {
      navigate(repoHref(importedRepository));
      setImportedRepository(undefined);
    }
  }, [importedRepository, repositoryCatalog.data, url.pathname]);
  if (
    session.error ||
    session.loading ||
    !session.data ||
    (!authenticated && !publicView)
  ) {
    return (
      <main id="main" className="sign-in-page" tabIndex={-1}>
        <div className="sign-in-main">
          {session.error ? (
            <div className="notice error" role="alert">
              <h1>Unable to check your session</h1>
              <p>{session.error}</p>
              <Button variant="outline" onClick={session.retry}>
                Try again
              </Button>
            </div>
          ) : session.loading || !session.data ? (
            <div className="notice" role="status">
              <Spinner /> Checking your session…
            </div>
          ) : (
            <SignIn
              mode={session.data.mode}
              canSignUp={session.data.can_sign_up}
              url={url}
            />
          )}
        </div>
        <div className="sign-in-appearance">
          <AppearanceControl theme={theme} setTheme={setTheme} />
        </div>
      </main>
    );
  }

  return (
    <ThemeSettingsContext.Provider
      value={{ theme, setTheme, codeTheme, setCodeTheme: selectCodeTheme }}
    >
      <RequestIdentity value={teamAccount}>
        <RequestSession value={transportSession}>
          <ForkCommandsProvider
            key={transportSession.key}
            account={teamAccount}
            csrf={session.data?.csrf ?? ""}
          >
            <ReleaseRecoveryProvider
              key={transportSession.key}
              account={teamAccount}
              csrf={session.data?.csrf ?? ""}
            >
              <FileCommandsProvider
                key={transportSession.key}
                account={teamAccount}
                csrf={session.data?.csrf ?? ""}
              >
                <CredentialRecoveryProvider
                  key={transportSession.key}
                  account={teamAccount}
                  session={session.data}
                >
                  <ProjectCommandsProvider
                    csrf={session.data?.csrf ?? ""}
                    account={teamAccount}
                  >
                    <div className="app-shell" key={teamAccount}>
                      <a className="skip-link" href="#main">
                        Skip to content
                      </a>
                      <GlobalHeader
                        session={session.data}
                        avatar={currentAvatar}
                        url={url}
                        repo={repo}
                        repositoryOrganization={repositoryOrganization}
                        viewedOrganization={viewedOrganization}
                        discussionCodeTheme={{
                          theme: resolved,
                          codeThemes: codeThemeChoices[codeTheme].themes,
                        }}
                        contextLabel={
                          viewedOrganization
                            ? viewedOrganization.name
                            : viewedUserHandle
                              ? viewedUserHandle
                              : organizations || newOrganization
                                ? "Organizations"
                                : homeDashboard
                                  ? "Dashboard"
                                  : profileSettings
                                    ? "Settings"
                                    : projectWorkspace
                                      ? "Projects"
                                      : allRepositories ||
                                          personalRepositories ||
                                          publicRepositories ||
                                          newRepository ||
                                          importRepository
                                        ? "Repositories"
                                        : "Dashboard"
                        }
                        contextHref={
                          viewedOrganization
                            ? organizationHref(viewedOrganization)
                            : handleActor.data
                              ? profileHref(handleActor.data)
                              : unclaimedHandleMatch && organizationHandle
                                ? `/${encodeURIComponent(organizationHandle)}`
                                : organizations || newOrganization
                                  ? "/-/organizations"
                                  : homeDashboard
                                    ? "/"
                                    : profileSettings
                                      ? "/-/settings"
                                      : projectWorkspace
                                        ? `/-/organizations/${projectWorkspace}/projects`
                                        : allRepositories ||
                                            personalRepositories ||
                                            publicRepositories ||
                                            newRepository ||
                                            importRepository
                                          ? "/-/repositories"
                                          : "/"
                        }
                        notificationsActive={notifications}
                        theme={theme}
                        setTheme={setTheme}
                        signingOut={signingOut}
                        onSignOut={() => void signOut()}
                        catalogRepositories={
                          repositoryCatalog.data?.repositories ??
                          catalog.data?.repositories ??
                          []
                        }
                      />
                      <main id="main" tabIndex={-1}>
                        {!homeDashboard && <PlaygroundTrail url={url} />}
                        {(teamCommands.intent ||
                          teamCommands.failure ||
                          teamCommands.resolved ||
                          teamCommands.storageError) && (
                          <div className="mx-auto w-full max-w-6xl px-4 pt-5 sm:px-8">
                            <TeamFeedback commands={teamCommands} />
                          </div>
                        )}
                        {sessionError && (
                          <p className="notice error" role="alert">
                            {sessionError}
                          </p>
                        )}
                        {homeDashboard && authenticated ? (
                          <HomeDashboard
                            key={teamAccount}
                            session={session.data}
                            avatar={currentAvatar}
                            url={url}
                          />
                        ) : myWork ? (
                          <PersonalWork key={teamAccount} url={url} />
                        ) : workSearch ? (
                          <Suspense
                            fallback={
                              <p role="status" className="notice">
                                <Spinner /> Loading search…
                              </p>
                            }
                          >
                            <WorkSearch key={teamAccount} url={url} />
                          </Suspense>
                        ) : codeSearch ? (
                          <Suspense
                            fallback={
                              <p role="status" className="notice">
                                <Spinner /> Loading code search…
                              </p>
                            }
                          >
                            <WorkspaceCodeSearch key={teamAccount} url={url} />
                          </Suspense>
                        ) : subscriptions ? (
                          <DiscussionSubscriptions
                            key={teamAccount}
                            csrf={session.data.csrf ?? ""}
                            repositories={catalog.data?.repositories ?? []}
                            url={url}
                          />
                        ) : watched ? (
                          <WatchedRepositories
                            key={teamAccount}
                            csrf={session.data.csrf ?? ""}
                          />
                        ) : inbox ? (
                          <Notifications
                            key={teamAccount}
                            csrf={session.data.csrf ?? ""}
                            repositories={catalog.data?.repositories ?? []}
                            url={url}
                          />
                        ) : transferId ? (
                          <TransferPage
                            key={transferId}
                            id={transferId}
                            csrf={session.data.csrf ?? ""}
                          />
                        ) : newOrganization ? (
                          <NewOrganization
                            key={teamAccount}
                            csrf={session.data.csrf ?? ""}
                          />
                        ) : organizations ? (
                          <div className="px-4 py-6 sm:px-8">
                            <OrganizationDirectory
                              key={teamAccount}
                              csrf={session.data.csrf ?? ""}
                            />
                          </div>
                        ) : newRepository ? (
                          <NewRepository
                            key={`${teamAccount}:${url.searchParams.get("organization") ?? "personal"}`}
                            session={session.data}
                            avatar={currentAvatar}
                            url={url}
                          />
                        ) : importRepository ? (
                          <ImportRepository
                            key={`${teamAccount}:${url.searchParams.get("organization") ?? "personal"}:${url.searchParams.get("import") ?? ""}`}
                            session={session.data}
                            avatar={currentAvatar}
                            url={url}
                          />
                        ) : organizationRoute || organizationHandle ? (
                          <>
                            {organizationRoute?.[2]?.startsWith("/projects") ? (
                              <OrganizationProjects
                                key={`${teamAccount}:${organizationRoute[1]}`}
                                organization={organizationRoute[1]}
                                project={organizationRoute[3]}
                                url={url}
                              />
                            ) : organizationRoute?.[2] ? (
                              <OrganizationInvitation
                                key={`${teamAccount}:${organizationRoute[1]}`}
                                id={organizationRoute[1]}
                                csrf={session.data.csrf ?? ""}
                              />
                            ) : organizationHandle && lookupHandleActor ? (
                              handleActor.loading ||
                              (lookupUnclaimedHandle &&
                                unclaimedOwnProfile.loading) ? (
                                <p role="status" className="notice">
                                  <Spinner /> Loading…
                                </p>
                              ) : handleActor.data ? (
                                <UserProfile
                                  key={`${teamAccount}:${handleActor.data.id}`}
                                  id={handleActor.data.id}
                                  preloaded={handleActor.data}
                                  handleRoute={organizationHandle}
                                  session={session.data}
                                  csrf={session.data.csrf ?? ""}
                                  avatar={currentAvatar}
                                  url={url}
                                />
                              ) : unclaimedHandleMatch ? (
                                <UserProfile
                                  key={`${teamAccount}:unclaimed:${organizationHandle}`}
                                  unclaimed={{
                                    handle: organizationHandle,
                                    name:
                                      session.data.user?.name ||
                                      organizationHandle,
                                    avatar:
                                      currentAvatar ??
                                      unclaimedOwnProfile.data?.avatar ??
                                      null,
                                  }}
                                  handleRoute={organizationHandle}
                                  session={session.data}
                                  csrf={session.data.csrf ?? ""}
                                  avatar={currentAvatar}
                                  url={url}
                                  onProfileClaimed={() => {
                                    handleActor.retry();
                                    unclaimedOwnProfile.retry();
                                  }}
                                />
                              ) : handleActor.status === 404 ? (
                                <div className="notice error" role="alert">
                                  <h1>Page not found</h1>
                                  <p>
                                    We couldn’t find an organization or user
                                    named @{organizationHandle}.
                                  </p>
                                  <Link href="/">Back to home</Link>
                                </div>
                              ) : (
                                <Result
                                  state={handleActor}
                                  timingLabel="Profile"
                                >
                                  {() => null}
                                </Result>
                              )
                            ) : (
                              <OrganizationPage
                                commands={teamCommands}
                                key={`${teamAccount}:${organizationHandle ?? organizationRoute?.[1]}`}
                                own={organizationView}
                                url={url}
                                csrf={session.data.csrf ?? ""}
                              />
                            )}
                          </>
                        ) : profileSettings ? (
                          <ProfileSettings
                            session={session.data}
                            avatar={currentAvatar}
                            onAvatarSaved={(next) =>
                              setAvatarState({
                                account: teamAccount,
                                session: transportSession.key,
                                avatar: next,
                              })
                            }
                            csrf={session.data.csrf ?? ""}
                            suggestedName={session.data.user?.name ?? ""}
                            section={settingsSection}
                            url={url}
                            theme={theme}
                            setTheme={setTheme}
                            codeTheme={codeTheme}
                            setCodeTheme={selectCodeTheme}
                            signingOut={signingOut}
                            onSignOut={() => void signOut()}
                          />
                        ) : actorRoute ? (
                          <UserProfile
                            key={`${teamAccount}:${actorRoute[1]}`}
                            id={actorRoute[1]}
                            repositories={Boolean(actorRoute[2])}
                            session={session.data}
                            csrf={session.data.csrf ?? ""}
                            avatar={currentAvatar}
                            url={url}
                          />
                        ) : datasets ? (
                          <Suspense
                            fallback={
                              <p role="status" className="notice">
                                <Spinner /> Loading datasets…
                              </p>
                            }
                          >
                            <DatasetCatalog
                              account={teamAccount}
                              key={url.searchParams.get("q") ?? ""}
                              url={url}
                            />
                          </Suspense>
                        ) : !repositoryCatalogPage && !route ? (
                          <div className="notice error" role="alert">
                            <h1>Page not found</h1>
                            <Link href="/">Back to repositories</Link>
                          </div>
                        ) : repositoryCatalogPage ? (
                          <div className="catalog">
                            <div className="section-heading">
                              <h1>
                                {publicRepositories
                                  ? "Public repositories"
                                  : personalRepositories
                                    ? "Personal repositories"
                                    : "Repositories"}
                              </h1>
                              <Button asChild variant="outline" size="sm">
                                <Link href="/-/datasets">Browse datasets</Link>
                              </Button>
                              {authenticated && !publicRepositories && (
                                <RepositoryOwnerActions
                                  key={importAccount}
                                  account={importAccount}
                                  personal={personalRepositories}
                                />
                              )}
                            </div>
                            {authenticated && (
                              <nav
                                aria-label="Repository ownership"
                                className="mb-5 flex flex-wrap gap-2 border-b pb-3"
                              >
                                <Button
                                  asChild
                                  variant={
                                    personalRepositories || publicRepositories
                                      ? "ghost"
                                      : "secondary"
                                  }
                                >
                                  <Link
                                    href="/-/repositories"
                                    aria-current={
                                      personalRepositories || publicRepositories
                                        ? undefined
                                        : "page"
                                    }
                                  >
                                    <RepoIcon
                                      data-icon="inline-start"
                                      aria-hidden="true"
                                    />
                                    All accessible
                                  </Link>
                                </Button>
                                <Button
                                  asChild
                                  variant={
                                    personalRepositories ? "secondary" : "ghost"
                                  }
                                >
                                  <Link
                                    href="/-/repositories/personal"
                                    aria-current={
                                      personalRepositories ? "page" : undefined
                                    }
                                  >
                                    <PersonIcon
                                      data-icon="inline-start"
                                      aria-hidden="true"
                                    />
                                    Personal
                                  </Link>
                                </Button>
                                <Button
                                  asChild
                                  variant={
                                    publicRepositories ? "secondary" : "ghost"
                                  }
                                >
                                  <Link
                                    href="/-/public"
                                    aria-current={
                                      publicRepositories ? "page" : undefined
                                    }
                                  >
                                    <GlobeIcon
                                      data-icon="inline-start"
                                      aria-hidden="true"
                                    />
                                    Public
                                  </Link>
                                </Button>
                              </nav>
                            )}
                            <BrowseRepositories
                              url={url}
                              scope={
                                publicRepositories
                                  ? { kind: "public" }
                                  : personalRepositories
                                    ? { kind: "personal" }
                                    : {
                                        kind: "all",
                                        subject: session.data.user?.subject,
                                      }
                              }
                            />
                          </div>
                        ) : (
                          <Result
                            state={repositoryCatalog}
                            timingLabel="Repository catalog"
                          >
                            {() =>
                              repo && route ? (
                                <DiscussionRepository.Provider value={repo}>
                                  <DiscussionCsrf.Provider
                                    value={session.data?.csrf ?? ""}
                                  >
                                    <DiscussionCodeTheme.Provider
                                      value={{
                                        theme: resolved,
                                        codeThemes:
                                          codeThemeChoices[codeTheme].themes,
                                      }}
                                    >
                                      <RepositoryPage
                                        key={repo.id}
                                        signInId={
                                          session.data?.sign_in_id ?? null
                                        }
                                        route={route}
                                        repo={repo}
                                        ownership={repositoryOwnership}
                                        url={url}
                                        theme={resolved}
                                        codeThemes={
                                          codeThemeChoices[codeTheme].themes
                                        }
                                        csrf={session.data?.csrf ?? ""}
                                        identity={session.data?.user ?? null}
                                        account={teamAccount}
                                        onRepositoryChanged={() => {
                                          catalog.retry();
                                          repositoryCatalog.retry();
                                        }}
                                      />
                                    </DiscussionCodeTheme.Provider>
                                  </DiscussionCsrf.Provider>
                                </DiscussionRepository.Provider>
                              ) : (
                                <div className="notice">
                                  <h1>Repository not found</h1>
                                  <Link href="/">Back to repositories</Link>
                                </div>
                              )
                            }
                          </Result>
                        )}
                      </main>
                      <footer className="site-footer">
                        <Link
                          className="footer-brand"
                          href="/"
                          aria-label="Crab repositories"
                        >
                          <img
                            className="footer-brand-mark"
                            src={crabMark}
                            alt=""
                          />
                          <strong>Crab</strong>
                        </Link>
                        <span className="footer-divider" aria-hidden="true">
                          ·
                        </span>
                        <span className="footer-tagline">
                          Git for any file at any scale
                        </span>
                      </footer>
                    </div>
                  </ProjectCommandsProvider>
                </CredentialRecoveryProvider>
              </FileCommandsProvider>
            </ReleaseRecoveryProvider>
          </ForkCommandsProvider>
        </RequestSession>
      </RequestIdentity>
    </ThemeSettingsContext.Provider>
  );
}
