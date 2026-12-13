import { useState, type FormEvent } from "react";
import { Failure } from "@/components/discussion/failure";
import { useSubmission } from "@/components/discussion/hooks";
import { useMutation } from "@/components/discussion/mutations";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import { Field, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { MutationError } from "@/features/organizations/feedback";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import {
  providerName,
  readsResults,
  type IntegrationProvider,
  type Policy,
} from "@/lib/integrations";
import {
  ConfigureIntegration,
  ReviewField,
  type Resource,
} from "./configure-integration";
import { IntegrationSelect } from "./integration-select";
import { ProviderMark } from "./provider-mark";
import { IntegrationRuns } from "./integration-runs";

export interface Connection {
  id: string;
  name: string;
  provider: IntegrationProvider;
  credential_version: string;
  // Read-only connections import results for the same commit.
  pipeline: {
    binding: string;
    organization?: string | null;
    label: string | null;
    reviewer: IntegrationProvider | null;
  };
}

interface PipelineOption {
  id: string;
  provider: IntegrationProvider;
  label: string;
}

export interface Connections {
  policies?: Policy[];
  available: boolean;
  items: Connection[];
  pipelines: PipelineOption[];
  shared: (PipelineOption & {
    name: string;
    reviewer?: IntegrationProvider | null;
  })[];
  reviewers: IntegrationProvider[];
}

interface Credentials {
  connection: Connection;
  ci_token: string;
  review_token: string | null;
}

export function connectionSource({ provider, pipeline }: Connection) {
  const source = `${pipeline.organization ? "Organization · " : ""}${providerName(provider)} · ${pipeline.label ?? "pipeline unavailable"}`;
  return pipeline.reviewer
    ? `${source} · ${providerName(pipeline.reviewer)} review`
    : source;
}

type Confirmation = { connection: Connection; kind: "rotate" | "disconnect" };

export function IntegrationSettings({
  repo,
  csrf,
}: {
  repo: Repository;
  csrf: string;
}) {
  const path = endpoint(repo, "settings/integrations");
  const connections = useRequest<Connections>(path);
  const mutation = useMutation(csrf, repo);
  const receipt = useSubmission();
  const [credentials, setCredentials] = useState<Credentials>();
  const [confirmation, setConfirmation] = useState<Confirmation>();
  const [copied, setCopied] = useState("");
  const [copyError, setCopyError] = useState("");

  async function edit(change: object, url = path) {
    setCopied("");
    setCopyError("");
    const result = await mutation.run<
      Credentials | { disconnected: boolean } | { attached: boolean }
    >(url, "POST", change);
    if (!result) return false;
    receipt({});
    setCredentials("connection" in result ? result : undefined);
    setConfirmation(undefined);
    connections.retry();
    return true;
  }

  async function confirm({ connection, kind }: Confirmation) {
    const action = {
      kind,
      id: connection.id,
      expected: connection.credential_version,
    };
    await edit(
      kind === "rotate" ? { ...action, credential: receipt(action) } : action,
    );
  }

  async function copy(label: string, value: string) {
    setCopyError("");
    try {
      await navigator.clipboard.writeText(value);
      setCopied(`${label} copied`);
    } catch {
      setCopyError(`Select and copy the ${label} from its field.`);
    }
  }

  const reviewer = credentials?.connection.pipeline.reviewer;
  return (
    <section className="settings-content" aria-labelledby="integrations-title">
      <div className="settings-title">
        <div>
          <h2 id="integrations-title">Integrations</h2>
          <p>Connect CI, advisory reviews and existing check results.</p>
        </div>
      </div>
      {credentials && (
        <section
          className="settings-section grid gap-4 p-4"
          aria-labelledby="ci-credentials"
        >
          <h3 id="ci-credentials" className="font-semibold">
            Configure {credentials.connection.name}
          </h3>
          <p className="text-sm text-muted-foreground">
            Save the CI token as <code>CRAB_CI_TOKEN</code>
            {credentials.review_token && (
              <>
                {" "}
                and the review token as <code>CRAB_REVIEW_TOKEN</code>
              </>
            )}
            . Use these secrets in trusted{" "}
            {providerName(credentials.connection.provider)} steps. Set{" "}
            <code>CRAB_ORIGIN</code> to this server’s public origin.
          </p>
          {[
            { id: "ci-token", label: "CI token", value: credentials.ci_token },
            {
              id: "ci-review-token",
              label: `${reviewer ? providerName(reviewer) : "Review"} reporting token`,
              value: credentials.review_token,
            },
          ]
            .filter(
              (field): field is { id: string; label: string; value: string } =>
                !!field.value,
            )
            .map(({ id, label, value }) => (
              <div key={id} className="grid gap-1 text-sm font-medium">
                <label htmlFor={id}>{label}</label>
                <div className="flex gap-2">
                  <Input
                    id={id}
                    readOnly
                    value={value}
                    className="min-w-0 font-mono"
                  />
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    onClick={() => void copy(label, value)}
                  >
                    Copy {label}
                  </Button>
                </div>
              </div>
            ))}
          <p role="status" className="sr-only">
            {copied}
          </p>
          <Failure message={copyError} />
          <Button
            className="w-fit"
            size="sm"
            variant="outline"
            onClick={() => {
              setCredentials(undefined);
              setCopyError("");
            }}
          >
            Hide credentials
          </Button>
        </section>
      )}
      <MutationError error={mutation.error} />
      <Result state={connections} timingLabel="CI connections">
        {({ available, items, pipelines, shared, reviewers, policies }) => (
          <section
            className="settings-section"
            aria-labelledby="ci-connections-title"
          >
            <header>
              <div>
                <h3 id="ci-connections-title">CI connections</h3>
                <p>
                  Configure CI jobs and import checks and deployment results for
                  pull requests and merge candidates.
                </p>
              </div>
            </header>
            {!available ? (
              <p className="px-4 py-3 text-sm text-muted-foreground">
                Integrations need a shared authentication state key on the
                server.
              </p>
            ) : !repo.archived ? (
              <>
                <SharedPipelines
                  shared={shared}
                  items={items}
                  pending={mutation.pending}
                  attach={(binding) =>
                    edit(
                      { id: receipt({ binding }), binding },
                      endpoint(repo, "settings/integrations/attach"),
                    )
                  }
                />
                <ConfigureIntegration
                  lookup={(input) =>
                    mutation.run<Resource[]>(
                      endpoint(repo, "settings/integrations/resources"),
                      "POST",
                      input,
                    )
                  }
                  policies={policies}
                  pending={mutation.pending}
                  reviewers={reviewers}
                  onSave={(body) =>
                    edit(
                      body,
                      endpoint(repo, "settings/integrations/configure"),
                    )
                  }
                />
                <PipelineForm
                  options={pipelines.filter(
                    ({ id }) =>
                      !items.some((item) => item.pipeline.binding === id),
                  )}
                  reviewers={reviewers}
                  pending={mutation.pending}
                  onConnect={edit}
                />
              </>
            ) : null}
            {items.length ? (
              <ul className="divide-y border-t">
                {items.map((connection) => (
                  <li key={connection.id} className="grid gap-3 p-4">
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <div className="flex min-w-0 items-center gap-3">
                        <ProviderMark provider={connection.provider} />
                        <div className="min-w-0">
                          <strong className="break-words text-sm">
                            {connection.name}
                          </strong>
                          <p className="text-sm text-muted-foreground">
                            {connectionSource(connection)}
                          </p>
                        </div>
                      </div>
                      <div className="flex flex-wrap gap-2">
                        <IntegrationRuns
                          repo={repo}
                          connection={connection}
                          csrf={csrf}
                        />
                        {!connection.pipeline.organization &&
                          !readsResults(connection.provider) && (
                            <Button
                              size="sm"
                              variant="outline"
                              disabled={mutation.pending || !available}
                              aria-label={`Rotate credentials for ${connection.name}`}
                              onClick={() =>
                                setConfirmation({
                                  connection,
                                  kind: "rotate",
                                })
                              }
                            >
                              Rotate credentials
                            </Button>
                          )}
                        <Button
                          size="sm"
                          variant="outline"
                          disabled={mutation.pending}
                          aria-label={`Disconnect ${connection.name}`}
                          onClick={() =>
                            setConfirmation({
                              connection,
                              kind: "disconnect",
                            })
                          }
                        >
                          Disconnect
                        </Button>
                      </div>
                    </div>
                    {confirmation?.connection.id === connection.id && (
                      <div
                        className="grid gap-2 rounded-md border bg-muted/50 p-3"
                        role="region"
                        aria-label="Confirm connection change"
                      >
                        <p className="text-sm">
                          {confirmation.kind === "rotate"
                            ? `Update the ${providerName(confirmation.connection.provider)} secrets after rotating.`
                            : "Branch rules that require this connection will block merges until the rule is updated."}
                        </p>
                        <div className="flex flex-wrap gap-2">
                          <Button
                            size="sm"
                            variant="outline"
                            disabled={mutation.pending}
                            onClick={() => setConfirmation(undefined)}
                          >
                            Cancel
                          </Button>
                          <Button
                            size="sm"
                            variant={
                              confirmation.kind === "disconnect"
                                ? "destructive"
                                : "default"
                            }
                            disabled={mutation.pending}
                            onClick={() => void confirm(confirmation)}
                          >
                            {confirmation.kind === "rotate"
                              ? "Confirm rotation"
                              : "Confirm disconnect"}
                          </Button>
                        </div>
                      </div>
                    )}
                  </li>
                ))}
              </ul>
            ) : (
              <p className="border-t px-4 py-3 text-sm text-muted-foreground">
                No CI connections.
              </p>
            )}
          </section>
        )}
      </Result>
    </section>
  );
}

function SharedPipelines({
  shared,
  items,
  pending,
  attach,
}: Pick<Connections, "shared" | "items"> & {
  pending: boolean;
  attach: (binding: string) => Promise<boolean>;
}) {
  const options = shared?.filter(
    (job) => !items.some((item) => item.pipeline.binding === job.id),
  );
  if (!options?.length) return null;
  return (
    <div className="grid gap-2 border-b p-4">
      <h4 className="text-sm font-semibold">
        Available from your organization
      </h4>
      {options.map((job) => (
        <div
          key={job.id}
          className="flex flex-wrap items-center justify-between gap-2"
        >
          <div className="flex min-w-0 items-center gap-3">
            <ProviderMark provider={job.provider} />
            <div className="min-w-0 text-sm">
              <strong>{job.name}</strong>
              <p className="break-words text-muted-foreground">
                {providerName(job.provider)} · {job.label}
                {job.reviewer && ` · ${providerName(job.reviewer)} review`}
              </p>
            </div>
          </div>
          <Button
            size="sm"
            variant="outline"
            disabled={pending}
            aria-label={`Use ${job.name}`}
            onClick={() => void attach(job.id)}
          >
            Use connection
          </Button>
        </div>
      ))}
    </div>
  );
}

function PipelineForm({
  options,
  reviewers,
  pending,
  onConnect,
}: {
  options: PipelineOption[];
  reviewers: IntegrationProvider[];
  pending: boolean;
  onConnect: (value: object) => Promise<boolean>;
}) {
  const [binding, setBinding] = useState("");
  const [name, setName] = useState("");
  const receipt = useSubmission();
  const option = options.find(({ id }) => id === binding);
  if (!options.length) return null;

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!option) return;
    const change = {
      kind: "connect",
      name: name.trim(),
      pipeline: {
        provider: option.provider,
        binding,
        reviewer: new FormData(event.currentTarget).get("reviewer") || null,
      },
    };
    if (await onConnect({ ...change, id: receipt(change) })) {
      setBinding("");
      setName("");
    }
  }

  return (
    <form
      onSubmit={submit}
      aria-label="Connect pipeline"
      className="grid gap-3 p-4"
    >
      <Field>
        <FieldLabel htmlFor="pipeline-binding">Pipeline</FieldLabel>
        <IntegrationSelect
          id="pipeline-binding"
          value={binding}
          onValueChange={setBinding}
          disabled={pending}
          placeholder="Select a pipeline"
          options={options.map((item) => ({
            value: item.id,
            label: `${providerName(item.provider)} · ${item.label}`,
          }))}
          required
        />
      </Field>
      <Field>
        <FieldLabel htmlFor="pipeline-name">Check name</FieldLabel>
        <Input
          id="pipeline-name"
          value={name}
          maxLength={100}
          onChange={(event) => setName(event.target.value)}
          required
        />
      </Field>
      <ReviewField
        pending={pending}
        key={binding}
        id="pipeline-reviewer"
        reviewers={reviewers}
      />
      <Button
        type="submit"
        className="w-fit"
        disabled={pending || !option || !name.trim()}
      >
        Connect pipeline
      </Button>
    </form>
  );
}
