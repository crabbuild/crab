import {
  RequestIdentity,
  useRequestLifetime,
  isStaleRequest,
} from "@/lib/request-lifetime";
import { Textarea } from "@/components/ui/textarea";
import { Input } from "@/components/ui/input";
import { FieldSelect } from "@/components/ui/field-select";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
import {
  AlertIcon,
  PencilIcon,
  PlusIcon,
  ShieldLockIcon,
  TrashIcon,
} from "@primer/octicons-react";
import { useContext, useEffect, useRef, useState } from "react";
import type { Connections } from "./integrations";

import {
  parseProtectionDraft,
  protectionDraftEvent,
  protectionDraftKey,
  writeProtectionDraft,
  type ProtectionDraft,
  type ProtectionFields,
  type ProtectionProposal,
  type ProtectionRule,
  type ProtectionState,
} from "./protection-draft";

const emptyFields: ProtectionFields = {
  branch: "",
  required_approvals: 0,
  checks: "",
};

function restore(key: string | null, account: string | null) {
  try {
    const raw = key ? sessionStorage.getItem(key) : null;
    return {
      raw,
      draft:
        key && raw !== null && account
          ? parseProtectionDraft(key, raw, account)
          : undefined,
    };
  } catch (cause) {
    return {
      raw: undefined,
      error:
        cause instanceof Error
          ? cause.message
          : "Could not read the saved proposal.",
    };
  }
}

