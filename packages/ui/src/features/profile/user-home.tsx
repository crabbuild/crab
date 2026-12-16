import {
  GitPullRequestIcon,
  HomeIcon,
  IssueOpenedIcon,
  OrganizationIcon,
  RepoForkedIcon,
  RepoIcon,
} from "@primer/octicons-react";
import { CalendarIcon, ClockIcon, PlusIcon } from "lucide-react";
import { useSubmission } from "@/components/discussion/hooks";
import { useMutation } from "@/components/discussion/mutations";
import { RelativeTime, timestamp } from "@/components/discussion/time";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { OrganizationAvatar, UserAvatar } from "@/components/ui/user-avatar";
import type { OrganizationMembershipEntry } from "@/features/organizations/choices";
import { useOrganizationDirectory } from "@/features/organizations/directory";
import {
  WorkResults,
  type WorkItem,
  type WorkPage,
} from "@/features/personal-work/results";
import { BrowseRepositories } from "@/features/repository/catalog-browse";
import { useRequest } from "@/lib/api";
import type {
  ActorProfile,
  AvatarConfig,
  OwnProfile,
  ReviewAvailability,
  Session,
} from "@/lib/contracts";
import { useMediaQuery } from "@/lib/media-query";
import { organizationHref } from "@/lib/organization-route";
import { repoHref } from "@/lib/repository-route";
import {
  buildContributionCalendar,
  groupContributionActivity,
  type ActivityMonthGroup,
  type ContributionCalendar,
  type PersonalRepoSummary,
} from "./contributions";

export interface UnclaimedPersonalProfile {
  handle: string;
  name: string;
  avatar?: AvatarConfig | null;
}

type ProfileTab = "overview" | "repositories" | "organizations" | "activity";

type RepositoriesPage = {
  repositories: PersonalRepoSummary[];
  next: string | null;
};

function tabHref(
  baseHref: string,
  tab: ProfileTab,
  legacyUuidRoute: boolean,
): string {
  if (tab === "overview") return baseHref;
  if (tab === "repositories" && legacyUuidRoute) {
    return `${baseHref}/repositories`;
  }
  return `${baseHref}?tab=${tab}`;
}

export function UserProfile({
  id,
  repositories: legacyRepositoriesTab = false,
  preloaded,
  unclaimed,
  handleRoute,
  session,
  csrf = "",
  avatar,
  url,
  onProfileClaimed,
}: {
  id?: string;
  repositories?: boolean;
  preloaded?: ActorProfile;
  unclaimed?: UnclaimedPersonalProfile;
  handleRoute?: string;
  session?: Session;
  csrf?: string;
  avatar?: AvatarConfig | null;
  url: URL;
  onProfileClaimed?: () => void;
}) {
  const actorState = useRequest<ActorProfile>(
    !unclaimed && !preloaded && id
      ? `/api/actors/${encodeURIComponent(id)}`
      : null,
  );
  const profile = preloaded ?? actorState.data;
  const authenticated = session?.authenticated ?? true;
  const ownProfile = useRequest<OwnProfile>(
    authenticated && !unclaimed ? "/api/profile" : null,
  );

  if (unclaimed) {
    return (
      <PersonalHomeView
        profile={null}
        unclaimed={unclaimed}
        baseHref={`/${encodeURIComponent(unclaimed.handle)}`}
        legacyUuidRoute={false}
        legacyRepositoriesTab={legacyRepositoriesTab}
        isOwn
        csrf={csrf}
        avatar={avatar ?? unclaimed.avatar ?? null}
        url={url}
        onProfileClaimed={onProfileClaimed}
      />
    );
  }

  if (profile) {
    const isOwn = Boolean(
      ownProfile.data?.profile && ownProfile.data.profile.id === profile.id,
    );
    const baseHref = handleRoute
      ? `/${encodeURIComponent(handleRoute)}`
      : `/-/users/${encodeURIComponent(profile.id)}`;
    return (
      <PersonalHomeView
        profile={profile}
        baseHref={baseHref}
        legacyUuidRoute={!handleRoute}
        legacyRepositoriesTab={legacyRepositoriesTab}
        isOwn={isOwn}
        csrf={csrf}
        avatar={
          isOwn
            ? (avatar ?? ownProfile.data?.avatar ?? profile.avatar ?? null)
            : (profile.avatar ?? null)
        }
        url={url}
      />
    );
  }

  return (
    <section className="account-profile">
      <Result state={actorState} timingLabel="Actor profile">
        {(loaded) => (
          <PersonalHomeView
            profile={loaded}
            baseHref={
              handleRoute
                ? `/${encodeURIComponent(handleRoute)}`
                : `/-/users/${encodeURIComponent(loaded.id)}`
            }
            legacyUuidRoute={!handleRoute}
            legacyRepositoriesTab={legacyRepositoriesTab}
            isOwn={Boolean(
              ownProfile.data?.profile &&
              ownProfile.data.profile.id === loaded.id,
            )}
            csrf={csrf}
            avatar={loaded.avatar ?? null}
            url={url}
          />
        )}
      </Result>
    </section>
  );
}

