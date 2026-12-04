import { useState } from "react";
import { Result } from "@/components/request/result";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import {
  Field,
  FieldContent,
  FieldDescription,
  FieldLabel,
} from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { RadioGroup, RadioGroupItem } from "@/components/ui/radio-group";
import type {
  TeamIdentityGroupChange,
  TeamIdentityGroupStatus,
  TeamProvisioningFailureCode,
} from "@/lib/contracts";
import type { Commands } from "./commands";
import { useTeamRead } from "./read";
import { useTeamDraft, type TeamDraftCheckpoint } from "./draft";

export function IdentityGroupSettings({
  organization,
  actor,
  team,
  commands,
  onChanged,
}: {
  organization: string;
  actor: string;
  team: string;
  commands: Commands;
  onChanged: () => void;
}) {
  const state = useTeamRead<TeamIdentityGroupStatus>(
    `/api/organizations/${organization}/teams/${team}/identity-group`,
    commands.generation,
  );
  const recovery = useTeamDraft(
    commands.account,
    organization,
    team,
    commands.locked,
    "identity_group",
  );
  const groupId = recovery.value?.group ?? "";
  const enrollment = recovery.value?.enrollment ?? "";
  const [review, setReview] = useState<{
    version: number;
    change: TeamIdentityGroupChange;
  }>();
  async function save(
    version: number,
    change: TeamIdentityGroupChange,
    draft?: TeamDraftCheckpoint,
  ) {
    const label =
      change.kind === "unlink"
        ? "Unlink identity group"
        : change.enrollment === "enroll_members"
          ? "Enable managed enrollment"
          : "Link identity group";
    const result = await commands.submitIdentityGroup(
      organization,
      actor,
      team,
      version,
      change,
      label,
      draft,
    );
    if (!result) return;
    setReview(undefined);
    state.retry();
    onChanged();
  }
  return (
    <section className="space-y-3" aria-labelledby="team-identity-group">
      <h3 id="team-identity-group" className="font-semibold">
        Identity provider group
      </h3>
      {recovery.feedback}
      <Result state={state} timingLabel="Identity provider group">
        {({
          group,
          version,
          enabled,
          can_link,
          applied_revision,
          applied_at_ms,
          diagnostics,
        }) => {
          const locked =
            commands.locked ||
            diagnostics.state !== "available" ||
            diagnostics.pending ||
            !!recovery.error;
          const draftChanged =
            !!recovery.value && recovery.value.version !== version;
          return (
            <div className="space-y-3">
              <Button variant="outline" onClick={state.retry}>
                Refresh group status
              </Button>
              <div
                className="space-y-1 text-sm"
                aria-label="Native applied state"
              >
                <p>
                  {applied_revision === null
                    ? "No completed native projection yet"
                    : `Native applied revision ${applied_revision}`}
                </p>
                <p className="text-muted-foreground">
                  {applied_at_ms === null
                    ? "Applied time unavailable."
                    : `Applied at ${new Date(applied_at_ms).toLocaleString(undefined, { timeZone: "UTC" })} UTC`}
                </p>
              </div>
              <ProvisioningStatus
                diagnostics={diagnostics}
                canRetry={can_link && !commands.locked}
                onRetry={async () => {
                  if (diagnostics.state !== "available" || !diagnostics.target)
                    return;
                  const result = await commands.retryProvisioning(
                    organization,
                    actor,
                    team,
                    diagnostics.target,
                  );
                  if (result) {
                    state.retry();
                    onChanged();
                  }
                }}
              />
              {group && (
                <>
                  <p className="break-words">
                    <strong>{group.name}</strong> manages this team’s roster.
                  </p>
                  <p className="text-sm text-muted-foreground">
                    {group.enrollment === "enroll_members"
                      ? "Managed enrollment can add group members to the organization. Their membership remains while another source or a manual grant retains it."
                      : "Only group members who already belong to the organization are synced. This link cannot enroll outsiders."}
                  </p>
                  <p className="break-all text-xs text-muted-foreground">
                    Generation: {group.generation}
                  </p>
                </>
              )}
              {review ? (
                <div className="space-y-3 rounded-md border p-3">
                  <p className="text-sm">
                    {review.change.kind === "unlink"
                      ? "Unlink this captured generation and clear its synced roster. Members retained manually or by another source keep their organization membership."
                      : "Allow this group to enroll members into the organization. This replaces the synchronization-only link with a new consented generation."}
                  </p>
                  <div className="flex flex-wrap gap-2">
                    <Button
                      variant={
                        review.change.kind === "unlink"
                          ? "destructive"
                          : "default"
                      }
                      disabled={
                        locked ||
                        !can_link ||
                        (review.change.kind === "link" && !enabled)
                      }
                      onClick={() => void save(review.version, review.change)}
                    >
                      {review.change.kind === "unlink"
                        ? "Clear roster and unlink"
                        : "Confirm managed enrollment"}
                    </Button>
                    <Button
                      variant="outline"
                      disabled={commands.locked}
                      onClick={() => setReview(undefined)}
                    >
                      Back
                    </Button>
                  </div>
                </div>
              ) : group ? (
                can_link && (
                  <div className="flex flex-wrap gap-2">
                    {enabled && group.enrollment === "existing_members" && (
                      <Button
                        variant="outline"
                        disabled={locked || !!recovery.value}
                        onClick={() =>
                          setReview({
                            version,
                            change: {
                              kind: "link",
                              group: group.id,
                              enrollment: "enroll_members",
                            },
                          })
                        }
                      >
                        Enroll group members
                      </Button>
                    )}
                    <Button
                      variant="outline"
                      disabled={locked || !!recovery.value}
                      onClick={() =>
                        setReview({
                          version,
                          change: {
                            kind: "unlink",
                            generation: group.generation,
                          },
                        })
                      }
                    >
                      Unlink group
                    </Button>
                  </div>
                )
              ) : enabled && can_link ? (
                <form
                  className="flex max-w-lg flex-col items-start gap-3"
                  onSubmit={(event) => {
                    event.preventDefault();
                    const checkpoint = recovery.checkpoint();
                    if (
                      enrollment &&
                      recovery.value &&
                      checkpoint &&
                      !draftChanged
                    )
                      void save(
                        recovery.value.version,
                        { kind: "link", group: groupId.trim(), enrollment },
                        checkpoint,
                      );
                  }}
                >
                  <p className="text-sm text-muted-foreground">
                    Linking replaces the team roster with the captured provider
                    group. Choose whether this link may also enroll organization
                    members.
                  </p>
                  <Field>
                    <FieldLabel htmlFor="team-scim-group">
                      SCIM group ID
                    </FieldLabel>
                    <Input
                      id="team-scim-group"
                      required
                      maxLength={36}
                      pattern="[a-fA-F0-9]{8}-[a-fA-F0-9]{4}-[a-fA-F0-9]{4}-[a-fA-F0-9]{4}-[a-fA-F0-9]{12}"
                      value={groupId}
                      onChange={(event) =>
                        recovery.save({
                          group: event.target.value,
                          enrollment,
                          version: recovery.value?.version ?? version,
                        })
                      }
                      disabled={locked}
                    />
                  </Field>
                  <RadioGroup
                    aria-label="Group enrollment"
                    value={enrollment}
                    disabled={locked}
                    onValueChange={(value) => {
                      if (
                        value === "existing_members" ||
                        value === "enroll_members"
                      )
                        recovery.save({
                          group: groupId,
                          enrollment: value,
                          version: recovery.value?.version ?? version,
                        });
                    }}
                  >
                    <Field orientation="horizontal">
                      <RadioGroupItem
                        id="group-existing-members"
                        value="existing_members"
                      />
                      <FieldContent>
                        <FieldLabel htmlFor="group-existing-members">
                          Sync existing organization members
                        </FieldLabel>
                        <FieldDescription>
                          Update this team’s roster without enrolling outsiders.
                        </FieldDescription>
                      </FieldContent>
                    </Field>
                    <Field orientation="horizontal">
                      <RadioGroupItem
                        id="group-enroll-members"
                        value="enroll_members"
                      />
                      <FieldContent>
                        <FieldLabel htmlFor="group-enroll-members">
                          Enroll group members
                        </FieldLabel>
                        <FieldDescription>
                          Grant organization membership to eligible group
                          members. Explicitly removed members require
                          reinstatement.
                        </FieldDescription>
                      </FieldContent>
                    </Field>
                  </RadioGroup>
                  {draftChanged && (
                    <Alert>
                      <AlertDescription>
                        The team changed after this draft was saved. Review its
                        current version before submitting.
                        <Button
                          type="button"
                          variant="outline"
                          disabled={locked}
                          onClick={() =>
                            recovery.value &&
                            recovery.save({ ...recovery.value, version })
                          }
                        >
                          Review current group version
                        </Button>
                      </AlertDescription>
                    </Alert>
                  )}
                  <Button
                    type="submit"
                    disabled={locked || !enrollment || draftChanged}
                  >
                    Link group and replace roster
                  </Button>
                </form>
              ) : (
                <p className="text-sm text-muted-foreground">
                  {enabled
                    ? "Only an organization owner can change this group link."
                    : "SCIM provisioning must be configured on the server to link a group."}
                </p>
              )}
            </div>
          );
        }}
      </Result>
    </section>
  );
}

