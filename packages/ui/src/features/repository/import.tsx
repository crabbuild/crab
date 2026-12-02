import { useEffect, useRef, useState, type FormEvent } from "react";
import {
  AlertIcon,
  CheckCircleFillIcon,
  EyeClosedIcon,
  EyeIcon,
  InfoIcon,
  KeyIcon,
  RepoCloneIcon,
  RepoIcon,
  SyncIcon,
} from "@primer/octicons-react";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import {
  Field,
  FieldContent,
  FieldDescription,
  FieldGroup,
  FieldLabel,
  FieldLegend,
  FieldSeparator,
  FieldSet,
} from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import {
  InputGroup,
  InputGroupAddon,
  InputGroupButton,
  InputGroupInput,
} from "@/components/ui/input-group";
import { Spinner } from "@/components/ui/spinner";
import { parseGitRepository } from "@/features/imports/source";
import type { OrganizationMembershipEntry } from "@/features/organizations/choices";
import { useOrganizationDirectory } from "@/features/organizations/directory";
import {
  display,
  needsExplicitPropertyValues,
  RepositoryPropertyFields,
  type PropertyOverrides,
} from "@/features/organizations/property-fields";
import {
  gitImportStatus,
  navigate,
  resumeGitImport,
  startGitImport,
  useRequest,
  type GitImportJob,
  type RepositoryVisibility,
} from "@/lib/api";
import type { AvatarConfig, Session } from "@/lib/contracts";
import { repoHref } from "@/lib/repository-route";
import { cn } from "@/lib/utils";
import {
  Availability,
  DESCRIPTION_LIMIT,
  OwnerField,
  OwnerPicker,
  repositoryName,
  validName,
  VisibilityFieldSet,
  type Destination,
} from "./destination-fields";

type ImportDraft = {
  source: string;
  name: string;
  nameEdited: boolean;
  description: string;
  mirror: boolean;
};

const importVisibilityHelp: Partial<Record<RepositoryVisibility, string>> = {
  public:
    "Anyone can view the imported code and commit history once setup finishes.",
  private: "Only people with access can view the imported repository.",
};

const jobStateBadge: Record<
  GitImportJob["state"],
  {
    label: string;
    variant: "info" | "secondary" | "success" | "destructive" | "warning";
  }
> = {
  queued: { label: "Queued", variant: "secondary" },
  running: { label: "Running", variant: "info" },
  succeeded: { label: "Imported", variant: "success" },
  failed: { label: "Failed", variant: "destructive" },
  interrupted: { label: "Interrupted", variant: "warning" },
};

