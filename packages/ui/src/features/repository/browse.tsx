import { repoHref } from "@/lib/repository-route";
import { useEffect, useState, type ReactNode } from "react";
import { Button } from "@/components/ui/button";
import { Badge } from "@/components/ui/badge";
import { downloadHref } from "./files/download";
import {
  BookIcon,
  FileDirectoryFillIcon,
  GitCommitIcon,
  DownloadIcon,
} from "@primer/octicons-react";
import { FileTypeIcon } from "./file-type-icon";
import {
  displayHex,
  endpoint,
  parentHex,
  useRequest,
  type Entry,
  type Page,
  type Commit,
  type Repository,
  type TreeAttribution,
} from "@/lib/api";
import type { FilePreview } from "@/lib/contracts";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { date, relativeDate, short, formatBytes } from "@/lib/format";
import { compareFileItems } from "./tree/sort";
import { RepositoryMarkdown } from "./files/markdown";
import type { CodeThemes } from "@/lib/code-theme";

const readmeNames = ["readme.md", "readme.markdown", "readme"];

function readmeEntry(entries: Entry[]) {
  for (const name of readmeNames) {
    const entry = entries.find(
      (entry) =>
        entry.kind === "Blob" &&
        entry.path.split("/").pop()?.toLowerCase() === name,
    );
    if (entry) return entry;
  }
}

function ReadmePreview({
  repo,
  rev,
  revision,
  directory,
  entry,
  onEntry,
  theme,
  codeThemes,
}: {
  repo: Repository;
  rev: string;
  revision: string;
  directory: string;
  entry: Entry;
  onEntry: (entry: Entry) => void;
  theme: "light" | "dark";
  codeThemes: CodeThemes;
}) {
  const state = useRequest<FilePreview>(
    endpoint(repo, "file-preview", { rev, path_hex: entry.path_hex }),
  );
  const name = entry.path.split("/").pop() ?? "README";
  return (
    <section className="panel repository-readme" aria-label={name}>
      <header>
        <BookIcon />
        <Link
          href={repoHref(repo, {
            rev: revision,
            path: entry.path_hex,
            kind: entry.kind,
          })}
          onClick={(event) => {
            event.preventDefault();
            onEntry(entry);
          }}
        >
          {name}
        </Link>
      </header>
      <Result state={state}>
        {(content) =>
          content.preview.state !== "inline" ? (
            <div className="notice">
              {content.preview.state === "omitted_size"
                ? "Preview omitted because of file size."
                : "This README is not supported UTF-8 text."}
            </div>
          ) : (
            <RepositoryMarkdown
              repo={repo}
              rev={rev}
              revision={revision}
              directory={directory}
              className="repository-readme-body"
              theme={theme}
              codeThemes={codeThemes}
            >
              {content.preview.text}
            </RepositoryMarkdown>
          )
        }
      </Result>
    </section>
  );
}

