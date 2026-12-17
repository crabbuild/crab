import { useRequestLifetime, isStaleRequest } from "@/lib/request-lifetime";
import { Disclosure } from "@/components/ui/collapsible";
import { Badge } from "@/components/ui/badge";
import {
  InputGroup,
  InputGroupInput,
  InputGroupAddon,
} from "@/components/ui/input-group";
import { Button } from "@/components/ui/button";
import { useBrowserPreference } from "@/lib/browser-preference";
import { useMediaQuery } from "@/lib/media-query";
import {
  Tooltip,
  TooltipContent,
  TooltipTrigger,
} from "@/components/ui/tooltip";
import { repoHref, repositoryRoute } from "@/lib/repository-route";
import { useLayoutEffect, useRef, useState, type ReactNode } from "react";

import { PanelLeftCloseIcon, PanelLeftOpenIcon } from "lucide-react";
import {
  ChevronLeftIcon,
  DownloadIcon,
  GitCommitIcon,
  ListUnorderedIcon,
  PencilIcon,
  SearchIcon,
  TagIcon,
  TrashIcon,
} from "@primer/octicons-react";
import {
  endpoint,
  navigate,
  useRequest,
  type Refs,
  type Repository,
} from "@/lib/api";
import { DiscussionMarkdown } from "@/components/discussion/markdown";
import { EditRelease } from "./form";
import { NewRelease } from "./create";
import { mutateRelease, type Release, type ReleasePage } from "./api";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { formatBytes, relativeDate, short } from "@/lib/format";

function timestamp(value: number) {
  return new Date(value).toLocaleString(undefined, {
    dateStyle: "medium",
    timeStyle: "short",
  });
}

function authorInitial(name: string) {
  const trimmed = name.trim();
  return trimmed ? trimmed.charAt(0).toUpperCase() : "?";
}

function latestPublishedNumber(items: Release[]) {
  return items.find((item) => !item.draft && !item.prerelease)?.number;
}

function ReleaseSearchForm({
  repo,
  query,
}: {
  repo: Repository;
  query: string;
}) {
  const [search, setSearch] = useState(query);
  return (
    <form
      role="search"
      aria-label="Search releases"
      className="release-search-form"
      onSubmit={(event) => {
        event.preventDefault();
        navigate(
          repoHref(repo, {
            view: "releases",
            query: search.trim() || undefined,
          }),
        );
      }}
    >
      <InputGroup>
        <InputGroupAddon>
          <SearchIcon aria-hidden="true" />
        </InputGroupAddon>
        <InputGroupInput
          aria-label="Find a release"
          placeholder="Find a release"
          value={search}
          maxLength={256}
          onChange={(event) => setSearch(event.target.value)}
        />
      </InputGroup>
    </form>
  );
}

function ReleaseMetaRow({
  repo,
  release,
}: {
  repo: Repository;
  release: Release;
}) {
  const occurredAt = release.draft
    ? release.updated_at
    : (release.published_at ?? release.created_at);
  return (
    <div className="release-meta-row">
      <span className="release-meta-item">
        <span className="release-author-avatar" aria-hidden="true">
          {authorInitial(release.author)}
        </span>
        <strong>{release.author}</strong>{" "}
        <span>{release.draft ? "drafted this" : "released this"}</span>{" "}
        <time
          dateTime={new Date(occurredAt).toISOString()}
          title={timestamp(occurredAt)}
        >
          {relativeDate(Math.floor(occurredAt / 1000))}
        </time>
      </span>
      <span className="release-meta-item release-meta-ref">
        <TagIcon aria-hidden="true" />
        {release.draft ? (
          <span>{release.tag_name}</span>
        ) : (
          <Link href={repoHref(repo, { view: "tags" })}>
            {release.tag_name}
          </Link>
        )}
      </span>
      <span className="release-meta-item release-meta-ref">
        <GitCommitIcon aria-hidden="true" />
        <Link
          href={repoHref(repo, {
            view: "commit",
            rev: release.target_oid,
          })}
        >
          {short(release.target_oid)}
        </Link>
      </span>
    </div>
  );
}

