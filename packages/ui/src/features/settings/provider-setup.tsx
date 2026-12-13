import { useState, type ReactNode } from "react";
import { Button } from "@/components/ui/button";
import {
  Field,
  FieldDescription,
  FieldGroup,
  FieldLabel,
} from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { providerName } from "@/lib/integrations";
import { IntegrationSelect } from "./integration-select";

const pagesPermissions = encodeURIComponent(
  JSON.stringify([
    { key: "account_settings", type: "read" },
    { key: "page", type: "read" },
  ]),
);
const gitlabTokens = {
  href: "https://docs.gitlab.com/user/project/settings/project_access_tokens/",
  link: "How to create a GitLab project token",
};
const access = {
  circleci: {
    href: "https://circleci.com/docs/guides/toolkit/managing-api-tokens/",
    link: "How to create a CircleCI personal API token",
    help: "Choose Read access for an account that follows the project. Select a recent pipeline to find its workflows.",
  },
  bitrise: {
    href: "https://docs.bitrise.io/en/bitrise-ci/api/authenticating-with-the-bitrise-api",
    link: "How to create a Bitrise API token",
    help: "Use a workspace or personal token with read access to the app and its builds.",
  },
  gitlab: {
    ...gitlabTokens,
    help: "Allow api access for a private control project. Choose a protected branch that can run pipelines.",
  },
  gitlab_status: {
    ...gitlabTokens,
    help: "Allow read_api for the mirrored project. Choose a branch with a published status to identify its author.",
  },
  azure_pipelines: {
    href: "https://learn.microsoft.com/en-us/azure/devops/organizations/accounts/use-personal-access-tokens-to-authenticate",
    link: "How to create an Azure DevOps token",
    help: "Allow Project and Team (Read) and Build (Read & execute). Use a trusted YAML pipeline.",
  },
  buildkite: {
    href: "https://buildkite.com/user/api-access-tokens",
    help: "Choose the control organization. Allow read_organizations, read_pipelines, read_builds and write_builds.",
  },
  cloudflare_pages: {
    href:
      "https://dash.cloudflare.com/?to=/:account/api-tokens&name=Crab%20Pages&permissionGroupKeys=" +
      pagesPermissions,
    help: "Limit the token to the account hosting your project. Allow Account Settings Read and Pages Read.",
  },
  vercel: {
    href: "https://vercel.com/account/tokens",
    help: "Choose the team hosting your project. Allow access to teams, projects and deployments.",
  },
  render: {
    href: "https://dashboard.render.com/u/settings?add-api-key=",
    link: "Create an API key on Render",
    help: "Use a key that can read the Git-backed service and its deploys.",
  },
};

type Supported = keyof typeof access;
export function hasProviderSetup(provider: string): provider is Supported {
  return Object.hasOwn(access, provider);
}

const labels = {
  sample_pipeline: "Sample pipeline",
  app: "App",
  workflow: "Workflow",
  team: "Vercel team",
  account: "Cloudflare account",
  organization: "Buildkite organization",
  pipeline: "Control pipeline",
  revision: "Control build",
  project: "Project",
  control_branch: "Protected control branch",
  sample_branch: "Sample branch",
  status: "Published status",
  service: "Service",
};
function hint(kind: Level["kind"], provider: Supported, empty: boolean) {
  switch (kind) {
    case "sample_pipeline":
      return empty
        ? "No recent pipelines found for followed projects."
        : "Crab uses this run only to find workflows in the project.";
    case "workflow":
      return empty
        ? "No workflows found for this selection."
        : "Crab checks this workflow on each mirrored commit.";
    case "revision":
      if (provider === "azure_pipelines")
        return empty
          ? "No successful branch builds with a full commit SHA."
          : "Choose a trusted successful build. Crab will pin its branch and commit.";
      return empty
        ? "No passed builds with a full commit SHA on the default branch."
        : "Choose a trusted build from the default branch. Crab will pin its commit for future runs.";
    case "control_branch":
      return empty
        ? "No protected branches found."
        : "Crab pins the selected commit. Update the connection if the branch moves.";
    case "sample_branch":
      if (!empty)
        return "Crab uses this branch tip only to find published statuses.";
      break;
    case "status":
      if (empty)
        return "No published statuses found on this commit. Try another branch.";
      return "Crab matches the status name and author on each commit.";
  }
  return empty ? "No matching resources found." : undefined;
}

export interface Selection {
  name: string;
  grant: string;
  targetKey?: string;
}
type Target = Selection & { label: string; production?: string };
interface Level {
  kind: keyof typeof labels;
  items: ({ label: string; state: string } | Target)[];
  value?: string;
}
export type Discover = (input: object) => Promise<Level | undefined>;