function PersonalHomeView({
  profile,
  unclaimed,
  baseHref,
  legacyUuidRoute,
  legacyRepositoriesTab,
  isOwn,
  csrf,
  avatar,
  url,
  onProfileClaimed,
}: {
  profile: ActorProfile | null;
  unclaimed?: UnclaimedPersonalProfile;
  baseHref: string;
  legacyUuidRoute: boolean;
  legacyRepositoriesTab: boolean;
  isOwn: boolean;
  csrf: string;
  avatar: AvatarConfig | null;
  url: URL;
  onProfileClaimed?: () => void;
}) {
  const compact = useMediaQuery("(max-width: 1023px)");
  const tabParam = url.searchParams.get("tab");
  const activeTab: ProfileTab =
    legacyRepositoriesTab || tabParam === "repositories"
      ? "repositories"
      : isOwn && tabParam === "organizations"
        ? "organizations"
        : isOwn && tabParam === "activity"
          ? "activity"
          : "overview";

  const displayName = profile?.name ?? unclaimed?.name ?? "";
  const displayHandle = profile?.handle ?? unclaimed?.handle ?? "";
  const displayAvatar = avatar ?? profile?.avatar ?? unclaimed?.avatar ?? null;

  const repoPreview = useRequest<RepositoriesPage>(
    unclaimed
      ? "/api/repos/personal?limit=6"
      : profile
        ? `/api/actors/${encodeURIComponent(profile.id)}/repositories?limit=6`
        : null,
  );
  const organizationDirectory = useOrganizationDirectory(undefined, isOwn);
  const organizations: OrganizationMembershipEntry[] = isOwn
    ? (organizationDirectory.data?.items ?? []).filter(
        (entry): entry is OrganizationMembershipEntry =>
          entry.kind === "member",
      )
    : [];
  const availability = useRequest<ReviewAvailability>(
    isOwn ? "/api/profile/review-availability" : null,
  );
  const authoredPulls = useRequest<WorkPage>(
    isOwn
      ? "/api/personal-work?kind=pull&relation=authored&state=all&limit=50"
      : null,
  );
  const authoredIssues = useRequest<WorkPage>(
    isOwn
      ? "/api/personal-work?kind=issue&relation=authored&state=all&limit=50"
      : null,
  );

  const claimMutation = useMutation(csrf, null);
  const claimSubmission = useSubmission();

  async function claimProfile() {
    if (!unclaimed || claimMutation.pending) return;
    const fields = { handle: unclaimed.handle, name: unclaimed.name };
    const created = await claimMutation.run<ActorProfile>(
      "/api/profile",
      "POST",
      {
        ...fields,
        request_id: claimSubmission(fields),
      },
    );
    if (!created) return;
    onProfileClaimed?.();
  }

  const personalRepos = repoPreview.data?.repositories ?? [];
  const workItems: WorkItem[] = [
    ...(authoredPulls.data?.items ?? []),
    ...(authoredIssues.data?.items ?? []),
  ];
  const calendar = buildContributionCalendar([
    ...workItems.map((item) => ({ timestampMs: item.created_at })),
    ...personalRepos
      .map((repo) => repo.created_at_ms ?? repo.metadata_updated_at_ms ?? 0)
      .filter((ts) => ts > 0)
      .map((timestampMs) => ({ timestampMs })),
  ]);
  const activityGroups = groupContributionActivity(workItems, personalRepos);

  const tabs: {
    id: ProfileTab;
    label: string;
    Icon: typeof HomeIcon;
    count?: number;
  }[] = [
    { id: "overview", label: "Overview", Icon: HomeIcon },
    {
      id: "repositories",
      label: "Repositories",
      Icon: RepoIcon,
      count: repoPreview.data
        ? personalRepos.length + (repoPreview.data.next ? 1 : 0)
        : undefined,
    },
    ...(isOwn
      ? [
          {
            id: "organizations" as const,
            label: "Organizations",
            Icon: OrganizationIcon,
            count: organizationDirectory.data
              ? organizations.length
              : undefined,
          },
          {
            id: "activity" as const,
            label: "Activity",
            Icon: GitPullRequestIcon,
          },
        ]
      : []),
  ];

  const hasExactRepoCount =
    repoPreview.data !== undefined && !repoPreview.data.next;

  return (
    <section aria-label="Personal home page">
      <div className="repo-header">
        <nav aria-label="User profile">
          {tabs.map(({ id, label, Icon, count }) => {
            const active = activeTab === id;
            return (
              <Link
                key={id}
                className={active ? "active" : ""}
                aria-current={active ? "page" : undefined}
                href={tabHref(baseHref, id, legacyUuidRoute)}
              >
                <Icon aria-hidden="true" className="text-muted-foreground" />
                <span>{label}</span>
                {count !== undefined && (
                  <span className="rounded-full bg-secondary px-2 py-0.5 text-xs font-medium text-secondary-foreground">
                    {id === "repositories" && repoPreview.data?.next
                      ? `${personalRepos.length}+`
                      : count}
                  </span>
                )}
              </Link>
            );
          })}
        </nav>
      </div>

      <div className="mx-auto w-full max-w-[1280px] px-(--page-gutter) py-(--page-block)">
        <div className="grid items-start gap-8 lg:grid-cols-[296px_minmax(0,1fr)]">
          <aside className="min-w-0" aria-label="Profile details">
            <div className="flex items-center gap-4 lg:block">
              <div className="shrink-0">
                <UserAvatar
                  name={displayHandle || displayName}
                  avatar={displayAvatar}
                  size={compact ? 72 : 260}
                  className="border border-border shadow-xs"
                />
              </div>
              <div className="min-w-0 wrap-anywhere lg:mt-4">
                <h1
                  dir="auto"
                  className="m-0 text-2xl font-semibold tracking-tight"
                >
                  {displayName}
                </h1>
                <p className="mt-0.5 mb-0 text-lg font-normal text-muted-foreground">
                  @{displayHandle}
                </p>
              </div>
            </div>

            <div className="mt-4 grid gap-2">
              {unclaimed ? (
                <>
                  <Button
                    type="button"
                    className="w-full"
                    disabled={claimMutation.pending}
                    onClick={() => void claimProfile()}
                  >
                    {claimMutation.pending
                      ? "Claiming profile…"
                      : `Claim @${unclaimed.handle}`}
                  </Button>
                  <Button asChild variant="outline" className="w-full">
                    <Link href="/-/profile">Customize in settings</Link>
                  </Button>
                  {claimMutation.error && (
                    <p role="alert" className="m-0 text-xs text-destructive">
                      {claimMutation.error}
                    </p>
                  )}
                </>
              ) : isOwn ? (
                <Button asChild variant="outline" className="w-full">
                  <Link href="/-/profile">Edit profile</Link>
                </Button>
              ) : null}
            </div>

            <ul className="mt-4 mb-0 grid list-none gap-2 p-0 text-sm text-muted-foreground">
              {profile && (
                <li className="flex items-center gap-2">
                  <CalendarIcon
                    className="size-4 shrink-0"
                    aria-hidden="true"
                  />
                  <span>Joined {timestamp(profile.created_at_ms)}</span>
                </li>
              )}
              {isOwn && (
                <li className="flex items-center gap-2">
                  <ClockIcon className="size-4 shrink-0" aria-hidden="true" />
                  {availability.data?.busy ? (
                    <Link
                      href="/-/settings/review-availability"
                      className="text-foreground hover:underline"
                    >
                      Busy for reviews
                    </Link>
                  ) : (
                    <Link
                      href="/-/settings/review-availability"
                      className="text-muted-foreground hover:text-foreground hover:underline"
                    >
                      Set review status
                    </Link>
                  )}
                </li>
              )}
              {hasExactRepoCount && (
                <li className="flex items-center gap-2">
                  <RepoIcon size={16} className="shrink-0" aria-hidden="true" />
                  <span>
                    {personalRepos.length}{" "}
                    {personalRepos.length === 1
                      ? "personal repository"
                      : "personal repositories"}
                  </span>
                </li>
              )}
            </ul>

            {isOwn && (
              <div className="mt-5 border-t pt-4">
                <div className="mb-2.5 flex items-center justify-between gap-2">
                  <h2 className="m-0 text-sm font-semibold text-foreground">
                    Organizations
                  </h2>
                  <Link
                    href="/-/organizations/new"
                    className="text-xs text-muted-foreground hover:text-foreground hover:underline"
                  >
                    New
                  </Link>
                </div>
                {organizations.length > 0 ? (
                  <ul className="m-0 flex list-none flex-wrap gap-2 p-0">
                    {organizations.map(({ organization }) => (
                      <li key={organization.id}>
                        <Link
                          href={organizationHref(organization)}
                          title={organization.name}
                          aria-label={organization.name}
                          className="inline-flex rounded-md transition-transform hover:scale-105"
                        >
                          <OrganizationAvatar
                            id={organization.id}
                            avatar={organization.avatar}
                            size={36}
                          />
                        </Link>
                      </li>
                    ))}
                  </ul>
                ) : (
                  <p className="m-0 text-xs text-muted-foreground">
                    Not a member of any organization yet.
                  </p>
                )}
              </div>
            )}
          </aside>

          <div className="grid min-w-0 gap-6">
            {activeTab === "overview" ? (
              <>
                {unclaimed && (
                  <section
                    aria-label="Profile enrollment"
                    className="flex flex-wrap items-center justify-between gap-3 rounded-lg border bg-card p-4"
                  >
                    <div className="min-w-0">
                      <p className="m-0 font-medium text-foreground">
                        @{unclaimed.handle} is ready to claim
                      </p>
                      <p className="mt-1 mb-0 text-sm text-muted-foreground">
                        Create your public profile so collaborators can find
                        your page at{" "}
                        <span className="font-mono">/{unclaimed.handle}</span>{" "}
                        and see your repositories.
                      </p>
                    </div>
                  </section>
                )}

                <section
                  aria-labelledby="profile-popular-repositories"
                  className="min-w-0"
                >
                  <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
                    <h2
                      id="profile-popular-repositories"
                      className="m-0 text-base font-semibold"
                    >
                      Popular repositories
                    </h2>
                    <div className="flex items-center gap-3">
                      <Link
                        className="text-sm"
                        href={tabHref(
                          baseHref,
                          "repositories",
                          legacyUuidRoute,
                        )}
                      >
                        View all repositories
                      </Link>
                      {isOwn && (
                        <Button asChild size="xs" variant="outline">
                          <Link href="/-/repositories/new">
                            <PlusIcon className="size-3.5" aria-hidden="true" />
                            New
                          </Link>
                        </Button>
                      )}
                    </div>
                  </div>

                  {repoPreview.loading ? (
                    <div
                      role="status"
                      className="flex items-center gap-2 rounded-lg border p-6 text-sm text-muted-foreground"
                    >
                      <Spinner /> Loading repositories…
                    </div>
                  ) : repoPreview.error ? (
                    <div className="rounded-lg border p-4 text-sm text-muted-foreground">
                      <p className="m-0">
                        Repositories could not be loaded right now.
                      </p>
                      <Button
                        type="button"
                        variant="outline"
                        size="xs"
                        className="mt-2"
                        onClick={repoPreview.retry}
                      >
                        Try again
                      </Button>
                    </div>
                  ) : personalRepos.length > 0 ? (
                    <ul
                      aria-label="Popular repositories"
                      className="m-0 grid list-none gap-4 p-0 sm:grid-cols-2"
                    >
                      {personalRepos.map((repo) => (
                        <li
                          key={repo.id}
                          className="grid min-w-0 content-between gap-3 rounded-lg border bg-card p-4"
                        >
                          <div className="grid min-w-0 gap-1.5">
                            <div className="flex min-w-0 flex-wrap items-center gap-2">
                              <RepoIcon
                                size={16}
                                aria-hidden="true"
                                className="shrink-0 text-muted-foreground"
                              />
                              <Link
                                href={repoHref(repo)}
                                className="min-w-0 font-semibold wrap-anywhere"
                              >
                                {repo.owner.toLowerCase() ===
                                displayHandle.toLowerCase()
                                  ? repo.name
                                  : `${repo.owner}/${repo.name}`}
                              </Link>
                              <Badge variant="outline">
                                {repo.visibility === "public"
                                  ? "Public"
                                  : "Private"}
                              </Badge>
                              {repo.fork && (
                                <Badge variant="outline" className="gap-1">
                                  <RepoForkedIcon
                                    size={12}
                                    aria-hidden="true"
                                  />
                                  Fork
                                </Badge>
                              )}
                              {repo.archived && (
                                <Badge variant="outline">Archived</Badge>
                              )}
                            </div>
                            {repo.description && (
                              <p
                                dir="auto"
                                className="m-0 line-clamp-2 text-sm wrap-anywhere text-muted-foreground"
                              >
                                {repo.description}
                              </p>
                            )}
                          </div>

                          <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-muted-foreground">
                            {repo.topics?.slice(0, 2).map((topic) => (
                              <span
                                key={topic}
                                className="rounded-full bg-secondary px-2 py-0.5 text-[11px] font-medium text-secondary-foreground"
                              >
                                {topic}
                              </span>
                            ))}
                            {repo.license && <span>{repo.license}</span>}
                            {repo.metadata_updated_at_ms !== undefined && (
                              <span>
                                Updated{" "}
                                <RelativeTime
                                  value={repo.metadata_updated_at_ms}
                                />
                              </span>
                            )}
                          </div>
                        </li>
                      ))}
                    </ul>
                  ) : (
                    <div className="rounded-lg border p-6 text-center text-sm text-muted-foreground">
                      <p className="m-0">
                        {isOwn
                          ? "You don’t have any personal repositories yet."
                          : "No repositories owned by this user are visible to you."}
                      </p>
                      {isOwn && (
                        <div className="mt-3 flex flex-wrap justify-center gap-2">
                          <Button asChild size="sm">
                            <Link href="/-/repositories/new">
                              New repository
                            </Link>
                          </Button>
                          <Button asChild size="sm" variant="outline">
                            <Link href="/-/repositories/import">
                              Import repository
                            </Link>
                          </Button>
                        </div>
                      )}
                    </div>
                  )}
                </section>

                {isOwn && (
                  <>
                    <ContributionHeatmap calendar={calendar} />
                    <ContributionTimeline
                      groups={activityGroups}
                      loading={authoredPulls.loading || authoredIssues.loading}
                    />
                  </>
                )}
              </>
            ) : activeTab === "repositories" ? (
              <BrowseRepositories
                url={url}
                scope={
                  unclaimed || !profile
                    ? { kind: "personal" }
                    : { kind: "profile", actor: profile.id }
                }
                actions={
                  isOwn ? (
                    <Button asChild size="sm">
                      <Link href="/-/repositories/new">
                        <PlusIcon className="size-3.5" aria-hidden="true" />
                        New
                      </Link>
                    </Button>
                  ) : undefined
                }
              />
            ) : activeTab === "organizations" ? (
              <section
                aria-labelledby="profile-organizations"
                className="grid gap-4"
              >
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <h2
                    id="profile-organizations"
                    className="m-0 text-base font-semibold"
                  >
                    Organizations
                  </h2>
                  <Button asChild size="sm" variant="outline">
                    <Link href="/-/organizations/new">New organization</Link>
                  </Button>
                </div>
                {organizations.length > 0 ? (
                  <ul className="m-0 grid list-none gap-3 p-0">
                    {organizations.map(({ organization, role }) => (
                      <li
                        key={organization.id}
                        className="flex flex-wrap items-center justify-between gap-3 rounded-lg border bg-card p-4"
                      >
                        <div className="flex min-w-0 items-center gap-3">
                          <OrganizationAvatar
                            id={organization.id}
                            avatar={organization.avatar}
                            size={40}
                          />
                          <div className="min-w-0">
                            <Link
                              href={organizationHref(organization)}
                              className="font-semibold wrap-anywhere"
                            >
                              {organization.name}
                            </Link>
                            <p className="m-0 font-mono text-xs text-muted-foreground">
                              @{organization.handle}
                            </p>
                          </div>
                        </div>
                        <Badge variant="outline">
                          {role === "owner" ? "Owner" : "Member"}
                        </Badge>
                      </li>
                    ))}
                  </ul>
                ) : (
                  <p className="m-0 rounded-lg border p-6 text-center text-sm text-muted-foreground">
                    You aren’t a member of any organizations yet.
                  </p>
                )}
              </section>
            ) : (
              <section
                aria-labelledby="profile-activity-tab"
                className="grid gap-5"
              >
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <h2
                    id="profile-activity-tab"
                    className="m-0 text-base font-semibold"
                  >
                    Recent activity
                  </h2>
                  <Button asChild size="sm" variant="outline">
                    <Link href="/-/work">Open My work</Link>
                  </Button>
                </div>
                <ContributionTimeline
                  groups={activityGroups}
                  loading={authoredPulls.loading || authoredIssues.loading}
                />
                {authoredPulls.data && (
                  <div className="grid gap-2">
                    <h3 className="m-0 text-sm font-semibold">
                      Recent pull requests
                    </h3>
                    <WorkResults
                      result={authoredPulls}
                      emptyMessage="You haven’t authored any pull requests yet."
                      sort="updated"
                      href={() =>
                        tabHref(baseHref, "activity", legacyUuidRoute)
                      }
                    />
                  </div>
                )}
              </section>
            )}
          </div>
        </div>
      </div>
    </section>
  );
}

