import { useRequestLifetime, isStaleRequest } from "@/lib/request-lifetime";
import { Disclosure } from "@/components/ui/collapsible";
import { Badge } from "@/components/ui/badge";
import {
  InputGroup,
  InputGroupInput,
  InputGroupAddon,
} from "@/components/ui/input-group";
import { Button } from "@/components/ui/button";
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover";
import { Input } from "@/components/ui/input";
import {
  repoHref,
  repositoryRoute,
  revisionAddress,
} from "@/lib/repository-route";
import { useMemo, useState } from "react";

import {
  CheckIcon,
  ChevronLeftIcon,
  DownloadIcon,
  GitCommitIcon,
  PencilIcon,
  SearchIcon,
  TagIcon,
  TrashIcon,
  TriangleDownIcon,
  XIcon,
} from "@primer/octicons-react";
import { ReleaseShell } from "./shell";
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

function shortDigest(digest: string) {
  const hex = digest.replace(/^sha256:/, "");
  return `sha256:${hex.slice(0, 12)}…`;
}

function CompareTagMenu({
  repo,
  refs,
  currentTag,
}: {
  repo: Repository;
  refs: Refs;
  currentTag: string;
}) {
  const [open, setOpen] = useState(false);
  const [filter, setFilter] = useState("");
  const tags = useMemo(
    () =>
      refs.refs
        .filter((ref) => ref.name.startsWith("refs/tags/"))
        .map((ref) => ({
          ref,
          name: ref.name.slice("refs/tags/".length),
          oid: ref.peeled ?? ref.oid,
        }))
        .reverse(),
    [refs.refs],
  );
  if (tags.length === 0) return null;
  const query = filter.trim().toLowerCase();
  const visible = query
    ? tags.filter((item) => item.name.toLowerCase().includes(query))
    : tags;
  const targetRevision = revisionAddress(refs, `refs/tags/${currentTag}`);
  return (
    <Popover
      open={open}
      onOpenChange={(next) => {
        setOpen(next);
        if (!next) setFilter("");
      }}
    >
      <PopoverTrigger asChild>
        <Button
          type="button"
          variant="outline"
          size="sm"
          className="release-compare-btn gap-1"
        >
          Compare
          <TriangleDownIcon aria-hidden="true" />
        </Button>
      </PopoverTrigger>
      <PopoverContent align="end" className="release-compare-popover p-0">
        <div className="release-compare-header">
          <span>Choose a tag to compare</span>
          <Button
            type="button"
            variant="ghost"
            size="icon-sm"
            aria-label="Close tag compare"
            onClick={() => setOpen(false)}
          >
            <XIcon aria-hidden="true" />
          </Button>
        </div>
        <div className="p-2">
          <Input
            aria-label="Filter tags"
            placeholder="Filter tags…"
            value={filter}
            onChange={(event) => setFilter(event.target.value)}
          />
        </div>
        <div className="release-compare-list">
          {visible.length ? (
            visible.map((item) =>
              item.name === currentTag ? (
                <div
                  key={item.ref.name}
                  className="release-compare-item active"
                  aria-current="true"
                >
                  <CheckIcon aria-hidden="true" />
                  <span className="truncate">{item.name}</span>
                </div>
              ) : (
                <Link
                  key={item.ref.name}
                  className="release-compare-item"
                  href={repoHref(repo, {
                    view: "commits",
                    rev: targetRevision,
                    since: item.oid,
                  })}
                  onClick={() => setOpen(false)}
                >
                  <span className="release-compare-spacer" aria-hidden="true" />
                  <span className="truncate">{item.name}</span>
                </Link>
              ),
            )
          ) : (
            <div className="px-3 py-2 text-xs text-muted-foreground">
              No matching tags
            </div>
          )}
        </div>
        <div className="release-compare-footer">
          <Link
            href={repoHref(repo, { view: "tags" })}
            onClick={() => setOpen(false)}
          >
            View all tags
          </Link>
        </div>
      </PopoverContent>
    </Popover>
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
          <small className="release-asset-digest" title={asset.digest}>
            {shortDigest(asset.digest)}
          </small>
          <small className="release-asset-meta">
            {formatBytes(asset.size)}
          </small>
        </a>
      ))}
      {release.immutable && assets.length > 0 && (
        <details className="p-3 text-sm">
          <summary className="cursor-pointer">SHA-256 checksums</summary>
          <pre className="mt-2 overflow-x-auto select-all">
            {assets
              .map(
                (asset) =>
                  `${asset.digest.replace(/^sha256:/, "")}  ${asset.name}`,
              )
              .join("\n")}
          </pre>
        </details>
      )}
    </Disclosure>
  );
}

function ReleaseCard({
  repo,
  refs,
  release,
  isLatest = false,
  manage,
}: {
  repo: Repository;
  refs: Refs;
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
              {release.immutable && (
                <Badge variant="secondary">Immutable</Badge>
              )}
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
          {(!release.draft || manage) && (
            <div className="release-header-actions">
              {!release.draft && (
                <CompareTagMenu
                  repo={repo}
                  refs={refs}
                  currentTag={release.tag_name}
                />
              )}
              {manage && !release.immutable && (
                <>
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
                </>
              )}
            </div>
          )}
        </header>
        {confirming && manage && !release.immutable && (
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
          <footer id="assets">
            <SourceArchive repo={repo} release={release} />
          </footer>
        )}
      </div>
    </article>
  );
}

function ReleaseList({
  repo,
  refs,
  before,
  csrf,
  canManage,
  query,
}: {
  repo: Repository;
  refs: Refs;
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
      active="releases"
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
                    refs={refs}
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
  refs,
  tag,
  number,
  csrf,
  canManage,
}: {
  repo: Repository;
  refs: Refs;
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
      active="releases"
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
              refs={refs}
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
  refs,
  csrf,
  canManage,
}: {
  repo: Repository;
  refs: Refs;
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
      active="releases"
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
                refs={refs}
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
    return (
      <LatestRelease
        repo={repo}
        refs={refs}
        csrf={csrf}
        canManage={canManage}
      />
    );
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
        refs={refs}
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
      refs={refs}
      before={url.searchParams.get("before") ?? undefined}
      csrf={csrf}
      canManage={canManage}
      query={url.searchParams.get("query") ?? ""}
    />
  );
}
