import { useRequestLifetime, isStaleRequest } from "@/lib/request-lifetime";
import { Badge } from "@/components/ui/badge";
import {
  InputGroup,
  InputGroupInput,
  InputGroupAddon,
} from "@/components/ui/input-group";
import { Button } from "@/components/ui/button";
import { repoHref, revisionAddress } from "@/lib/repository-route";
import { useState } from "react";

import {
  CopyIcon,
  GitBranchIcon,
  GitCompareIcon,
  SearchIcon,
  TagIcon,
  TrashIcon,
} from "@primer/octicons-react";
import {
  endpoint,
  useRequest,
  type Ref,
  type Refs,
  type Repository,
} from "@/lib/api";
import { Link } from "@/components/navigation/link";
import { short } from "@/lib/format";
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
  const defaultRef =
    type === "branches" && !normalizedQuery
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
        <h2 className="text-2xl leading-[1.3]">
          {type === "branches" ? "Branches" : "Tags"}
        </h2>
        {type === "branches" && repo.forked_from && onBranchCopied && (
          <UpstreamBranches
            repo={repo}
            upstream={repo.forked_from}
            refs={refs}
            onRefresh={onBranchCopied}
          />
        )}
      </header>
      <nav
        className="refs-tabs"
        aria-label={type === "tags" ? "Releases and tags" : "Repository refs"}
      >
        {type === "tags" && (
          <Link href={repoHref(repo, { view: "releases" })}>Releases</Link>
        )}
        {type === "branches" && (
          <Link
            className="active"
            aria-current="page"
            href={repoHref(repo, { view: "branches" })}
          >
            <GitBranchIcon /> Branches
          </Link>
        )}
        <Link
          className={type === "tags" ? "active" : ""}
          aria-current={type === "tags" ? "page" : undefined}
          href={repoHref(repo, { view: "tags" })}
        >
          <TagIcon /> Tags
        </Link>
        <Link href={repoHref(repo, { view: "rulesets" })}>Rulesets</Link>
      </nav>
      <InputGroup>
        <InputGroupInput
          aria-label={`Search ${type}`}
          placeholder={`Search ${type}…`}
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
        title={type === "branches" ? "Branches" : "Tags"}
        repo={repo}
        refs={remaining}
        kind={type === "branches" ? "branch" : "tag"}
        defaultName={refs.head?.name}
        protectedBranches={protectedBranches}
        onDeleteBranch={onDeleteBranch}
        empty={
          normalizedQuery
            ? `No ${type} match “${query.trim()}”.`
            : defaultRef
              ? "No other branches yet."
              : `No ${type} yet.`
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
