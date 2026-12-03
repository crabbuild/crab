import { useContext, useState } from "react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Link } from "@/components/navigation/link";
import { RequestIdentity } from "@/lib/request-lifetime";
import { repoHref } from "@/lib/repository-route";
import type { Repository } from "@/lib/api";
import { useFileCommands } from "./commands";

export function FileRecovery({ repositories }: { repositories: Repository[] }) {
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