const CONTRIBUTION_LEVEL_COLORS = [
  "var(--contrib-0)",
  "var(--contrib-1)",
  "var(--contrib-2)",
  "var(--contrib-3)",
  "var(--contrib-4)",
] as const;

function ContributionHeatmap({ calendar }: { calendar: ContributionCalendar }) {
  const cellSize = 11;
  const cellGap = 3;
  const pitch = cellSize + cellGap;
  const leftAxisWidth = 28;
  const topAxisHeight = 18;
  const svgWidth = leftAxisWidth + calendar.weeks.length * pitch;
  const svgHeight = topAxisHeight + 7 * pitch;
  const weekdayLabels = [
    { row: 1, label: "Mon" },
    { row: 3, label: "Wed" },
    { row: 5, label: "Fri" },
  ];

  return (
    <section aria-labelledby="contribution-graph-heading" className="min-w-0">
      <div className="mb-2 flex flex-wrap items-baseline justify-between gap-2">
        <h2
          id="contribution-graph-heading"
          className="m-0 text-base font-normal text-foreground"
        >
          <strong className="font-semibold">
            {calendar.total.toLocaleString()}
          </strong>{" "}
          {calendar.total === 1 ? "contribution" : "contributions"} in the last
          year
        </h2>
        <Link
          href="/-/work"
          className="text-xs text-muted-foreground hover:text-foreground hover:underline"
        >
          View My work
        </Link>
      </div>

      <div className="rounded-lg border bg-card p-3 sm:p-4">
        <div
          tabIndex={0}
          role="region"
          aria-label="Contribution calendar"
          className="overflow-x-auto rounded pb-1 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
        >
          <svg
            width={svgWidth}
            height={svgHeight}
            viewBox={`0 0 ${svgWidth} ${svgHeight}`}
            role="img"
            aria-label={`${calendar.total} contributions in the last year`}
            className="block max-w-none"
          >
            {calendar.months.map((month) => (
              <text
                key={`${month.label}-${month.weekIndex}`}
                x={leftAxisWidth + month.weekIndex * pitch}
                y={11}
                fontSize={10}
                fill="currentColor"
                className="text-muted-foreground"
              >
                {month.label}
              </text>
            ))}
            {weekdayLabels.map(({ row, label }) => (
              <text
                key={label}
                x={0}
                y={topAxisHeight + row * pitch + 9}
                fontSize={10}
                fill="currentColor"
                className="text-muted-foreground"
              >
                {label}
              </text>
            ))}
            {calendar.weeks.map((week, weekIndex) =>
              week.map((day, dayIndex) => (
                <rect
                  key={day.date}
                  x={leftAxisWidth + weekIndex * pitch}
                  y={topAxisHeight + dayIndex * pitch}
                  width={cellSize}
                  height={cellSize}
                  rx={2}
                  ry={2}
                  fill={CONTRIBUTION_LEVEL_COLORS[day.level]}
                  opacity={day.inWindow ? 1 : 0.35}
                >
                  <title>
                    {day.count === 0
                      ? `No contributions on ${day.date}`
                      : `${day.count} ${day.count === 1 ? "contribution" : "contributions"} on ${day.date}`}
                  </title>
                </rect>
              )),
            )}
          </svg>
        </div>

        <div className="mt-2 flex flex-wrap items-center justify-between gap-2 text-xs text-muted-foreground">
          <span>
            Counts authored pull requests, issues, and personal repositories.
          </span>
          <div className="flex items-center gap-1" aria-hidden="true">
            <span>Less</span>
            {CONTRIBUTION_LEVEL_COLORS.map((color, index) => (
              <span
                key={index}
                className="inline-block size-2.5 rounded-[2px]"
                style={{ backgroundColor: color }}
              />
            ))}
            <span>More</span>
          </div>
        </div>
      </div>
    </section>
  );
}

