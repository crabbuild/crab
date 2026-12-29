import { useRef, useState, type FormEvent } from "react";
import { useSubmission } from "@/components/discussion/hooks";
import { Button } from "@/components/ui/button";
import { Field, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import {
  GithubSetupForm,
  type GithubAccount,
  type GithubSetup,
} from "./github-setup";
import {
  ProviderSetup,
  hasProviderSetup,
  type Discover,
  type Selection,
} from "./provider-setup";
import { IntegrationSelect } from "./integration-select";
import { ProviderMark } from "./provider-mark";
import { NetlifyAccess, type AuthorizeNetlify } from "./netlify-access";
import { Textarea } from "@/components/ui/textarea";
import {
  providerName,
  readsResults,
  isDeployment,
  type IntegrationProvider,
  type Policy,
} from "@/lib/integrations";

const fields = {
  vercel: [
    ["team_id", "Vercel team ID"],
    ["project_id", "Vercel project ID"],
    ["environment", "Deployment environment", "environment"],
  ],
  netlify: [
    ["site_id", "Netlify site ID"],
    ["context", "Deploy context", "context"],
  ],
  cloudflare_pages: [
    ["account_id", "Cloudflare account ID"],
    ["project", "Pages project name"],
    ["environment", "Deployment environment", "environment"],
  ],
  render: [["service_id", "Render service ID"]],
  sonarqube: [
    ["endpoint", "SonarQube base URL", "url"],
    ["project", "Project key"],
    ["branch", "Analysis branch"],
  ],
  circleci: [
    ["project_slug", "CircleCI project slug"],
    ["workflow", "Workflow name"],
  ],
  bitrise: [
    ["app_slug", "Bitrise app slug"],
    ["workflow", "Workflow name"],
  ],
  codecov: [
    ["repository", "GitHub repository (owner/name)"],
    ["minimum", "Minimum coverage (%)", "number"],
  ],
  github_checks: [
    ["repository", "GitHub repository (owner/name)"],
    ["check_name", "Exact check name"],
    ["app_id", "Publishing GitHub App ID", "number"],
  ],
  gitlab_status: [
    ["project_id", "GitLab.com project ID", "number"],
    ["status_name", "Exact status name"],
    ["author_id", "Publishing GitLab user ID", "number"],
  ],
  github_actions: [
    ["repository", "Control repository (owner/name)"],
    ["repository_id", "Repository ID", "number"],
    ["workflow", "Workflow ID", "number"],
    ["app_id", "GitHub App ID", "number"],
    ["installation", "Installation ID", "number"],
    ["branch", "Control branch"],
    ["commit", "Control commit SHA"],
  ],
  buildkite: [
    ["organization", "Organization slug"],
    ["pipeline", "Pipeline slug"],
    ["pipeline_id", "Pipeline UUID"],
    ["branch", "Control branch"],
    ["commit", "Control commit SHA"],
  ],
  gitlab: [
    ["project_id", "GitLab.com project ID", "number"],
    ["branch", "Control branch"],
    ["commit", "Control commit SHA"],
  ],
  azure_pipelines: [
    ["organization", "Azure DevOps organization"],
    ["project", "Project slug or ID"],
    ["pipeline_id", "YAML pipeline ID", "number"],
    ["branch", "Control branch"],
    ["commit", "Control commit SHA"],
  ],
  external: [
    ["label", "Connector name"],
    ["endpoint", "Connector HTTPS endpoint", "url"],
    ["job", "Job"],
    ["revision", "Pinned revision"],
  ],
} as const;

export type Provider = keyof typeof fields;
export interface TokenAccount {
  kind: "token";
  provider: Provider;
  id: string;
  version: number;
  name: string;
  endpoint?: string | null;
}
export type ProviderAccount = TokenAccount | GithubAccount;

const credentials: Record<Provider, string> = {
  vercel: "Vercel access token",
  netlify: "Netlify access token",
  cloudflare_pages: "Cloudflare API token",
  render: "Render API key",
  sonarqube: "SonarQube token (optional for public projects)",
  circleci: "CircleCI personal API token",
  bitrise: "Bitrise API token",
  codecov: "Codecov API token (optional for public repositories)",
  github_checks: "GitHub token (optional for public repositories)",
  gitlab_status: "GitLab read API token",
  github_actions: "GitHub App private key (PEM)",
  buildkite: "Buildkite API token",
  gitlab: "GitLab API token",
  azure_pipelines: "Azure DevOps personal access token",
  external: "Connector bearer token",
};
const guidance: Record<Provider, string> = {
  vercel:
    "Enter your team ID and a token that can read its projects and deployments. Preview builds must be ready. Production builds must also be promoted.",
  netlify:
    "Use a token with access to the site. Select which deploy context must be ready for this commit.",
  cloudflare_pages:
    "Enter your account ID and a token with Pages Read access. Only a successful final deploy stage counts.",
  render:
    "Use a key that can read the service and its deploys. Choose a Git-backed service. Only a live deploy counts.",
  sonarqube:
    "Use a public HTTPS SonarQube Cloud or Server URL and a token with Browse permission. Use a branch that publishes analyses with the exact Git revision. For PR-only analyses, use GitHub Checks or GitLab commit status.",
  circleci:
    "Use the full project slug from CircleCI, such as gh/team/repo or circleci/organization-id/project-id, and the exact workflow name.",
  bitrise:
    "Use the app slug from Bitrise and the exact workflow name. Choose a token that can read the app’s builds.",
  codecov:
    "Set a whole percentage from 1 to 100. Crab checks total coverage from Codecov for this GitHub repository. Use a read API token for private repositories.",
  github_checks:
    "Use a token with Checks read access. Choose the exact check name and the App ID that publishes it.",
  gitlab_status:
    "Use a project token with read_api access. Choose the exact status name and the ID of the user or bot that publishes it.",
  github_actions:
    "Install your GitHub App on the control repository. Grant Actions read and write access and use a workflow with workflow_dispatch inputs.",
  buildkite:
    "Use a token that can create and read builds on the selected pipeline.",
  gitlab:
    "Use a project token with API access. Allow pipeline variables and protect the control branch.",
  azure_pipelines:
    "Use a Build (Read & execute) token. Allow Crab variables at queue time. For project names with spaces, enter the project ID.",
  external:
    "Enter the public HTTPS URL of a service that implements the Crab CI connector protocol.",
};

const resourceFields: Partial<Record<Provider, string>> = {
  vercel: "project_id",
  netlify: "site_id",
  cloudflare_pages: "project",
  render: "service_id",
  gitlab: "project_id",
  github_checks: "app_id",
  gitlab_status: "author_id",
  azure_pipelines: "pipeline_id",
};

export interface Resource {
  id: number | string;
  name: string;
}

function readJob(provider: Provider, data: FormData, githubApp?: string) {
  const job: Record<string, string | number> = { provider };
  for (const [name, , type] of fields[provider]) {
    const value = String(data.get(name)).trim();
    job[name] = type === "number" ? Number(value) : value;
  }
  if (githubApp) job.github_app = githubApp;
  return job;
}

export function ConfigureIntegration({
  pending,
  organization,
  lookup,
  policies = [],
  reviewers,
  onSave,
}: {
  pending: boolean;
  policies?: Policy[];
  organization?: {
    preset?: Policy;
    provider: Provider;
    close: () => void;
    authorizeNetlify: AuthorizeNetlify;
    githubSetup: GithubSetup;
    accounts: ProviderAccount[];
    account?: string;
    manage: GithubSetup;
    discover: Discover;
  };
  lookup: (input: object) => Promise<Resource[] | undefined>;
  reviewers: IntegrationProvider[];
  onSave: (body: object) => Promise<boolean>;
}) {
  const formRef = useRef<HTMLFormElement>(null);
  const [open, setOpen] = useState(Boolean(organization));
  const [provider, setProvider] = useState<Provider>(
    organization?.provider ?? "github_actions",
  );
  const receipt = useSubmission();
  const [authorizing, setAuthorizing] = useState(false);
  const [resources, setResources] = useState<Resource[]>();
  const results = readsResults(provider);
  const preset = organization?.preset;
  const [selected, setSelected] = useState<string[]>(preset ? [preset.id] : []);
  const githubApp =
    provider === "github_checks" ? preset?.github_app : undefined;
  const published =
    provider === "github_checks" || provider === "gitlab_status";
  const resourceField = resourceFields[provider];
  const [manual, setManual] = useState(
    () =>
      provider === "github_checks" &&
      !!organization?.accounts.some(
        (a) => a.kind === "token" && a.id === organization.account,
      ),
  );
  const [choice, setChoice] = useState<Selection>();
  const github =
    organization &&
    (provider === "github_actions" || provider === "github_checks")
      ? provider
      : undefined;
  const supported =
    organization && hasProviderSetup(provider) ? provider : undefined;
  const guided = (github || supported) && !manual;
  const [selectedAccount, setSelectedAccount] = useState(organization?.account);
  const accounts = organization?.accounts ?? [];
  const tokens = accounts.filter(
    (a): a is TokenAccount =>
      a.kind === "token" &&
      (a.provider === provider ||
        (a.provider === "gitlab" && provider === "gitlab_status")),
  );
  const selectedToken = selectedAccount ?? tokens[0]?.id ?? "new";
  const saved =
    guided && github ? undefined : tokens.find((a) => a.id === selectedToken);
  const reference = saved && { id: saved.id, version: saved.version };
  function resetSetup(manual: boolean) {
    setChoice(undefined);
    setResources(undefined);
    setAuthorizing(false);
    setManual(manual);
  }

  const resourceName = published
    ? "published result"
    : provider === "render"
      ? "service"
      : provider === "netlify"
        ? "site"
        : provider === "azure_pipelines"
          ? "pipeline"
          : "project";
  async function discover(form: HTMLFormElement) {
    if (authorizing) return;
    const data = new FormData(form);
    const value = (name: string) => String(data.get(name)).trim();
    const scope: Record<string, unknown> = {
      provider,
      secret: reference ?? value("secret"),
    };
    switch (provider) {
      case "vercel":
        scope.team_id = value("team_id");
        break;
      case "cloudflare_pages":
        scope.account_id = value("account_id");
        break;
      case "github_checks":
        scope.repository = value("repository");
        scope.github_app = githubApp;
        scope.sha = value("sample");
        break;
      case "gitlab_status":
        scope.project_id = Number(value("project_id"));
        scope.sha = value("sample");
        break;
      case "azure_pipelines":
        scope.organization = value("organization");
        scope.project = value("project");
        break;
    }
    setResources(await lookup(scope));
  }

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (authorizing || pending || (guided && !choice)) return;
    const data = new FormData(event.currentTarget);
    const policies = !results && selected.length ? { policies: selected } : {};
    const pin = event.currentTarget.elements.namedItem("retrieval");
    let retrieval: unknown;
    if (pin instanceof HTMLTextAreaElement) {
      try {
        retrieval = JSON.parse(pin.value);
      } catch {
        pin.setCustomValidity("Paste the JSON output from --print-pin.");
        pin.reportValidity();
        return;
      }
    }
    const body = {
      name: String(data.get("name")).trim(),
      reviewer: data.get("reviewer") || null,
      ...(retrieval !== undefined ? { retrieval } : {}),
      ...(guided && choice
        ? { setup_grant: choice.grant, ...policies }
        : {
            configuration: {
              job: readJob(provider, data, githubApp),
              secret: reference ?? String(data.get("secret")).trim(),
              ...policies,
            },
          }),
    };
    if (await onSave({ id: receipt(body), ...body })) {
      receipt({});
      setResources(undefined);
      setSelected([]);
      setOpen(false);
      organization?.close();
    }
  }

  const credential = saved ? null : (
    <Field>
      <FieldLabel htmlFor="ci-provider-secret">
        {credentials[provider]}
      </FieldLabel>
      {provider === "github_actions" ? (
        <Textarea
          id="ci-provider-secret"
          name="secret"
          autoComplete="off"
          spellCheck={false}
          maxLength={16384}
          required
        />
      ) : (
        <Input
          id="ci-provider-secret"
          name="secret"
          type="password"
          autoComplete="off"
          maxLength={1024}
          required={
            provider !== "github_checks" &&
            provider !== "codecov" &&
            provider !== "sonarqube"
          }
        />
      )}
    </Field>
  );

  if (!open)
    return (
      <div className="px-4 py-3">
        <Button size="sm" onClick={() => setOpen(true)}>
          Add integration
        </Button>
      </div>
    );
  return (
    <form
      ref={formRef}
      aria-label="Add integration"
      onSubmit={submit}
      className="grid w-full min-w-0 max-w-2xl gap-4 p-4 sm:p-5"
    >
      {preset && (
        <div className="grid gap-1">
          <h3 className="font-semibold">{preset.name}</h3>
          <p className="text-sm text-muted-foreground">
            Choose where {preset.name} already reports its decision. Verify the
            publisher before requiring this check. If it has no published
            status, select a CI job to report the result.
          </p>
        </div>
      )}
      {organization && !preset ? (
        <div className="flex items-center gap-3">
          <ProviderMark provider={provider} />
          <h3 className="text-base font-semibold">
            Connect {providerName(provider)}
          </h3>
        </div>
      ) : (
        <Field>
          <FieldLabel htmlFor="ci-provider">
            {preset ? "Result source" : "Provider"}
          </FieldLabel>
          <IntegrationSelect
            id="ci-provider"
            value={provider}
            disabled={pending}
            onValueChange={(key) => {
              resetSetup(false);
              setSelectedAccount(undefined);
              setProvider(key as Provider);
            }}
            options={(Object.keys(fields) as Provider[])
              .filter(
                (key) =>
                  !preset ||
                  (preset.id === "sonarqube" && key === "sonarqube") ||
                  !readsResults(key) ||
                  key === "github_checks" ||
                  key === "gitlab_status",
              )
              .map((value) => ({ value, label: providerName(value) }))}
          />
        </Field>
      )}
      {(github || supported) && (
        <Button
          type="button"
          size="sm"
          className="w-fit"
          variant="outline"
          disabled={pending}
          onClick={() => resetSetup(!manual)}
        >
          {manual ? "Use guided setup" : "Set up manually"}
        </Button>
      )}
      {organization && !(guided && github) && (
        <div className="grid gap-2">
          {tokens.length > 0 && (
            <Field>
              <FieldLabel htmlFor="saved-account">Provider account</FieldLabel>
              <IntegrationSelect
                id="saved-account"
                value={selectedToken}
                disabled={pending}
                onValueChange={(id) => {
                  resetSetup(manual);
                  setSelectedAccount(id);
                }}
                options={[
                  ...tokens.map((a) => ({
                    value: a.id,
                    label: a.name + " · " + a.id.slice(-8),
                  })),
                  { value: "new", label: "Use a new credential" },
                ]}
              />
            </Field>
          )}
          <p className="text-sm text-muted-foreground">
            {saved
              ? "This integration will use the saved credential. Rotate it in Provider accounts."
              : "Saving a credential creates a reusable provider account named after this integration. Organization owners can use it for other integrations."}
          </p>
        </div>
      )}
      {!guided && (
        <p className="text-sm text-muted-foreground">{guidance[provider]}</p>
      )}
      {githubApp && (
        <p className="text-sm">
          Only checks published by{" "}
          <a
            className="underline"
            target="_blank"
            rel="noreferrer"
            href={`https://github.com/apps/${githubApp}`}
          >
            {githubApp}
          </a>{" "}
          will count. For a custom workflow, use the separate GitHub Checks
          connector.
        </p>
      )}
      {results && (
        <p className="text-sm text-muted-foreground">
          Crab reads existing results for the same commit SHA. Mirror both pull
          request heads and merge candidates before requiring this check. This
          connection never starts a job.
        </p>
      )}
      {guided && github && organization && (
        <GithubSetupForm
          key={github}
          provider={github}
          setup={organization.githubSetup}
          accounts={accounts.filter((a) => a.kind === "github")}
          account={
            organization.account &&
            tokens.some((a) => a.id === organization.account)
              ? undefined
              : organization.account
          }
          manage={organization.manage}
          pending={pending}
          publisher={githubApp}
          select={setChoice}
        />
      )}
      {guided && supported && organization && (
        <ProviderSetup
          key={supported + selectedToken}
          reference={reference}
          provider={supported}
          discover={organization.discover}
          pending={pending}
          select={setChoice}
        >
          {credential}
        </ProviderSetup>
      )}
      {(!guided || choice) && (
        <Field>
          <FieldLabel htmlFor="ci-check-name">
            {organization ? "Connection name" : "Check name"}
          </FieldLabel>
          <Input
            id="ci-check-name"
            name="name"
            key={choice?.targetKey ?? choice?.grant}
            defaultValue={preset?.name ?? choice?.name.slice(0, 100)}
            maxLength={100}
            required
          />
        </Field>
      )}
      {!guided && (
        <fieldset
          key={provider}
          className="grid gap-3"
          disabled={pending}
          onChange={(event) => {
            const field = event.target;
            if (
              field instanceof HTMLInputElement &&
              [
                "team_id",
                "account_id",
                "organization",
                "project",
                "secret",
                "repository",
                "sample",
                "project_id",
              ].includes(field.name)
            )
              setResources(undefined);
          }}
        >
          <legend className="sr-only">{providerName(provider)} settings</legend>
          {fields[provider].map(([name, label, type]) => (
            <Field key={name}>
              <FieldLabel htmlFor={`ci-job-${name}`}>{label}</FieldLabel>
              {type === "environment" || type === "context" ? (
                <IntegrationSelect
                  id={`ci-job-${name}`}
                  name={name}
                  disabled={pending}
                  defaultValue={
                    type === "context" ? "deploy-preview" : "preview"
                  }
                  options={[
                    ...(type === "context"
                      ? [
                          { value: "deploy-preview", label: "Deploy Preview" },
                          { value: "branch-deploy", label: "Branch deploy" },
                        ]
                      : [{ value: "preview", label: "Preview" }]),
                    { value: "production", label: "Production" },
                  ]}
                />
              ) : (
                <Input
                  id={`ci-job-${name}`}
                  name={name}
                  type={type ?? "text"}
                  key={name === "endpoint" ? selectedToken : name}
                  readOnly={name === "endpoint" && !!saved}
                  defaultValue={
                    name === "endpoint" && saved?.endpoint
                      ? saved.endpoint
                      : provider === "sonarqube" && name === "endpoint"
                        ? "https://sonarcloud.io"
                        : undefined
                  }
                  required
                  min={type === "number" ? 1 : undefined}
                  max={
                    name === "minimum"
                      ? 100
                      : type === "number"
                        ? Number.MAX_SAFE_INTEGER
                        : undefined
                  }
                  pattern={name === "commit" ? "[0-9a-f]{40}" : undefined}
                />
              )}
            </Field>
          ))}
          {organization && !saved && provider === "netlify" ? (
            <NetlifyAccess
              authorize={organization.authorizeNetlify}
              change={(waiting) => {
                setResources(undefined);
                setAuthorizing(waiting);
              }}
            >
              {credential}
            </NetlifyAccess>
          ) : (
            credential
          )}
          {resourceField && !authorizing && (
            <>
              {published && (
                <Field>
                  <FieldLabel htmlFor="ci-sample">
                    Sample commit SHA for lookup (optional)
                  </FieldLabel>
                  <Input id="ci-sample" name="sample" maxLength={40} />
                  <p className="text-sm text-muted-foreground">
                    Enter the repository or project, token and a commit that
                    already has results. Pick the matching publisher and name
                    below, or enter both manually.
                  </p>
                </Field>
              )}
              <Button
                type="button"
                size="sm"
                className="w-fit"
                variant="outline"
                onClick={(event) => {
                  const form = event.currentTarget.form;
                  if (form) void discover(form);
                }}
              >
                {published
                  ? "Find published results"
                  : isDeployment(provider)
                    ? `Find ${providerName(provider)} ${resourceName}s`
                    : provider === "gitlab"
                      ? "Find GitLab projects"
                      : "Find Azure pipelines"}
              </Button>
              {resources &&
                (resources.length ? (
                  <Field>
                    <FieldLabel htmlFor="ci-resources">
                      Select a {resourceName}
                    </FieldLabel>
                    <IntegrationSelect
                      id="ci-resources"
                      disabled={pending}
                      placeholder={`Choose a ${resourceName}`}
                      options={resources.map((item, index) => ({
                        value: String(index),
                        label:
                          item.name === item.id
                            ? item.name
                            : `${item.name} (#${item.id})`,
                      }))}
                      onValueChange={(index) => {
                        const result = resources[Number(index)];
                        const inputs = formRef.current?.elements;
                        const input = inputs?.namedItem(resourceField);
                        if (!result || !(input instanceof HTMLInputElement))
                          return;
                        if (published) {
                          const field = inputs?.namedItem(
                            provider === "github_checks"
                              ? "check_name"
                              : "status_name",
                          );
                          if (!(field instanceof HTMLInputElement)) return;
                          field.value = result.name;
                        }
                        input.value = String(result.id);
                        setResources(undefined);
                        input.focus();
                      }}
                    />
                  </Field>
                ) : (
                  <p role="status" className="text-sm text-muted-foreground">
                    No resources found. Check token access or enter the ID
                    directly.
                  </p>
                ))}
            </>
          )}
        </fieldset>
      )}
      {!results && policies.length > 0 && (
        <details
          open={selected.length > 0}
          className="rounded-md border p-3 text-sm"
        >
          <summary className="cursor-pointer font-medium">
            Required policy results ({selected.length})
          </summary>
          <p className="my-2 text-muted-foreground">
            Every selected policy must pass for this exact checkout.
          </p>
          <div className="grid max-h-56 gap-2 overflow-auto sm:grid-cols-2">
            {policies.map((policy) => (
              <label key={policy.id} className="flex items-center gap-2">
                <input
                  type="checkbox"
                  disabled={pending || preset?.id === policy.id}
                  checked={selected.includes(policy.id)}
                  onChange={(e) =>
                    setSelected(
                      e.target.checked
                        ? [...selected, policy.id]
                        : selected.filter((id) => id !== policy.id),
                    )
                  }
                />
                {policy.name}
              </label>
            ))}
          </div>
          {selected.includes("retrieval") ||
          selected.includes("retrieval_release") ? (
            <Field className="mt-3">
              <FieldLabel htmlFor="retrieval-pin">
                Retrieval policy pin
              </FieldLabel>
              <p id="pin-help" className="text-muted-foreground">
                Paste the output of{" "}
                <code>python3 retrieval_checks.py --print-pin policy.json</code>{" "}
                from your trusted checkout. Use a dedicated job with{" "}
                <code>--confirm</code> to submit scores.
              </p>
              <Textarea
                id="retrieval-pin"
                name="retrieval"
                required
                aria-describedby="pin-help"
                onInput={(event) => event.currentTarget.setCustomValidity("")}
                className="font-mono text-xs"
              />
            </Field>
          ) : (
            selected.length > 0 && (
              <>
                <p className="my-2">
                  Submit this file with{" "}
                  <code>python3 crab_ci.py confirm --results results.json</code>{" "}
                  in trusted CI. Replace each placeholder with success, failure,
                  skipped or error.
                </p>
                <pre className="overflow-auto rounded-md bg-muted p-2 text-xs">
                  {JSON.stringify(
                    {
                      sha: "<CRAB_HEAD_SHA>",
                      results: selected.map((provider) => ({
                        provider,
                        state: "<decision>",
                      })),
                    },
                    null,
                    2,
                  )}
                </pre>
              </>
            )
          )}
        </details>
      )}
      {!results && (
        <ReviewField
          pending={pending}
          id="ci-setup-reviewer"
          reviewers={reviewers}
        />
      )}
      <div className="flex gap-2">
        <Button
          type="submit"
          size="sm"
          disabled={pending || authorizing || (guided && !choice)}
        >
          Save integration
        </Button>
        <Button
          size="sm"
          type="button"
          variant="outline"
          disabled={pending}
          onClick={() => {
            receipt({});
            setResources(undefined);
            setSelected([]);
            setOpen(false);
            organization?.close();
          }}
        >
          Cancel
        </Button>
      </div>
    </form>
  );
}

