import { useRequestLifetime, isStaleRequest } from "@/lib/request-lifetime";
import { Disclosure } from "@/components/ui/collapsible";
import { FieldSelect } from "@/components/ui/field-select";
import { useState } from "react";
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
  const state = useRequest<TeamAccessState>(url);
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
              initial={data}
              url={url}
              repositoryId={repo.id}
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
  repositoryId,
  csrf,
  reload,
}: {
  initial: TeamAccessState;
  url: string;
  repositoryId: string;
  csrf: string;
  reload: () => void;
}) {
  const [state, setState] = useState(initial);
  const [draft, setDraft] = useState(state.organization.teams);
  const [names, setNames] = useState(state.team_names);
  const [saving, setSaving] = useState(false);
  const [saved, setSaved] = useState(false);
  const [error, setError] = useState<string>();
  const [reloadNeeded, setReloadNeeded] = useState(false);
  const capture = useRequestLifetime({
    scope: repositoryId,
    route: true,
    reset: () => {
      setSaving(false);
      setSaved(false);
      setError(undefined);
    },
  });
  const original = state.organization.teams;
  const selected = new Set(draft.map((grant) => grant.team));
  const changed =
    draft.length !== original.length ||
    original.some(
      (grant) =>
        !draft.some(
          (item) => item.team === grant.team && item.access === grant.access,
        ),
    );
  const unavailable = draft.some((grant) => !names[grant.team]);
  const locked = saving || reloadNeeded;
  const organization = state.organization.id;

  function edit(next: TeamGrant[]) {
    setDraft(next);
    setSaved(false);
    setError(undefined);
  }

  async function save() {
    const lifetime = capture();
    if (locked || !changed || unavailable) return;
    setSaving(true);
    setSaved(false);
    setError(undefined);
    try {
      const update: TeamAccessUpdate = {
        expected_revision: state.revision,
        teams: draft,
      };
      const response = await lifetime.fetch(url, {
        method: "PUT",
        headers: {
          Accept: "application/json",
          "Content-Type": "application/json",
          "X-CSRF-Token": csrf,
          "X-Crab-Repository-Id": repositoryId,
        },
        body: JSON.stringify(update),
      });
      lifetime.check();
      if (
        response.status === 409 ||
        response.status === 404 ||
        response.status === 403
      ) {
        setReloadNeeded(true);
        setError(
          response.status === 409
            ? "Repository access changed while you were editing. Reload to review the latest grants."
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
      setState(current);
      setDraft(current.organization.teams);
      setNames(current.team_names);
      setSaved(true);
    } catch (failure) {
      if (isStaleRequest(failure) || !lifetime.current()) return;
      setError(
        "Couldn’t confirm that team access was saved. Try again or reload the grants.",
      );
    } finally {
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
            setNames({ ...names, [team.id]: team.name });
            edit([...draft, { team: team.id, access: "read" }]);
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
      {error && (
        <div className="notice error" role="alert">
          <p>{error}</p>
          <Button variant="outline" onClick={reload}>
            Reload grants
          </Button>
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
        {changed && !reloadNeeded && (
          <Button
            variant="outline"
            disabled={saving}
            onClick={() => edit(original)}
          >
            Discard changes
          </Button>
        )}
      </div>
    </div>
  );
}
