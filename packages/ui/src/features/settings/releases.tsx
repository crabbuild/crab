import { useMutation } from "@/components/discussion/mutations";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import { endpoint, type Repository } from "@/lib/api";
import { useReleasePolicy, type ReleasePolicy } from "../releases/api";

export function ReleaseSettings({
  repo,
  csrf,
}: {
  repo: Repository;
  csrf: string;
}) {
  const policy = useReleasePolicy(repo);
  const mutation = useMutation(csrf, repo);
  if (policy.data?.mirror) return null;
  return (
    <section className="settings-section" aria-labelledby="releases-heading">
      <header>
        <div>
          <h3 id="releases-heading">Immutable releases</h3>
          <p>
            Lock each release, its tag and its files when published. Turning
            this off leaves existing locks in place.
          </p>
        </div>
      </header>
      <Result state={policy}>
        {(current) => (
          <div className="grid justify-items-start gap-3 p-4">
            <p role="status">
              {current.lock_future_releases
                ? "Future releases will lock on publication."
                : "Future releases will remain editable."}
            </p>
            {mutation.error && (
              <p role="alert" className="text-destructive">
                {mutation.error}
              </p>
            )}
            <Button
              variant="outline"
              disabled={repo.archived || mutation.pending}
              onClick={async () => {
                if (mutation.conflict) {
                  mutation.reset();
                  policy.retry();
                  return;
                }
                const result = await mutation.run<ReleasePolicy>(
                  endpoint(repo, "settings/releases"),
                  "PUT",
                  {
                    request_id: crypto.randomUUID(),
                    expected_version: current.version,
                    lock_future_releases: !current.lock_future_releases,
                  },
                );
                if (result) policy.retry();
              }}
            >
              {mutation.conflict
                ? "Reload settings"
                : current.lock_future_releases
                  ? "Allow edits to future releases"
                  : "Lock future releases"}
            </Button>
          </div>
        )}
      </Result>
    </section>
  );
}
