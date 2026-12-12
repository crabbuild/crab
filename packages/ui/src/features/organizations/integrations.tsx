import { useState } from "react";
import {
  MarkGithubIcon,
  ShieldCheckIcon,
  TriangleUpIcon,
  GlobeIcon,
  RocketIcon,
  GraphIcon,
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
  type Resource,
} from "@/features/settings/configure-integration";
import { useRequest } from "@/lib/api";
import {
  providerName,
  readsResults,
  isDeployment,
  type IntegrationProvider,
  type Policy,
} from "@/lib/integrations";
import { MutationError } from "./feedback";

const providers = {
  vercel: [
    TriangleUpIcon,
    "Check preview or production deployments for a team project",
    "bg-foreground text-background",
  ],
  netlify: [
    GlobeIcon,
    "Check Deploy Previews, branch deploys or production builds",
    "bg-teal-500/15 text-teal-700 dark:text-teal-300",
  ],
  cloudflare_pages: [
    CloudIcon,
    "Check the final deploy stage for a Pages project",
    "bg-orange-500/15 text-orange-700 dark:text-orange-300",
  ],
  render: [
    RocketIcon,
    "Check when a Git commit goes live on a service",
    "bg-purple-500/15 text-purple-700 dark:text-purple-300",
  ],
  sonarqube: [
    GraphIcon,
    "Read the quality gate for a project analysis by commit",
    "bg-sky-500/15 text-sky-700 dark:text-sky-300",
  ],
  codecov: [
    GraphIcon,
    "Require a minimum coverage percentage by commit",
    "bg-pink-500/15 text-pink-700 dark:text-pink-300",
  ],
  github_checks: [
    MarkGithubIcon,
    "Read security, quality and coverage checks by commit",
    "bg-foreground text-background",
  ],
  gitlab_status: [
    GitBranchIcon,
    "Read security, test and deployment statuses by commit",
    "bg-orange-500/15 text-orange-700 dark:text-orange-300",
  ],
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

interface Tokens {
  ci_token: string;
  review_token?: string | null;
}

interface Job {
  id: string;
  name: string;
  label: string;
  provider: Provider;
  reviewer?: IntegrationProvider | null;
}

export function OrganizationIntegrations({
  organization,
  csrf,
}: {
  organization: string;
  csrf: string;
}) {
  const path = `/api/organizations/${organization}/integrations`;
  const state = useRequest<{
    items: Job[];
    available: boolean;
    reviewers: IntegrationProvider[];
    policies?: Policy[];
  }>(path);
  const mutation = useMutation(csrf, null);
  const [query, setQuery] = useState("");
  const [provider, setProvider] = useState<Provider>();
  const [preset, setPreset] = useState<Policy>();
  const [removing, setRemoving] = useState<string>();
  const [tokens, setTokens] = useState<Tokens>();
  const choices = (Object.keys(providers) as Provider[]).filter((key) =>
    `${providerName(key)} ${providers[key][1]}`
      .toLowerCase()
      .includes(query.trim().toLowerCase()),
  );

  async function save(body: object) {
    const result = await mutation.run<Tokens | { attached: true }>(
      path,
      "POST",
      body,
    );
    if (!result) return false;
    if ("ci_token" in result) setTokens(result);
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
          Share trusted CI jobs, advisory reviews and existing results with this
          organization. Repository admins can use it for pull requests and merge
          candidates without seeing provider credentials.
        </p>
      </div>
      <MutationError error={mutation.error} />
      {tokens && (
        <div className="grid gap-3 rounded-lg border p-4">
          <h3 className="font-semibold">Finish setup in your pipeline</h3>
          <p className="text-sm">
            Save the credentials below in the trusted job and set{" "}
            <code>CRAB_ORIGIN</code> to this server’s public origin. Keep them
            away from pull request code. You won’t see them again after closing.
          </p>
          <TokenField
            label="Organization CI token"
            name="CRAB_CI_TOKEN"
            token={tokens.ci_token}
          />
          {tokens.review_token && (
            <TokenField
              label="Organization review token"
              name="CRAB_REVIEW_TOKEN"
              token={tokens.review_token}
            />
          )}
          <Button
            className="w-fit"
            size="sm"
            onClick={() => setTokens(undefined)}
          >
            Done
          </Button>
        </div>
      )}
      <Result state={state} timingLabel="Organization connections">
        {({ available, items, reviewers = [], policies = [] }) => (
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
                            {job.reviewer &&
                              ` · ${providerName(job.reviewer)} review`}
                          </p>
                        </div>
                        <Button
                          variant="outline"
                          size="sm"
                          aria-label={`Remove ${job.name}`}
                          disabled={
                            mutation.pending || Boolean(provider || tokens)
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
                  policies={policies}
                  organization={{
                    preset,
                    provider,
                    close: () => {
                      mutation.reset();
                      setProvider(undefined);
                      setPreset(undefined);
                    },
                  }}
                  lookup={(input) =>
                    mutation.run<Resource[]>(path + "/resources", "POST", input)
                  }
                  reviewers={reviewers}
                  onSave={save}
                />
              </div>
            ) : (
              <div className="grid gap-3">
                <div className="flex flex-wrap items-center justify-between gap-3">
                  <h3 className="font-semibold">Connector catalog</h3>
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
                {[
                  {
                    name: "Connector catalog",
                    title: "CI/CD jobs and code review",
                    items: choices.filter((key) => !readsResults(key)),
                  },
                  {
                    name: "Deployment connectors",
                    title: "Deployments and previews",
                    items: choices.filter(isDeployment),
                  },
                  {
                    name: "Result connectors",
                    title: "Security and quality results",
                    items: choices.filter(
                      (key) => readsResults(key) && !isDeployment(key),
                    ),
                  },
                ].map(({ name, title, items: group }) => {
                  if (!group.length) return null;
                  return (
                    <section
                      key={name}
                      aria-label={name}
                      className="grid gap-2"
                    >
                      <h4 className="text-sm font-semibold">{title}</h4>
                      <div className="grid gap-2 lg:grid-cols-2">
                        {group.map((key) => {
                          const [Icon, description, color] = providers[key];
                          return (
                            <button
                              type="button"
                              className="flex items-center gap-3 rounded-lg border p-3 text-left transition-colors hover:bg-muted focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50"
                              key={key}
                              disabled={Boolean(tokens || removing)}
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
                    </section>
                  );
                })}
                <PolicyCatalog
                  policies={policies}
                  query={query}
                  hasMatches={choices.length > 0}
                  disabled={Boolean(tokens || removing)}
                  choose={(policy) => {
                    setPreset(policy);
                    setProvider("github_checks");
                  }}
                />
              </div>
            )}
          </>
        )}
      </Result>
    </section>
  );
}

function PolicyCatalog({
  policies,
  query,
  hasMatches,
  disabled,
  choose,
}: {
  policies: Policy[];
  query: string;
  hasMatches: boolean;
  disabled: boolean;
  choose: (policy: Policy) => void;
}) {
  const visible = policies.filter(({ name, category, id }) =>
    `${name} ${category} ${id}`
      .toLowerCase()
      .includes(query.trim().toLowerCase()),
  );
  if (!visible.length)
    return (
      !hasMatches && (
        <p role="status" className="text-sm text-muted-foreground">
          No matching connectors. Try a provider name or clear the search.
        </p>
      )
    );
  return (
    <section aria-label="Policy integrations" className="grid gap-3">
      <h4 className="text-sm font-semibold">Policy results</h4>
      <p className="text-sm text-muted-foreground">
        Use a published GitHub check, a GitLab status or a trusted CI job. Crab
        reads the decision through that source. No vendor credentials are
        needed.
      </p>
      <div className="grid gap-x-5 gap-y-1 lg:grid-cols-2">
        {visible.map((policy) => (
          <button
            type="button"
            key={policy.id}
            aria-label={`Connect ${policy.name} policy`}
            className="flex items-center gap-3 rounded-lg p-2 text-left hover:bg-muted focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50"
            disabled={disabled}
            onClick={() => choose(policy)}
          >
            <span className="grid size-9 shrink-0 place-items-center rounded-lg bg-muted text-muted-foreground">
              <ShieldCheckIcon size={18} aria-hidden="true" />
            </span>
            <span className="flex-1 text-sm">
              <strong className="block font-medium">{policy.name}</strong>
              <span className="text-muted-foreground">{policy.category}</span>
            </span>
            <PlusIcon
              aria-hidden="true"
              className="shrink-0 text-muted-foreground"
            />
          </button>
        ))}
      </div>
    </section>
  );
}

function TokenField({
  label,
  name,
  token,
}: {
  label: string;
  name: string;
  token: string;
}) {
  const [copy, setCopy] = useState("Copy");
  return (
    <div className="grid gap-1">
      <code className="text-xs">{name}</code>
      <div className="flex gap-2">
        <Input
          aria-label={label}
          className="min-w-0 font-mono"
          readOnly
          value={token}
          onFocus={(event) => event.currentTarget.select()}
        />
        <Button
          variant="outline"
          aria-label={`${copy} ${name}`}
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
    </div>
  );
}
