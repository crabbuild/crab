import { useState } from "react";
import { ShieldCheckIcon, PlusIcon, SearchIcon } from "@primer/octicons-react";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { ProviderMark } from "@/features/settings/provider-mark";
import { ProviderAccounts } from "./provider-accounts";
import type { GithubAccount } from "@/features/settings/github-setup";
import { SharedConnection, type SharedJob } from "./shared-connection";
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
  isWorkflowResult,
  type IntegrationProvider,
  type Policy,
} from "@/lib/integrations";
import { MutationError } from "./feedback";

const providers = {
  vercel: "Check preview and production deployments",
  netlify: "Check preview, branch or production builds",
  cloudflare_pages: "Check the final deploy stage for a Pages project",
  render: "Check when a Git commit goes live on a service",
  sonarqube: "Read the quality gate for a project analysis by commit",
  codecov: "Require a minimum coverage percentage by commit",
  github_checks: "Read security, quality and coverage checks",
  gitlab_status: "Read security, test and deployment statuses",
  circleci: "Check a CircleCI workflow for the exact Git commit",
  bitrise: "Check a mobile app workflow by Git commit",
  github_actions: "Run a workflow with a GitHub App",
  gitlab: "Start a GitLab.com project pipeline",
  buildkite: "Queue builds on your Buildkite agents",
  azure_pipelines: "Run an Azure DevOps YAML pipeline",
  external: "Connect a custom runner over HTTPS",
} satisfies Record<Provider, string>;

