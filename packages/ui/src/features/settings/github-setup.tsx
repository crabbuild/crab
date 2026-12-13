import { useEffect, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { Field, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { IntegrationSelect } from "./integration-select";

export type GithubSetup = <T>(input: object) => Promise<T | undefined>;
interface Registration {
  state: string;
  slug: string;
}
interface Repo {
  id: number;
  full_name: string;
  default_branch: string;
}
interface Choice {
  id: number;
  name: string;
  grant: string;
}
interface Targets {
  branches: string[];
  choices: Choice[];
  branch: string;
  sha: string;
}

export function GithubSetupForm({
  provider,
  publisher,
  setup,
  pending,
  select,
}: {
  provider: "github_actions" | "github_checks";
  publisher?: string;
  setup: GithubSetup;
  pending: boolean;
  select: (choice?: Choice) => void;
}) {
  const actions = provider === "github_actions";
  const target = actions ? "workflow" : "check";
  const [owner, setOwner] = useState("");
  const [waiting, setWaiting] = useState(false);
  const [app, setApp] = useState<Registration>();
  const [repos, setRepos] = useState<Repo[]>();
  const [repo, setRepo] = useState("");
  const [branches, setBranches] = useState<string[]>([]);
  const [targets, setTargets] = useState<Targets>();
  const channel = useRef<BroadcastChannel | null>(null);
  useEffect(() => () => channel.current?.close(), []);

  function register() {
    // A new tab keeps Crab's form alive. Only the matching same-origin callback
    // can return the one-time code. No App key or token goes into browser storage.
    channel.current?.close();
    const state = "crab-github-" + crypto.randomUUID();
    const listener = new BroadcastChannel(state);
    channel.current = listener;
    listener.onmessage = async ({ data }) => {
      if (typeof data !== "string" || listener !== channel.current) return;
      listener.close();
      setWaiting(false);
      setApp(
        await setup<Registration>({ step: "register", provider, code: data }),
      );
    };
    const form = document.createElement("form");
    const account = owner.trim()
      ? "/organizations/" + encodeURIComponent(owner.trim())
      : "";
    form.action =
      "https://github.com" + account + "/settings/apps/new?state=" + state;
    form.target = "_blank";
    form.rel = "noopener noreferrer";
    form.method = "post";
    const manifest = document.createElement("input");
    manifest.type = "hidden";
    manifest.name = "manifest";
    manifest.value = JSON.stringify({
      name: "Crab " + (actions ? "Actions " : "Checks ") + state.slice(-10),
      url: location.origin,
      redirect_url: location.origin + "/",
      public: false,
      default_permissions: {
        contents: "read",
        ...(actions ? { actions: "write" } : { checks: "read" }),
      },
    });
    form.append(manifest);
    document.body.append(form);
    form.submit();
    form.remove();
    setWaiting(true);
  }

  async function refresh() {
    if (!app) return;
    select();
    setRepo("");
    setBranches([]);
    setTargets(undefined);
    setRepos(undefined);
    const result = await setup<{ repositories: Repo[] }>({
      step: "repositories",
      state: app.state,
    });
    setRepos(result?.repositories);
  }

  async function loadChoices(id: string, sampleBranch?: string) {
    if (!app || pending) return;
    // A previous grant must not survive a branch change, even if discovery fails.
    select();
    if (id !== repo) setBranches([]);
    setRepo(id);
    setTargets(undefined);
    const page = await setup<Targets>({
      step: "choices",
      state: app.state,
      repository_id: Number(id),
      github_app: publisher,
      sample_branch: sampleBranch,
    });
    if (page) {
      setBranches(page.branches);
      setTargets(page);
    }
  }

  if (!app)
    return (
      <div className="grid gap-3 text-sm">
        <p>
          Create a private GitHub App for this connection. Review its
          permissions on GitHub, then install it only on the repositories you
          want Crab to access.
        </p>
        <p className="text-muted-foreground">
          {actions
            ? "Crab needs read access to contents and write access to Actions on a private control repository."
            : "Crab needs read access to contents and checks to find published results on a sample branch."}
        </p>
        <details>
          <summary className="cursor-pointer">
            Register under a GitHub organization
          </summary>
          <p className="mt-2 text-muted-foreground">
            For organization repositories, use the organization’s GitHub handle.
            A private App can only be installed on its owner’s account.
          </p>
          <Field className="mt-2">
            <FieldLabel htmlFor="github-app-owner">
              GitHub organization handle
            </FieldLabel>
            <Input
              id="github-app-owner"
              value={owner}
              maxLength={39}
              onChange={(e) => setOwner(e.target.value)}
              placeholder="Leave blank for your personal account"
            />
          </Field>
        </details>
        <Button
          className="w-fit"
          type="button"
          onClick={register}
          disabled={
            pending ||
            (!!owner.trim() && !/^[A-Za-z0-9][A-Za-z0-9-]*$/.test(owner.trim()))
          }
        >
          {waiting ? "Reopen GitHub" : "Continue with GitHub"}
        </Button>
        {waiting && (
          <p role="status">
            Complete registration in the GitHub tab. Keep this page open.
          </p>
        )}
      </div>
    );

  return (
    <div className="grid min-w-0 gap-3 text-sm">
      <p>
        Install <strong>{app.slug}</strong> on GitHub, then return to load
        repositories. Finish within 10 minutes. Canceling setup leaves the App
        on GitHub.
      </p>
      <div className="flex flex-wrap gap-2">
        <Button asChild size="sm">
          <a
            target="_blank"
            rel="noreferrer"
            href={`https://github.com/apps/${app.slug}/installations/new`}
          >
            Install on GitHub ↗
          </a>
        </Button>
        <Button
          type="button"
          size="sm"
          variant="outline"
          disabled={pending}
          onClick={refresh}
        >
          Load repositories
        </Button>
      </div>
      {repos &&
        (repos.length ? (
          <Field>
            <FieldLabel htmlFor="github-repo">GitHub repository</FieldLabel>
            <IntegrationSelect
              id="github-repo"
              disabled={pending}
              value={repo}
              placeholder="Choose a repository"
              onValueChange={(id) => void loadChoices(id)}
              options={repos.map((r) => ({
                value: String(r.id),
                label: r.full_name,
              }))}
            />
          </Field>
        ) : (
          <p role="status">
            No eligible {actions && "private "}repositories found. Check the
            installation selection and reload.
          </p>
        ))}
      {!actions && branches.length > 0 && (
        <Field>
          <FieldLabel htmlFor="github-branch">Sample branch</FieldLabel>
          <IntegrationSelect
            id="github-branch"
            disabled={pending}
            value={targets?.branch ?? ""}
            placeholder="Choose a sample branch"
            onValueChange={(branch) => void loadChoices(repo, branch)}
            options={branches.map((branch) => ({
              value: branch,
              label: branch,
            }))}
          />
          <p className="text-muted-foreground">
            Choose a branch where the check has run. Crab checks each pull
            request and merge candidate on its own commit.
          </p>
        </Field>
      )}
      {targets && (
        <>
          <p className="break-all text-muted-foreground">
            {actions
              ? "Pinned control commit"
              : "Checking published results on"}{" "}
            · {targets.branch} · <code>{targets.sha}</code>
          </p>
          {targets.choices.length ? (
            <Field>
              <FieldLabel htmlFor="github-target">
                {actions ? "Workflow" : "Published check"}
              </FieldLabel>
              <IntegrationSelect
                key={targets.sha}
                id="github-target"
                placeholder={`Choose a ${target}`}
                disabled={pending}
                onValueChange={(index) =>
                  select(targets.choices[Number(index)])
                }
                options={targets.choices.map((item, index) => ({
                  value: String(index),
                  label: `${item.name} (${actions ? "#" : "App "}${item.id})`,
                }))}
              />
              {actions && (
                <p className="text-muted-foreground">
                  Choose a workflow that accepts Crab’s workflow_dispatch
                  inputs.
                </p>
              )}
            </Field>
          ) : (
            <p role="status">
              No matching {target}s found.{" "}
              {actions
                ? "Check the default branch"
                : "Try another sample branch"}{" "}
              or switch to manual setup.
            </p>
          )}
        </>
      )}
    </div>
  );
}
