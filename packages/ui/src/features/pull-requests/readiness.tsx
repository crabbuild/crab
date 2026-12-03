import { Button } from "@/components/ui/button";
import { endpoint, type Repository } from "@/lib/api";
import { useMutation } from "@/components/discussion/mutations";
import { GitPullRequestDraftIcon } from "@primer/octicons-react";

export function PullReadinessControl({
  repo,
  pull,
  csrf,
  onSaved,
  variant = "default",
}: {
  repo: Repository;
  pull: {
    number: number;
    version: number;
    draft: boolean;
    can_manage: boolean;
  };
  csrf: string;
  onSaved: () => void;
  variant?: "default" | "sidebar";
}) {
  const mutation = useMutation(csrf, repo);
  if (!pull.can_manage || repo.archived) return null;
  const sidebar = variant === "sidebar";
  return (
    <div
      className={
        sidebar
          ? "grid gap-1.5"
          : `pull-readiness-control${pull.draft ? " merge-footer" : ""}`
      }
    >
      <Button
        size={sidebar ? "lg" : "sm"}
        variant={sidebar ? "ghost" : pull.draft ? "default" : "ghost"}
        className={sidebar ? "pull-sidebar-action" : undefined}
        disabled={mutation.pending}
        onClick={async () => {
          const saved = await mutation.run(
            endpoint(repo, `pulls/${pull.number}/readiness`),
            "PUT",
            { version: pull.version, draft: !pull.draft },
          );
          if (saved) onSaved();
        }}
      >
        {sidebar && <GitPullRequestDraftIcon aria-hidden="true" />}
        {mutation.pending
          ? "Saving…"
          : pull.draft
            ? "Mark ready for review"
            : "Convert to draft"}
      </Button>
      {mutation.error && (
        <p className="error" role="alert">
          {mutation.error}
        </p>
      )}
      {mutation.conflict && (
        <Button variant="outline" size="sm" onClick={onSaved}>
          Reload pull request
        </Button>
      )}
    </div>
  );
}