function SourceArchive({
  repo,
  release,
}: {
  repo: Repository;
  release: Release;
}) {
  const assets = release.assets ?? [];
  const totalCount = assets.length + (release.draft ? 0 : 1);
  if (totalCount === 0) return null;
  return (
    <Disclosure
      className="release-assets"
      expanded={!release.draft || assets.length > 0}
      summary={
        <>
          Assets <span>{totalCount}</span>
        </>
      }
    >
      {!release.draft && (
        <a
          href={endpoint(repo, "archive", {
            rev: `refs/tags/${release.tag_name}`,
          })}
          download={`${repo.name}-${release.tag_name}.zip`}
        >
          <DownloadIcon aria-hidden="true" />
          <span className="release-asset-name">Source code (zip)</span>
        </a>
      )}
      {assets.map((asset) => (
        <a
          key={asset.id}
          href={endpoint(
            repo,
            `releases/${release.number}/assets/${encodeURIComponent(asset.id)}`,
          )}
          download={asset.name}
        >
          <DownloadIcon aria-hidden="true" />
          <span className="release-asset-name">{asset.name}</span>
          <small className="release-asset-meta">
            {asset.content_type} · {formatBytes(asset.size)}
          </small>
        </a>
      ))}
    </Disclosure>
  );
}

function ReleaseCard({
  repo,
  release,
  isLatest = false,
  manage,
}: {
  repo: Repository;
  release: Release;
  isLatest?: boolean;
  manage?: { edit: () => void; remove: () => Promise<void> };
}) {
  const [confirming, setConfirming] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [error, setError] = useState<string>();
  const capture = useRequestLifetime({
    scope: `${repo.id}:${release.number}`,
    route: true,
    reset: () => {
      setDeleting(false);
      setError(undefined);
    },
  });
  return (
    <article className="panel release-card">
      <div className="release-content">
        <header>
          <div className="min-w-0 flex-1">
            <div className="release-title-row">
              <h3>
                <Link
                  href={repoHref(repo, {
                    view: "releases",
                    release: release.tag_name,
                  })}
                >
                  {release.title}
                </Link>
              </h3>
              {release.draft && <Badge variant="secondary">Draft</Badge>}
              {!release.draft && isLatest && (
                <Badge className="release-badge-latest">Latest</Badge>
              )}
              {release.prerelease && (
                <Badge variant="warning">Pre-release</Badge>
              )}
            </div>
            <ReleaseMetaRow repo={repo} release={release} />
          </div>
          {manage && (
            <div className="release-header-actions">
              <Button
                aria-label={`Edit ${release.title}`}
                title="Edit release"
                size="icon-sm"
                variant="outline"
                onClick={manage.edit}
              >
                <PencilIcon data-icon="inline-start" aria-hidden="true" />
              </Button>
              <Button
                aria-label={`Delete ${release.title}`}
                title="Delete release"
                size="icon-sm"
                variant="outline"
                className="release-delete-btn"
                onClick={() => {
                  setError(undefined);
                  setConfirming(true);
                }}
              >
                <TrashIcon data-icon="inline-start" aria-hidden="true" />
              </Button>
            </div>
          )}
        </header>
        {confirming && manage && (
          <div className="release-delete-confirm">
            <div>
              <strong>Delete this release?</strong>
              <span>
                The release notes will be removed.{" "}
                {release.draft
                  ? "No Git tag will be published."
                  : `Tag ${release.tag_name} will remain available to Git clients.`}
              </span>
              {error && (
                <span className="release-delete-error" role="alert">
                  {error}
                </span>
              )}
            </div>
            <div>
              <Button
                variant="outline"
                size="sm"
                disabled={deleting}
                onClick={() => {
                  setConfirming(false);
                  setError(undefined);
                }}
              >
                Cancel
              </Button>
              <Button
                size="sm"
                variant="destructive"
                disabled={deleting}
                onClick={async () => {
                  const lifetime = capture();
                  setDeleting(true);
                  setError(undefined);
                  try {
                    await lifetime.read(() => manage.remove());
                  } catch (failure) {
                    if (isStaleRequest(failure) || !lifetime.current()) return;
                    setError(
                      failure instanceof Error
                        ? failure.message
                        : "The release could not be deleted",
                    );
                    setDeleting(false);
                  }
                }}
              >
                {deleting ? "Deleting…" : "Delete this release"}
              </Button>
            </div>
          </div>
        )}
        <DiscussionMarkdown>{release.body}</DiscussionMarkdown>
        {(!release.draft || (release.assets?.length ?? 0) > 0) && (
          <footer>
            <SourceArchive repo={repo} release={release} />
          </footer>
        )}
      </div>
    </article>
  );
}

