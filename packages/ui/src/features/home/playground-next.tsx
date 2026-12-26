import { Link } from "@/components/navigation/link";
import { Commands } from "@/features/repository/empty";
import { repoHref } from "@/lib/repository-route";
import { createProject } from "./playground-progress";

export function PlaygroundNext({ personal }: { personal: string | null }) {
  const repo = personal ? { owner: "local", name: personal } : null;
  return (
    <section
      aria-label="Next steps"
      className="min-w-0 space-y-3 rounded-lg border p-3 [&_a]:underline [&_a]:underline-offset-4"
    >
      <h3 className="font-semibold">Bring your own project</h3>
      <div className="flex flex-wrap gap-x-4 gap-y-2">
        {repo ? (
          <Link href={repoHref(repo, { view: "upload", rev: "main" })}>
            Upload a file or dataset
          </Link>
        ) : (
          <Link href={createProject}>Create a repository</Link>
        )}
        <Link href="/-/repositories/import">Import from GitHub</Link>
        <a href="https://crab.build/docs/server/deployment">
          Deploy Crab Server
        </a>
      </div>
      {repo && (
        <details>
          <summary className="cursor-pointer font-medium">
            Push a change with Git
          </summary>
          <p className="my-2">
            Run in a new directory with Git configured. Refresh your repository
            to see the commit.
          </p>
          <Commands
            title={"Clone local/" + personal + " and add a note"}
            commands={`git clone '${location.origin}/git${repoHref(repo).replaceAll("'", "%27")}.git' crab-notes &&
cd crab-notes &&
echo 'My first Crab change' >> notes.txt &&
git add notes.txt &&
git commit -m 'Add a field note' &&
git push origin HEAD:refs/heads/main`}
          />
        </details>
      )}
      <details>
        <summary className="cursor-pointer font-medium">
          Try team sign-in and permissions
        </summary>
        <p className="my-2">
          Stop this Playground in settings first. Use a new directory and the
          default team project with ports 8788 and 18080 free. Open
          127.0.0.1:8788 in separate profiles to compare access in demo/team.{" "}
          <a href="https://github.com/crabbuild/crab/blob/main/crates/crab-server/deploy/oidc/README.md#start-the-idp">
            Local test accounts
          </a>
        </p>
        <Commands
          title="Start the team Playground"
          commands="docker compose -f oci://ghcr.io/crabbuild/crab-server:playground-team up -d --wait --yes"
        />
      </details>
    </section>
  );
}
