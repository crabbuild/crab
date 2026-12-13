import { useState } from "react";
import { useMutation } from "@/components/discussion/mutations";
import { Button } from "@/components/ui/button";
import { Field, FieldLabel } from "@/components/ui/field";
import { Textarea } from "@/components/ui/textarea";
import type {
  ProviderAccount,
  Provider,
} from "@/features/settings/configure-integration";
import { NetlifyAccess } from "@/features/settings/netlify-access";
import { Input } from "@/components/ui/input";
import { providerName } from "@/lib/integrations";
import { ProviderMark } from "@/features/settings/provider-mark";
import { MutationError } from "./feedback";
import type { SharedJob } from "./shared-connection";

type Panel = { id: string; action: "rotate" | "revoke" };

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
  accounts: ProviderAccount[];
  jobs: SharedJob[];
  path: string;
  csrf: string;
  query: string;
  disabled: boolean;
  refresh: () => void;
  add: (kind: Provider, id?: string) => void;
}) {
  const [panel, setPanel] = useState<Panel>();
  const [authorizing, setAuthorizing] = useState(false);
  const mutation = useMutation(csrf, null);
  const busy = disabled || mutation.pending;
  function show(next?: Panel) {
    mutation.reset();
    setAuthorizing(false);
    setPanel(next);
  }
  async function change(input: object) {
    if (await mutation.run(path + "/connections", "POST", input)) {
      show();
      refresh();
    }
  }
  const matches = (label: string) =>
    label.toLowerCase().includes(query.trim().toLowerCase());
  const token = (
    <Field>
      <FieldLabel htmlFor="rotate-token">Replacement provider token</FieldLabel>
      <Input
        name="secret"
        id="rotate-token"
        type="password"
        required
        disabled={busy}
        autoComplete="off"
        maxLength={1024}
      />
    </Field>
  );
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
      <h3 className="font-semibold">Saved accounts</h3>
      <p className="text-sm text-muted-foreground">
        Save a credential from Available to reuse it here. Repository admins can
        only attach integrations you configure.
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
          .filter((a) =>
            matches(
              a.kind === "github"
                ? "GitHub " + a.slug + " " + a.account
                : providerName(a.provider) +
                    " " +
                    a.name +
                    " " +
                    (a.endpoint ?? ""),
            ),
          )
          .map((app) => {
            const github = app.kind === "github";
            const bound = jobs.filter((job) => job.authorization === app.id);
            const current = panel?.id === app.id ? panel.action : undefined;
            return (
              <li key={app.id} className="grid min-w-0 gap-3 p-4">
                <div className="flex items-center gap-3">
                  <ProviderMark
                    provider={github ? "github_actions" : app.provider}
                  />
                  <div className="min-w-0 break-words">
                    <strong>
                      {github
                        ? app.account + " · " + app.slug
                        : providerName(app.provider) + " · " + app.name}
                    </strong>
                    <p className="text-muted-foreground">
                      {github
                        ? "App #" +
                          app.app_id +
                          " · Installation #" +
                          app.installation +
                          " · Key version "
                        : (app.endpoint ? app.endpoint + " · " : "") +
                          app.id.slice(-8) +
                          " · Token version "}
                      {app.version + 1}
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
                      if (authorizing || busy) return;
                      const secret = String(
                        new FormData(e.currentTarget).get("secret"),
                      ).trim();
                      void change({
                        action: "rotate",
                        id: app.id,
                        expected: app.version,
                        secret,
                      });
                    }}
                  >
                    {github ? (
                      <Field>
                        <FieldLabel htmlFor="rotate-app-key">
                          New private key for App #{app.app_id} (PEM)
                        </FieldLabel>
                        <Textarea
                          required
                          disabled={busy}
                          name="secret"
                          id="rotate-app-key"
                          maxLength={16384}
                          spellCheck={false}
                          autoComplete="off"
                        />
                      </Field>
                    ) : app.provider === "netlify" ? (
                      <NetlifyAccess
                        change={setAuthorizing}
                        authorize={(input) =>
                          mutation.run(path + "/netlify/oauth", "POST", input)
                        }
                      >
                        {token}
                      </NetlifyAccess>
                    ) : (
                      token
                    )}
                    <p>
                      {github
                        ? "Crab verifies the installation first. Remove the old key on GitHub after testing."
                        : "All listed integrations will use this token immediately. Test each connection before retiring the old token."}
                    </p>
                    <div className="flex gap-2">
                      <Button
                        type="submit"
                        size="sm"
                        disabled={busy || authorizing}
                      >
                        {github ? "Verify and rotate" : "Save replacement"}
                      </Button>
                      {cancel}
                    </div>
                  </form>
                ) : current === "revoke" ? (
                  <div className="grid gap-2">
                    <p>
                      Disconnecting deletes the saved credential and all{" "}
                      {bound.length} listed integrations. Required checks will
                      block merges.
                      {github
                        ? "The App stays installed on GitHub."
                        : "Revoke the token separately at the provider."}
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
                    {!github && (
                      <Button
                        size="sm"
                        disabled={busy}
                        onClick={() => add(app.provider, app.id)}
                      >
                        Add integration
                      </Button>
                    )}
                    {!github && app.provider === "gitlab" && (
                      <Button
                        size="sm"
                        disabled={busy}
                        onClick={() => add("gitlab_status", app.id)}
                      >
                        Add status
                      </Button>
                    )}
                    {github && app.actions && (
                      <Button
                        size="sm"
                        disabled={busy}
                        onClick={() => add("github_actions", app.id)}
                      >
                        Add workflow
                      </Button>
                    )}
                    {github && app.checks && (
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
                      {github ? "Rotate key" : "Rotate token"}
                    </Button>
                    <Button
                      variant="outline"
                      size="sm"
                      disabled={busy}
                      onClick={() => show({ action: "revoke", id: app.id })}
                    >
                      {github ? "Disconnect App" : "Disconnect account"}
                    </Button>
                  </div>
                )}
              </li>
            );
          })}
        <li className="hidden p-4 only:block">
          {query ? "No matching accounts." : "No provider accounts yet."}
        </li>
      </ul>
    </section>
  );
}
