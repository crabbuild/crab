import {
  RequestIdentity,
  useRequestLifetime,
  isStaleRequest,
} from "@/lib/request-lifetime";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Input } from "@/components/ui/input";
import { Separator } from "@/components/ui/separator";
import type {
  AccessUpdate,
  MembershipState,
  RepositoryMember,
  RepositoryGroup,
  Session,
} from "@/lib/contracts";
import { endpoint, navigate, useRequest, type Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
import {
  AlertIcon,
  GearIcon,
  IssueOpenedIcon,
  EyeIcon,
  PencilIcon,
  PersonIcon,
  PlusIcon,
  ShieldLockIcon,
  SyncIcon,
  TrashIcon,
} from "@primer/octicons-react";
import { ChevronDownIcon } from "lucide-react";
import { useContext, useEffect, useRef, useState, type FormEvent } from "react";

import { GroupAccess } from "./groups";
import { proposalHref, useSettingsCheckpoint } from "./checkpoint";
import { memberDraftKey, parseMemberDraft } from "./member-draft";
import {
  isRepositoryRole,
  repositoryRoleLabels,
  repositoryRoles,
} from "@/lib/repository-roles";

type DraftMember = RepositoryMember & { id: number };

type MembershipFailure = { error?: { code?: string; message?: string } };

function failureMessage(body: unknown, fallback: string) {
  const message = (body as MembershipFailure).error?.message;
  return typeof message === "string" ? message : fallback;
}

const memberAccess = {
  read: {
    description: "Can view and clone the repository.",
    Icon: EyeIcon,
  },
  triage: {
    description: "Can manage issues and pull requests without pushing code.",
    Icon: IssueOpenedIcon,
  },
  moderate: {
    description: "Can edit issues, issue comments, labels, and milestones.",
    Icon: IssueOpenedIcon,
  },
  write: {
    description: "Can push changes and collaborate on the repository.",
    Icon: PencilIcon,
  },
  maintain: {
    description: "Can push, edit the description, and configure PR merges.",
    Icon: GearIcon,
  },
  admin: {
    description: "Can manage repository settings and members.",
    Icon: ShieldLockIcon,
  },
};

function memberAccessDetails(access: RepositoryMember["access"]) {
  return { ...memberAccess[access], label: repositoryRoleLabels[access] };
}

function MemberAccess({ access }: { access: RepositoryMember["access"] }) {
  const details = memberAccessDetails(access);
  const { Icon } = details;
  return (
    <span
      className="member-role"
      data-access={access}
      title={details.description}
    >
      <Icon size={16} aria-hidden="true" />
      <span>{details.label}</span>
    </span>
  );
}

export function MemberSettings({
  repo,
  csrf,
  identity,
}: {
  repo: Repository;
  csrf: string;
  identity: Session["user"];
}) {
  const account = useContext(RequestIdentity);
  const key = account ? memberDraftKey(account, repo.id) : null;
  const { checkpoint, record, setRecord, storageError, persist } =
    useSettingsCheckpoint(account, key, parseMemberDraft);
  const [accepted, setAccepted] = useState<MembershipState>();
  const [error, setError] = useState<string>();
  const [success, setSuccess] = useState<string>();
  const membershipRead = useRequest<MembershipState>(
    endpoint(repo, "members"),
    repo.id,
  );
  const current = membershipRead.data;
  const state =
    current &&
    (accepted && accepted.revision > current.revision ? accepted : current);
  const members = record?.update.members ?? state?.members ?? [];
  const draft = members.map((member, id) => ({ ...member, id }));
  const groups = record?.update.groups ?? state?.groups ?? [];
  const baseline = record?.repository;
  const targetChanged =
    baseline &&
    (baseline.owner !== repo.owner ||
      baseline.name !== repo.name ||
      baseline.organization_id !== repo.organization_id);
  const stale =
    record && state && record.update.expected_revision !== state.revision;
  const [saving, setSaving] = useState(false);
  const [editing, setEditing] = useState<number>();
  const [form, setForm] = useState<RepositoryMember>();
  const [removing, setRemoving] = useState<number>();
  const [redirecting, setRedirecting] = useState(false);
  const busy = useRef(false);
  const subjectInput = useRef<HTMLInputElement>(null);
  const locked =
    saving ||
    redirecting ||
    !state?.can_admin ||
    !!targetChanged ||
    !!stale ||
    !!record?.submitted ||
    checkpoint.current === undefined;

  function newMember() {
    return { subject: "", name: "", access: "read" } as const;
  }

  function startNewMember() {
    setEditing(undefined);
    setForm(newMember());
    setRemoving(undefined);
    setError(undefined);
    setSuccess(undefined);
  }

  function closeForm() {
    setEditing(undefined);
    setForm(undefined);
  }

  function stage(
    nextMembers: RepositoryMember[],
    nextGroups: RepositoryGroup[],
  ) {
    if (!account || !state || locked) return;
    persist({
      format: 1,
      account,
      repository: record?.repository ?? {
        id: repo.id,
        owner: repo.owner,
        name: repo.name,
        organization_id: repo.organization_id,
      },
      update: {
        expected_revision: record?.update.expected_revision ?? state.revision,
        members: nextMembers,
        groups: nextGroups,
      },
      submitted: false,
    });
    setError(undefined);
    setSuccess(undefined);
  }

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
  function load() {
    membershipRead.retry();
    setAccepted(undefined);
    setError(undefined);
    setSuccess(undefined);
    closeForm();
    setRemoving(undefined);
  }

  useEffect(() => {
    if (!redirecting) return;
    const lifetime = capture();
    const timer = window.setTimeout(() => {
      if (lifetime.current()) navigate(repoHref(repo));
    }, 750);
    return () => window.clearTimeout(timer);
  }, [redirecting, repo, capture]);

  async function save() {
    if (!record || locked || busy.current) return;
    if (!persist({ ...record, submitted: true })) {
      setRecord(record);
      return;
    }
    const submitted = checkpoint.current;
    const lifetime = capture();
    busy.current = true;
    setError(undefined);
    setSuccess(undefined);
    setSaving(true);
    try {
      const update: AccessUpdate = record.update;
      const response = await lifetime.fetch(endpoint(repo, "members"), {
        method: "PUT",
        headers: {
          Accept: "application/json",
          "Content-Type": "application/json",
          "X-CSRF-Token": csrf,
          "X-Crab-Repository-Id": repo.id,
        },
        body: JSON.stringify(update),
      });
      const body: unknown = await lifetime.read(() => response.json());
      lifetime.check();
      if (!response.ok) {
        const failure = body as MembershipFailure;
        const code = failure.error?.code;
        // These validation replies precede the catalog write. Other failures
        // can occur after commit while resolving the caller's new access.
        if (
          response.status === 422 &&
          checkpoint.current === submitted &&
          (code === "administrator_required" ||
            code === "invalid_membership" ||
            code === "oidc_required")
        )
          persist(record);
        setError(
          code === "membership_changed"
            ? "Another administrator changed membership. Reload to compare the current grants."
            : failureMessage(body, "Membership could not be confirmed"),
        );
        return;
      }
      const membership = body as MembershipState;
      if (
        !(
          membership.revision === update.expected_revision ||
          membership.revision === update.expected_revision + 1
        ) ||
        membership.members.length !== update.members.length ||
        !membership.members.every(({ subject, name, access }, index) => {
          const member = update.members[index];
          return (
            member.subject === subject &&
            member.name === name &&
            member.access === access
          );
        }) ||
        membership.groups.length !== update.groups.length ||
        !membership.groups.every(({ group, access }, index) => {
          const grant = update.groups[index];
          return grant.group === group && grant.access === access;
        })
      )
        throw new Error(
          "The reply did not confirm the original membership proposal.",
        );
      setAccepted(membership);
      if (checkpoint.current === submitted) persist(undefined);
      closeForm();
      setRemoving(undefined);
      setSuccess("Access updated.");
      if (identity && !membership.can_admin) setRedirecting(true);
    } catch (failure) {
      if (isStaleRequest(failure) || !lifetime.current()) return;
      setError(
        failure instanceof Error
          ? failure.message
          : "Membership could not be updated",
      );
    } finally {
      busy.current = false;
      if (lifetime.current()) setSaving(false);
    }
  }

  function saveMember(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!form) return;
    const member = {
      subject: form.subject.trim(),
      name: form.name.trim(),
      access: form.access,
    };
    if (!member.subject || !member.name) return;
    stage(
      editing === undefined
        ? [...members, member]
        : members.map((candidate, index) =>
            index === editing ? member : candidate,
          ),
      groups,
    );
    setEditing(undefined);
    setForm(undefined);
    setError(undefined);
  }

  function startEdit(member: DraftMember) {
    setEditing(member.id);
    setForm({
      subject: member.subject,
      name: member.name,
      access: member.access,
    });
    setRemoving(undefined);
  }

  const missingRequiredField = draft.some(
    (member) => !member.subject.trim() || !member.name.trim(),
  );
  if (membershipRead.loading)
    return (
      <section className="settings-content">
        <p role="status">Loading members…</p>
      </section>
    );
  if (!state)
    return (
      <section className="settings-content">
        <p role="alert">
          {membershipRead.error ?? "Membership could not be loaded"}
        </p>
        <Button variant="outline" onClick={() => void load()}>
          Retry
        </Button>
      </section>
    );
  return (
    <section className="settings-content" aria-labelledby="member-settings">
      <div className="settings-title members-settings-title">
        <div>
          <h2 id="member-settings">Members</h2>
          <p>Manage who can access this repository and what they can do.</p>
        </div>
        <Button
          size="sm"
          variant="default"
          disabled={locked}
          onClick={startNewMember}
        >
          <PlusIcon data-icon="inline-start" />
          Add member
        </Button>
      </div>
      {record && (record.submitted || stale || targetChanged) && (
        <div className="notice">
          <p>
            Original revision {record.update.expected_revision} · current
            revision {state.revision}.
            {targetChanged && " Repository ownership changed."}
          </p>
          {record.submitted && (
            <p>The saved proposal may have changed access.</p>
          )}
          <details>
            <summary>Current membership</summary>
            <ul>
              {state.members.map(({ subject, name, access }) => (
                <li key={subject}>
                  {name} ({subject}) · {repositoryRoleLabels[access]}
                </li>
              ))}
              {state.groups.map(({ group, access }) => (
                <li key={`group:${group}`}>
                  {group} · {repositoryRoleLabels[access]}
                </li>
              ))}
            </ul>
          </details>
          <Button variant="outline" onClick={() => void load()}>
            <SyncIcon data-icon="inline-start" />
            Reload members
          </Button>
          <Button variant="outline" asChild>
            <a download="crab-membership.json" href={proposalHref(record)}>
              Export proposal
            </a>
          </Button>
        </div>
      )}
      {storageError && (
        <div className="notice error" role="alert">
          <p>{storageError}</p>
          {record && (
            <a download="crab-membership.json" href={proposalHref(record)}>
              Export current proposal
            </a>
          )}
        </div>
      )}
      {error && <p role="alert">{error}</p>}
      {success && <p role="status">{success}</p>}
      <div className="member-settings">
        {draft.length === 0 ? (
          <div className="member-list-shell member-empty">
            <PersonIcon size={24} aria-hidden="true" />
            <strong>No members yet</strong>
            <p>Add someone to grant access to this repository.</p>
          </div>
        ) : (
          <div className="member-list-shell">
            <div className="member-list-header" aria-hidden="true">
              <span>Member</span>
              <span>Access</span>
              <span>Actions</span>
            </div>
            <ul className="member-list" aria-label="Repository members">
              {draft.map((member) => {
                const label = member.name || member.subject;
                return (
                  <li className="member-row" key={member.id}>
                    <div className="member-identity">
                      <span className="member-avatar" aria-hidden="true">
                        <PersonIcon size={16} />
                      </span>
                      <div className="member-subject">
                        <strong>{label}</strong>
                        <span title="Identity provider subject">
                          {member.subject}
                        </span>
                      </div>
                    </div>
                    <MemberAccess access={member.access} />
                    <div className="member-actions">
                      <Button
                        size="icon-sm"
                        variant="ghost"
                        aria-label={`Edit ${label}`}
                        title={`Edit ${label}`}
                        disabled={locked}
                        onClick={() => startEdit(member)}
                      >
                        <PencilIcon data-icon="inline-start" />
                      </Button>
                      <Button
                        size="icon-sm"
                        variant="destructive"
                        aria-label={`Remove ${label}`}
                        title={`Remove ${label}`}
                        disabled={locked}
                        onClick={() => {
                          setRemoving(member.id);
                          setEditing(undefined);
                          setForm(undefined);
                        }}
                      >
                        <TrashIcon data-icon="inline-start" />
                      </Button>
                    </div>
                  </li>
                );
              })}
            </ul>
          </div>
        )}
      </div>
      {form && !locked && (
        <Dialog
          open
          onOpenChange={(open) => {
            if (!open) closeForm();
          }}
        >
          <DialogContent
            className="sm:max-w-xl max-h-[calc(100dvh-2rem)] overflow-y-auto"
            onOpenAutoFocus={(event) => {
              event.preventDefault();
              subjectInput.current?.focus();
            }}
          >
            <DialogHeader>
              <DialogTitle>
                {editing === undefined ? "Add member" : "Edit member"}
              </DialogTitle>
              <DialogDescription>
                Grant repository access to someone who can sign in with your
                identity provider.
              </DialogDescription>
            </DialogHeader>
            <form className="member-form" onSubmit={saveMember}>
              <div className="member-form-fields">
                <label className="member-field">
                  <span>Subject</span>
                  <Input
                    ref={subjectInput}
                    value={form.subject}
                    required
                    placeholder="e.g. provider|user-id"
                    autoComplete="off"
                    aria-describedby="member-subject-help"
                    onChange={(event) =>
                      setForm({ ...form, subject: event.target.value })
                    }
                  />
                  <span id="member-subject-help" className="member-field-help">
                    The stable identity-provider subject for this person.
                  </span>
                </label>
                <label className="member-field">
                  <span>Display name</span>
                  <Input
                    value={form.name}
                    required
                    placeholder="e.g. Ada Lovelace"
                    autoComplete="name"
                    aria-describedby="member-name-help"
                    onChange={(event) =>
                      setForm({ ...form, name: event.target.value })
                    }
                  />
                  <span id="member-name-help" className="member-field-help">
                    The name shown in this repository&apos;s member list.
                  </span>
                </label>
                <div className="member-field">
                  <span>Access</span>
                  <div className="member-access-control">
                    <DropdownMenu>
                      <DropdownMenuTrigger asChild>
                        <Button
                          variant="outline"
                          className="member-access-trigger"
                          aria-label="Access"
                          aria-describedby="member-access-help"
                        >
                          {memberAccessDetails(form.access).label}
                          <ChevronDownIcon data-icon="inline-end" />
                        </Button>
                      </DropdownMenuTrigger>
                      <DropdownMenuContent className="w-72">
                        <DropdownMenuRadioGroup
                          value={form.access}
                          aria-label="Access level"
                          onValueChange={(access) => {
                            if (isRepositoryRole(access))
                              setForm({ ...form, access });
                          }}
                        >
                          {repositoryRoles.map((access) => {
                            const details = memberAccessDetails(access);
                            const { Icon } = details;
                            return (
                              <DropdownMenuRadioItem
                                key={access}
                                value={access}
                              >
                                <Icon aria-hidden="true" />
                                <div>
                                  <div>{details.label}</div>
                                  <p className="text-xs text-muted-foreground">
                                    {details.description}
                                  </p>
                                </div>
                              </DropdownMenuRadioItem>
                            );
                          })}
                        </DropdownMenuRadioGroup>
                      </DropdownMenuContent>
                    </DropdownMenu>

                    <span id="member-access-help" className="member-field-help">
                      <MemberAccess access={form.access} />
                    </span>
                  </div>
                </div>
              </div>
              <div className="member-form-actions">
                <Button variant="outline" type="button" onClick={closeForm}>
                  Cancel
                </Button>
                <Button variant="default" type="submit">
                  {editing === undefined ? "Add member" : "Save member"}
                </Button>
              </div>
            </form>
          </DialogContent>
        </Dialog>
      )}
      {removing !== undefined && !locked && (
        <div
          className="member-remove-confirm"
          role="region"
          aria-label="Remove member"
        >
          <AlertIcon size={20} aria-hidden="true" />
          <div>
            <strong>Remove this member?</strong>
            <p>The change will take effect when you save membership.</p>
            <div className="member-actions">
              <Button
                variant="outline"
                size="sm"
                onClick={() => setRemoving(undefined)}
              >
                Cancel
              </Button>
              <Button
                size="sm"
                variant="destructive"
                onClick={() => {
                  stage(
                    members.filter((_, index) => index !== removing),
                    groups,
                  );
                  setRemoving(undefined);
                  setError(undefined);
                }}
              >
                Remove member
              </Button>
            </div>
          </div>
        </div>
      )}
      {missingRequiredField && (
        <p className="settings-help" role="status">
          Every member needs a subject and display name before saving.
        </p>
      )}
      {state?.groups_supported && (
        <>
          <Separator className="my-6" />
          <GroupAccess
            value={groups}
            onChange={(next) => stage(members, next)}
            disabled={locked}
          />
        </>
      )}
      <Separator className="my-6" />
      <div className="member-save-bar">
        <span className="member-save-hint">
          Changes apply to the repository when you save.
        </span>
        <Button
          variant="default"
          disabled={locked || !record || missingRequiredField}
          onClick={() => void save()}
        >
          {saving ? "Saving…" : "Save access"}
        </Button>
        {record && (
          <Button
            variant="outline"
            disabled={saving}
            onClick={() => {
              if (persist(undefined)) {
                closeForm();
                setRemoving(undefined);
                setError(undefined);
                setSuccess(undefined);
              }
            }}
          >
            Discard membership proposal
          </Button>
        )}
      </div>
    </section>
  );
}