export function BranchProtectionSettings({
  repo,
  csrf,
  onRepositoryChanged,
}: {
  repo: Repository;
  csrf: string;
  onRepositoryChanged: () => void;
}) {
  const [state, setState] = useState<ProtectionState>({
    version: repo.protection_version,
    rules: repo.protected_branches,
  });
  const account = useContext(RequestIdentity);
  const key = account ? protectionDraftKey(account, repo.id) : null;
  const [initial] = useState(() => restore(key, account));
  const checkpoint = useRef(initial.raw);
  const [draft, setDraft] = useState(initial.draft);
  const [storageError, setStorageError] = useState(initial.error);
  const fields =
    draft?.proposal.kind === "edit" ? draft.proposal.fields : emptyFields;
  const editing =
    draft?.proposal.kind === "edit" ? draft.proposal.index : undefined;
  const deleting =
    draft?.proposal.kind === "remove"
      ? draft.baseline.rules[draft.proposal.index]?.branch
      : undefined;
  const branch = fields.branch;
  const approvals = String(fields.required_approvals);
  const codeOwners = !!fields.required_code_owner_reviews;
  const requireLastPushApproval = !!fields.require_last_push_approval;
  const requireResolution = !!fields.require_conversation_resolution;
  const requireUpToDate = !!fields.require_up_to_date;
  const requireQueue = !!fields.require_merge_queue;
  const requireLinearHistory = !!fields.require_linear_history;
  const allowDeletions = !!fields.allow_deletions;
  const checks = fields.checks;
  const integrations = fields.required_integrations ?? [];
  const [chooseIntegrations, setChooseIntegrations] = useState(
    !!integrations.length,
  );
  const connections = useRequest<Connections>(
    chooseIntegrations ||
      state.rules.some((rule) => rule.required_integrations?.length)
      ? endpoint(repo, "settings/integrations")
      : null,
  );
  const [saving, setSaving] = useState(false);
  const busy = useRef(false);
  const targetChanged =
    draft !== undefined &&
    (draft.organization !== (repo.organization_id ?? null) ||
      draft.repository.owner !== repo.owner ||
      draft.repository.name !== repo.name);
  const stale = draft !== undefined && draft.baseline.version !== state.version;
  const needsReview = targetChanged || stale;
  const blocked = saving || repo.archived || needsReview || !!draft?.submitted;
  const [error, setError] = useState<string>();
  const capture = useRequestLifetime({
    scope: JSON.stringify([
      repo.id,
      repo.owner,
      repo.name,
      repo.organization_id,
    ]),
    route: true,
    reset: () => {
      setSaving(false);
      setError(undefined);
    },
  });
  const requiredChecks = checks
    .split(/\r?\n/)
    .map((check) => check.trim())
    .filter(Boolean);
  const hasRequiredChecks =
    requiredChecks.length > 0 || integrations.length > 0;

  useEffect(() => {
    setState({
      version: repo.protection_version,
      rules: repo.protected_branches,
    });
  }, [repo.protection_version, repo.protected_branches]);

  useEffect(() => {
    if (!key) return;
    const onCheckpoint = (event: Event) => {
      if ((event as CustomEvent<string>).detail !== key) return;
      if (sessionStorage.getItem(key) === null && checkpoint.current !== null) {
        const previous = checkpoint.current;
        checkpoint.current = null;
        // Removing an older durable copy must leave newer unsaved input in the editor.
        setDraft((current) =>
          JSON.stringify(current) === previous ? undefined : current,
        );
        setError(undefined);
        setStorageError(undefined);
      }
    };
    window.addEventListener(protectionDraftEvent, onCheckpoint);
    return () => window.removeEventListener(protectionDraftEvent, onCheckpoint);
  }, [key]);

  function persist(next: ProtectionDraft | undefined) {
    if (next) setDraft(next);
    try {
      if (!key || checkpoint.current === undefined)
        throw new Error(
          "Browser storage must be available before sending branch protection changes.",
        );
      const raw = next ? JSON.stringify(next) : null;
      const previous = checkpoint.current;
      if (next && raw !== null) parseProtectionDraft(key, raw, next.account);
      checkpoint.current = raw;
      try {
        writeProtectionDraft(key, previous, raw);
      } catch (cause) {
        checkpoint.current = previous;
        throw cause;
      }
      if (!next) setDraft(undefined);
      setStorageError(undefined);
      return true;
    } catch (cause) {
      setStorageError(
        cause instanceof Error ? cause.message : "Could not save the proposal.",
      );
      return false;
    }
  }

  function start(proposal: ProtectionProposal) {
    if (!account || draft || storageError || saving || repo.archived) return;
    setError(undefined);
    persist({
      format: 1,
      account,
      repository: { id: repo.id, owner: repo.owner, name: repo.name },
      organization: repo.organization_id ?? null,
      baseline: state,
      proposal,
    });
  }

  function startEdit(index: number | null) {
    const original = index === null ? undefined : state.rules[index];
    if (!original) {
      setChooseIntegrations(false);
      start({ kind: "edit", index, fields: emptyFields });
      return;
    }
    const { required_checks, ...fields } = original;
    setChooseIntegrations(!!fields.required_integrations?.length);
    start({
      kind: "edit",
      index,
      fields: { ...fields, checks: required_checks.join("\n") },
    });
  }

  function editFields(patch: Partial<ProtectionFields>) {
    if (!draft || draft.proposal.kind !== "edit" || blocked) return;
    persist({
      ...draft,
      proposal: { ...draft.proposal, fields: { ...fields, ...patch } },
    });
    setError(undefined);
  }

  function cancel() {
    if (!busy.current && persist(undefined)) setError(undefined);
  }

  async function replaceRules(rules: ProtectionRule[]) {
    if (!draft || blocked || busy.current) return;
    const submitted = { expected_version: draft.baseline.version, rules };
    if (!persist({ ...draft, submitted })) {
      // The proposal remains editable when its write-ahead record could not be saved.
      setDraft(draft);
      return;
    }
    const submittedCheckpoint = checkpoint.current;
    const lifetime = capture();
    busy.current = true;
    setSaving(true);
    setError(undefined);
    try {
      const response = await lifetime.fetch(
        endpoint(repo, "settings/branch-protections"),
        {
          method: "PUT",
          headers: {
            Accept: "application/json",
            "Content-Type": "application/json",
            "X-CSRF-Token": csrf,
            "X-Crab-Repository-Id": repo.id,
          },
          body: JSON.stringify(submitted),
        },
      );
      const body: unknown = await lifetime.read(() => response.json());
      lifetime.check();
      if (!response.ok) {
        const failure = body as { error?: { code?: string; message?: string } };
        if (failure.error?.code === "settings_changed") onRepositoryChanged();
        if (
          failure.error?.code === "invalid_request" &&
          (response.status === 400 || response.status === 422) &&
          checkpoint.current === submittedCheckpoint
        ) {
          // The server rejected the input before applying the replacement.
          persist(draft);
        }
        throw new Error(
          failure.error?.message ?? `Request failed (${response.status})`,
        );
      }
      const result = body as ProtectionState;
      if (
        result.version !== submitted.expected_version + 1 ||
        !Array.isArray(result.rules)
      )
        throw new Error(
          "The reply did not confirm the expected branch protection version.",
        );
      setState(result);
      // The acknowledgement owns only the exact submitted local proposal.
      if (checkpoint.current === submittedCheckpoint) persist(undefined);
      onRepositoryChanged();
    } catch (failure) {
      if (isStaleRequest(failure) || !lifetime.current()) return;
      setError(
        failure instanceof Error
          ? failure.message
          : "Branch protection settings could not be updated.",
      );
    } finally {
      busy.current = false;
      if (lifetime.current()) setSaving(false);
    }
  }

  function saveRule() {
    if (!draft || draft.proposal.kind !== "edit") return;
    const { checks: _, ...selection } = fields;
    const rule: ProtectionRule = {
      branch: branch.trim(),
      required_approvals: selection.required_approvals,
      ...(codeOwners ? { required_code_owner_reviews: true } : {}),
      ...(requireLastPushApproval ? { require_last_push_approval: true } : {}),
      ...(requireResolution ? { require_conversation_resolution: true } : {}),
      ...(requireUpToDate ? { require_up_to_date: true } : {}),
      ...(requireQueue ? { require_merge_queue: true } : {}),
      ...(requireLinearHistory ? { require_linear_history: true } : {}),
      ...(allowDeletions ? { allow_deletions: true } : {}),
      required_checks: requiredChecks,
      ...(integrations.length ? { required_integrations: integrations } : {}),
    };
    const rules = [...draft.baseline.rules];
    if (draft.proposal.index === null) rules.push(rule);
    else rules[draft.proposal.index] = rule;
    void replaceRules(rules);
  }

  return (
    <section className="settings-content" aria-labelledby="branch-settings">
      <div className="settings-title">
        <div>
          <h2 id="branch-settings">Branches</h2>
          <p>Control how changes reach important branches.</p>
        </div>
        {!repo.archived && !draft && !storageError && !saving && (
          <Button size="sm" variant="default" onClick={() => startEdit(null)}>
            <PlusIcon data-icon="inline-start" />
            Add branch protection rule
          </Button>
        )}
      </div>
      <section
        className="settings-section protection-settings"
        aria-labelledby="protection-heading"
      >
        <header>
          <div>
            <h3 id="protection-heading">Branch protection rules</h3>
            <p>
              Pull requests must satisfy the configured requirements before
              merging into a protected branch.
            </p>
          </div>
        </header>
        {storageError && (
          <div role="alert">
            <p>{storageError}</p>
            {draft && (
              <a
                download="crab-branch-protection.json"
                href={`data:application/json;charset=utf-8,${encodeURIComponent(JSON.stringify(draft))}`}
              >
                Export current proposal
              </a>
            )}
          </div>
        )}
        {draft && (draft.submitted || needsReview) && (
          <div className="notice" role="status">
            <strong>
              {draft.submitted
                ? "Branch protection outcome unknown"
                : targetChanged
                  ? "Branch protection target changed"
                  : "Branch protection rules changed"}
            </strong>
            <p>
              Original version {draft.baseline.version} · current version{" "}
              {state.version}.
              {draft.submitted &&
                " Current rules cannot confirm which request saved them."}{" "}
              Export the original proposal or discard it explicitly before
              editing current rules.
            </p>
            {error && <p>{error}</p>}
            <Button
              variant="outline"
              size="sm"
              disabled={saving}
              onClick={onRepositoryChanged}
            >
              Refresh current rules
            </Button>
          </div>
        )}
        {state.rules.length === 0 ? (
          <div className="settings-empty">
            <ShieldLockIcon size={24} />
            <strong>No branch protection rules</strong>
            <p>Add a rule to require pull requests for an exact branch.</p>
          </div>
        ) : (
          <ul className="protection-list">
            {state.rules.map((rule, index) => (
              <li key={rule.branch}>
                <ShieldLockIcon />
                <div className="protection-summary">
                  <strong>
                    <code>{rule.branch}</code>
                  </strong>
                  {(rule.required_approvals > 0 ||
                    rule.required_code_owner_reviews ||
                    !rule.require_last_push_approval) && (
                    <p>
                      {rule.required_approvals === 0
                        ? rule.required_code_owner_reviews
                          ? "Code owner approval required"
                          : "No approving reviews required"
                        : `${rule.required_approvals} approving review${rule.required_approvals === 1 ? "" : "s"} required`}
                      {rule.required_approvals > 0 &&
                      rule.required_code_owner_reviews
                        ? " · Code owner approval required"
                        : ""}
                    </p>
                  )}
                  {rule.require_last_push_approval && (
                    <p>Approval of the most recent push required</p>
                  )}
                  {rule.require_conversation_resolution && (
                    <p>Conversation resolution required</p>
                  )}
                  {rule.require_merge_queue && <p>Merge queue required</p>}
                  {rule.allow_deletions && <p>Deletions allowed</p>}
                  {rule.require_linear_history && (
                    <p>Linear history required</p>
                  )}
                  {rule.require_up_to_date && !rule.require_merge_queue && (
                    <p>Up-to-date head branch required</p>
                  )}
                  {(rule.required_checks.length > 0 ||
                    !!rule.required_integrations?.length) && (
                    <div className="protection-checks">
                      {rule.required_checks.map((check) => (
                        <Badge variant="outline" key={check}>
                          {check}
                        </Badge>
                      ))}
                      {rule.required_integrations?.map((id) => (
                        <Badge variant="outline" key={id}>
                          GitHub Actions ·{" "}
                          {connections.data?.items.find(
                            (item) => item.id === id,
                          )?.name ?? "Workflow"}
                        </Badge>
                      ))}
                    </div>
                  )}
                </div>
                {!repo.archived && (
                  <div className="protection-actions">
                    <Button
                      variant="outline"
                      size="sm"
                      aria-label={`Edit ${rule.branch}`}
                      disabled={!!draft || !!storageError || saving}
                      onClick={() => startEdit(index)}
                    >
                      <PencilIcon data-icon="inline-start" />
                      Edit
                    </Button>
                    <Button
                      size="sm"
                      variant="destructive"
                      aria-label={`Delete ${rule.branch}`}
                      disabled={!!draft || !!storageError || saving}
                      onClick={() => start({ kind: "remove", index })}
                    >
                      <TrashIcon data-icon="inline-start" />
                      Delete
                    </Button>
                  </div>
                )}
                {deleting === rule.branch && (
                  <div
                    className="protection-delete-confirm"
                    role="region"
                    aria-label={`Delete ${rule.branch} protection`}
                  >
                    <AlertIcon />
                    <div>
                      <strong>Remove protection from {rule.branch}?</strong>
                      <p>
                        Direct updates will be allowed after this rule is
                        removed.
                      </p>
                      {error && !draft?.submitted && !needsReview && (
                        <p className="error" role="alert">
                          {error}
                        </p>
                      )}
                      <div>
                        <Button
                          variant="outline"
                          size="sm"
                          disabled={saving || !!draft?.submitted}
                          onClick={cancel}
                        >
                          Cancel
                        </Button>
                        <Button
                          size="sm"
                          variant="destructive"
                          disabled={blocked}
                          onClick={() => {
                            if (!draft || draft.proposal.kind !== "remove")
                              return;
                            const { index } = draft.proposal;
                            void replaceRules(
                              draft.baseline.rules.filter(
                                (_, candidate) => candidate !== index,
                              ),
                            );
                          }}
                        >
                          {saving ? "Removing…" : "Remove rule"}
                        </Button>
                      </div>
                    </div>
                  </div>
                )}
              </li>
            ))}
          </ul>
        )}
        {editing !== undefined && (
          <div className="protection-form">
            <h3>
              {editing === null
                ? "Add branch protection rule"
                : `Edit ${draft?.baseline.rules[editing]?.branch}`}
            </h3>
            <label htmlFor="protection-branch">Branch name</label>
            <Input
              id="protection-branch"
              value={branch}
              maxLength={255}
              autoFocus
              disabled={blocked}
              onChange={(event) => editFields({ branch: event.target.value })}
            />
            <p className="settings-help-inline">
              Use an exact branch name without the <code>refs/heads/</code>
              prefix.
            </p>
            <label htmlFor="protection-approvals">
              Required approving reviews
            </label>
            <FieldSelect
              id="protection-approvals"
              value={approvals}
              disabled={blocked}
              onValueChange={(nextValue) =>
                editFields({ required_approvals: Number(nextValue) })
              }
              options={[
                ...Array.from({ length: 21 }, (_, value) => ({
                  value: String(value),
                  label: value,
                })),
              ]}
            />
            <label className="flex items-center gap-2">
              <Checkbox
                checked={codeOwners}
                disabled={blocked}
                onCheckedChange={(checked) =>
                  editFields({ required_code_owner_reviews: checked === true })
                }
              />
              Require review from code owners
            </label>
            <p className="settings-help-inline">
              Require an approval for matching paths from an eligible owner in
              the base branch&apos;s CODEOWNERS file.
            </p>
            <label className="flex items-center gap-2">
              <Checkbox
                checked={requireLastPushApproval}
                disabled={blocked}
                onCheckedChange={(checked) =>
                  editFields({ require_last_push_approval: checked === true })
                }
              />
              Require approval of the most recent reviewable push
            </label>
            <p className="settings-help-inline">
              A repository writer other than the person who pushed must approve.
            </p>
            <label className="flex items-center gap-2">
              <Checkbox
                checked={requireResolution}
                disabled={blocked}
                onCheckedChange={(checked) =>
                  editFields({
                    require_conversation_resolution: checked === true,
                  })
                }
              />
              Require conversation resolution
            </label>
            <p className="settings-help-inline">
              Resolve every published review thread before merging.
            </p>
            <label className="flex items-center gap-2">
              <Checkbox
                checked={requireQueue}
                disabled={blocked || (!hasRequiredChecks && !requireQueue)}
                onCheckedChange={(checked) =>
                  editFields({ require_merge_queue: checked === true })
                }
              />
              Require merge queue
            </label>
            <p className="settings-help-inline">
              Require every pull request to pass checks in the queue. Configure
              at least one required check and a compatible queue merge method.
            </p>
            <label className="flex items-center gap-2">
              <Checkbox
                checked={requireLinearHistory}
                disabled={blocked}
                onCheckedChange={(checked) =>
                  editFields({ require_linear_history: checked === true })
                }
              />
              Require linear history
            </label>
            <label className="flex items-center gap-2">
              <Checkbox
                checked={allowDeletions}
                disabled={blocked}
                onCheckedChange={(checked) =>
                  editFields({ allow_deletions: checked === true })
                }
              />
              Allow deletions
            </label>
            <p className="settings-help-inline">
              Writers can delete the branch when the default branch and ruleset
              settings permit it.
            </p>
            <label htmlFor="protection-checks">Required status checks</label>
            <Textarea
              id="protection-checks"
              value={checks}
              rows={4}
              placeholder={"ci/test\nsecurity"}
              disabled={blocked}
              onChange={(event) => editFields({ checks: event.target.value })}
            />
            <p className="settings-help-inline">
              Enter one exact, case-insensitive check name per line.
            </p>
            <label className="flex items-center gap-2">
              <Checkbox
                checked={requireUpToDate}
                disabled={blocked || (!hasRequiredChecks && !requireUpToDate)}
                onCheckedChange={(checked) =>
                  editFields({ require_up_to_date: checked === true })
                }
              />
              Require branches to be up to date before merging
            </label>
            {!hasRequiredChecks && (
              <p className="settings-help-inline">
                Add a required check or workflow to use this setting.
              </p>
            )}
            {chooseIntegrations ? (
              <fieldset className="grid gap-2 rounded-md border p-3">
                <legend className="text-sm font-semibold">
                  Required GitHub Actions workflows
                </legend>
                <Result state={connections} timingLabel="Available workflows">
                  {({ items, available }) => (
                    <>
                      {!available && (
                        <p className="settings-help-inline">
                          GitHub Actions is unavailable on this server.
                        </p>
                      )}
                      {items.map((item) => (
                        <label
                          key={item.id}
                          className="flex items-center gap-2 text-sm"
                        >
                          <Checkbox
                            checked={integrations.includes(item.id)}
                            disabled={
                              blocked ||
                              (!available && !integrations.includes(item.id))
                            }
                            onCheckedChange={(checked) =>
                              editFields({
                                required_integrations:
                                  checked === true
                                    ? [...integrations, item.id]
                                    : integrations.filter(
                                        (id) => id !== item.id,
                                      ),
                              })
                            }
                          />
                          {item.name} · workflow {item.workflow}
                        </label>
                      ))}
                      {integrations
                        .filter((id) => !items.some((item) => item.id === id))
                        .map((id) => (
                          <label
                            key={id}
                            className="flex items-center gap-2 text-sm"
                          >
                            <Checkbox
                              checked
                              disabled={blocked}
                              onCheckedChange={() =>
                                editFields({
                                  required_integrations: integrations.filter(
                                    (item) => item !== id,
                                  ),
                                })
                              }
                            />
                            Disconnected workflow{" "}
                            <code className="break-all">{id}</code>
                          </label>
                        ))}
                      {items.length === 0 && available && (
                        <p className="text-sm">
                          <Link
                            className="underline"
                            href={repoHref(repo, {
                              view: "settings",
                              section: "integrations",
                            })}
                          >
                            Connect a GitHub Actions workflow
                          </Link>
                        </p>
                      )}
                    </>
                  )}
                </Result>
              </fieldset>
            ) : (
              <Button
                className="w-fit"
                variant="outline"
                size="sm"
                onClick={() => setChooseIntegrations(true)}
              >
                Require a GitHub Actions workflow
              </Button>
            )}
            {error && !draft?.submitted && !needsReview && (
              <p className="error" role="alert">
                {error}
              </p>
            )}
            <div>
              <Button
                variant="outline"
                size="sm"
                disabled={saving || !!draft?.submitted}
                onClick={cancel}
              >
                Cancel
              </Button>
              <Button
                size="sm"
                variant="default"
                disabled={
                  blocked ||
                  branch.trim().length === 0 ||
                  ((requireUpToDate || requireQueue) && !hasRequiredChecks)
                }
                onClick={saveRule}
              >
                {saving ? "Saving…" : "Save changes"}
              </Button>
            </div>
          </div>
        )}
      </section>
    </section>
  );
}
