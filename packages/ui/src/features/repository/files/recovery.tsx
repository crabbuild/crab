import {
  listFileDrafts,
  parseFileDraft,
  clearFileDraft,
  fileDraftEvent,
  type FileDraftCheckpoint,
} from "./draft";
import { useContext, useState, useEffect } from "react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Link } from "@/components/navigation/link";
import { RequestIdentity } from "@/lib/request-lifetime";
import { repoHref } from "@/lib/repository-route";
import type { Repository } from "@/lib/api";
import { useFileCommands } from "./commands";

export function FileRecovery({ repositories }: { repositories: Repository[] }) {
  return (
    <>
      <FileDraftRecovery repositories={repositories} />
      <FileCommandRecovery repositories={repositories} />
    </>
  );
}
function FileCommandRecovery({ repositories }: { repositories: Repository[] }) {
  const account = useContext(RequestIdentity);
  const commands = useFileCommands();
  const [files, setFiles] = useState<File[]>([]);
  const [discard, setDiscard] = useState<string | null>(null);
  if (!account || (!commands.raw && !commands.error && !commands.confirmed))
    return null;
  const intent = commands.intent;
  const repo = intent && repositories.find((r) => r.id === intent.repo.id);
  return (
    <section
      aria-label="Saved file command"
      className="notice mx-auto max-w-6xl space-y-2"
    >
      <h2>Saved file command</h2>
      <p>
        Recovery belongs to your account in this tab. Closing the tab ends local
        recovery. Current repository access is still required.
      </p>
      {commands.error && <p role="alert">{commands.error}</p>}
      {commands.confirmed && (
        <p role="status">
          File command confirmed: <code>{commands.confirmed.commit}</code>.{" "}
          <a
            download="crab-file-result.json"
            href={`data:application/json;charset=utf-8,${encodeURIComponent(JSON.stringify(commands.confirmed))}`}
          >
            Export confirmed file result
          </a>
        </p>
      )}
      {commands.raw && (
        <>
          <p>
            {intent
              ? `${intent.repo.owner}/${intent.repo.name} · ${intent.body.branch} · ${intent.body.message}`
              : "Unreadable file command"}
          </p>
          <p>
            {commands.unsent
              ? "No file request was sent: its checkpoint could not be saved. The captured input remains available for export."
              : "A missing reply does not prove that no Git commit was published. Retry only this original command; conflicts and access denials retain it."}
          </p>
          {repo && (
            <Button asChild variant="outline">
              <Link href={repoHref(repo, { rev: intent?.body.branch })}>
                Open original repository
              </Link>
            </Button>
          )}
          {intent?.kind === "upload" && (
            <div>
              <p>
                Reselect the original files. Names, paths, sizes, content hashes
                and original request bytes must match before any upload is sent.
              </p>
              <ul>
                {intent.files.map((f) => (
                  <li key={f.path_hex}>
                    {f.name} · {f.size} bytes
                  </li>
                ))}
              </ul>
              <Input
                type="file"
                multiple
                aria-label="Reselect original upload files"
                disabled={commands.pending}
                onChange={(event) =>
                  setFiles(Array.from(event.target.files ?? []))
                }
              />
            </div>
          )}
          {intent && (
            <Button
              disabled={commands.pending}
              onClick={() => void commands.retry(files)}
            >
              Retry original file command
            </Button>
          )}
          <Button asChild variant="ghost">
            <a
              download="crab-file-command.json"
              href={`data:application/json;charset=utf-8,${encodeURIComponent(commands.raw)}`}
            >
              Export file command
            </a>
          </Button>
          {discard === commands.raw ? (
            <>
              <p>
                Discard removes local recovery only. A commit may already exist.
                Inspect the repository before creating a new command.
              </p>
              <Button
                variant="destructive"
                disabled={commands.pending}
                onClick={() => {
                  if (discard !== null) commands.discard(discard);
                  setDiscard(null);
                  setFiles([]);
                }}
              >
                Confirm discard file command
              </Button>
              <Button variant="ghost" onClick={() => setDiscard(null)}>
                Keep file command
              </Button>
            </>
          ) : (
            <Button
              variant="outline"
              disabled={commands.pending}
              onClick={() => setDiscard(commands.raw)}
            >
              Discard file command
            </Button>
          )}
        </>
      )}
      <Button
        variant="outline"
        disabled={commands.pending}
        onClick={commands.reload}
      >
        Retry file storage
      </Button>
    </section>
  );
}

