import { useState, type FormEvent } from "react";
import { Failure } from "@/components/discussion/failure";
import { useSubmission } from "@/components/discussion/hooks";
import { useMutation } from "@/components/discussion/mutations";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import { Field, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import { providerName, type IntegrationProvider } from "@/lib/integrations";
import { IntegrationRuns } from "./integration-runs";

export interface Connection {
  id: string;
  name: string;
  provider: IntegrationProvider;
  credential_version: string;
  // Crab starts and polls this operator-authorized pipeline.
  pipeline: {
    binding: string;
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
  available: boolean;
  items: Connection[];
  pipelines: PipelineOption[];
  reviewers: IntegrationProvider[];
}

interface Credentials {
  connection: Connection;
  ci_token: string;
  review_token: string | null;
}

export function connectionSource({ provider, pipeline }: Connection) {
  const source = `${providerName(provider)} · ${pipeline.label ?? "pipeline unavailable"}`;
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

  async function edit(change: object) {
    setCopied("");
    setCopyError("");
    const result = await mutation.run<Credentials | { disconnected: boolean }>(
      path,
      "POST",
      change,
    );
    if (!result) return false;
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
      setCopyError(
        `Select and copy the ${label.toLowerCase()} from its field.`,
      );
    }
  }

  const reviewer = credentials?.connection.pipeline.reviewer;
  return (
    <section className="settings-content" aria-labelledby="integrations-title">
      <div className="settings-title">
        <div>
          <h2 id="integrations-title">Integrations</h2>
          <p>Connect CI and code review to this repository.</p>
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
            {providerName(credentials.connection.provider)} steps.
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
                    Copy {label.toLowerCase()}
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
      <Failure message={mutation.error} />
      <Result state={connections} timingLabel="CI connections">
        {({ available, items, pipelines, reviewers }) => (
          <section
            className="settings-section"
            aria-labelledby="ci-connections-title"
          >
            <header>
              <div>
                <h3 id="ci-connections-title">CI connections</h3>
                <p>Connect a pipeline the server operator authorized.</p>
              </div>
            </header>
            {!available ? (
              <p className="px-4 py-3 text-sm text-muted-foreground">
                Integrations need a shared authentication state key on the
                server.
              </p>
            ) : !repo.archived ? (
              <PipelineForm
                options={pipelines.filter(
                  ({ id }) =>
                    !items.some((item) => item.pipeline.binding === id),
                )}
                reviewers={reviewers}
                pending={mutation.pending}
                onConnect={edit}
              />
            ) : null}
            {items.length ? (
              <ul className="divide-y border-t">
                {items.map((connection) => (
                  <li key={connection.id} className="grid gap-3 p-4">
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <div className="min-w-0">
                        <strong className="break-words text-sm">
                          {connection.name}
                        </strong>
                        <p className="text-sm text-muted-foreground">
                          {connectionSource(connection)}
                        </p>
                      </div>
                      <div className="flex flex-wrap gap-2">
                        <IntegrationRuns
                          repo={repo}
                          connection={connection}
                          csrf={csrf}
                        />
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
  const [reviewer, setReviewer] = useState("");
  const receipt = useSubmission();
  const option = options.find(({ id }) => id === binding);
  const selected = reviewers.find((item) => item === reviewer);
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
        reviewer: selected ?? null,
      },
    };
    if (await onConnect({ ...change, id: receipt(change) })) {
      setBinding("");
      setName("");
      setReviewer("");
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
        <select
          id="pipeline-binding"
          className="rounded-md border bg-background p-2"
          value={binding}
          onChange={(event) => setBinding(event.target.value)}
          required
        >
          <option value="">Select a pipeline</option>
          {options.map((item) => (
            <option key={item.id} value={item.id}>
              {`${providerName(item.provider)} · ${item.label}`}
            </option>
          ))}
        </select>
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
      {reviewers.length > 0 && (
        <Field>
          <FieldLabel htmlFor="pipeline-reviewer">Advisory review</FieldLabel>
          <select
            id="pipeline-reviewer"
            className="rounded-md border bg-background p-2"
            value={reviewer}
            onChange={(event) => setReviewer(event.target.value)}
          >
            <option value="">None</option>
            {reviewers.map((item) => (
              <option key={item} value={item}>
                {providerName(item)}
              </option>
            ))}
          </select>
        </Field>
      )}
      {selected && (
        <p className="text-sm text-muted-foreground">
          {`The review step sends pull request changes to ${providerName(selected)}.`}
        </p>
      )}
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