function ContributionTimeline({
  groups,
  loading,
}: {
  groups: ActivityMonthGroup[];
  loading: boolean;
}) {
  return (
    <section
      aria-labelledby="contribution-activity-heading"
      className="min-w-0"
    >
      <h2
        id="contribution-activity-heading"
        className="mb-3 text-base font-semibold"
      >
        Contribution activity
      </h2>

      {loading && groups.length === 0 ? (
        <p
          role="status"
          className="flex items-center gap-2 text-sm text-muted-foreground"
        >
          <Spinner /> Loading activity…
        </p>
      ) : groups.length === 0 ? (
        <p className="m-0 rounded-lg border p-6 text-center text-sm text-muted-foreground">
          No recorded pull request, issue, or repository activity yet.
        </p>
      ) : (
        <div className="grid gap-5">
          {groups.slice(0, 6).map((group) => (
            <div key={group.key} className="grid gap-3">
              <div className="flex items-center gap-3">
                <h3 className="m-0 text-xs font-semibold text-foreground">
                  {group.label}
                </h3>
                <div className="h-px flex-1 bg-border" />
              </div>

              <div className="relative ml-3 grid gap-4 border-l border-border pl-5">
                {group.pullRequests.total > 0 && (
                  <div className="relative grid gap-1.5">
                    <span className="absolute -left-[31px] flex size-5 items-center justify-center rounded-full border bg-background text-muted-foreground">
                      <GitPullRequestIcon size={12} aria-hidden="true" />
                    </span>
                    <p className="m-0 text-sm font-medium text-foreground">
                      Opened {group.pullRequests.total}{" "}
                      {group.pullRequests.total === 1
                        ? "pull request"
                        : "pull requests"}{" "}
                      in {group.pullRequests.repositories.length}{" "}
                      {group.pullRequests.repositories.length === 1
                        ? "repository"
                        : "repositories"}
                    </p>
                    <ul className="m-0 grid list-none gap-1 p-0 text-sm">
                      {group.pullRequests.repositories.map((entry) => (
                        <li
                          key={`${entry.owner}/${entry.name}`}
                          className="flex flex-wrap items-center justify-between gap-2"
                        >
                          <Link
                            href={repoHref({
                              owner: entry.owner,
                              name: entry.name,
                            })}
                          >
                            {entry.owner}/{entry.name}
                          </Link>
                          <div className="flex items-center gap-1.5 text-xs">
                            {Boolean(entry.merged) && (
                              <Badge variant="outline">
                                {entry.merged} merged
                              </Badge>
                            )}
                            {Boolean(entry.open) && (
                              <Badge variant="outline">{entry.open} open</Badge>
                            )}
                            {Boolean(entry.closed) && (
                              <Badge variant="outline">
                                {entry.closed} closed
                              </Badge>
                            )}
                          </div>
                        </li>
                      ))}
                    </ul>
                  </div>
                )}

                {group.issues.total > 0 && (
                  <div className="relative grid gap-1.5">
                    <span className="absolute -left-[31px] flex size-5 items-center justify-center rounded-full border bg-background text-muted-foreground">
                      <IssueOpenedIcon size={12} aria-hidden="true" />
                    </span>
                    <p className="m-0 text-sm font-medium text-foreground">
                      Opened {group.issues.total}{" "}
                      {group.issues.total === 1 ? "issue" : "issues"} in{" "}
                      {group.issues.repositories.length}{" "}
                      {group.issues.repositories.length === 1
                        ? "repository"
                        : "repositories"}
                    </p>
                    <ul className="m-0 grid list-none gap-1 p-0 text-sm">
                      {group.issues.repositories.map((entry) => (
                        <li
                          key={`${entry.owner}/${entry.name}`}
                          className="flex flex-wrap items-center justify-between gap-2"
                        >
                          <Link
                            href={repoHref({
                              owner: entry.owner,
                              name: entry.name,
                            })}
                          >
                            {entry.owner}/{entry.name}
                          </Link>
                          <span className="text-xs text-muted-foreground">
                            {entry.count}{" "}
                            {entry.count === 1 ? "issue" : "issues"}
                          </span>
                        </li>
                      ))}
                    </ul>
                  </div>
                )}

                {group.repositories.length > 0 && (
                  <div className="relative grid gap-1.5">
                    <span className="absolute -left-[31px] flex size-5 items-center justify-center rounded-full border bg-background text-muted-foreground">
                      <RepoIcon size={12} aria-hidden="true" />
                    </span>
                    <p className="m-0 text-sm font-medium text-foreground">
                      Created {group.repositories.length}{" "}
                      {group.repositories.length === 1
                        ? "repository"
                        : "repositories"}
                    </p>
                    <ul className="m-0 grid list-none gap-1 p-0 text-sm">
                      {group.repositories.map((repo) => (
                        <li key={repo.id}>
                          <Link href={repoHref(repo)}>
                            {repo.owner}/{repo.name}
                          </Link>
                        </li>
                      ))}
                    </ul>
                  </div>
                )}
              </div>
            </div>
          ))}
        </div>
      )}
    </section>
  );
}
