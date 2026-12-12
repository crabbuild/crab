import { useState, type FormEvent } from "react";
import { useSubmission } from "@/components/discussion/hooks";
import { Button } from "@/components/ui/button";
import { Field, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import { providerName, type IntegrationProvider } from "@/lib/integrations";

const fields = {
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
const credentials: Record<Provider, string> = {
  github_actions: "GitHub App private key (PEM)",
  buildkite: "Buildkite API token",
  gitlab: "GitLab API token",
  azure_pipelines: "Azure DevOps personal access token",
  external: "Connector bearer token",
};
const guidance: Record<Provider, string> = {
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

interface Resource {
  id: number;
  name: string;
}

export function ConfigureIntegration({
  pending,
  organization,
  reviewers,
  onSave,
}: {
  pending: boolean;
  organization?: {
    provider: Provider;
    close: () => void;
    lookup: (input: object) => Promise<Resource[] | undefined>;
  };
  reviewers: IntegrationProvider[];
  onSave: (body: object) => Promise<boolean>;
}) {
  const [open, setOpen] = useState(Boolean(organization));
  const [provider, setProvider] = useState<Provider>(
    organization?.provider ?? "github_actions",
  );
  const receipt = useSubmission();
  const [resources, setResources] = useState<Resource[]>();
  const lookup = organization?.lookup;
  const resourceField = provider === "gitlab" ? "project_id" : "pipeline_id";

  async function discover(form: HTMLFormElement) {
    const data = new FormData(form);
    const secret = String(data.get("secret")).trim();
    const scope =
      provider === "azure_pipelines"
        ? {
            organization: String(data.get("organization")).trim(),
            project: String(data.get("project")).trim(),
          }
        : {};
    setResources(await lookup?.({ provider, secret, ...scope }));
  }

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const data = new FormData(event.currentTarget);
    const job: Record<string, string | number> = { provider };
    for (const [name, , type] of fields[provider]) {
      const value = String(data.get(name)).trim();
      job[name] = type === "number" ? Number(value) : value;
    }
    const body = {
      name: String(data.get("name")).trim(),
      reviewer: data.get("reviewer") || null,
      configuration: { job, secret: String(data.get("secret")).trim() },
    };
    if (await onSave({ id: receipt(body), ...body })) {
      receipt({});
      setOpen(false);
      organization?.close();
    }
  }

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
      aria-label="Add integration"
      onSubmit={submit}
      className="grid max-w-xl gap-3 p-4"
    >
      {organization ? (
        <h3 className="font-semibold">Connect {providerName(provider)}</h3>
      ) : (
        <Field>
          <FieldLabel htmlFor="ci-provider">Provider</FieldLabel>
          <select
            id="ci-provider"
            className="rounded-md border bg-background p-2"
            value={provider}
            onChange={(event) => setProvider(event.target.value as Provider)}
          >
            {Object.keys(fields).map((key) => (
              <option key={key} value={key}>
                {providerName(key as Provider)}
              </option>
            ))}
          </select>
        </Field>
      )}
      <p className="text-sm text-muted-foreground">{guidance[provider]}</p>
      <Field>
        <FieldLabel htmlFor="ci-check-name">
          {organization ? "Connection name" : "Check name"}
        </FieldLabel>
        <Input id="ci-check-name" name="name" maxLength={100} required />
      </Field>
      <fieldset
        key={provider}
        className="grid gap-3"
        disabled={pending}
        onChange={(event) => {
          const field = event.target;
          if (
            field instanceof HTMLInputElement &&
            ["organization", "project", "secret"].includes(field.name)
          )
            setResources(undefined);
        }}
      >
        <legend className="sr-only">{providerName(provider)} settings</legend>
        {fields[provider].map(([name, label, type]) => (
          <Field key={name}>
            <FieldLabel htmlFor={`ci-job-${name}`}>{label}</FieldLabel>
            <Input
              id={`ci-job-${name}`}
              name={name}
              type={type ?? "text"}
              required
              min={type === "number" ? 1 : undefined}
              max={type === "number" ? Number.MAX_SAFE_INTEGER : undefined}
              pattern={name === "commit" ? "[0-9a-f]{40}" : undefined}
            />
          </Field>
        ))}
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
              required
            />
          )}
        </Field>
        {lookup &&
          (provider === "gitlab" || provider === "azure_pipelines") && (
            <>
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
                {provider === "gitlab"
                  ? "Find GitLab projects"
                  : "Find Azure pipelines"}
              </Button>
              {resources &&
                (resources.length ? (
                  <Field>
                    <FieldLabel htmlFor="ci-resources">
                      Select a {provider === "gitlab" ? "project" : "pipeline"}
                    </FieldLabel>
                    <select
                      className="w-full min-w-0 rounded-md border bg-background p-2"
                      id="ci-resources"
                      defaultValue=""
                      onChange={(event) => {
                        const input =
                          event.currentTarget.form?.elements.namedItem(
                            resourceField,
                          );
                        if (
                          input instanceof HTMLInputElement &&
                          event.currentTarget.value
                        ) {
                          input.value = event.currentTarget.value;
                          input.focus();
                          setResources(undefined);
                        }
                      }}
                    >
                      <option value="">Choose from the first 50 results</option>
                      {resources.map((item) => (
                        <option key={item.id} value={item.id}>
                          {item.name} (#{item.id})
                        </option>
                      ))}
                    </select>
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
      <ReviewField id="ci-setup-reviewer" reviewers={reviewers} />
      <div className="flex gap-2">
        <Button type="submit" size="sm" disabled={pending}>
          Save integration
        </Button>
        <Button
          size="sm"
          type="button"
          variant="outline"
          disabled={pending}
          onClick={() => {
            receipt({});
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
  reviewers,
}: {
  id: string;
  reviewers: IntegrationProvider[];
}) {
  const [selected, setSelected] = useState("");
  if (!reviewers.length) return null;
  const provider = reviewers.find((item) => item === selected);
  return (
    <Field>
      <FieldLabel htmlFor={id}>Advisory review</FieldLabel>
      <select
        id={id}
        name="reviewer"
        className="rounded-md border bg-background p-2"
        value={selected}
        onChange={(event) => setSelected(event.target.value)}
      >
        <option value="">None</option>
        {reviewers.map((item) => (
          <option key={item} value={item}>
            {providerName(item)}
          </option>
        ))}
      </select>
      {provider && (
        <p className="text-sm text-muted-foreground">
          {`The review step sends pull request changes to ${providerName(provider)}.`}
        </p>
      )}
    </Field>
  );
}