export function Directory({
  repo,
  rev,
  revision,
  path,
  onEntry,
  header,
  theme,
  codeThemes,
}: {
  repo: Repository;
  rev: string;
  revision: string;
  path: string;
  onEntry: (entry: Entry) => void;
  header: ReactNode;
  theme: "light" | "dark";
  codeThemes: CodeThemes;
}) {
  const [cursors, setCursors] = useState<(string | undefined)[]>([undefined]);
  const cursor = cursors[cursors.length - 1];
  const state = useRequest<Page<Entry>>(
    endpoint(repo, "tree", {
      rev,
      path_hex: path,
      cursor,
      limit: "100",
    }),
  );
  const attribution = useRequest<TreeAttribution>(
    state.data
      ? endpoint(repo, "tree-attribution", {
          rev,
          path_hex: path,
          cursor,
          limit: "100",
        })
      : null,
  );
  useEffect(() => {
    if (attribution.data?.state !== "indexing") return;
    const timer = window.setTimeout(
      attribution.retry,
      attribution.data.retry_after_ms,
    );
    return () => window.clearTimeout(timer);
  }, [attribution.data, attribution.retry]);
  return (
    <Result state={state}>
      {(page) => {
        const attributionPage =
          attribution.data?.state === "ready" ? attribution.data : null;
        const currentAttribution =
          attributionPage &&
          attributionPage.generation === page.generation &&
          attributionPage.commit === page.commit &&
          attributionPage.directory_oid === page.directory_oid
            ? new Map(
                attributionPage.items.map((entry) => [
                  `${entry.path_hex}:${entry.oid}`,
                  entry.last_commit,
                ]),
              )
            : null;
        const items = page.items.map((entry) => ({
          ...entry,
          last_commit: currentAttribution?.get(
            `${entry.path_hex}:${entry.oid}`,
          ),
        }));
        const readme = readmeEntry(items);
        return (
          <>
            <section
              className="panel directory-panel"
              aria-label="Folders and files"
            >
              {header}
              {attribution.error && (
                <div className="notice" role="status">
                  Commit metadata is temporarily unavailable.{" "}
                  <Button variant="outline" onClick={attribution.retry}>
                    Try again
                  </Button>
                </div>
              )}
              {(path || items.length > 0) && (
                <table className="file-table">
                  <thead>
                    <tr>
                      <th>Name</th>
                      <th className="directory-size">Size</th>
                      <th className="directory-commit-cell">Last commit</th>
                      <th className="directory-commit-date">Updated</th>
                      <th className="directory-download">
                        <span className="sr-only">Download</span>
                      </th>
                    </tr>
                  </thead>
                  <tbody>
                    {path && (
                      <tr>
                        <td className="directory-name">
                          <Link
                            href={repoHref(repo, {
                              rev: revision,
                              path: parentHex(path),
                            })}
                            aria-label=".. (parent folder)"
                          >
                            <FileDirectoryFillIcon
                              aria-hidden="true"
                              className="folder-icon"
                            />
                            ..
                          </Link>
                        </td>
                        <td className="directory-size" />
                        <td className="directory-commit-cell" />
                        <td className="directory-commit-date" />
                        <td className="directory-download" />
                      </tr>
                    )}
                    {[...items]
                      .sort((left, right) =>
                        compareFileItems(
                          left.path.split("/").at(-1) ?? left.path,
                          left.kind === "Tree",
                          right.path.split("/").at(-1) ?? right.path,
                          right.kind === "Tree",
                        ),
                      )
                      .map((entry) => (
                        <tr key={entry.path_hex}>
                          <td className="directory-name">
                            <Link
                              href={repoHref(repo, {
                                rev,
                                path: entry.path_hex,
                                kind: entry.kind,
                              })}
                              onClick={(event) => {
                                event.preventDefault();
                                onEntry(entry);
                              }}
                            >
                              {entry.kind === "Tree" ? (
                                <FileDirectoryFillIcon className="folder-icon" />
                              ) : (
                                <FileTypeIcon
                                  path={entry.path}
                                  className="file-icon"
                                />
                              )}
                              <span className="truncate">
                                {entry.path.split("/").pop()}
                              </span>
                            </Link>
                          </td>
                          <td className="directory-size muted">
                            <div className="flex items-center justify-end gap-2">
                              {entry.classification === "LfsPointer" && (
                                <Badge variant="outline">LFS</Badge>
                              )}
                              {entry.classification === "CrabPointer" && (
                                <Badge variant="outline">Crab / Xet</Badge>
                              )}
                              {entry.size != null && (
                                <span
                                  title={`${entry.size.toLocaleString()} bytes`}
                                >
                                  {formatBytes(entry.size)}
                                </span>
                              )}
                            </div>
                          </td>
                          <td className="directory-commit-cell">
                            {entry.last_commit ? (
                              <Link
                                className="directory-commit-message"
                                href={repoHref(repo, {
                                  view: "commit",
                                  rev: entry.last_commit.oid,
                                })}
                                title={`${entry.last_commit.message || "Untitled commit"} by ${entry.last_commit.author}`}
                              >
                                {entry.last_commit.message || "Untitled commit"}
                              </Link>
                            ) : (
                              <span className="muted">
                                {attribution.loading
                                  ? "Loading…"
                                  : attribution.data?.state === "indexing"
                                    ? "Indexing…"
                                    : "Unavailable"}
                              </span>
                            )}
                          </td>
                          <td className="directory-commit-date muted">
                            {entry.last_commit && (
                              <time
                                dateTime={new Date(
                                  entry.last_commit.author_seconds * 1000,
                                ).toISOString()}
                                title={date(entry.last_commit.author_seconds)}
                              >
                                {relativeDate(entry.last_commit.author_seconds)}
                              </time>
                            )}
                          </td>
                          <td className="directory-download">
                            {entry.kind === "Blob" && entry.classification && (
                              <Button asChild variant="ghost" size="icon-sm">
                                <a
                                  href={downloadHref(
                                    repo,
                                    page.commit,
                                    entry.path_hex,
                                    entry.classification,
                                  )}
                                  download={
                                    entry.classification === "OrdinaryGit"
                                      ? entry.path.split("/").at(-1)
                                      : undefined
                                  }
                                  aria-label={`Download ${entry.path.split("/").at(-1)}`}
                                  title={`Download ${entry.path.split("/").at(-1)}`}
                                >
                                  <DownloadIcon data-icon="inline-start" />
                                </a>
                              </Button>
                            )}
                          </td>
                        </tr>
                      ))}
                  </tbody>
                </table>
              )}
              {items.length === 0 && (
                <div className="notice">This directory is empty.</div>
              )}
              {(page.next || cursors.length > 1) && (
                <div className="pagination">
                  <Button
                    variant="outline"
                    disabled={cursors.length === 1}
                    onClick={() => setCursors((value) => value.slice(0, -1))}
                  >
                    Previous
                  </Button>
                  <Button
                    variant="outline"
                    disabled={!page.next}
                    onClick={() =>
                      setCursors((value) => [...value, page.next ?? undefined])
                    }
                  >
                    Next
                  </Button>
                </div>
              )}
            </section>
            {readme && (
              <ReadmePreview
                revision={revision}
                repo={repo}
                rev={rev}
                directory={path}
                entry={readme}
                onEntry={onEntry}
                theme={theme}
                codeThemes={codeThemes}
              />
            )}
          </>
        );
      }}
    </Result>
  );
}

