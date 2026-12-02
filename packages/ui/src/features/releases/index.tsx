import { useRequestLifetime, isStaleRequest } from "@/lib/request-lifetime";
import { Disclosure } from "@/components/ui/collapsible";
import { Badge } from "@/components/ui/badge";
import {
  InputGroup,
  InputGroupInput,
  InputGroupAddon,
} from "@/components/ui/input-group";
import { Button } from "@/components/ui/button";
import { repoHref, repositoryRoute } from "@/lib/repository-route";
import { useState } from "react";

import {
  ChevronLeftIcon,
  DownloadIcon,
  GitCommitIcon,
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
import { EditRelease, NewRelease } from "./form";
import { mutateRelease, type Release, type ReleasePage } from "./api";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { short } from "@/lib/format";

function timestamp(value: number) {
  return new Date(value).toLocaleString(undefined, {
    dateStyle: "medium",
    timeStyle: "short",
  });
}

function ReleaseNavigation({
  repo,
  query,
}: {
  repo: Repository;
  query?: string;
}) {
  const [search, setSearch] = useState(query ?? "");
  return (
    <div className="release-navigation">
      <nav className="release-tabs" aria-label="Releases and tags">
        <Link
          className="active"
          aria-current="page"
          href={repoHref(repo, { view: "releases" })}
        >
          Releases
        </Link>
        <Link href={repoHref(repo, { view: "tags" })}>Tags</Link>
      </nav>
      {query !== undefined && (
        <form
          role="search"
          aria-label="Search releases"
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
            <InputGroupInput
              aria-label="Find a release"
              placeholder="Find a release"
              value={search}
              maxLength={256}
              onChange={(event) => setSearch(event.target.value)}
            />
            <InputGroupAddon>
              <SearchIcon aria-hidden="true" />
            </InputGroupAddon>
          </InputGroup>
        </form>
      )}
    </div>
  );
}

function ReleaseMeta({ release }: { release: Release }) {
  const occurredAt = release.draft
    ? release.updated_at
    : (release.published_at ?? release.created_at);
  return (
    <p className="release-meta muted">
      <strong>{release.author}</strong>{" "}
      {release.draft ? "saved this draft" : "released this"} on{" "}
      <time dateTime={new Date(occurredAt).toISOString()}>
        {timestamp(occurredAt)}
      </time>
    </p>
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
  return (
    <Disclosure
      className="release-assets"
      expanded
      summary={
        <>
          Assets <span>{assets.length + 1}</span>
        </>
      }
    >
      <a
        href={endpoint(repo, "archive", {
          rev: `refs/tags/${release.tag_name}`,
        })}
        download={`${repo.name}-${release.tag_name}.zip`}
      >
        <DownloadIcon /> Source code (zip)
      </a>
      {assets.map((asset) => (
        <a
          key={asset.id}
          href={endpoint(
            repo,
            `releases/${release.number}/assets/${encodeURIComponent(asset.id)}`,
          )}
          download={asset.name}
        >
          <DownloadIcon />
          <span>
            {asset.name}
            <small>
              {asset.content_type} · {asset.size.toLocaleString()} bytes
            </small>
          </span>
        </a>
      ))}
    </Disclosure>
  );
}

function ReleaseCard({
  repo,
  release,
  manage,
}: {
  repo: Repository;
  release: Release;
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
          <div>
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
            <ReleaseMeta release={release} />
            <div className="release-ref-meta">
              <TagIcon />
              {release.draft ? (
                <span>{release.tag_name}</span>
              ) : (
                <Link href={repoHref(repo, { view: "tags" })}>
                  {release.tag_name}
                </Link>
              )}
              <GitCommitIcon />
              <Link
                href={repoHref(repo, {
                  view: "commit",
                  rev: release.target_oid,
                })}
              >
                {short(release.target_oid)}
              </Link>
            </div>
          </div>
          <div className="release-header-actions">
            {release.draft && <Badge variant="info">Draft</Badge>}
            {release.prerelease && <Badge variant="warning">Pre-release</Badge>}
            {manage && (
              <>
                <Button
                  aria-label={`Edit ${release.title}`}
                  title="Edit release"
                  size="icon-sm"
                  variant="ghost"
                  onClick={manage.edit}
                >
                  <PencilIcon data-icon="inline-start" />
                </Button>
                <Button
                  aria-label={`Delete ${release.title}`}
                  title="Delete release"
                  size="icon-sm"
                  variant="destructive"
                  onClick={() => {
                    setError(undefined);
                    setConfirming(true);
                  }}
                >
                  <TrashIcon data-icon="inline-start" />
                </Button>
              </>
            )}
          </div>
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
        {!release.draft && (
          <footer>
            <SourceArchive repo={repo} release={release} />
          </footer>
        )}
      </div>
    </article>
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
  return (
    <Result state={releases}>
      {(page) => (
        <>
          {page.items.length ? (
            <div className="release-workspace">
              <aside className="release-index" aria-label="Release list">
                <h3>Release list</h3>
                {page.items.map((release, index) => (
                  <Link
                    key={release.number}
                    className={index === 0 ? "active" : undefined}
                    href={repoHref(repo, {
                      view: "releases",
                      release: release.tag_name,
                    })}
                  >
                    {release.tag_name}
                  </Link>
                ))}
              </aside>
              <div className="release-list">
                {page.items.map((release) => (
                  <ReleaseCard
                    key={release.number}
                    repo={repo}
                    release={release}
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
  return (
    <Result state={release}>
      {(current) => (
        <div className="release-detail">
          <Link
            className="release-back"
            href={repoHref(repo, { view: "releases" })}
          >
            <ChevronLeftIcon /> Releases
          </Link>
          <ReleaseCard
            repo={repo}
            release={current}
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
    return (
      <NewRelease
        repo={repo}
        refs={refs}
        csrf={csrf}
        onPublished={onPublished}
      />
    );
  return (
    <section className="releases-page">
      <div className="releases-heading">
        <h2>Releases</h2>
        {repo.access === "write" && !repo.archived && (
          <Link
            className="button-link primary"
            href={repoHref(repo, { view: "releases", action: "new" })}
          >
            Draft a new release
          </Link>
        )}
      </div>
      <ReleaseNavigation
        repo={repo}
        query={selected ? undefined : (url.searchParams.get("query") ?? "")}
      />
      {selected && route?.action === "edit" ? (
        canManage ? (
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
        )
      ) : selected ? (
        <ReleaseDetail
          repo={repo}
          tag={selected}
          number={url.searchParams.get("release_number") ?? undefined}
          csrf={csrf}
          canManage={canManage}
        />
      ) : (
        <ReleaseList
          repo={repo}
          before={url.searchParams.get("before") ?? undefined}
          csrf={csrf}
          canManage={canManage}
          query={url.searchParams.get("query") ?? ""}
        />
      )}
    </section>
  );
}