const failureMessages: Record<TeamProvisioningFailureCode, string> = {
  authority_unavailable: "Membership authority was unavailable.",
  source_changed: "The captured provisioning source changed.",
  preparation_required: "Provisioning preparation is required.",
};

function ProvisioningStatus({
  diagnostics,
  canRetry,
  onRetry,
}: {
  diagnostics: TeamIdentityGroupStatus["diagnostics"];
  canRetry: boolean;
  onRetry: () => Promise<void>;
}) {
  if (diagnostics.state !== "available") {
    const message =
      diagnostics.state === "not_authorized"
        ? "Only an organization owner can inspect desired provisioning state. Pending status is unknown."
        : diagnostics.state === "preparation_required"
          ? "Provisioning diagnostics require operator preparation. Pending status is unknown."
          : "Provisioning diagnostics are unavailable. Pending status is unknown; the native applied state above is still visible.";
    return (
      <Alert>
        <AlertDescription>{message}</AlertDescription>
      </Alert>
    );
  }
  const {
    desired_group_revision,
    desired_projection_revision,
    target,
    pending,
    failure,
  } = diagnostics;
  return (
    <div
      className="space-y-3 rounded-md border p-3"
      aria-label="Provisioning diagnostics"
    >
      <dl className="grid gap-1 text-sm">
        <div>
          <dt className="inline font-medium">Desired group revision: </dt>
          <dd className="inline">
            {desired_group_revision ?? "No approved source binding"}
          </dd>
        </div>
        <div>
          <dt className="inline font-medium">Desired projection revision: </dt>
          <dd className="inline">
            {desired_projection_revision ?? "No approved source binding"}
          </dd>
        </div>
      </dl>
      <p className="text-sm">
        {pending
          ? "Saved provisioning work is pending. No completion has been confirmed."
          : "No saved provisioning work is pending for this target."}
      </p>
      {failure && (
        <Alert variant="destructive">
          <AlertDescription>
            <p>Last recorded failure: {failureMessages[failure.code]}</p>
            <p className="text-sm">
              Recorded at{" "}
              {new Date(failure.at * 1000).toLocaleString(undefined, {
                timeZone: "UTC",
              })}{" "}
              UTC. A retry request alone does not clear this failure.
            </p>
          </AlertDescription>
        </Alert>
      )}
      {target && (
        <>
          <p className="break-all text-xs text-muted-foreground">
            Saved target: group {target.group} · generation {target.generation}{" "}
            · projection {target.projection_revision}
          </p>
          {pending && (
            <Button
              variant="outline"
              disabled={!canRetry}
              onClick={() => void onRetry()}
            >
              Retry saved projection
            </Button>
          )}
        </>
      )}
    </div>
  );
}