interface Tokens {
  ci_token: string;
  review_token?: string | null;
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
    items: SharedJob[];
    accounts?: GithubAccount[];
    available: boolean;
    reviewers: IntegrationProvider[];
    policies?: Policy[];
  }>(path);
  const mutation = useMutation(csrf, null);
  const [query, setQuery] = useState("");
  const [account, setAccount] = useState<string>();
  const [provider, setProvider] = useState<Provider>();
  const [preset, setPreset] = useState<Policy>();
  const [tab, setTab] = useState<string>();
  const [tokens, setTokens] = useState<Tokens>();
  const choices = (Object.keys(providers) as Provider[]).filter((key) =>
    `${providerName(key)} ${providers[key]}`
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
    setTab(undefined);
    return true;
  }

  return (
    <section className="grid min-w-0 gap-5" aria-labelledby="org-ci-title">
      <div>
        <h2 id="org-ci-title" className="text-xl font-semibold">
          Integrations
        </h2>
        <p className="mt-1 text-sm text-muted-foreground">
          Connect a service once. Repository admins can use its checks without
          seeing your credentials.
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
        {({
          available,
          items,
          accounts = [],
          reviewers = [],
          policies = [],
        }) => (
          <>
            {available && provider ? (
              <div className="rounded-lg border">
                <ConfigureIntegration
                  pending={mutation.pending}
                  policies={policies}
                  organization={{
                    discover: (input) =>
                      mutation.run(path + "/setup", "POST", input),
                    accounts,
                    account,
                    manage: (input) =>
                      mutation.run(path + "/github/connections", "POST", input),
                    githubSetup: (input) =>
                      mutation.run(path + "/github/setup", "POST", input),
                    authorizeNetlify: (input) =>
                      mutation.run(path + "/netlify/oauth", "POST", input),
                    preset,
                    provider,
                    close: () => {
                      mutation.reset();
                      setProvider(undefined);
                      setAccount(undefined);
                      setPreset(undefined);
                      state.retry();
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
              <Tabs
                value={tab ?? (items.length ? "connected" : "available")}
                onValueChange={(value) => {
                  setTab(value);
                  setQuery("");
                }}
                className="min-w-0 gap-5"
              >
                <div className="flex flex-wrap items-center justify-between gap-3">
                  <TabsList
                    className="max-w-full overflow-x-auto justify-start"
                    aria-label="Integration views"
                  >
                    <TabsTrigger value="available" className="px-3">
                      Available
                    </TabsTrigger>
                    <TabsTrigger value="connected" className="px-3">
                      Connected{" "}
                      <span className="font-mono text-xs">{items.length}</span>
                    </TabsTrigger>
                    <TabsTrigger value="accounts">
                      Provider accounts
                    </TabsTrigger>
                  </TabsList>
                  <div className="relative w-full sm:w-64">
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
                {!available && (
                  <p>
                    Integrations need a shared authentication state key on the
                    server.
                  </p>
                )}
                <TabsContent value="accounts">
                  <ProviderAccounts
                    accounts={accounts}
                    jobs={items}
                    path={path}
                    csrf={csrf}
                    query={query}
                    disabled={!available || Boolean(tokens)}
                    refresh={() => {
                      setQuery("");
                      state.retry();
                    }}
                    add={(kind, id) => {
                      setQuery("");
                      setAccount(id);
                      setProvider(kind);
                    }}
                  />
                </TabsContent>
                <TabsContent value="connected">
                  <section
                    aria-label="Shared connections"
                    className="grid min-w-0 gap-3"
                  >
                    <h3 className="font-semibold">Shared connections</h3>
                    {items.length === 0 ? (
                      <div className="grid justify-items-start gap-3 rounded-lg border border-dashed p-6">
                        <p>No shared connections yet.</p>
                        <Button
                          size="sm"
                          onClick={() => {
                            setTab("available");
                            setQuery("");
                          }}
                        >
                          Browse connectors
                        </Button>
                      </div>
                    ) : (
                      <ul className="divide-y rounded-lg border">
                        {items
                          .filter((job) =>
                            [job.name, job.label, providerName(job.provider)]
                              .join(" ")
                              .toLowerCase()
                              .includes(query.trim().toLowerCase()),
                          )
                          .map((job) => (
                            <SharedConnection
                              key={job.id + ":" + job.version}
                              job={job}
                              csrf={csrf}
                              path={path}
                              disabled={!available || Boolean(tokens)}
                              refresh={() => {
                                setQuery("");
                                state.retry();
                              }}
                            />
                          ))}
                        <li className="hidden p-4 only:block" role="status">
                          No matching connections.
                        </li>
                      </ul>
                    )}
                  </section>
                </TabsContent>
                <TabsContent
                  value="available"
                  className="grid gap-5 data-[state=inactive]:hidden"
                >
                  {[
                    {
                      name: "Connector catalog",
                      title: "CI/CD jobs and code review",
                      items: choices.filter((key) => !readsResults(key)),
                    },
                    {
                      name: "Workflow result connectors",
                      title: "Existing CI workflows",
                      items: choices.filter(isWorkflowResult),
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
                        (key) =>
                          readsResults(key) &&
                          !isDeployment(key) &&
                          !isWorkflowResult(key),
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
                        <h3 className="text-sm font-semibold">{title}</h3>
                        <div className="grid gap-x-6 gap-y-1 lg:grid-cols-2">
                          {group.map((key) => {
                            const description = providers[key];
                            const connected = items.filter(
                              (job) => job.provider === key,
                            ).length;
                            return (
                              <button
                                type="button"
                                className="group flex min-w-0 items-center gap-3 rounded-lg p-2 text-left transition-colors hover:bg-muted focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50"
                                key={key}
                                disabled={!available || Boolean(tokens)}
                                aria-label={`Connect ${providerName(key)}`}
                                onClick={() => setProvider(key)}
                              >
                                <ProviderMark provider={key} />
                                <span className="flex-1 text-sm">
                                  <strong className="flex flex-wrap items-center gap-x-2 font-medium">
                                    {providerName(key)}
                                    {connected > 0 && (
                                      <span className="text-xs font-normal text-muted-foreground">
                                        {connected} connected
                                      </span>
                                    )}
                                  </strong>
                                  <span className="text-muted-foreground">
                                    {description}
                                  </span>
                                </span>
                                <PlusIcon
                                  aria-hidden="true"
                                  className="shrink-0 text-muted-foreground group-hover:text-foreground"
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
                    disabled={!available || Boolean(tokens)}
                    choose={(policy) => {
                      setPreset(policy);
                      setProvider("github_checks");
                    }}
                  />
                </TabsContent>
              </Tabs>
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
  const visible = policies.filter(({ name, category, id, github_app }) =>
    `${name} ${category} ${id} ${github_app ?? ""}`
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
      <h3 className="text-sm font-semibold">Policy results</h3>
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
              <span className="text-muted-foreground">
                {policy.category}
                {policy.github_app && " · GitHub Checks"}
              </span>
            </span>
            <PlusIcon
              aria-hidden="true"
              className="shrink-0 text-muted-foreground group-hover:text-foreground"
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
