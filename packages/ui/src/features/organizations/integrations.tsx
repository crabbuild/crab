import { useState } from "react";
import {
  MarkGithubIcon,
  GitBranchIcon,
  StackIcon,
  CloudIcon,
  PlugIcon,
  PlusIcon,
  SearchIcon,
} from "@primer/octicons-react";
import { useMutation } from "@/components/discussion/mutations";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import {
  ConfigureIntegration,
  type Provider,
} from "@/features/settings/configure-integration";
import { useRequest } from "@/lib/api";
import { providerName } from "@/lib/integrations";
import { MutationError } from "./feedback";

const providers = {
  github_actions: [
    MarkGithubIcon,
    "Run a workflow with a GitHub App",
    "bg-foreground text-background",
  ],
  gitlab: [
    GitBranchIcon,
    "Start a GitLab.com project pipeline",
    "bg-orange-500/15 text-orange-700 dark:text-orange-300",
  ],
  buildkite: [
    StackIcon,
    "Queue builds on your Buildkite agents",
    "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300",
  ],
  azure_pipelines: [
    CloudIcon,
    "Run an Azure DevOps YAML pipeline",
    "bg-blue-500/15 text-blue-700 dark:text-blue-300",
  ],
  external: [
    PlugIcon,
    "Connect a custom runner over HTTPS",
    "bg-purple-500/15 text-purple-700 dark:text-purple-300",
  ],
} satisfies Record<Provider, [typeof PlugIcon, string, string]>;

interface Job {
  id: string;
  name: string;
  label: string;
  provider: Provider;
}