function ImportForm({
  destination,
  personalName,
  avatar,
  organizations,
  selectedOrganization,
  onSelectOwner,
  ownerLocked,
  destinationError,
  onRetryDestination,
  organizationId,
  organizationName,
  requestedJob,
  canStart,
  storageKey,
  csrf,
  draft,
  onDraft,
}: {
  destination?: Destination;
  personalName: string;
  avatar: AvatarConfig | null;
  organizations: OrganizationMembershipEntry[];
  selectedOrganization?: OrganizationMembershipEntry;
  onSelectOwner: (organization?: string) => void;
  ownerLocked: boolean;
  destinationError?: string;
  onRetryDestination?: () => void;
  organizationId?: string;
  organizationName?: string;
  requestedJob?: string;
  canStart: boolean;
  storageKey: string;
  csrf: string;
  draft: ImportDraft;
  onDraft: (draft: ImportDraft) => void;
}) {
  const [savedJob] = useState(() => {
    if (requestedJob) return requestedJob;
    try {
      return sessionStorage.getItem(storageKey) ?? "";
    } catch {
      return "";
    }
  });
  const [jobId, setJobId] = useState(savedJob);
  const [job, setJob] = useState<GitImportJob>();
  const [visibility, setVisibility] = useState<RepositoryVisibility>(
    () => destination?.visibilities[0] ?? "private",
  );
  const [properties, setProperties] = useState<PropertyOverrides>({});
  const [token, setToken] = useState("");
  const [showToken, setShowToken] = useState(false);
  const [error, setError] = useState<string>();
  const [submitting, setSubmitting] = useState(false);
  const [statusCheck, setStatusCheck] = useState(0);
  const [attempt, setAttempt] = useState<{ id: string; intent: string }>();
  const notifiedJob = useRef<string | undefined>(undefined);

  const definitions = destination?.properties ?? [];
  const incomplete = needsExplicitPropertyValues(definitions, properties);
  const visibilities: RepositoryVisibility[] = job
    ? [job.visibility]
    : (destination?.visibilities ?? []);
  const selectedVisibility = visibilities.includes(visibility)
    ? visibility
    : visibilities[0];
  const running =
    job?.state === "queued" ||
    job?.state === "running" ||
    (!!jobId && !job && !error);
  const fixedDestination = !!job || running || submitting;
  const backHref = organizationId
    ? `/-/organizations/${encodeURIComponent(organizationId)}?tab=repositories`
    : "/-/repositories";
  const importedHref = job?.repository ? repoHref(job.repository) : undefined;
  const savedProperties = definitions.flatMap(({ id, name }) => {
    const value = job?.properties?.[id];
    return value === undefined ? [] : [{ id, name, value }];
  });

  const parsedSourceName = parseGitRepository(draft.source);
  const effectiveName = repositoryName(
    job?.name ??
      (draft.nameEdited ? draft.name : draft.name || (parsedSourceName ?? "")),
  );
  const availabilityLabel =
    organizationName ?? destination?.owner ?? personalName;

  function remember(id: string) {
    setJobId(id);
    try {
      if (id) sessionStorage.setItem(storageKey, id);
      else sessionStorage.removeItem(storageKey);
    } catch {
      // The active page can still show status when browser storage is disabled.
    }
  }

  useEffect(() => {
    if (
      !jobId ||
      submitting ||
      (job && job.state !== "queued" && job.state !== "running")
    )
      return;
    const controller = new AbortController();
    const timer = window.setTimeout(
      () => {
        void gitImportStatus(jobId, controller.signal, organizationId)
          .then((next) => {
            setError(undefined);
            setJob(next);
          })
          .catch((failure: unknown) => {
            if (!controller.signal.aborted) {
              setError(
                failure instanceof Error
                  ? failure.message
                  : "Could not check import progress",
              );
              // Keep polling after a transient network failure; a single failed
              // status request must not strand an otherwise healthy import.
              setJob((current) => (current ? { ...current } : current));
            }
          });
      },
      job ? 1_500 : 0,
    );
    return () => {
      controller.abort();
      window.clearTimeout(timer);
    };
  }, [job, jobId, organizationId, statusCheck, submitting]);

  useEffect(() => {
    if (
      job?.state === "succeeded" &&
      job.repository &&
      notifiedJob.current !== job.id
    ) {
      notifiedJob.current = job.id;
      try {
        sessionStorage.removeItem(storageKey);
      } catch {
        // Navigation still opens the imported repository.
      }
      navigate(repoHref(job.repository));
    }
  }, [job, storageKey]);

  function reset() {
    remember("");
    if (requestedJob) {
      navigate(
        organizationId
          ? `/-/repositories/import?${new URLSearchParams({ organization: organizationId })}`
          : "/-/repositories/import",
      );
    }
    setAttempt(undefined);
    onDraft({
      source: "",
      name: "",
      nameEdited: false,
      description: "",
      mirror: false,
    });
    setVisibility(destination?.visibilities[0] ?? "private");
    setProperties({});
    setToken("");
    setShowToken(false);
    setJob(undefined);
    setError(undefined);
    setSubmitting(false);
  }

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (job?.resumable) {
      if (!canStart) return;
      setSubmitting(true);
      setError(undefined);
      try {
        setJob(
          await resumeGitImport(
            job.id,
            token || undefined,
            csrf,
            organizationId,
          ),
        );
      } catch (failure) {
        setError(
          failure instanceof Error
            ? failure.message
            : "Could not resume import",
        );
      } finally {
        setToken("");
        setShowToken(false);
        setSubmitting(false);
      }
      return;
    }
    if (job || !canStart || !destination) return;
    if (organizationId && incomplete) return;
    if (!selectedVisibility) return;
    const sourceValue = draft.source.trim();
    if (!sourceValue) {
      setError("Enter a Git source URL or a GitHub owner/name.");
      return;
    }
    const targetName = repositoryName(
      draft.nameEdited
        ? draft.name
        : draft.name || (parseGitRepository(sourceValue) ?? ""),
    );
    if (!validName(targetName)) {
      setError("Enter a valid repository name.");
      return;
    }
    setSubmitting(true);
    setError(undefined);
    setJob(undefined);
    const fields = {
      source: sourceValue,
      owner: organizationId ? undefined : destination.owner,
      name: targetName,
      description: draft.description.trim() || undefined,
      visibility: selectedVisibility,
      ...(draft.mirror ? { mirror: true } : {}),
      ...(organizationId && Object.keys(properties).length
        ? { properties }
        : {}),
    };
    const intent = JSON.stringify(fields);
    const request_id =
      attempt?.intent === intent && !job ? attempt.id : crypto.randomUUID();
    setAttempt({ id: request_id, intent });
    remember(request_id);
    try {
      const next = await startGitImport(
        {
          ...fields,
          request_id,
          token: token || undefined,
        },
        csrf,
        organizationId,
      );
      setJob(next);
    } catch (failure) {
      setError(
        failure instanceof Error ? failure.message : "Could not start import",
      );
    } finally {
      setToken("");
      setShowToken(false);
      setSubmitting(false);
    }
  }

  const showSourceToken =
    (!job && canStart) || Boolean(job?.resumable && canStart);
  const badge = job ? jobStateBadge[job.state] : undefined;
  const ownerDisplay = job
    ? organizationId
      ? (organizationName ?? job.owner)
      : job.owner
    : availabilityLabel;

  return (
    <form className="mt-6" onSubmit={submit}>
      <FieldGroup>
        <FieldSet>
          <FieldLegend>Source repository</FieldLegend>
          <FieldGroup className="gap-4">
            <Field>
              <FieldLabel htmlFor="import-repository-source">
                Git source <span aria-hidden="true">*</span>
              </FieldLabel>
              <InputGroup>
                <InputGroupAddon align="inline-start">
                  <RepoCloneIcon aria-hidden="true" />
                </InputGroupAddon>
                <InputGroupInput
                  id="import-repository-source"
                  required
                  autoFocus={!jobId}
                  autoComplete="url"
                  placeholder="https://github.com/owner/repository.git"
                  value={job?.source ?? draft.source}
                  disabled={fixedDestination}
                  aria-describedby="import-repository-source-help"
                  onChange={(event) => {
                    const nextSource = event.target.value;
                    const parsedName = parseGitRepository(nextSource);
                    onDraft({
                      ...draft,
                      source: nextSource,
                      name:
                        !draft.nameEdited && parsedName
                          ? parsedName
                          : draft.name,
                    });
                  }}
                />
              </InputGroup>
              <FieldDescription id="import-repository-source-help">
                Paste an HTTPS or SSH Git clone URL, or a GitHub{" "}
                <code>owner/name</code> shortcut.
              </FieldDescription>
            </Field>
            {showSourceToken && (
              <Field>
                <FieldLabel htmlFor="import-repository-token">
                  Source token (optional, HTTPS private repos)
                </FieldLabel>
                <InputGroup>
                  <InputGroupAddon align="inline-start">
                    <KeyIcon aria-hidden="true" />
                  </InputGroupAddon>
                  <InputGroupInput
                    id="import-repository-token"
                    type={showToken ? "text" : "password"}
                    value={token}
                    placeholder="Optional personal access token"
                    autoComplete="new-password"
                    disabled={running || submitting}
                    aria-describedby="import-repository-token-help"
                    onChange={(event) => setToken(event.target.value)}
                  />
                  <InputGroupAddon align="inline-end">
                    <InputGroupButton
                      size="icon-xs"
                      aria-label={
                        showToken ? "Hide source token" : "Show source token"
                      }
                      aria-pressed={showToken}
                      disabled={running || submitting}
                      onClick={() => setShowToken((value) => !value)}
                    >
                      {showToken ? (
                        <EyeClosedIcon size={14} aria-hidden="true" />
                      ) : (
                        <EyeIcon size={14} aria-hidden="true" />
                      )}
                    </InputGroupButton>
                  </InputGroupAddon>
                </InputGroup>
                <FieldDescription id="import-repository-token-help">
                  {job?.resumable
                    ? "Enter a fresh personal access token if the interrupted repository requires authentication."
                    : "Used for the initial import and never stored unless read-only mirror sync is enabled."}
                </FieldDescription>
              </Field>
            )}
          </FieldGroup>
        </FieldSet>
        <FieldSeparator />
        <FieldSet>
          <FieldLegend>Destination repository</FieldLegend>
          <div className="grid gap-2">
            <div className="flex flex-wrap items-end gap-x-2 gap-y-3">
              <OwnerField htmlFor="import-repository-owner">
                <OwnerPicker
                  id="import-repository-owner"
                  personal={personalName}
                  avatar={avatar}
                  organizations={organizations}
                  selected={selectedOrganization}
                  disabled={
                    fixedDestination || ownerLocked || Boolean(requestedJob)
                  }
                  onSelect={onSelectOwner}
                />
              </OwnerField>
              <span
                className="hidden pb-1 text-xl leading-6 text-muted-foreground sm:block"
                aria-hidden="true"
              >
                /
              </span>
              <Field className="min-w-56 flex-1">
                <FieldLabel htmlFor="import-repository-name">
                  Repository name <span aria-hidden="true">*</span>
                </FieldLabel>
                <Input
                  id="import-repository-name"
                  required
                  autoComplete="off"
                  maxLength={100}
                  value={job?.name ?? draft.name}
                  placeholder="repository"
                  disabled={fixedDestination}
                  aria-describedby="import-repository-name-help"
                  onChange={(event) =>
                    onDraft({
                      ...draft,
                      name: event.target.value,
                      nameEdited: true,
                    })
                  }
                />
              </Field>
            </div>
            {!job && effectiveName && effectiveName !== draft.name.trim() && (
              <p className="m-0 flex items-center gap-1.5 text-sm text-muted-foreground">
                <InfoIcon aria-hidden="true" />
                <span>
                  Your imported repository will be created as{" "}
                  <strong>{effectiveName}</strong>.
                </span>
              </p>
            )}
            {!job && destination?.owner && validName(effectiveName) && (
              <Availability
                owner={destination.owner}
                label={availabilityLabel}
                name={effectiveName}
              />
            )}
            {!job &&
              destination?.owner &&
              /^user-[0-9a-f]{32}$/i.test(destination.owner) && (
                <p className="m-0 flex items-start gap-1.5 text-sm text-muted-foreground">
                  <InfoIcon className="mt-0.5 shrink-0" aria-hidden="true" />
                  <span>
                    Set a username in{" "}
                    <Link
                      href="/-/settings/profile"
                      className="font-medium text-foreground underline underline-offset-4"
                    >
                      Settings › Profile
                    </Link>{" "}
                    to import repositories under your username.
                  </span>
                </p>
              )}
            <p
              id="import-repository-name-help"
              className="m-0 text-sm text-muted-foreground"
            >
              Automatically filled from the Git source URL until you edit it.
            </p>
          </div>
          {!job && (
            <Field>
              <FieldLabel htmlFor="import-repository-description">
                Description (optional)
              </FieldLabel>
              <Input
                id="import-repository-description"
                maxLength={DESCRIPTION_LIMIT}
                value={draft.description}
                placeholder="What should people know about this repository?"
                disabled={fixedDestination}
                aria-describedby="import-repository-description-count"
                onChange={(event) =>
                  onDraft({ ...draft, description: event.target.value })
                }
              />
              <FieldDescription id="import-repository-description-count">
                {draft.description.length}/{DESCRIPTION_LIMIT} characters
              </FieldDescription>
            </Field>
          )}
        </FieldSet>
        <FieldSeparator />
        {visibilities.length > 0 && (
          <VisibilityFieldSet
            idPrefix="import-repository"
            visibilities={visibilities}
            value={selectedVisibility}
            disabled={fixedDestination || Boolean(jobId) || !selectedVisibility}
            onChange={setVisibility}
            helpOverrides={importVisibilityHelp}
          />
        )}
        <FieldSet>
          <FieldLegend variant="label">Sync options</FieldLegend>
          <div className="rounded-md border px-3 py-3">
            <Field orientation="horizontal" className="items-start">
              <Checkbox
                id="import-repository-mirror"
                aria-describedby="import-repository-mirror-help"
                checked={job ? (job.mirror ?? false) : draft.mirror}
                disabled={!!job || running || submitting || !canStart}
                onCheckedChange={(checked) =>
                  onDraft({ ...draft, mirror: checked === true })
                }
              />
              <FieldContent>
                <FieldLabel
                  htmlFor="import-repository-mirror"
                  className="items-center gap-1.5"
                >
                  <SyncIcon
                    size={14}
                    className="text-muted-foreground"
                    aria-hidden="true"
                  />
                  Keep as a read-only mirror
                </FieldLabel>
                <FieldDescription id="import-repository-mirror-help">
                  Crab follows the source&apos;s branches and tags every 15
                  minutes, and pushes and browser edits are refused. A source
                  token is sealed on the server for those syncs.
                </FieldDescription>
              </FieldContent>
            </Field>
          </div>
        </FieldSet>
        {!job && definitions.length > 0 && (
          <>
            <FieldSeparator />
            <RepositoryPropertyFields
              definitions={definitions}
              values={properties}
              onChange={setProperties}
              disabled={fixedDestination}
            />
          </>
        )}
        {savedProperties.length > 0 && (
          <>
            <FieldSeparator />
            <dl className="m-0 grid gap-2 rounded-md border bg-muted/20 p-3 text-sm wrap-anywhere">
              {savedProperties.map(({ id, name, value }) => (
                <div key={id} className="grid gap-0.5">
                  <dt className="font-medium">{name}</dt>
                  <dd className="m-0 text-muted-foreground">
                    {display(value)}
                  </dd>
                </div>
              ))}
            </dl>
          </>
        )}
        <FieldSeparator />
        {destinationError && !job && (
          <Alert variant="destructive">
            <AlertIcon aria-hidden="true" />
            <AlertDescription className="flex flex-wrap items-center justify-between gap-2">
              <span>{destinationError}</span>
              {onRetryDestination && (
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  onClick={onRetryDestination}
                >
                  Reload destination settings
                </Button>
              )}
            </AlertDescription>
          </Alert>
        )}
        {error && (
          <Alert variant="destructive">
            <AlertIcon aria-hidden="true" />
            <AlertDescription>{error}</AlertDescription>
          </Alert>
        )}
        {!!jobId && !job && !error && (
          <div
            className="flex items-center gap-2 rounded-lg border bg-muted/20 px-4 py-3 text-sm text-muted-foreground"
            role="status"
          >
            <Spinner />
            <span>Checking import progress…</span>
          </div>
        )}
        {job && badge && (
          <div
            className={cn(
              "grid gap-2 rounded-lg border px-4 py-3 text-sm",
              job.state === "succeeded"
                ? "border-(--success)/30 bg-(--success)/10 text-(--success)"
                : job.state === "failed"
                  ? "border-destructive-border bg-destructive-muted text-destructive-muted-foreground"
                  : "border-border bg-muted/20 text-foreground",
            )}
            role="status"
            aria-live="polite"
          >
            <div className="flex flex-wrap items-center gap-2">
              {running ? (
                <Spinner />
              ) : job.state === "succeeded" ? (
                <CheckCircleFillIcon aria-hidden="true" />
              ) : (
                <AlertIcon aria-hidden="true" />
              )}
              <Badge variant={badge.variant}>{badge.label}</Badge>
              <code className="text-xs font-semibold">
                {ownerDisplay}/{job.name}
              </code>
              {organizationId && !importedHref && (
                <Link
                  href={`/-/repositories/import?${new URLSearchParams({
                    organization: organizationId,
                    import: job.id,
                  })}`}
                  className="ms-auto text-xs font-semibold underline underline-offset-4"
                >
                  Import status link
                </Link>
              )}
              {importedHref && (
                <Link
                  href={importedHref}
                  className="ms-auto inline-flex items-center gap-1.5 text-xs font-semibold underline underline-offset-4"
                >
                  <RepoIcon size={14} aria-hidden="true" />
                  Open repository
                </Link>
              )}
            </div>
            <p className="m-0 text-sm">{job.message}</p>
          </div>
        )}
        {!job && selectedVisibility && (
          <p className="m-0 flex items-start gap-2 text-sm text-muted-foreground">
            <InfoIcon className="mt-0.5 shrink-0" aria-hidden="true" />
            <span>
              You are importing a {selectedVisibility}{" "}
              {draft.mirror ? "read-only mirror " : ""}repository{" "}
              {organizationName ? (
                <>
                  into the <strong>{organizationName}</strong> organization
                </>
              ) : (
                "into your personal account"
              )}
              .
            </span>
          </p>
        )}
        <div className="flex flex-wrap items-center justify-between gap-3">
          <Button asChild variant="outline" disabled={submitting}>
            <Link href={backHref}>
              {job || requestedJob ? "Back to repositories" : "Cancel"}
            </Link>
          </Button>
          <div className="flex flex-wrap items-center gap-2">
            {((jobId && !job && error) || job?.resumable) && (
              <Button
                type="button"
                variant="outline"
                onClick={() => {
                  setJob(undefined);
                  setError(undefined);
                  setStatusCheck((value) => value + 1);
                }}
              >
                Check import status
              </Button>
            )}
            {(job || (requestedJob && error)) && !running && canStart && (
              <Button
                type="button"
                variant="outline"
                disabled={submitting}
                onClick={reset}
              >
                Start another import
              </Button>
            )}
            {((!job && canStart) ||
              running ||
              (job?.resumable && canStart)) && (
              <Button
                type="submit"
                disabled={
                  running ||
                  submitting ||
                  !destination ||
                  (!!organizationId && !job && incomplete) ||
                  !selectedVisibility
                }
              >
                {submitting || running
                  ? "Importing…"
                  : job?.resumable
                    ? "Resume import"
                    : "Start import"}
              </Button>
            )}
          </div>
        </div>
      </FieldGroup>
    </form>
  );
}

