import { useState, type ReactNode } from "react";
import { Button } from "@/components/ui/button";
import {
  Field,
  FieldDescription,
  FieldGroup,
  FieldLabel,
} from "@/components/ui/field";
import { providerName } from "@/lib/integrations";
import { IntegrationSelect } from "./integration-select";

const pagesPermissions = encodeURIComponent(
  JSON.stringify([
    { key: "account_settings", type: "read" },
    { key: "page", type: "read" },
  ]),
);
const access = {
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
    help: "Use a key that can read the Git-backed service and its deploys.",
  },
};

type Supported = keyof typeof access;
export function hasProviderSetup(provider: string): provider is Supported {
  return Object.hasOwn(access, provider);
}

const labels = {
  team: "Vercel team",
  account: "Cloudflare account",
  organization: "Buildkite organization",
  pipeline: "Control pipeline",
  revision: "Control build",
  project: "Project",
  service: "Service",
};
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
  discover,
  pending,
  select,
  children,
}: {
  provider: Supported;
  discover: Discover;
  pending: boolean;
  select: (choice?: Selection) => void;
  children: ReactNode;
}) {
  const [levels, setLevels] = useState<Level[]>([]);
  const [target, setTarget] = useState<Target>();
  const [environment, setEnvironment] = useState("preview");
  const { href, help } = access[provider];

  function reset() {
    select(undefined);
    setTarget(undefined);
    setEnvironment("preview");
    setLevels([]);
  }

  async function start(form: HTMLFormElement | null) {
    if (!form || pending) return;
    const input = form.elements.namedItem("secret");
    if (!(input instanceof HTMLInputElement) || !input.reportValidity()) return;
    const page = await discover({ provider, secret: input.value.trim() });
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
        <FieldDescription>
          <a href={href} target="_blank" rel="noreferrer">
            {provider === "render" ? "Create an API key" : "Create a token"} on{" "}
            {providerName(provider)} ↗
          </a>{" "}
          {help}
        </FieldDescription>
        <fieldset disabled={pending}>{children}</fieldset>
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
      {levels.map(({ kind, items, value }, index) => (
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
              {kind === "revision"
                ? "No passed builds with a full commit SHA on the default branch."
                : "No matching resources found."}{" "}
              Check access or set up manually.
            </p>
          )}
          {kind === "revision" && items.length > 0 && (
            <FieldDescription>
              Choose a trusted build from the default branch. Crab will pin its
              commit for future runs.
            </FieldDescription>
          )}
        </Field>
      ))}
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
