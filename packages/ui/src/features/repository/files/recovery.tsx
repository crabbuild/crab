import {
  listFileDrafts,
  parseFileDraft,
  clearFileDraft,
  fileDraftEvent,
  type FileDraftCheckpoint,
} from "./draft";
import { useContext, useState, useEffect } from "react";
import { Button } from "@/components/ui/button";
import { UploadPicker } from "./upload-picker";
import type { SelectedFile } from "./upload";
import { Link } from "@/components/navigation/link";
import { RecoveryPanel } from "@/components/request/recovery-panel";
import { GitCommitIcon, PencilIcon } from "@primer/octicons-react";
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
  const [files, setFiles] = useState<SelectedFile[]>([]);
  const [discard, setDiscard] = useState<string | null>(null);
  if (!account || (!commands.raw && !commands.error && !commands.confirmed))
    return null;
  const intent = commands.intent;
  const repo = intent && repositories.find((r) => r.id === intent.repo.id);
  return (
    <RecoveryPanel
      title="Saved file command"
      label="File command"
      icon={<GitCommitIcon size={14} aria-hidden="true" />}
      alert={!!commands.error}
      description="Recovery belongs to your account in this tab. Closing the tab ends local recovery. Current repository access is still required."
    >
      <div className="grid gap-2.5 px-4 py-3">
        {commands.error && (
          <p role="alert" className="text-destructive">
            {commands.error}
          </p>
        )}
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
            <p className="font-medium wrap-anywhere">
              {intent
                ? `${intent.repo.owner}/${intent.repo.name} · ${intent.body.branch} · ${intent.body.message}`
                : "Unreadable file command"}
            </p>
            <p className="text-muted-foreground">
              {commands.unsent
                ? "No file request was sent: its checkpoint could not be saved. The captured input remains available for export."
                : "A missing reply does not prove that no Git commit was published. Retry only this original command; conflicts and access denials retain it."}
            </p>
            {intent?.kind === "upload" && (
              <div className="grid gap-2">
                <p>
                  Reselect the original files or folders. Only the listed paths
                  will be sent. Names, paths, sizes, content hashes and original
                  request bytes must match before any upload is sent.
                </p>
                {intent.generated && (
                  <p>
                    The generated README.md is saved with this command. Reselect
                    only the original data files.
                  </p>
                )}
                <ul className="max-h-64 overflow-auto wrap-anywhere">
                  {intent.files.map((f) => (
                    <li key={f.path_hex}>
                      {f.name} · {f.size} bytes
                    </li>
                  ))}
                </ul>
                <UploadPicker
                  disabled={commands.pending}
                  recovery
                  select={(added) => {
                    const next = new Map(files.map((row) => [row.name, row]));
                    const names = new Set(intent.files.map((f) => f.name));
                    for (const row of added)
                      if (names.has(row.name)) next.set(row.name, row);
                    setFiles([...next.values()]);
                  }}
                />
                <p role="status">
                  {commands.progress ??
                    `${files.length} of ${intent.files.length} original paths selected`}
                </p>
              </div>
            )}
            <div className="flex flex-wrap gap-2">
              {intent && (
                <Button
                  size="sm"
                  disabled={commands.pending}
                  onClick={() =>
                    void commands.retry(files).then((result) => {
                      if (result) setFiles([]);
                    })
                  }
                >
                  Retry original file command
                </Button>
              )}
              {repo && (
                <Button asChild size="sm" variant="outline">
                  <Link href={repoHref(repo, { rev: intent?.body.branch })}>
                    Open original repository
                  </Link>
                </Button>
              )}
              <Button asChild size="sm" variant="ghost">
                <a
                  download="crab-file-command.json"
                  href={`data:application/json;charset=utf-8,${encodeURIComponent(commands.raw)}`}
                >
                  Export file command
                </a>
              </Button>
              {discard !== commands.raw && (
                <Button
                  size="sm"
                  variant="ghost"
                  disabled={commands.pending}
                  onClick={() => setDiscard(commands.raw)}
                >
                  Discard file command
                </Button>
              )}
            </div>
            {discard === commands.raw && (
              <div className="grid gap-2">
                <p>
                  Discard removes local recovery only. A commit may already
                  exist. Inspect the repository before creating a new command.
                </p>
                <div className="flex flex-wrap gap-2">
                  <Button
                    size="sm"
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
                  <Button
                    size="sm"
                    variant="ghost"
                    onClick={() => setDiscard(null)}
                  >
                    Keep file command
                  </Button>
                </div>
              </div>
            )}
          </>
        )}
        <Button
          className="w-fit"
          size="sm"
          variant="outline"
          disabled={commands.pending}
          onClick={commands.reload}
        >
          Retry file storage
        </Button>
      </div>
    </RecoveryPanel>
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
    <RecoveryPanel
      title="Saved file drafts"
      label="File drafts"
      icon={<PencilIcon size={14} aria-hidden="true" />}
      count={drafts.length || undefined}
      alert={!!error || unavailable || drafts.some((row) => row.volatile)}
      description="Text drafts retain their original branch, commit and file identity. A changed source never silently retargets saved text. Discard removes this copy only; submitted commands keep their separate recovery record."
    >
      {(error || unavailable) && (
        <p role="alert" className="px-4 py-3 text-destructive">
          {error ??
            "File draft storage is unavailable. Allow storage and retry; any unsaved text below remains available for export."}
        </p>
      )}
      {drafts.map((row, index) => {
        const repo =
          row.record && repositories.find((r) => r.id === row.record?.repo.id);
        return (
          <div key={`${row.key}:${index}`} className="grid gap-2 px-4 py-3">
            <p className="font-medium wrap-anywhere">
              {row.record
                ? `${row.record.repo.owner}/${row.record.repo.name} · ${row.record.source.kind} · ${row.record.data.name || row.record.source.path_hex} · ${row.record.source.branch}`
                : "Unreadable file draft"}
              {row.volatile ? " · Unsaved" : ""}
            </p>
            {row.record && (
              <p className="text-muted-foreground">
                Original commit: <code>{row.record.source.head}</code>
              </p>
            )}
            <div className="flex flex-wrap gap-2">
              {repo && row.record && (
                <Button asChild size="sm" variant="outline">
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
              <Button asChild size="sm" variant="ghost">
                <a
                  download="crab-file-draft.json"
                  href={`data:application/json;charset=utf-8,${encodeURIComponent(row.content)}`}
                >
                  Export file draft
                </a>
              </Button>
              {!(
                discard?.key === row.key && discard.content === row.content
              ) && (
                <Button
                  size="sm"
                  variant="ghost"
                  onClick={() => setDiscard(row)}
                >
                  Discard file draft
                </Button>
              )}
            </div>
            {discard?.key === row.key && discard.content === row.content && (
              <div className="grid gap-2">
                <p>
                  Discard only this exact draft copy? A submitted file command
                  is not cancelled.
                </p>
                <div className="flex flex-wrap gap-2">
                  <Button
                    size="sm"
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
                  <Button
                    size="sm"
                    variant="ghost"
                    onClick={() => setDiscard(null)}
                  >
                    Keep file draft
                  </Button>
                </div>
              </div>
            )}
          </div>
        );
      })}
      {unavailable && (
        <div className="px-4 py-3">
          <Button size="sm" onClick={() => refresh((n) => n + 1)}>
            Retry file draft storage
          </Button>
        </div>
      )}
    </RecoveryPanel>
  );
}