/** GitHub-style standalone page for importing a Git repository into a personal or organization owner. */
export function ImportRepository({
  session,
  avatar,
  url,
}: {
  session: Session;
  avatar: AvatarConfig | null;
  url: URL;
}) {
  const requestedOrganization =
    url.searchParams.get("organization") ?? undefined;
  const requestedJob = url.searchParams.get("import") ?? undefined;
  const directory = useOrganizationDirectory();
  const allMemberships = (directory.data?.items ?? []).filter(
    (entry): entry is OrganizationMembershipEntry => entry.kind === "member",
  );
  const creatableOrganizations = allMemberships.filter(
    (entry) => entry.can_create,
  );
  const [chosen, setChosen] = useState(requestedOrganization);

  const personalAccount =
    session.mode === "local"
      ? "local"
      : session.user
        ? JSON.stringify([session.user.issuer, session.user.subject])
        : "local";
  const sharedOrgMode = Boolean(requestedJob && requestedOrganization);
  const lockedMembership = sharedOrgMode
    ? allMemberships.find(
        (entry) => entry.organization.id === requestedOrganization,
      )
    : undefined;
  const chosenOrganization = creatableOrganizations.find(
    (entry) => entry.organization.id === chosen,
  );
  const activeMembership = sharedOrgMode
    ? lockedMembership
    : chosenOrganization;
  const activeOrganizationId = sharedOrgMode
    ? requestedOrganization
    : chosenOrganization?.organization.id;
  const activeOrganizationName = activeMembership?.organization.name;
  const canStart = sharedOrgMode ? Boolean(lockedMembership?.can_create) : true;
  const resolving = sharedOrgMode
    ? directory.loading
    : Boolean(chosen && !chosenOrganization && directory.loading);

  const personal = useRequest<Destination>(
    sharedOrgMode ? null : "/api/repos/creation",
  );
  const ownedEndpoint =
    activeOrganizationId && !resolving && (!sharedOrgMode || canStart)
      ? `/api/organizations/${encodeURIComponent(activeOrganizationId)}/repositories/creation`
      : null;
  const owned = useRequest<Destination>(ownedEndpoint);
  const destinationState = activeOrganizationId ? owned : personal;

  const [draft, setDraft] = useState<ImportDraft>({
    source: "",
    name: "",
    nameEdited: false,
    description: "",
    mirror: false,
  });

  const personalName =
    personal.data?.owner ?? session.user?.name ?? "Personal account";
  const account = activeMembership?.actor ?? personalAccount;
  const storageKey = activeOrganizationId
    ? `crab:git-import:${account}:${activeOrganizationId}`
    : `crab:git-import:personal:${personalAccount}`;
  const createHref = activeOrganizationId
    ? `/-/repositories/new?${new URLSearchParams({ organization: activeOrganizationId })}`
    : "/-/repositories/new";

  return (
    <div className="mx-auto w-full max-w-3xl px-4 py-8 sm:px-6">
      <header className="border-b pb-4">
        <h1 className="text-2xl font-semibold">Import a repository</h1>
        <p className="mt-1 mb-0 text-sm text-muted-foreground">
          Crab copies branches, tags, and Git LFS files from an existing Git
          repository straight into your object storage. Starting fresh instead?{" "}
          <Link
            href={createHref}
            className="font-medium text-foreground underline underline-offset-4"
          >
            Create a new repository.
          </Link>
        </p>
      </header>
      <p className="mt-4 mb-0 text-xs text-muted-foreground italic">
        Required fields are marked with an asterisk (*).
      </p>
      {sharedOrgMode ? (
        directory.loading ? (
          <div className="mt-6 flex items-center gap-2 text-sm text-muted-foreground">
            <Spinner />
            <span>Loading import status…</span>
          </div>
        ) : (
          <ImportForm
            key={`shared:${activeOrganizationId}:${account}:${requestedJob}`}
            destination={owned.data}
            personalName={personalName}
            avatar={avatar}
            organizations={creatableOrganizations}
            selectedOrganization={activeMembership}
            onSelectOwner={setChosen}
            ownerLocked
            destinationError={owned.error}
            onRetryDestination={owned.retry}
            organizationId={activeOrganizationId}
            organizationName={activeOrganizationName}
            requestedJob={requestedJob}
            canStart={canStart}
            storageKey={storageKey}
            csrf={session.csrf ?? ""}
            draft={draft}
            onDraft={setDraft}
          />
        )
      ) : (
        <Result
          state={
            resolving ? { loading: true, retry: () => {} } : destinationState
          }
          timingLabel="Repository owner"
        >
          {(data) => (
            <ImportForm
              key={
                activeOrganizationId
                  ? `org:${activeOrganizationId}:${account}`
                  : `personal:${personalAccount}`
              }
              destination={data}
              personalName={personalName}
              avatar={avatar}
              organizations={creatableOrganizations}
              selectedOrganization={chosenOrganization}
              onSelectOwner={setChosen}
              ownerLocked={false}
              organizationId={activeOrganizationId}
              organizationName={activeOrganizationName}
              requestedJob={requestedJob}
              canStart
              storageKey={storageKey}
              csrf={session.csrf ?? ""}
              draft={draft}
              onDraft={setDraft}
            />
          )}
        </Result>
      )}
    </div>
  );
}
