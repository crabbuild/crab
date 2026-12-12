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
  external: [
    ["label", "Connector name"],
    ["endpoint", "Connector HTTPS endpoint", "url"],
    ["job", "Job"],
    ["revision", "Pinned revision"],
  ],
} as const;

type Provider = keyof typeof fields;

export function ConfigureIntegration({
  pending,
  reviewers,
  onSave,
}: {
  pending: boolean;
  reviewers: IntegrationProvider[];
  onSave: (body: object) => Promise<boolean>;
}) {
  const [open, setOpen] = useState(false);
  const [provider, setProvider] = useState<Provider>("github_actions");
  const receipt = useSubmission();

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
      <Field>
        <FieldLabel htmlFor="ci-check-name">Check name</FieldLabel>
        <Input id="ci-check-name" name="name" maxLength={100} required />
      </Field>
      <fieldset key={provider} className="grid gap-3">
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
            {provider === "github_actions"
              ? "GitHub App private key (PEM)"
              : provider === "buildkite"
                ? "Buildkite API token"
                : "Connector bearer token"}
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
