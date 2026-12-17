import { useRequestLifetime, isStaleRequest } from "@/lib/request-lifetime";
import { Badge } from "@/components/ui/badge";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import {
  InputGroup,
  InputGroupInput,
  InputGroupAddon,
} from "@/components/ui/input-group";
import { Button } from "@/components/ui/button";
import { repoHref, revisionAddress } from "@/lib/repository-route";
import { useMemo, useState } from "react";

import {
  CopyIcon,
  DownloadIcon,
  FileZipIcon,
  GitBranchIcon,
  GitCommitIcon,
  GitCompareIcon,
  KebabHorizontalIcon,
  NoteIcon,
  SearchIcon,
  TagIcon,
  TrashIcon,
} from "@primer/octicons-react";
import {
  endpoint,
  navigate,
  useRequest,
  type Ref,
  type Refs,
  type Repository,
} from "@/lib/api";
import { Link } from "@/components/navigation/link";
import { short } from "@/lib/format";
import { ReleaseShell } from "@/features/releases/shell";
import type { Release, ReleasePage } from "@/features/releases/api";
import { UpstreamBranches } from "./upstream-branches";

const names = new Intl.Collator("en", {
  numeric: true,
  sensitivity: "base",
});

function refName(ref: Ref) {
  return ref.name.replace(/^refs\/(?:heads|tags)\//, "");
}

export type BranchRetarget = {
  pull: number;
  version: number;
  base_ref: string;
  pulls: number[];
  token: string;
};

type DeleteBranch = (
  name: string,
  oid: string,
  retarget: BranchRetarget | null,
  requestId: string,
) => Promise<void>;

function RefRow({
  repo,
  ref,
  revision,
  defaultBranch,
  protectedBranch,
  canCompare,
  base,
  onDelete,
  tag,
}: {
  repo: Repository;
  ref: Ref;
  revision: string;
  defaultBranch: boolean;
  protectedBranch: boolean;
  canCompare: boolean;
  base?: string;
  onDelete?: DeleteBranch;
  tag: boolean;
}) {
  const [copied, setCopied] = useState(false);
  const [confirmation, setConfirmation] = useState<string>();
  const [deleting, setDeleting] = useState(false);
  const capture = useRequestLifetime({
    scope: `${repo.id}:${ref.name}`,
    route: true,
    reset: () => {
      setDeleting(false);
      setError(undefined);
    },
  });
  const [error, setError] = useState<string>();
  const name = refName(ref);
  const preview = useRequest<{ retarget: BranchRetarget | null }>(
    confirmation && onDelete
      ? endpoint(repo, "branches/deletion", { name, expected_oid: ref.oid })
      : null,
    repo.id,
  );
  const retarget = preview.data?.retarget;
  return (
    <li>
      <div className="ref-name-cell">
        <Link href={repoHref(repo, { rev: revision })}>{name}</Link>
        <Button
          aria-label={copied ? `Copied ${name}` : `Copy ${name}`}
          title={copied ? "Copied" : "Copy ref name"}
          size="icon-sm"
          variant="ghost"
          onClick={async () => {
            try {
              await navigator.clipboard.writeText(name);
              setCopied(true);
            } catch {
              setCopied(false);
            }
          }}
        >
          <CopyIcon data-icon="inline-start" />
        </Button>
      </div>
      <Link
        className="ref-commit"
        href={repoHref(repo, { view: "commit", rev: ref.peeled ?? ref.oid })}
      >
        {short(ref.peeled ?? ref.oid)}
      </Link>
      <div className="ref-labels">
        {defaultBranch && <Badge variant="outline">default</Badge>}
        {protectedBranch && <Badge variant="info">protected</Badge>}
      </div>
      <div className="ref-actions">
        {tag && (
          <a
            className="button-link ref-download"
            href={endpoint(repo, "archive", { rev: ref.name })}
            download={`${repo.name}-${name}.zip`}
          >
            Download zip
          </a>
        )}
        {canCompare && (
          <Link
            className="button-link ref-compare"
            href={repoHref(repo, {
              view: "pulls",
              pull: "new",
              base,
              head: ref.name,
            })}
          >
            <GitCompareIcon /> Compare
          </Link>
        )}
        {onDelete && (
          <Button
            aria-label={`Delete ${name}`}
            title={`Delete ${name}`}
            size="icon-sm"
            variant="destructive"
            onClick={() => {
              setError(undefined);
              setConfirmation(crypto.randomUUID());
            }}
          >
            <TrashIcon data-icon="inline-start" />
          </Button>
        )}
      </div>
      {confirmation && (
        <div className="ref-delete-confirm">
          <div>
            <strong>Delete {name}?</strong>
            {preview.loading && (
              <span role="status">Checking affected pull requests…</span>
            )}
            {retarget && (
              <span>
                Pull {retarget.pulls.length === 1 ? "request" : "requests"}{" "}
                {retarget.pulls.map((pull) => `#${pull}`).join(", ")} will move
                to{" "}
                <code>{retarget.base_ref.replace(/^refs\/heads\//, "")}</code>.
              </span>
            )}
            {retarget === null && <span>This removes the branch ref.</span>}
            {preview.error && (
              <span className="ref-delete-error" role="alert">
                {preview.error}
              </span>
            )}
            {error && (
              <span className="ref-delete-error" role="alert">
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
                setConfirmation(undefined);
                setError(undefined);
              }}
            >
              Cancel
            </Button>
            <Button
              size="sm"
              variant="destructive"
              disabled={deleting || retarget === undefined}
              onClick={async () => {
                if (!onDelete || retarget === undefined) return;
                const lifetime = capture();
                setDeleting(true);
                setError(undefined);
                try {
                  await lifetime.read(() =>
                    onDelete(ref.name, ref.oid, retarget, confirmation),
                  );
                } catch (failure) {
                  if (isStaleRequest(failure) || !lifetime.current()) return;
                  setError(
                    failure instanceof Error
                      ? failure.message
                      : "The branch could not be deleted",
                  );
                  setDeleting(false);
                }
              }}
            >
              {deleting ? "Deleting…" : "Delete branch"}
            </Button>
          </div>
        </div>
      )}
    </li>
  );
}

function TagsPage({
  repo,
  refs,
  matching,
  query,
  setQuery,
}: {
  repo: Repository;
  refs: Refs;
  matching: Ref[];
  query: string;
  setQuery: (value: string) => void;
}) {
  const [copiedTag, setCopiedTag] = useState<string>();
  const releases = useRequest<ReleasePage>(
    endpoint(repo, "releases", { limit: "100" }),
    repo.id,
  );
  const byTag = useMemo(() => {
    const map = new Map<string, Release>();
    for (const release of releases.data?.items ?? []) {
      if (!release.draft && !map.has(release.tag_name)) {
        map.set(release.tag_name, release);
      }
    }
    return map;
  }, [releases.data]);
  const ordered = useMemo(
    () =>
      [...matching].sort((left, right) =>
        names.compare(refName(right), refName(left)),
      ),
    [matching],
  );
  const canCreate = repo.access === "write" && !repo.archived;
  const searchBox = (
    <div className="release-search-form">
      <InputGroup>
        <InputGroupAddon>
          <SearchIcon aria-hidden="true" />
        </InputGroupAddon>
        <InputGroupInput
          aria-label="Search tags"
          placeholder="Search tags…"
          value={query}
          onChange={(event) => setQuery(event.target.value)}
        />
      </InputGroup>
    </div>
  );

  return (
    <ReleaseShell
      repo={repo}
      active="tags"
      title={<h2>Tags</h2>}
      controls={searchBox}
    >
      <section className="panel tags-panel" aria-label="Tags">
        <header className="tags-panel-header">
          <TagIcon aria-hidden="true" />
          <span>Tags</span>
          {ordered.length > 0 && (
            <span className="repo-about-count">{ordered.length}</span>
          )}
        </header>
        {ordered.length ? (
          <ol className="tags-list">
            {ordered.map((ref) => {
              const name = refName(ref);
              const revision = revisionAddress(refs, ref.name);
              const targetOid = ref.peeled ?? ref.oid;
              const release = byTag.get(name);
              const browseHref = repoHref(repo, { rev: revision });
              const zipHref = endpoint(repo, "archive", { rev: ref.name });
              const releaseHref = repoHref(repo, {
                view: "releases",
                release: name,
              });
              const createHref = `${repoHref(repo, {
                view: "releases",
                action: "new",
              })}?tag=${encodeURIComponent(name)}`;
              return (
                <li key={ref.name} className="tag-row">
                  <div className="tag-row-main">
                    <div className="tag-row-title">
                      <Link href={release ? releaseHref : browseHref}>
                        {name}
                      </Link>
                      {copiedTag === name && (
                        <span className="text-xs text-muted-foreground">
                          Copied
                        </span>
                      )}
                    </div>
                    <div className="tag-row-meta">
                      <Link
                        className="ref-commit"
                        href={repoHref(repo, {
                          view: "commit",
                          rev: targetOid,
                        })}
                      >
                        <GitCommitIcon aria-hidden="true" />
                        {short(targetOid)}
                      </Link>
                      <a
                        className="tag-meta-link"
                        href={zipHref}
                        download={`${repo.name}-${name}.zip`}
                        aria-label="Download zip"
                      >
                        <FileZipIcon aria-hidden="true" />
                        zip
                      </a>
                      {release && (
                        <>
                          <Link className="tag-meta-link" href={releaseHref}>
                            <NoteIcon aria-hidden="true" />
                            Notes
                          </Link>
                          <Link
                            className="tag-meta-link"
                            href={`${releaseHref}#assets`}
                          >
                            <DownloadIcon aria-hidden="true" />
                            Downloads
                          </Link>
                        </>
                      )}
                    </div>
                  </div>
                  <DropdownMenu modal={false}>
                    <DropdownMenuTrigger asChild>
                      <Button
                        type="button"
                        variant="ghost"
                        size="icon-sm"
                        aria-label={`More actions for tag ${name}`}
                      >
                        <KebabHorizontalIcon aria-hidden="true" />
                      </Button>
                    </DropdownMenuTrigger>
                    <DropdownMenuContent align="end">
                      <DropdownMenuItem onSelect={() => navigate(browseHref)}>
                        Browse files
                      </DropdownMenuItem>
                      {release ? (
                        <DropdownMenuItem
                          onSelect={() => navigate(releaseHref)}
                        >
                          View release
                        </DropdownMenuItem>
                      ) : canCreate ? (
                        <DropdownMenuItem onSelect={() => navigate(createHref)}>
                          Create release
                        </DropdownMenuItem>
                      ) : null}
                      <DropdownMenuItem asChild>
                        <a href={zipHref} download={`${repo.name}-${name}.zip`}>
                          Download zip
                        </a>
                      </DropdownMenuItem>
                      <DropdownMenuSeparator />
                      <DropdownMenuItem
                        onSelect={async () => {
                          await navigator.clipboard?.writeText(name);
                          setCopiedTag(name);
                        }}
                      >
                        Copy tag name
                      </DropdownMenuItem>
                    </DropdownMenuContent>
                  </DropdownMenu>
                </li>
              );
            })}
          </ol>
        ) : (
          <div className="notice ref-empty" role="status">
            {query.trim() ? `No tags match “${query.trim()}”.` : "No tags yet."}
          </div>
        )}
      </section>
    </ReleaseShell>
  );
}

export function RefsPage({
  repo,
  refs,
  type,
  onDeleteBranch,
  onBranchCopied,
}: {
  repo: Repository;
  refs: Refs;
  type: "branches" | "tags";
  onDeleteBranch?: DeleteBranch;
  onBranchCopied?: () => void;
}) {
  const [query, setQuery] = useState("");
  const normalizedQuery = query.trim().toLocaleLowerCase();
  const prefix = type === "branches" ? "refs/heads/" : "refs/tags/";
  const matching = refs.refs
    .filter(
      (ref) =>
        ref.name.startsWith(prefix) &&
        refName(ref).toLocaleLowerCase().includes(normalizedQuery),
    )
    .sort((left, right) => names.compare(refName(left), refName(right)));
  if (type === "tags") {
    return (
      <TagsPage
        repo={repo}
        refs={refs}
        matching={matching}
        query={query}
        setQuery={setQuery}
      />
    );
  }
  const defaultRef = !normalizedQuery
    ? matching.find((ref) => ref.name === refs.head?.name)
    : undefined;
  const remaining = defaultRef
    ? matching.filter((ref) => ref.name !== defaultRef.name)
    : matching;
  const protectedBranches = new Map(
    repo.protected_branches.map((rule) => [
      `refs/heads/${rule.branch}`,
      Boolean(rule.allow_deletions),
    ]),
  );
  return (
    <section className="refs-page">
      <header className="mb-5 flex flex-wrap items-center justify-between gap-3 max-sm:mb-4">
        <h2 className="text-2xl leading-[1.3]">Branches</h2>
        {repo.forked_from && onBranchCopied && (
          <UpstreamBranches
            repo={repo}
            upstream={repo.forked_from}
            refs={refs}
            onRefresh={onBranchCopied}
          />
        )}
      </header>
      <nav className="refs-tabs" aria-label="Repository refs">
        <Link
          className="active"
          aria-current="page"
          href={repoHref(repo, { view: "branches" })}
        >
          <GitBranchIcon /> Branches
        </Link>
        <Link href={repoHref(repo, { view: "tags" })}>
          <TagIcon /> Tags
        </Link>
        <Link href={repoHref(repo, { view: "rulesets" })}>Rulesets</Link>
      </nav>
      <InputGroup>
        <InputGroupInput
          aria-label="Search branches"
          placeholder="Search branches…"
          value={query}
          onChange={(event) => setQuery(event.target.value)}
        />
        <InputGroupAddon>
          <SearchIcon aria-hidden="true" />
        </InputGroupAddon>
      </InputGroup>
      {defaultRef && (
        <RefGroup
          knownRefs={refs}
          title="Default"
          repo={repo}
          refs={[defaultRef]}
          kind="branch"
          defaultName={refs.head?.name}
          protectedBranches={protectedBranches}
          onDeleteBranch={onDeleteBranch}
        />
      )}
      <RefGroup
        knownRefs={refs}
        title="Branches"
        repo={repo}
        refs={remaining}
        kind="branch"
        defaultName={refs.head?.name}
        protectedBranches={protectedBranches}
        onDeleteBranch={onDeleteBranch}
        empty={
          normalizedQuery
            ? `No branches match “${query.trim()}”.`
            : defaultRef
              ? "No other branches yet."
              : "No branches yet."
        }
      />
    </section>
  );
}

function RefGroup({
  knownRefs,
  title,
  repo,
  refs,
  kind,
  defaultName,
  protectedBranches,
  onDeleteBranch,
  empty,
}: {
  knownRefs: Refs;
  title: string;
  repo: Repository;
  refs: Ref[];
  kind: "branch" | "tag";
  defaultName?: string;
  protectedBranches: ReadonlyMap<string, boolean>;
  onDeleteBranch?: DeleteBranch;
  empty?: string;
}) {
  return (
    <section
      className="ref-group"
      aria-labelledby={`ref-group-${title.replaceAll(" ", "-").toLowerCase()}`}
    >
      <h3 id={`ref-group-${title.replaceAll(" ", "-").toLowerCase()}`}>
        {title}
      </h3>
      {refs.length ? (
        <div className={`panel ref-table ${kind}`}>
          <div className="ref-table-header" aria-hidden="true">
            <span>{kind === "branch" ? "Branch" : "Tag"}</span>
            <span>{kind === "branch" ? "Commit" : "Target"}</span>
            {kind === "branch" && <span>Status</span>}
            <span>{kind === "branch" ? "Actions" : "Source"}</span>
          </div>
          <ol className="ref-list">
            {refs.map((ref) => (
              <RefRow
                revision={revisionAddress(knownRefs, ref.name)}
                key={ref.name}
                repo={repo}
                ref={ref}
                defaultBranch={ref.name === defaultName}
                protectedBranch={protectedBranches.has(ref.name)}
                canCompare={
                  repo.access === "write" &&
                  !repo.archived &&
                  ref.name.startsWith("refs/heads/") &&
                  Boolean(defaultName) &&
                  ref.name !== defaultName
                }
                base={defaultName}
                onDelete={
                  kind === "branch" &&
                  ref.name !== defaultName &&
                  protectedBranches.get(ref.name) !== false &&
                  onDeleteBranch
                    ? onDeleteBranch
                    : undefined
                }
                tag={kind === "tag"}
              />
            ))}
          </ol>
        </div>
      ) : (
        <div className="notice ref-empty" role="status">
          {empty}
        </div>
      )}
    </section>
  );
}