function FileDraftRecovery({ repositories }: { repositories: Repository[] }) {
  const account = useContext(RequestIdentity);
  const [volatile, setVolatile] = useState<
    (FileDraftCheckpoint & { owner?: object })[]
  >([]);
  const [, refresh] = useState(0);
  const [error, setError] = useState<string>();
  const [discard, setDiscard] = useState<FileDraftCheckpoint | null>(null);
  useEffect(() => {
    const changed = (event: Event) => {
      const detail = (
        event as CustomEvent<
          FileDraftCheckpoint & {
            volatile?: boolean;
            removed?: boolean;
            owner?: object;
          }
        >
      ).detail;
      if (detail)
        setVolatile((old) => {
          // Replace failed edits from this mounted owner instead of retaining
          // every keystroke; a different editor's original remains exportable.
          const rest = old.filter(
            (row) =>
              row.key !== detail.key ||
              (row.content !== detail.content &&
                (!detail.owner || row.owner !== detail.owner)),
          );
          return detail.volatile
            ? [
                ...rest,
                {
                  key: detail.key,
                  content: detail.content,
                  owner: detail.owner,
                },
              ]
            : rest;
        });
      refresh((n) => n + 1);
    };
    window.addEventListener(fileDraftEvent, changed);
    return () => window.removeEventListener(fileDraftEvent, changed);
  }, []);
  if (!account) return null;
  let rows: ReturnType<typeof listFileDrafts> = [];
  let unavailable = false;
  try {
    rows = listFileDrafts(account);
  } catch {
    unavailable = true;
  }
  const pending = volatile.flatMap((row) => {
    try {
      return [{ ...row, record: parseFileDraft(row, account), volatile: true }];
    } catch {
      return [];
    }
  });
  const drafts = [
    ...rows.map((row) => ({ ...row, volatile: false })),
    ...pending,
  ];
  if (!drafts.length && !error && !unavailable) return null;
  return (
    <section
      aria-label="Saved file drafts"
      className="notice mx-auto max-w-6xl space-y-2"
    >
      <h2>Saved file drafts</h2>
      <p>
        Text drafts retain their original branch, commit and file identity. A
        changed source never silently retargets saved text. Discard removes this
        copy only; submitted commands keep their separate recovery record.
      </p>
      {(error || unavailable) && (
        <p role="alert">
          {error ??
            "File draft storage is unavailable. Allow storage and retry; any unsaved text below remains available for export."}
        </p>
      )}
      {drafts.map((row, index) => {
        const repo =
          row.record && repositories.find((r) => r.id === row.record?.repo.id);
        return (
          <div key={`${row.key}:${index}`} className="space-y-2 border-t py-2">
            <p>
              {row.record
                ? `${row.record.repo.owner}/${row.record.repo.name} · ${row.record.source.kind} · ${row.record.data.name || row.record.source.path_hex} · ${row.record.source.branch}`
                : "Unreadable file draft"}
              {row.volatile ? " · Unsaved" : ""}
            </p>
            {row.record && (
              <p>
                Original commit: <code>{row.record.source.head}</code>
              </p>
            )}
            {repo && row.record && (
              <Button asChild variant="outline">
                <Link
                  href={repoHref(repo, {
                    rev: row.record.source.head,
                    path: row.record.source.path_hex,
                    kind: row.record.source.kind === "edit" ? "Blob" : "Tree",
                  })}
                >
                  Review original file source
                </Link>
              </Button>
            )}
            <Button asChild variant="ghost">
              <a
                download="crab-file-draft.json"
                href={`data:application/json;charset=utf-8,${encodeURIComponent(row.content)}`}
              >
                Export file draft
              </a>
            </Button>
            {discard?.key === row.key && discard.content === row.content ? (
              <>
                <p>
                  Discard only this exact draft copy? A submitted file command
                  is not cancelled.
                </p>
                <Button
                  variant="destructive"
                  onClick={() => {
                    try {
                      if (row.volatile)
                        window.dispatchEvent(
                          new CustomEvent(fileDraftEvent, {
                            detail: {
                              key: row.key,
                              content: row.content,
                              removed: true,
                            },
                          }),
                        );
                      else if (!clearFileDraft(row))
                        throw new Error(
                          "The draft changed. Review the latest copy before discarding.",
                        );
                      setDiscard(null);
                      setError(undefined);
                    } catch {
                      setError(
                        "The file draft could not be removed. Its exact copy remains available for export.",
                      );
                    }
                  }}
                >
                  Confirm discard file draft
                </Button>
                <Button variant="ghost" onClick={() => setDiscard(null)}>
                  Keep file draft
                </Button>
              </>
            ) : (
              <Button variant="outline" onClick={() => setDiscard(row)}>
                Discard file draft
              </Button>
            )}
          </div>
        );
      })}
      {unavailable && (
        <Button onClick={() => refresh((n) => n + 1)}>
          Retry file draft storage
        </Button>
      )}
    </section>
  );
}