export function ProviderSetup({
  provider,
  reference,
  discover,
  pending,
  select,
  children,
}: {
  provider: Supported;
  reference?: { id: string; version: number };
  discover: Discover;
  pending: boolean;
  select: (choice?: Selection) => void;
  children: ReactNode;
}) {
  const [levels, setLevels] = useState<Level[]>([]);
  const [target, setTarget] = useState<Target>();
  const [environment, setEnvironment] = useState("preview");
  const info = access[provider];

  function reset() {
    select(undefined);
    setTarget(undefined);
    setEnvironment("preview");
    setLevels([]);
  }

  async function start(form: HTMLFormElement | null) {
    if (!form || pending) return;
    const input = form.elements.namedItem("secret");
    const secret =
      reference ??
      (input instanceof HTMLInputElement && input.reportValidity()
        ? input.value.trim()
        : undefined);
    if (!secret) return;
    const organization = form.elements.namedItem("organization");
    if (
      organization instanceof HTMLInputElement &&
      !organization.reportValidity()
    )
      return;
    const page = await discover({
      provider,
      secret,
      ...(organization instanceof HTMLInputElement && {
        organization: organization.value.trim(),
      }),
    });
    if (page) setLevels([page]);
  }

  async function choose(index: number, value: string) {
    const level = levels[index];
    const item = level.items[Number(value)];
    if (!item || pending) return;
    const previous = levels.slice(0, index);
    // Changing an account or pipeline immediately invalidates every child choice.
    select(undefined);
    setTarget(undefined);
    setEnvironment("preview");
    const selected = [...previous, { ...level, value }];
    if ("state" in item) {
      setLevels([...previous, { ...level, value: "" }]);
      const page = await discover({ state: item.state });
      if (page) setLevels([...selected, page]);
    } else {
      setLevels(selected);
      setTarget(item);
      select({ name: item.name, grant: item.grant });
    }
  }

  if (!levels.length)
    return (
      <FieldGroup className="gap-3">
        {!reference && (
          <FieldDescription>
            <a href={info.href} target="_blank" rel="noreferrer">
              {"link" in info
                ? info.link
                : "Create a token on " + providerName(provider)}{" "}
              ↗
            </a>{" "}
            {info.help}
          </FieldDescription>
        )}
        <fieldset disabled={pending}>
          <FieldGroup className="gap-3">
            {provider === "azure_pipelines" && (
              <Field>
                <FieldLabel htmlFor="setup-organization">
                  Azure DevOps organization
                </FieldLabel>
                <Input
                  id="setup-organization"
                  name="organization"
                  placeholder="Organization name"
                  required
                  maxLength={128}
                />
                <FieldDescription>
                  Use the name after dev.azure.com/ in your project URL.
                </FieldDescription>
              </Field>
            )}
            {children}
          </FieldGroup>
        </fieldset>
        <Button
          type="button"
          variant="outline"
          size="sm"
          className="w-fit"
          disabled={pending}
          onClick={(event) => void start(event.currentTarget.form)}
        >
          {pending
            ? "Checking access…"
            : "Continue with " + providerName(provider)}
        </Button>
      </FieldGroup>
    );
  return (
    <FieldGroup className="min-w-0 gap-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <p className="text-sm text-muted-foreground">
          Complete each selection within 10 minutes.
        </p>
        <Button
          type="button"
          variant="outline"
          size="sm"
          onClick={reset}
          disabled={pending}
        >
          Change credential
        </Button>
      </div>
      {levels.map(({ kind, items, value }, index) => {
        const description = hint(kind, provider, !items.length);
        return (
          <Field key={kind}>
            <FieldLabel htmlFor={"setup-" + kind}>{labels[kind]}</FieldLabel>
            {items.length ? (
              <IntegrationSelect
                id={"setup-" + kind}
                disabled={pending}
                value={value ?? ""}
                placeholder={"Choose " + labels[kind].toLowerCase()}
                options={items.map(({ label }, i) => ({
                  label,
                  value: String(i),
                }))}
                onValueChange={(value) => void choose(index, value)}
              />
            ) : (
              <p role="status" className="text-sm text-muted-foreground">
                {description} Check access or set up manually.
              </p>
            )}
            {items.length > 0 && description && (
              <FieldDescription>{description}</FieldDescription>
            )}
          </Field>
        );
      })}
      {target?.production && (
        <Field>
          <FieldLabel htmlFor="setup-environment">
            Deployment environment
          </FieldLabel>
          <IntegrationSelect
            id="setup-environment"
            value={environment}
            disabled={pending}
            options={[
              { value: "preview", label: "Preview" },
              { value: "production", label: "Production" },
            ]}
            onValueChange={(value) => {
              setEnvironment(value);
              select({
                name: target.name,
                targetKey: target.grant,
                grant:
                  value === "production" && target.production
                    ? target.production
                    : target.grant,
              });
            }}
          />
        </Field>
      )}
    </FieldGroup>
  );
}