function ReleaseShell({
  repo,
  items,
  selectedTag,
  title,
  controls,
  children,
}: {
  repo: Repository;
  items?: Release[];
  selectedTag?: string;
  title?: ReactNode;
  controls?: ReactNode;
  children: ReactNode;
}) {
  const sidebarElement = useRef<HTMLElement>(null);
  const compact = useMediaQuery("(max-width: 640px)");
  const [sidebar, setSidebar] = useBrowserPreference("crab-release-sidebar", [
    "expanded",
    "collapsed",
  ] as const);
  const collapsed = !compact && sidebar === "collapsed";
  const toggle = collapsed ? "Expand sidebar" : "Collapse sidebar";
  const ToggleIcon = collapsed ? PanelLeftOpenIcon : PanelLeftCloseIcon;

  useLayoutEffect(() => {
    const element = sidebarElement.current;
    if (!element || compact) return;
    // Measure sticky position so the collapse button remains pinned in the viewport.
    const update = () => {
      const top = Math.max(0, element.getBoundingClientRect().top);
      element.style.setProperty(
        "--release-sidebar-height",
        `${Math.max(200, innerHeight - top)}px`,
      );
    };
    update();
    const observer = new ResizeObserver(update);
    observer.observe(document.body);
    window.addEventListener("resize", update);
    window.addEventListener("scroll", update, { passive: true });
    return () => {
      observer.disconnect();
      window.removeEventListener("resize", update);
      window.removeEventListener("scroll", update);
    };
  }, [compact]);

  const navItems = [
    {
      label: "Releases",
      href: repoHref(repo, { view: "releases" }),
      active: true,
    },
    {
      label: "Tags",
      href: repoHref(repo, { view: "tags" }),
      active: false,
    },
  ];

  return (
    <section className="releases-page">
      <div
        className="release-shell"
        data-sidebar={compact ? undefined : sidebar}
      >
        <aside
          ref={sidebarElement}
          className="release-sidebar"
          aria-label="Release navigation"
        >
          <nav className="release-sidebar-nav" aria-label="Releases and tags">
            {navItems.map(({ label, href, active }) => (
              <Tooltip key={label}>
                <TooltipTrigger asChild>
                  <Link
                    className={active ? "active" : undefined}
                    aria-label={label}
                    aria-current={active ? "page" : undefined}
                    href={href}
                  >
                    <TagIcon
                      size={16}
                      className="size-4 shrink-0"
                      aria-hidden="true"
                    />
                    <span className="release-sidebar-label">{label}</span>
                  </Link>
                </TooltipTrigger>
                {collapsed && (
                  <TooltipContent side="right">{label}</TooltipContent>
                )}
              </Tooltip>
            ))}
          </nav>
          {!collapsed && items && items.length > 0 && (
            <div className="release-index" aria-label="Release list">
              <h3>
                <ListUnorderedIcon aria-hidden="true" />
                Release list
              </h3>
              {items.map((release, index) => {
                const active = selectedTag
                  ? release.tag_name === selectedTag
                  : index === 0;
                return (
                  <Link
                    key={release.number}
                    className={active ? "active" : undefined}
                    href={repoHref(repo, {
                      view: "releases",
                      release: release.tag_name,
                    })}
                  >
                    {release.tag_name}
                  </Link>
                );
              })}
            </div>
          )}
          {!compact && (
            <Tooltip>
              <TooltipTrigger asChild>
                <Button
                  type="button"
                  variant="ghost"
                  size="lg"
                  className="release-sidebar-toggle h-11"
                  aria-label={toggle}
                  aria-expanded={!collapsed}
                  onClick={() =>
                    setSidebar(collapsed ? "expanded" : "collapsed")
                  }
                >
                  <ToggleIcon data-icon="inline-start" aria-hidden="true" />
                  <span className="release-sidebar-label">{toggle}</span>
                </Button>
              </TooltipTrigger>
              {collapsed && (
                <TooltipContent side="right">{toggle}</TooltipContent>
              )}
            </Tooltip>
          )}
        </aside>
        <div className="release-main">
          {(title || controls) && (
            <div className="release-main-header">
              <div className="release-main-title">{title}</div>
              {controls && (
                <div className="release-main-controls">{controls}</div>
              )}
            </div>
          )}
          {children}
        </div>
      </div>
    </section>
  );
}

