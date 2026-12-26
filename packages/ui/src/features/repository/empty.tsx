import { useState } from "react";
import { Copy, FilePlus2, Upload } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Link } from "@/components/navigation/link";
import type { Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";

export function Commands({
  title,
  commands,
}: {
  title: string;
  commands: string;
}) {
  const [result, setResult] = useState("");
  return (
    <div className="min-w-0 space-y-2">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h3 className="font-medium">{title}</h3>
        <Button
          size="sm"
          variant="outline"
          onClick={async () => {
            try {
              await navigator.clipboard.writeText(commands);
              setResult("Copied");
            } catch {
              setResult("Select the commands and copy manually.");
            }
          }}
        >
          <Copy aria-hidden="true" />
          Copy commands
        </Button>
      </div>
      <pre className="overflow-auto rounded-lg bg-muted p-3 text-xs select-all">
        <code>{commands}</code>
      </pre>
      <span role="status">{result}</span>
    </div>
  );
}

export function EmptyRepository({
  repo,
  branch,
  canWrite,
}: {
  repo: Repository;
  branch: string | null;
  canWrite: boolean;
}) {
  const url =
    window.location.origin +
    "/git" +
    repoHref(repo).replaceAll("'", "%27") +
    ".git";
  const name = branch?.slice("refs/heads/".length);
  // Git permits shell metacharacters in branch names. Quote the entire refspec.
  const target = "'HEAD:" + branch?.replaceAll("'", "'\\''") + "'";
  return (
    <section className="mx-auto w-full max-w-3xl space-y-5 rounded-xl border p-5 text-sm">
      <h2 className="text-lg font-semibold">This repository is empty</h2>
      {!canWrite || !branch ? (
        <p>Ask a maintainer to push the first commit.</p>
      ) : (
        <>
          <p>
            Make the first commit on <code className="break-all">{name}</code>{" "}
            in your browser or with Git. No Crab CLI is required.
          </p>
          <div className="flex flex-wrap gap-2">
            <Button asChild>
              <Link href={repoHref(repo, { view: "create", rev: branch })}>
                <FilePlus2 />
                Create README
              </Link>
            </Button>
            <Button asChild variant="outline">
              <Link href={repoHref(repo, { view: "upload", rev: branch })}>
                <Upload />
                Upload files
              </Link>
            </Button>
          </div>
          <Commands
            title="Start in a new folder"
            commands={`git clone '${url}' crab-project
cd crab-project
echo '# Welcome' > README.md
git add README.md
git commit -m 'Initial commit'
git push origin ${target}`}
          />
          <Commands
            title="Push an existing Git repository"
            commands={`git remote add crab '${url}'
git push crab ${target}`}
          />
          <Link className="underline" href="/-/repositories/import">
            Import from GitHub into a new repository
          </Link>
        </>
      )}
    </section>
  );
}
