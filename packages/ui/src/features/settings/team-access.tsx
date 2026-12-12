import {
  RequestIdentity,
  useRequestLifetime,
  isStaleRequest,
} from "@/lib/request-lifetime";
import { Disclosure } from "@/components/ui/collapsible";
import { FieldSelect } from "@/components/ui/field-select";
import { useContext, useEffect, useRef, useState } from "react";
import { UsersIcon } from "lucide-react";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import type {
  TeamAccessState,
  TeamAccessUpdate,
  TeamGrant,
} from "@/lib/contracts";
import {
  isRepositoryRole,
  repositoryRoleLabels,
  repositoryRoles,
} from "@/lib/repository-roles";
import { teamHref } from "../organizations/teams/model";
import { TeamPicker } from "./team-picker";
import { proposalHref, useSettingsCheckpoint } from "./checkpoint";
import { parseTeamAccessDraft, teamAccessDraftKey } from "./team-access-draft";

function sameGrants(left: TeamGrant[], right: TeamGrant[]) {
  return (
    left.length === right.length &&
    left.every((grant) =>
      right.some(
        (item) => item.team === grant.team && item.access === grant.access,
      ),
    )
  );
}

export function RepositoryTeamSettings({
  repo,
  organization,
  csrf,
}: {
  repo: Repository;
  organization: string;
  csrf: string;
}) {
  const url = endpoint(repo, "team-access");
  const state = useRequest<TeamAccessState>(url, repo.id);
  return (
    <section className="settings-content" aria-labelledby="team-access-title">
      <div className="settings-title">
        <div>
          <h2 id="team-access-title">Team access</h2>
          <p>
            Give teams in the owning organization access to this repository.
          </p>
        </div>
      </div>
      <Result state={state} timingLabel="Repository team access">
        {(data) =>
          data.organization.id === organization ? (
            <GrantEditor
              key={repo.id}
              initial={data}
              url={url}
              repo={repo}
              csrf={csrf}
              reload={state.retry}
            />
          ) : (
            <p role="alert">Repository ownership changed. Reload the page.</p>
          )
        }
      </Result>
    </section>
  );
}