function ReleaseList({
  repo,
  before,
  csrf,
  canManage,
  query,
}: {
  repo: Repository;
  before?: string;
  csrf: string;
  canManage: boolean;
  query: string;
}) {
  const capture = useRequestLifetime({ scope: repo.id, route: true });
  const releases = useRequest<ReleasePage>(
    endpoint(repo, "releases", { before, limit: "20", query }),
  );
  const items = releases.data?.items;
  const latestNumber =
    !before && !query && items ? latestPublishedNumber(items) : undefined;
  return (
    <ReleaseShell
      repo={repo}
      items={items}
      title={<h2>Releases</h2>}
      controls={
        <>
          {canManage && (
            <Link
              className="button-link"
              href={repoHref(repo, { view: "releases", action: "new" })}
            >
              Draft a new release
            </Link>
          )}
          <ReleaseSearchForm key={query} repo={repo} query={query} />
        </>
      }
    >
      <Result state={releases}>
        {(page) => (
          <>
            {page.items.length ? (
              <div className="release-list">
                {page.items.map((release) => (
                  <ReleaseCard
                    key={release.number}
                    repo={repo}
                    release={release}
                    isLatest={release.number === latestNumber}
                    manage={
                      canManage
                        ? {
                            edit: () =>
                              navigate(
                                repoHref(repo, {
                                  view: "releases",
                                  release: release.tag_name,
                                  action: "edit",
                                }),
                              ),
                            remove: async () => {
                              const lifetime = capture();
                              await mutateRelease(
                                repo,
                                csrf,
                                release,
                                "DELETE",
                                { version: release.version },
                                lifetime,
                              );
                              lifetime.check();
                              releases.retry();
                            },
                          }
                        : undefined
                    }
                  />
                ))}
              </div>
            ) : (
              <div className="notice release-empty">
                <TagIcon size={24} />
                <h3>There aren’t any releases here</h3>
                <p>
                  {query
                    ? "No release tag, title, notes, or author matches this search."
                    : "Published releases and their source archives will appear here."}
                </p>
              </div>
            )}
            {page.next && (
              <nav className="release-pagination" aria-label="Release pages">
                <Link
                  className="button-link"
                  href={repoHref(repo, {
                    view: "releases",
                    before: String(page.next),
                    query: query || undefined,
                  })}
                >
                  Older releases
                </Link>
              </nav>
            )}
          </>
        )}
      </Result>
    </ReleaseShell>
  );
}

function ReleaseDetail({
  repo,
  tag,
  number,
  csrf,
  canManage,
}: {
  repo: Repository;
  tag: string;
  number?: string;
  csrf: string;
  canManage: boolean;
}) {
  const capture = useRequestLifetime({ scope: repo.id, route: true });
  const release = useRequest<Release>(
    endpoint(repo, `releases/tag/${encodeURIComponent(tag)}`, {
      release_number: number,
    }),
  );
  const summary = useRequest<ReleasePage>(
    endpoint(repo, "releases", { limit: "20" }),
  );
  const latestNumber = summary.data?.items
    ? latestPublishedNumber(summary.data.items)
    : undefined;
  return (
    <ReleaseShell
      repo={repo}
      items={summary.data?.items}
      selectedTag={tag}
      title={
        <Link
          className="release-back"
          href={repoHref(repo, { view: "releases" })}
        >
          <ChevronLeftIcon aria-hidden="true" /> Releases
        </Link>
      }
      controls={
        canManage ? (
          <Link
            className="button-link"
            href={repoHref(repo, { view: "releases", action: "new" })}
          >
            Draft a new release
          </Link>
        ) : undefined
      }
    >
      <Result state={release}>
        {(current) => (
          <div className="release-detail">
            <ReleaseCard
              repo={repo}
              release={current}
              isLatest={current.number === latestNumber}
              manage={
                canManage
                  ? {
                      edit: () =>
                        navigate(
                          repoHref(repo, {
                            view: "releases",
                            release: tag,
                            action: "edit",
                          }),
                        ),
                      remove: async () => {
                        const lifetime = capture();
                        await mutateRelease(
                          repo,
                          csrf,
                          current,
                          "DELETE",
                          {
                            version: current.version,
                          },
                          lifetime,
                        );
                        lifetime.check();
                        navigate(repoHref(repo, { view: "releases" }));
                      },
                    }
                  : undefined
              }
            />
          </div>
        )}
      </Result>
    </ReleaseShell>
  );
}

