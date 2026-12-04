import {
  useRequestLifetime,
  type RequestSessionOwner,
} from "@/lib/request-lifetime";
import { Disclosure } from "@/components/ui/collapsible";
import { useCallback, useEffect, useRef, useState } from "react";
import { useMutation } from "@/components/discussion/mutations";
import { Link } from "@/components/navigation/link";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import type {
  TeamAcknowledgement,
  TeamCommand,
  TeamIdentityGroupChange,
  TeamIdentityGroupOutcome,
  TeamProvisioningTarget,
  TeamProvisioningRetryOutcome,
} from "@/lib/contracts";
import { teamHref } from "./model";
import {
  teamJournal,
  isIdentityGroupIntent,
  isNativeTeamIntent,
  isProvisioningRetryIntent,
  type TeamIntent,
  type NativeTeamIntent,
  type IdentityGroupIntent,
  type ProvisioningRetryIntent,
} from "./journal";
import { clearTeamDraft, type TeamDraftCheckpoint } from "./draft";
type Resolution =
  | {
      kind: "native";
      intent: NativeTeamIntent;
      acknowledgement: TeamAcknowledgement;
    }
  | {
      kind: "identity_group";
      intent: IdentityGroupIntent;
      acknowledgement: TeamIdentityGroupOutcome;
    }
  | {
      kind: "provisioning_retry";
      intent: ProvisioningRetryIntent;
      acknowledgement: TeamProvisioningRetryOutcome;
    };