export function ReviewField({
  id,
  pending,
  reviewers,
}: {
  id: string;
  pending: boolean;
  reviewers: IntegrationProvider[];
}) {
  const [selected, setSelected] = useState("none");
  if (!reviewers.length) return null;
  const provider = reviewers.find((item) => item === selected);
  return (
    <Field>
      <FieldLabel htmlFor={id}>Advisory review</FieldLabel>
      <IntegrationSelect
        id={id}
        value={selected}
        onValueChange={setSelected}
        disabled={pending}
        options={[
          { value: "none", label: "None" },
          ...reviewers.map((value) => ({ value, label: providerName(value) })),
        ]}
      />
      {provider && <input type="hidden" name="reviewer" value={provider} />}
      {provider && (
        <p className="text-sm text-muted-foreground">
          {provider === "coderabbit" ? (
            "The review step sends pull request changes to CodeRabbit."
          ) : (
            <>
              Generate{" "}
              {provider === "clippy"
                ? "Cargo JSON with cargo clippy --message-format=json"
                : "a reviewdog RDJSON report"}{" "}
              in an isolated job. Run{" "}
              <code>python3 crab_ci.py review --report report.json</code> in the
              trusted reporting step to annotate changed files.
            </>
          )}
        </p>
      )}
    </Field>
  );
}