export function OrganizationIntegrations({
  organization,
  csrf,
}: {
  organization: string;
  csrf: string;
}) {
  const path = `/api/organizations/${organization}/integrations`;
  const state = useRequest<{ items: Job[]; available: boolean }>(path);
  const mutation = useMutation(csrf, null);
  const [query, setQuery] = useState("");
  const [provider, setProvider] = useState<Provider>();
  const [removing, setRemoving] = useState<string>();
  const [token, setToken] = useState<string>();
  const [copy, setCopy] = useState("Copy");
  const choices = (Object.keys(providers) as Provider[]).filter((key) =>
    `${providerName(key)} ${providers[key][1]}`
      .toLowerCase()
      .includes(query.trim().toLowerCase()),
  );

  async function save(body: object) {
    const result = await mutation.run<{ ci_token: string }>(path, "POST", body);
    if (!result) return false;
    setToken(result.ci_token);
    setCopy("Copy");
    setQuery("");
    state.retry();
    return true;
  }

  async function remove(id: string) {
    if (!(await mutation.run(`${path}/${id}`, "DELETE", {}))) return;
    setRemoving(undefined);
    state.retry();
  }

  return (
    <section className="grid gap-5" aria-labelledby="org-ci-title">
      <div>
        <h2 id="org-ci-title" className="text-xl font-semibold">
          Integrations
        </h2>
        <p className="mt-1 text-sm text-muted-foreground">
          Share a trusted CI job with this organization. Repository admins can
          use it for pull requests and merge candidates without seeing provider
          credentials.
        </p>
      </div>
      <MutationError error={mutation.error} />
      {token && (
        <div className="grid gap-3 rounded-lg border p-4">
          <h3 className="font-semibold">Finish setup in your pipeline</h3>
          <p className="text-sm">
            Save this token as <code>CRAB_CI_TOKEN</code> in the trusted job and
            set <code>CRAB_ORIGIN</code> to this server’s public origin. Keep
            the token away from pull request code. You won’t see it again after
            closing.
          </p>
          <div className="flex gap-2">
            <Input
              aria-label="Organization CI token"
              className="min-w-0 font-mono"
              readOnly
              value={token}
              onFocus={(event) => event.currentTarget.select()}
            />
            <Button
              variant="outline"
              onClick={async () => {
                try {
                  await navigator.clipboard.writeText(token);
                  setCopy("Copied");
                } catch {
                  setCopy("Select and copy manually");
                }
              }}
            >
              {copy}
            </Button>
          </div>
          <Button
            className="w-fit"
            size="sm"
            onClick={() => setToken(undefined)}
          >
            Done
          </Button>
        </div>
      )}
      <Result state={state} timingLabel="Organization connections">
        {({ available, items }) => (
          <>
            {items.length > 0 && (
              <section aria-label="Shared connections" className="grid gap-2">
                <h3 className="font-semibold">Shared connections</h3>
                <ul className="divide-y rounded-lg border">
                  {items.map((job) => (
                    <li key={job.id} className="grid gap-2 p-3">
                      <div className="flex flex-wrap items-center justify-between gap-2">
                        <div className="min-w-0 break-words text-sm">
                          <strong>{job.name}</strong>
                          <p className="text-muted-foreground">
                            {providerName(job.provider)} · {job.label}
                          </p>
                        </div>
                        <Button
                          variant="outline"
                          size="sm"
                          aria-label={`Remove ${job.name}`}
                          disabled={
                            mutation.pending || Boolean(provider || token)
                          }
                          onClick={() => setRemoving(job.id)}
                        >
                          Remove
                        </Button>
                      </div>
                      {removing === job.id && (
                        <div className="grid gap-2 rounded-md bg-muted p-3 text-sm">
                          <p>
                            All repositories will lose access. Required checks
                            using this connection will block merges until their
                            rules change.
                          </p>
                          <div className="flex gap-2">
                            <Button
                              size="sm"
                              variant="destructive"
                              disabled={mutation.pending}
                              onClick={() => void remove(job.id)}
                            >
                              Remove connection
                            </Button>
                            <Button
                              size="sm"
                              variant="outline"
                              disabled={mutation.pending}
                              onClick={() => setRemoving(undefined)}
                            >
                              Cancel
                            </Button>
                          </div>
                        </div>
                      )}
                    </li>
                  ))}
                </ul>
              </section>
            )}
            {!available ? (
              <p>
                Integrations need a shared authentication state key on the
                server.
              </p>
            ) : provider ? (
              <div className="rounded-lg border">
                <ConfigureIntegration
                  pending={mutation.pending}
                  organization={{
                    provider,
                    close: () => {
                      mutation.reset();
                      setProvider(undefined);
                    },
                    lookup: (input) =>
                      mutation.run<{ id: number; name: string }[]>(
                        path + "/resources",
                        "POST",
                        input,
                      ),
                  }}
                  reviewers={[]}
                  onSave={save}
                />
              </div>
            ) : (
              <section aria-label="Connector catalog" className="grid gap-3">
                <div className="flex flex-wrap items-center justify-between gap-3">
                  <h3 className="font-semibold">CI/CD connectors</h3>
                  <div className="relative w-full sm:w-56">
                    <SearchIcon
                      aria-hidden="true"
                      className="absolute left-3 top-1/2 -translate-y-1/2 text-muted-foreground"
                    />
                    <Input
                      className="pl-9"
                      type="search"
                      aria-label="Search connectors"
                      placeholder="Search connectors"
                      value={query}
                      onChange={(event) => setQuery(event.target.value)}
                    />
                  </div>
                </div>
                <div className="grid gap-2 lg:grid-cols-2">
                  {choices.map((key) => {
                    const [Icon, description, color] = providers[key];
                    return (
                      <button
                        type="button"
                        className="flex items-center gap-3 rounded-lg border p-3 text-left transition-colors hover:bg-muted focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50"
                        key={key}
                        disabled={Boolean(token || removing)}
                        aria-label={`Connect ${providerName(key)}`}
                        onClick={() => setProvider(key)}
                      >
                        <span
                          className={`grid size-9 shrink-0 place-items-center rounded-lg ${color}`}
                        >
                          <Icon size={20} aria-hidden="true" />
                        </span>
                        <span className="flex-1 text-sm">
                          <strong className="block font-medium">
                            {providerName(key)}
                          </strong>
                          <span className="text-muted-foreground">
                            {description}
                          </span>
                        </span>
                        <PlusIcon
                          aria-hidden="true"
                          className="shrink-0 text-muted-foreground"
                        />
                      </button>
                    );
                  })}
                </div>
                {!choices.length && (
                  <p role="status" className="text-sm text-muted-foreground">
                    No matching connectors. Try a provider name or clear the
                    search.
                  </p>
                )}
              </section>
            )}
          </>
        )}
      </Result>
    </section>
  );
}
