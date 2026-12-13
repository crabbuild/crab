import { useState } from "react";
import { useMutation } from "@/components/discussion/mutations";
import { Button } from "@/components/ui/button";
import { Field, FieldLabel } from "@/components/ui/field";
import { Textarea } from "@/components/ui/textarea";
import type { GithubAccount } from "@/features/settings/github-setup";
import { ProviderMark } from "@/features/settings/provider-mark";
import { MutationError } from "./feedback";
import type { SharedJob } from "./shared-connection";

type Panel = { id: string; action: "rotate" | "revoke" | "adopt" };

export function ProviderAccounts({
  accounts,
  jobs,
  path,
  csrf,
  query,
  disabled,
  refresh,
  add,
}: {
  accounts: GithubAccount[];
  jobs: SharedJob[];
  path: string;
  csrf: string;
  query: string;
  disabled: boolean;
  refresh: () => void;
  add: (kind: "github_actions" | "github_checks", id?: string) => void;
}) {
  const [panel, setPanel] = useState<Panel>();
  const mutation = useMutation(csrf, null);
  const busy = disabled || mutation.pending;
  function show(next?: Panel) {
    mutation.reset();
    setPanel(next);
  }
  async function change(input: object) {
    if (await mutation.run(path + "/github/connections", "POST", input)) {
      show();
      refresh();
    }
  }
  const matches = (label: string) =>
    label.toLowerCase().includes(query.trim().toLowerCase());
  const cancel = (
    <Button
      variant="outline"
      size="sm"
      type="button"
      disabled={mutation.pending}
      onClick={() => show()}
    >
      Cancel
    </Button>
  );
  return (
    <section className="grid gap-3" aria-label="Provider accounts">
      <h3 className="font-semibold">GitHub Apps</h3>
      <p className="text-sm text-muted-foreground">
        Owners can reuse an installation across workflows and checks. Repository
        admins can only attach the integrations you configure.
      </p>
      <div className="flex flex-wrap gap-2">
        <Button
          size="sm"
          disabled={busy}
          onClick={() => add("github_actions", "new")}
        >
          Connect Actions App
        </Button>
        <Button
          size="sm"
          variant="outline"
          disabled={busy}
          onClick={() => add("github_checks", "new")}
        >
          Connect Checks App
        </Button>
      </div>
      <MutationError
        error={
          mutation.conflict
            ? "The account or its integrations changed, or this installation is already connected. Refresh and check the list."
            : mutation.error
        }
      />
      <ul className="divide-y rounded-lg border text-sm">
        {accounts
          .filter((app) => matches("GitHub " + app.slug + " " + app.account))
          .map((app) => {
            const bound = jobs.filter((job) => job.authorization === app.id);
            const current = panel?.id === app.id ? panel.action : undefined;
            return (
              <li key={app.id} className="grid min-w-0 gap-3 p-4">
                <div className="flex items-center gap-3">
                  <ProviderMark provider="github_actions" />
                  <div className="min-w-0 break-words">
                    <strong>
                      {app.account} · {app.slug}
                    </strong>
                    <p className="text-muted-foreground">
                      App #{app.app_id} · Installation #{app.installation} · Key
                      version {app.version + 1}
                    </p>
                  </div>
                </div>
                <p className="break-words">
                  {bound.length
                    ? "Used by " + bound.map((job) => job.name).join(", ")
                    : "No integrations yet"}
                </p>
                {current === "rotate" ? (
                  <form
                    className="grid gap-3"
                    onSubmit={(e) => {
                      e.preventDefault();
                      const pem = String(
                        new FormData(e.currentTarget).get("pem"),
                      ).trim();
                      void change({
                        action: "rotate",
                        id: app.id,
                        expected: app.version,
                        pem,
                      });
                    }}
                  >
                    <Field>
                      <FieldLabel htmlFor="rotate-app-key">
                        New private key for App #{app.app_id} (PEM)
                      </FieldLabel>
                      <Textarea
                        required
                        disabled={busy}
                        name="pem"
                        id="rotate-app-key"
                        maxLength={16384}
                        spellCheck={false}
                        autoComplete="off"
                      />
                    </Field>
                    <p>
                      Crab verifies the installation first. All listed
                      integrations will use the new key. Remove the old key on
                      GitHub after testing.
                    </p>
                    <div className="flex gap-2">
                      <Button type="submit" size="sm" disabled={busy}>
                        Verify and rotate
                      </Button>
                      {cancel}
                    </div>
                  </form>
                ) : current === "revoke" ? (
                  <div className="grid gap-2">
                    <p>
                      Disconnecting deletes the saved key and all {bound.length}{" "}
                      listed integrations. Required checks will block merges.
                      The App stays installed on GitHub.
                    </p>
                    <div className="flex gap-2">
                      <Button
                        size="sm"
                        variant="destructive"
                        disabled={busy}
                        onClick={() =>
                          void change({
                            action: "revoke",
                            id: app.id,
                            expected: app.version,
                            jobs: bound.map((job) => job.id),
                          })
                        }
                      >
                        Disconnect and remove integrations
                      </Button>
                      {cancel}
                    </div>
                  </div>
                ) : (
                  <div className="flex flex-wrap gap-2">
                    {app.actions && (
                      <Button
                        size="sm"
                        disabled={busy}
                        onClick={() => add("github_actions", app.id)}
                      >
                        Add workflow
                      </Button>
                    )}
                    {app.checks && (
                      <Button
                        size="sm"
                        disabled={busy}
                        onClick={() => add("github_checks", app.id)}
                      >
                        Add check
                      </Button>
                    )}
                    <Button
                      variant="outline"
                      size="sm"
                      disabled={busy}
                      onClick={() => show({ action: "rotate", id: app.id })}
                    >
                      Rotate key
                    </Button>
                    <Button
                      variant="outline"
                      size="sm"
                      disabled={busy}
                      onClick={() => show({ action: "revoke", id: app.id })}
                    >
                      Disconnect App
                    </Button>
                  </div>
                )}
              </li>
            );
          })}
        {jobs
          .filter(
            (job) =>
              !job.authorization &&
              (job.provider === "github_actions" || job.reader_app_id) &&
              matches("GitHub " + job.name),
          )
          .map((job) => (
            <li key={job.id} className="grid justify-items-start gap-2 p-4">
              <strong>{job.name} · Dedicated App key</strong>
              {panel?.id === job.id && panel.action === "adopt" ? (
                <>
                  <p>
                    Allow organization owners to browse all repositories granted
                    to this App and create other integrations. The existing job
                    and its attachments stay in place.
                  </p>
                  <div className="flex gap-2">
                    <Button
                      size="sm"
                      disabled={busy}
                      onClick={() =>
                        void change({
                          action: "adopt",
                          binding: job.id,
                          expected: job.version,
                        })
                      }
                    >
                      Verify and share App
                    </Button>
                    {cancel}
                  </div>
                </>
              ) : (
                <Button
                  size="sm"
                  variant="outline"
                  disabled={busy}
                  onClick={() => show({ action: "adopt", id: job.id })}
                >
                  Reuse existing App
                </Button>
              )}
            </li>
          ))}
        <li className="hidden p-4 only:block">
          {query ? "No matching accounts." : "No GitHub Apps connected yet."}
        </li>
      </ul>
    </section>
  );
}