export function History({
  repo,
  rev,
  base,
  revision,
  path,
  kind,
}: {
  repo: Repository;
  rev: string;
  base?: string;
  revision: string;
  path: string;
  kind: string;
}) {
  const [cursors, setCursors] = useState<(string | undefined)[]>([undefined]);
  const state = useRequest<Page<Commit>>(
    endpoint(repo, "commits", {
      rev,
      base,
      path_hex: path || undefined,
      cursor: cursors[cursors.length - 1],
      limit: path ? "1" : "30",
    }),
  );
  return (
    <Result state={state}>
      {(page) => (
        <>
          <div className="section-heading">
            <h2>Commits</h2>
            {path ? (
              <span className="muted">
                History for{" "}
                <Link href={repoHref(repo, { rev: revision, path, kind })}>
                  {displayHex(path)}
                </Link>
              </span>
            ) : base ? (
              <span className="muted">
                Commits since{" "}
                <Link href={repoHref(repo, { view: "commit", rev: base })}>
                  {short(base)}
                </Link>
              </span>
            ) : (
              <span className="muted">First-parent history</span>
            )}
          </div>
          <section className="panel">
            <CommitList repo={repo} commits={page.items} />
            <div className="pagination">
              <Button
                variant="outline"
                disabled={cursors.length === 1}
                onClick={() => setCursors((value) => value.slice(0, -1))}
              >
                Newer
              </Button>
              <Button
                variant="outline"
                disabled={!page.next}
                onClick={() =>
                  setCursors((value) => [...value, page.next ?? undefined])
                }
              >
                Older
              </Button>
            </div>
          </section>
        </>
      )}
    </Result>
  );
}

export function CommitList({
  repo,
  commits,
  commitHref,
}: {
  repo: Pick<Repository, "owner" | "name">;
  commits: Commit[];
  commitHref?: (oid: string) => string;
}) {
  return (
    <ol className="commit-list">
      {commits.map((commit) => {
        const subject = commit.message.split("\n", 1)[0].trim();
        return (
          <li key={commit.oid}>
            <span className="commit-icon" aria-hidden="true">
              <GitCommitIcon />
            </span>
            <div>
              <Link
                className="commit-subject"
                href={
                  commitHref?.(commit.oid) ??
                  repoHref(repo, {
                    view: "commit",
                    rev: commit.oid,
                  })
                }
              >
                {subject || "Untitled commit"}
              </Link>
              <p className="muted">
                <strong>{commit.author}</strong> committed on{" "}
                {date(commit.author_seconds)}
              </p>
            </div>
            {commitHref ? (
              <code className="oid">{short(commit.oid)}</code>
            ) : (
              <Link className="oid" href={repoHref(repo, { rev: commit.oid })}>
                {short(commit.oid)}
              </Link>
            )}
          </li>
        );
      })}
    </ol>
  );
}