function GrantEditor({
  initial,
  url,
  repo,
  csrf,
  reload,
}: {
  initial: TeamAccessState;
  url: string;
  repo: Repository;
  csrf: string;
  reload: () => void;
}) {
  const account = useContext(RequestIdentity);
  const key = account ? teamAccessDraftKey(account, repo.id) : null;
  const { checkpoint, record, setRecord, storageError, persist } =
    useSettingsCheckpoint(account, key, parseTeamAccessDraft);
  const [accepted, setAccepted] = useState<TeamAccessState>();
  const state =
    accepted?.organization.id === initial.organization.id &&
    accepted.revision > initial.revision
      ? accepted
      : initial;
  const organization = state.organization.id;
  const original = state.organization.teams;
  const draft = record?.grants ?? original;
  const names = { ...record?.names, ...state.team_names };
  const [saving, setSaving] = useState(false);
  const busy = useRef(false);
  const [saved, setSaved] = useState(false);
  const [error, setError] = useState<string>();
  const capture = useRequestLifetime({
    scope: JSON.stringify([repo.id, repo.owner, repo.name, organization]),
    route: true,
    reset: () => {
      setSaving(false);
      setSaved(false);
      setError(undefined);
    },
  });
  const selected = new Set(draft.map((grant) => grant.team));
  const changed = !sameGrants(draft, original);
  const unavailable = draft.some((grant) => !names[grant.team]);
  const targetChanged =
    record &&
    (record.organization !== organization ||
      record.repository.owner !== repo.owner ||
      record.repository.name !== repo.name);
  const stale = record && record.revision !== state.revision;
  const locked =
    saving ||
    repo.archived ||
    !!record?.submitted ||
    !!stale ||
    !!targetChanged ||
    checkpoint.current === undefined;

  useEffect(() => {
    if (!record) setError(undefined);
  }, [record]);

  function edit(next: TeamGrant[], labels = names) {
    if (!account || locked) return;
    const baseline = record ?? {
      format: 1 as const,
      account,
      repository: { id: repo.id, owner: repo.owner, name: repo.name },
      organization,
      revision: state.revision,
      submitted: false,
    };
    persist({
      ...baseline,
      grants: next,
      names: Object.fromEntries(
        next.flatMap(({ team }) =>
          labels[team] ? [[team, labels[team]]] : [],
        ),
      ),
    });
    setSaved(false);
    setError(undefined);
  }

  async function save() {
    if (!record || locked || busy.current || !changed || unavailable) return;
    if (!persist({ ...record, submitted: true })) {
      setRecord(record);
      return;
    }
    const submitted = checkpoint.current;
    const lifetime = capture();
    busy.current = true;
    setSaving(true);
    setSaved(false);
    setError(undefined);
    try {
      const update: TeamAccessUpdate = {
        expected_revision: record.revision,
        teams: record.grants,
      };
      const response = await lifetime.fetch(url, {
        method: "PUT",
        headers: {
          Accept: "application/json",
          "Content-Type": "application/json",
          "X-CSRF-Token": csrf,
          "X-Crab-Repository-Id": repo.id,
        },
        body: JSON.stringify(update),
      });
      lifetime.check();
      if (
        response.status === 409 ||
        response.status === 404 ||
        response.status === 403
      ) {
        setError(
          response.status === 409
            ? "Repository access changed while you were editing. Reload to compare the current grants."
            : "Your access to these settings changed. Reload to check your permissions.",
        );
        return;
      }
      const body = await lifetime.read(() => response.json());
      lifetime.check();
      if (!response.ok) {
        setError(body?.error?.message ?? "Team access could not be saved.");
        return;
      }
      const current: TeamAccessState = body;
      if (
        current.organization.id !== record.organization ||
        !sameGrants(current.organization.teams, update.teams)
      )
        throw new Error(
          "The reply did not confirm the original team access proposal.",
        );
      setAccepted(current);
      if (checkpoint.current === submitted) persist(undefined);
      setSaved(true);
    } catch (failure) {
      if (isStaleRequest(failure) || !lifetime.current()) return;
      setError(
        "Couldn’t confirm that team access was saved. Reload to compare the current grants.",
      );
    } finally {
      busy.current = false;
      if (lifetime.current()) setSaving(false);
    }
  }

  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <p className="max-w-prose text-muted-foreground">
          Members get their highest role across team, individual, and SSO group
          grants.
        </p>
        <TeamPicker
          organization={organization}
          selected={selected}
          disabled={locked || draft.length >= 100}
          onSelect={(team) => {
            edit([...draft, { team: team.id, access: "read" }], {
              ...names,
              [team.id]: team.name,
            });
          }}
        />
      </div>
      {draft.length ? (
        <ul
          aria-label="Repository team grants"
          className="m-0 list-none divide-y rounded-lg border p-0"
        >
          {draft.map((grant) => {
            const name = names[grant.team];
            const label = name ?? `Unavailable team ${grant.team}`;
            return (
              <li
                key={grant.team}
                className="grid grid-cols-[minmax(0,1fr)_auto] items-center gap-2 p-3 sm:grid-cols-[minmax(0,1fr)_auto_auto] sm:gap-4"
              >
                <div className="col-span-2 flex min-w-0 items-center gap-2 wrap-anywhere sm:col-span-1">
                  <UsersIcon
                    aria-hidden="true"
                    className="size-4 shrink-0 text-muted-foreground"
                  />
                  {name ? (
                    <Link
                      href={teamHref(organization, grant.team)}
                      className="min-w-0 font-medium"
                    >
                      {name}
                    </Link>
                  ) : (
                    <span className="min-w-0 text-muted-foreground">
                      {label}
                    </span>
                  )}
                </div>
                <FieldSelect
                  aria-label={`Role for ${label}`}
                  className="w-28"
                  disabled={locked || !name}
                  value={grant.access}
                  onValueChange={(nextValue) => {
                    const role = nextValue;
                    if (isRepositoryRole(role))
                      edit(
                        draft.map((item) =>
                          item.team === grant.team
                            ? { ...item, access: role }
                            : item,
                        ),
                      );
                  }}
                  options={[
                    ...repositoryRoles.map((value) => ({
                      value: value,
                      label: repositoryRoleLabels[value],
                    })),
                  ]}
                />
                <Button
                  variant="outline"
                  className="justify-self-end"
                  aria-label={`Remove ${label}`}
                  disabled={locked}
                  onClick={() =>
                    edit(draft.filter((item) => item.team !== grant.team))
                  }
                >
                  Remove
                </Button>
              </li>
            );
          })}
        </ul>
      ) : (
        <p className="rounded-lg border p-4 text-muted-foreground">
          No teams have access through a team grant.
        </p>
      )}
      {unavailable && (
        <p role="status">Remove grants for unavailable teams before saving.</p>
      )}
      <Disclosure
        className="text-muted-foreground"
        summaryClassName="w-fit cursor-pointer"
        summary={<>What can each role do?</>}
      >
        <dl className="mt-2 grid grid-cols-[auto_minmax(0,1fr)] gap-x-4 gap-y-1">
          <dt className="font-medium">Read</dt>
          <dd>View and clone the repository.</dd>
          <dt className="font-medium">Triage</dt>
          <dd>Manage issues and pull requests without pushing code.</dd>
          <dt className="font-medium">Write</dt>
          <dd>Push changes and collaborate on the repository.</dd>
          <dt className="font-medium">Admin</dt>
          <dd>Manage repository settings and direct collaborator access.</dd>
        </dl>
      </Disclosure>
      {storageError && (
        <div className="notice error" role="alert">
          <p>{storageError}</p>
          {record && (
            <a download="crab-team-access.json" href={proposalHref(record)}>
              Export current proposal
            </a>
          )}
        </div>
      )}
      {record && (record.submitted || stale || targetChanged) && (
        <div className="notice" role="status">
          <p>
            Original revision {record.revision} · current revision{" "}
            {state.revision}.
          </p>
          {targetChanged && <p>Repository ownership changed.</p>}
          {record.submitted && (
            <p>
              The saved proposal may have changed access. Current grants cannot
              confirm which request saved them.
            </p>
          )}
          <strong>Current team grants</strong>
          {original.length === 0 ? (
            <p>No current team grants.</p>
          ) : (
            <ul>
              {original.map((grant) => (
                <li key={grant.team}>
                  {state.team_names[grant.team] ?? grant.team} ·{" "}
                  {repositoryRoleLabels[grant.access]}
                </li>
              ))}
            </ul>
          )}
        </div>
      )}
      {(error || record?.submitted || stale || targetChanged) && (
        <div className="notice error" role="alert">
          <p>
            {error ??
              "Review the original proposal and current grants before making a new change."}
          </p>
          <Button variant="outline" onClick={reload}>
            Reload grants
          </Button>
          {record && (
            <Button variant="outline" asChild>
              <a download="crab-team-access.json" href={proposalHref(record)}>
                Export proposal
              </a>
            </Button>
          )}
        </div>
      )}
      {saved && <p role="status">Team access saved.</p>}
      <div className="flex flex-wrap items-center gap-2">
        <Button
          disabled={locked || !changed || unavailable}
          onClick={() => void save()}
        >
          {saving ? "Saving…" : "Save team access"}
        </Button>
        {record && (
          <Button
            variant="outline"
            disabled={saving}
            onClick={() => {
              if (persist(undefined)) {
                setError(undefined);
                setSaved(false);
              }
            }}
          >
            Discard changes
          </Button>
        )}
      </div>
    </div>
  );
}