function LatestRelease({
  repo,
  csrf,
  canManage,
}: {
  repo: Repository;
  csrf: string;
  canManage: boolean;
}) {
  const capture = useRequestLifetime({ scope: repo.id, route: true });
  const releases = useRequest<ReleasePage>(
    endpoint(repo, "releases", { limit: "20" }),
  );
  const items = releases.data?.items;
  const latest = items?.find((item) => !item.draft && !item.prerelease);
  return (
    <ReleaseShell
      repo={repo}
      items={items}
      selectedTag={latest?.tag_name}
      title={
        <Link
          className="release-back"
          href={repoHref(repo, { view: "releases" })}
        >
          <ChevronLeftIcon aria-hidden="true" /> Releases
        </Link>
      }
      controls={
        canManage ? (
          <Link
            className="button-link"
            href={repoHref(repo, { view: "releases", action: "new" })}
          >
            Draft a new release
          </Link>
        ) : undefined
      }
    >
      <Result state={releases}>
        {() =>
          latest ? (
            <div className="release-detail">
              <ReleaseCard
                repo={repo}
                release={latest}
                isLatest
                manage={
                  canManage
                    ? {
                        edit: () =>
                          navigate(
                            repoHref(repo, {
                              view: "releases",
                              release: latest.tag_name,
                              action: "edit",
                            }),
                          ),
                        remove: async () => {
                          const lifetime = capture();
                          await mutateRelease(
                            repo,
                            csrf,
                            latest,
                            "DELETE",
                            {
                              version: latest.version,
                            },
                            lifetime,
                          );
                          lifetime.check();
                          navigate(repoHref(repo, { view: "releases" }));
                        },
                      }
                    : undefined
                }
              />
            </div>
          ) : (
            <div className="notice release-empty">
              <TagIcon size={24} />
              <h3>There isn’t a latest release yet</h3>
              <p>
                Published non-prerelease releases will appear here once created.
              </p>
            </div>
          )
        }
      </Result>
    </ReleaseShell>
  );
}

export function Releases({
  repo,
  refs,
  url,
  csrf,
  onPublished,
}: {
  repo: Repository;
  refs: Refs;
  url: URL;
  csrf: string;
  onPublished: () => void;
}) {
  const route = repositoryRoute(url);
  const selected = route?.release;
  const canManage = repo.access === "write" && !repo.archived;
  if (route?.action === "new")
    return <NewRelease repo={repo} refs={refs} onPublished={onPublished} />;
  if (route?.action === "latest")
    return <LatestRelease repo={repo} csrf={csrf} canManage={canManage} />;
  if (selected && route?.action === "edit") {
    return (
      <section className="releases-page">
        <div className="release-main-header">
          <Link
            className="release-back"
            href={repoHref(repo, { view: "releases", release: selected })}
          >
            <ChevronLeftIcon aria-hidden="true" /> Back to {selected}
          </Link>
        </div>
        {canManage ? (
          <EditRelease
            repo={repo}
            tag={selected}
            refs={refs}
            csrf={csrf}
            onPublished={onPublished}
          />
        ) : (
          <div className="notice error" role="alert">
            Write access to an active repository is required to edit a release.
          </div>
        )}
      </section>
    );
  }
  if (selected) {
    return (
      <ReleaseDetail
        repo={repo}
        tag={selected}
        number={url.searchParams.get("release_number") ?? undefined}
        csrf={csrf}
        canManage={canManage}
      />
    );
  }
  return (
    <ReleaseList
      repo={repo}
      before={url.searchParams.get("before") ?? undefined}
      csrf={csrf}
      canManage={canManage}
      query={url.searchParams.get("query") ?? ""}
    />
  );
}