export function useTeamCommands(
  csrf: string,
  account: string | null,
  session?: RequestSessionOwner,
) {
  const mutation = useMutation(csrf, null, session);
  const capture = useRequestLifetime({ session });
  const current = useRef<TeamIntent | null>(null);
  const busy = useRef<ReturnType<typeof capture> | null>(null);
  const [intent, setIntent] = useState<TeamIntent | null>(null);
  const [resolved, setResolved] = useState<Resolution>();
  const [failure, setFailure] = useState<TeamIntent>();
  const [invalid, setInvalid] = useState(false);
  const [reconciling, setReconciling] = useState(false);
  const [generation, setGeneration] = useState(0);
  const [storageError, setStorageError] = useState<string>();
  const activeAccount = useRef(account);
  activeAccount.current = account;
  const retryStorage = useCallback(() => {
    if (!account || (current.current && current.current.account !== account))
      return;
    try {
      const saved = current.current;
      if (saved) teamJournal.save(saved);
      else {
        const restored = teamJournal.read(account);
        if (restored) {
          current.current = restored;
          setIntent(restored);
        }
      }
      setStorageError(undefined);
    } catch (error) {
      setStorageError(
        error instanceof Error
          ? error.message
          : "Team recovery storage is unavailable.",
      );
    }
  }, [account]);
  useEffect(retryStorage, [retryStorage]);
  // Only a canonical rejection proves that the command made no change. An
  // access denial, conflict of submission IDs, or missing response retains it.
  useEffect(() => {
    // Cross-store provisioning settles only through its exact permanent result.
    // A generic rejection marker cannot discard an admitted identity request.
    if (
      !mutation.pending &&
      mutation.rejected &&
      current.current &&
      isNativeTeamIntent(current.current) &&
      current.current.account === account
    ) {
      try {
        teamJournal.remove(current.current);
      } catch (error) {
        setStorageError(
          error instanceof Error
            ? error.message
            : "Team recovery storage is unavailable.",
        );
        return;
      }
      setFailure(current.current);
      current.current = null;
      setIntent(null);
      setGeneration((value) => value + 1);
    }
  }, [mutation.pending, mutation.rejected, account]);
  useEffect(() => {
    if (!intent) return;
    const preserve = (event: BeforeUnloadEvent) => event.preventDefault();
    window.addEventListener("beforeunload", preserve);
    return () => window.removeEventListener("beforeunload", preserve);
  }, [intent]);
  async function send(captured: TeamIntent, cancel: boolean) {
    if (
      busy.current?.current() ||
      captured.account !== activeAccount.current ||
      (cancel && !isNativeTeamIntent(captured))
    )
      return;
    const lifetime = capture();
    busy.current = lifetime;
    setInvalid(false);
    setReconciling(false);
    try {
      teamJournal.save(captured);
      setStorageError(undefined);
      let resolution: Resolution;
      if (isProvisioningRetryIntent(captured)) {
        const value = await mutation.run<TeamProvisioningRetryOutcome>(
          `/api/organizations/${captured.organization}/teams/${captured.team}/identity-group/retry`,
          "POST",
          captured.body,
          null,
          {
            prepared: captured.prepared,
            save: () => teamJournal.save(captured),
            current: () => captured.account === activeAccount.current,
          },
        );
        if (
          !value ||
          !lifetime.current() ||
          captured.account !== activeAccount.current
        )
          return;
        if (
          !["applied", "pending", "superseded"].includes(value.state) ||
          value.target?.group !== captured.body.group ||
          value.target?.generation !== captured.body.generation ||
          value.target?.projection_revision !==
            captured.body.projection_revision
        ) {
          setInvalid(true);
          return;
        }
        if (value.state === "pending") {
          setReconciling(true);
          return;
        }
        resolution = {
          kind: "provisioning_retry",
          intent: captured,
          acknowledgement: value,
        };
      } else if (isIdentityGroupIntent(captured)) {
        const value = await mutation.run<TeamIdentityGroupOutcome>(
          `/api/organizations/${captured.organization}/teams/${captured.team}/identity-group`,
          "PUT",
          captured.body,
          null,
          {
            prepared: captured.prepared,
            save: () => teamJournal.save(captured),
            current: () => captured.account === activeAccount.current,
          },
        );
        if (
          !value ||
          !lifetime.current() ||
          captured.account !== activeAccount.current
        )
          return;
        if (!["applied", "no_effect"].includes(value.state)) {
          setInvalid(true);
          return;
        }
        resolution = {
          kind: "identity_group",
          intent: captured,
          acknowledgement: value,
        };
      } else {
        const value = await mutation.run<TeamAcknowledgement>(
          `/api/organizations/${captured.organization}/teams/${cancel ? "cancel" : "commands"}`,
          "POST",
          captured.body,
        );
        if (
          !value ||
          !lifetime.current() ||
          captured.account !== activeAccount.current
        )
          return;
        const { command, request_id } = captured.body;
        const target =
          command.kind === "create"
            ? request_id
            : command.kind === "policy"
              ? captured.organization
              : command.team;
        if (
          value.id !== target ||
          !["applied", "cancelled"].includes(value.outcome)
        ) {
          setInvalid(true);
          return;
        }
        resolution = {
          kind: "native",
          intent: captured,
          acknowledgement: value,
        };
      }
      if (
        captured.draft &&
        (resolution.kind === "native"
          ? resolution.acknowledgement.outcome === "applied"
          : resolution.kind === "identity_group" &&
            resolution.acknowledgement.state === "applied")
      )
        clearTeamDraft(captured.draft);
      teamJournal.remove(captured);
      current.current = null;
      setIntent(null);
      setFailure(undefined);
      setResolved(resolution);
      setGeneration((previous) => previous + 1);
      return resolution;
    } catch (error) {
      setStorageError(
        error instanceof Error
          ? error.message
          : "Team recovery storage is unavailable.",
      );
    } finally {
      if (busy.current === lifetime) busy.current = null;
    }
  }
  async function start(captured: TeamIntent) {
    if (!account || current.current || busy.current?.current() || storageError)
      return;
    // Keep inputs exportable if checkpoint storage fails; send still saves
    // the immutable record before any HTTP can begin.
    current.current = captured;
    setIntent(captured);
    setResolved(undefined);
    setFailure(undefined);
    return send(captured, false);
  }
  function submit(
    organization: string,
    actor: string,
    command: TeamCommand,
    label: string,
    draft?: TeamDraftCheckpoint,
  ) {
    if (!account || current.current || busy.current?.current() || storageError)
      return Promise.resolve(undefined);
    const captured: NativeTeamIntent = {
      account,
      organization,
      actor,
      body: { request_id: crypto.randomUUID(), command },
      label,
      ...(draft ? { draft } : {}),
    };
    return start(captured).then((result) =>
      result?.kind === "native" ? result.acknowledgement : undefined,
    );
  }
  function submitIdentityGroup(
    organization: string,
    actor: string,
    team: string,
    version: number,
    change: TeamIdentityGroupChange,
    label: string,
    draft?: TeamDraftCheckpoint,
  ) {
    if (!account) return Promise.resolve(undefined);
    const body = {
      request_id: crypto.randomUUID(),
      version,
      change: { ...change },
    };
    return start({
      account,
      organization,
      actor,
      team,
      body,
      prepared: JSON.stringify(body),
      label,
      ...(draft ? { draft } : {}),
    }).then((result) =>
      result?.kind === "identity_group" ? result.acknowledgement : undefined,
    );
  }
  function retryProvisioning(
    organization: string,
    actor: string,
    team: string,
    target: TeamProvisioningTarget,
  ) {
    if (!account) return Promise.resolve(undefined);
    const body = { ...target };
    return start({
      account,
      organization,
      actor,
      team,
      body,
      prepared: JSON.stringify(body),
      label: "Retry saved projection",
    }).then((result) =>
      result?.kind === "provisioning_retry"
        ? result.acknowledgement
        : undefined,
    );
  }
  return {
    submit,
    submitIdentityGroup,
    retryProvisioning,
    reconciling,
    dismiss: () => {
      setFailure(undefined);
      setResolved(undefined);
      mutation.reset();
    },
    account,
    intent,
    resolved,
    failure,
    invalid,
    generation,
    pending: mutation.pending,
    locked: !!intent || !!storageError,
    storageError,
    retryStorage,
    error: mutation.error,
    conflict: mutation.conflict,
    recover: (cancel: boolean) =>
      current.current
        ? send(current.current, cancel)
        : Promise.resolve(undefined),
    raw: () => {
      if (!account) return;
      try {
        return teamJournal.raw(account) ?? undefined;
      } catch {
        return;
      }
    },
  };
}
export type Commands = ReturnType<typeof useTeamCommands>;
export function TeamFeedback({ commands }: { commands: Commands }) {
  const { intent } = commands;
  const resolved =
    commands.resolved?.intent.account === commands.account
      ? commands.resolved
      : undefined;
  if (intent && intent.account !== commands.account)
    return (
      <Alert className="mb-5">
        <AlertDescription>
          Sign in with the account that started the team submission to resolve
          it.
        </AlertDescription>
      </Alert>
    );
  if (commands.storageError)
    return (
      <Alert className="mb-5" variant="destructive">
        <AlertTitle>Team recovery is blocked</AlertTitle>
        <AlertDescription>
          <p>{commands.storageError}</p>
          {intent && <OriginalIntent intent={intent} />}
          {commands.raw() && (
            <Button asChild variant="outline">
              <a
                download="crab-team-submission.json"
                href={`data:application/json;charset=utf-8,${encodeURIComponent(commands.raw() ?? "")}`}
              >
                Export saved submission
              </a>
            </Button>
          )}
          <Button
            variant="outline"
            disabled={commands.pending}
            onClick={commands.retryStorage}
          >
            Retry recovery storage
          </Button>
        </AlertDescription>
      </Alert>
    );
  if (intent)
    return (
      <Alert className="mb-5">
        <AlertTitle>
          {commands.pending
            ? `${intent.label}…`
            : "Team submission needs confirmation"}
        </AlertTitle>
        <AlertDescription>
          {!commands.pending && (
            <>
              <p>
                {commands.invalid
                  ? "The server returned an invalid acknowledgement."
                  : commands.reconciling
                    ? "The saved projection is still pending. No completion has been confirmed."
                    : commands.error}
              </p>
              <p>
                {isIdentityGroupIntent(intent) ? (
                  "Retry the original identity group submission. Its group, consent, version and request ID stay unchanged; it cannot be cancelled here."
                ) : isProvisioningRetryIntent(intent) ? (
                  "Retry only this saved provisioning target. Its group, generation and revision stay unchanged; this does not change consent or retry a newer target."
                ) : (
                  <>
                    Retry the original submission, or cancel it. Cancellation
                    confirms a completed change or prevents an unapplied change
                    from running later.
                  </>
                )}
              </p>
              <OriginalIntent intent={intent} />
              <div className="flex flex-wrap gap-2">
                <Button
                  variant="outline"
                  onClick={() => void commands.recover(false)}
                >
                  Retry original submission
                </Button>
                {isNativeTeamIntent(intent) && (
                  <Button
                    variant="outline"
                    onClick={() => void commands.recover(true)}
                  >
                    Cancel or recover submission
                  </Button>
                )}
              </div>
            </>
          )}
        </AlertDescription>
      </Alert>
    );
  if (
    commands.error &&
    commands.failure &&
    commands.failure.account === commands.account
  )
    return (
      <Alert variant="destructive" className="mb-5">
        <AlertTitle>Team change was not saved</AlertTitle>
        <AlertDescription>
          {commands.error}
          <OriginalIntent intent={commands.failure} />
          <Button variant="ghost" onClick={commands.dismiss}>
            Dismiss team notification
          </Button>
        </AlertDescription>
      </Alert>
    );
  if (!resolved) return null;
  if (resolved.kind === "identity_group")
    return (
      <Alert className="mb-5" role="status" aria-label="Team submission result">
        <AlertDescription>
          {resolved.acknowledgement.state === "no_effect"
            ? "The original identity group request completed without changes."
            : `${resolved.intent.label} completed.`}
          <Button variant="ghost" onClick={commands.dismiss}>
            Dismiss team notification
          </Button>
        </AlertDescription>
      </Alert>
    );
  if (resolved.kind === "provisioning_retry")
    return (
      <Alert className="mb-5" role="status" aria-label="Team submission result">
        <AlertDescription>
          {resolved.acknowledgement.state === "applied"
            ? "The saved projection target is applied."
            : "The saved projection target is no longer pending. This retry did not adopt a newer target or settle an original consent change."}
          <Button variant="ghost" onClick={commands.dismiss}>
            Dismiss team notification
          </Button>
        </AlertDescription>
      </Alert>
    );
  const cancelled = resolved.acknowledgement.outcome === "cancelled";
  const command = resolved.intent.body.command;
  const decisionMessages = {
    approve: "Team request approved.",
    decline: "Team request declined.",
    withdraw: "Team request withdrawn.",
  };
  const message =
    command.kind === "propose_hierarchy"
      ? "Team request sent."
      : command.kind === "decide_hierarchy"
        ? decisionMessages[command.decision]
        : `${resolved.intent.label} completed.`;
  return (
    <Alert className="mb-5" role="status" aria-label="Team submission result">
      <AlertDescription>
        {cancelled
          ? "Submission cancelled. A late request cannot apply this change."
          : message}
        {!cancelled && command.kind === "create" && (
          <>
            {" "}
            <Link
              href={teamHref(
                resolved.intent.organization,
                resolved.acknowledgement.id,
              )}
            >
              Open team
            </Link>
          </>
        )}
        {!cancelled && command.kind === "propose_hierarchy" && (
          <>
            {" "}
            <Link
              href={teamHref(
                resolved.intent.organization,
                undefined,
                "requests",
              )}
            >
              View team requests
            </Link>
          </>
        )}
        <Button variant="ghost" onClick={commands.dismiss}>
          Dismiss team notification
        </Button>
      </AlertDescription>
    </Alert>
  );
}

function OriginalIntent({ intent }: { intent: TeamIntent }) {
  return (
    <Disclosure className="my-2" summary={<>Original submission</>}>
      <p className="break-all">
        Account: {intent.actor} · Organization: {intent.organization}
      </p>
      <pre className="max-h-56 overflow-auto whitespace-pre-wrap break-all text-xs">
        {JSON.stringify(intent.body, null, 2)}
      </pre>
      <Button asChild variant="outline" size="sm">
        <a
          download="crab-team-submission.json"
          href={`data:application/json;charset=utf-8,${encodeURIComponent(JSON.stringify({ format: 1, intent }))}`}
        >
          Export original submission
        </a>
      </Button>
    </Disclosure>
  );
}
