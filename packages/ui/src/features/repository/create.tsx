import {
  recordStep,
  useWalkthrough,
} from "@/features/home/playground-progress";
import { useRef, useState, type ReactNode } from "react";
import {
  CheckIcon,
  InfoIcon,
  SearchIcon,
  TriangleDownIcon,
} from "@primer/octicons-react";
import { useMutation } from "@/components/discussion/mutations";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover";
import {
  Field,
  FieldDescription,
  FieldError,
  FieldGroup,
  FieldLabel,
  FieldLegend,
  FieldSeparator,
  FieldSet,
} from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import type { OrganizationMembershipEntry } from "@/features/organizations/choices";
import { useOrganizationDirectory } from "@/features/organizations/directory";
import {
  RepositoryPropertyFields,
  needsExplicitPropertyValues,
  type PropertyOverrides,
} from "@/features/organizations/property-fields";
import { navigate, useRequest, type RepositoryVisibility } from "@/lib/api";
import type { AvatarConfig, Session } from "@/lib/contracts";
import { repoHref } from "@/lib/repository-route";
import { cn } from "@/lib/utils";
import {
  Availability,
  DESCRIPTION_LIMIT,
  OwnerField,
  OwnerPicker,
  VisibilityFieldSet,
  repositoryName,
  validName,
  type Destination,
} from "./destination-fields";
import { GITIGNORE_TEMPLATES, LICENSE_TEMPLATES } from "./init-templates";

type RepositoryAddress = { id: string; owner: string; name: string };
type Submission = {
  request_id: string;
  name: string;
  description: string;
  visibility: RepositoryVisibility;
  properties?: PropertyOverrides;
  add_readme?: boolean;
  gitignore_template?: string;
  license_template?: string;
};
type Draft = { name: string; description: string };

const flavors = ["brave", "bright", "cosmic", "crisp", "fuzzy", "lucky"];
const places = ["harbor", "kelp", "lagoon", "pebble", "reef", "tide"];

function suggestName() {
  const [flavor, place] = crypto.getRandomValues(new Uint32Array(2));
  return `${flavors[flavor % flavors.length]}-${places[place % places.length]}`;
}

function recover(key: string): Submission | undefined {
  const raw = sessionStorage.getItem(key);
  if (raw === null) return;
  const data: unknown = JSON.parse(raw);
  if (typeof data !== "object" || data === null || Array.isArray(data))
    throw new Error(
      "The saved repository submission could not be read. Export it before discarding it.",
    );
  const value = data as { [key: string]: unknown };
  if (
    "format" in value ||
    typeof value.request_id !== "string" ||
    !/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(value.request_id) ||
    typeof value.name !== "string" ||
    typeof value.description !== "string" ||
    !["public", "private"].includes(String(value.visibility)) ||
    (value.properties !== undefined &&
      (typeof value.properties !== "object" ||
        value.properties === null ||
        Array.isArray(value.properties) ||
        !Object.values(value.properties).every(
          (value) =>
            typeof value === "string" ||
            typeof value === "boolean" ||
            (Array.isArray(value) &&
              value.every((value) => typeof value === "string")),
        ))) ||
    (value.add_readme !== undefined && typeof value.add_readme !== "boolean") ||
    [value.gitignore_template, value.license_template].some(
      (value) => value !== undefined && typeof value !== "string",
    )
  )
    throw new Error(
      "The saved repository submission could not be read. Its recovery record has been retained; export it before discarding it.",
    );
  return value as Submission;
}

function savedRepositoryRecord(key: string) {
  try {
    return sessionStorage.getItem(key) ?? "";
  } catch {
    return "Browser storage is unavailable.";
  }
}

function TemplatePicker({
  id,
  labelId,
  emptyLabel,
  pickerTitle,
  searchPlaceholder,
  selected,
  options,
  disabled,
  onSelect,
}: {
  id: string;
  labelId: string;
  emptyLabel: string;
  pickerTitle: string;
  searchPlaceholder: string;
  selected?: string;
  options: ReadonlyArray<{ value: string; label: string }>;
  disabled: boolean;
  onSelect: (value?: string) => void;
}) {
  const [open, setOpen] = useState(false);
  const [filter, setFilter] = useState("");
  const needle = filter.trim().toLowerCase();
  const filtered = needle
    ? options.filter(
        (item) =>
          item.label.toLowerCase().includes(needle) ||
          item.value.toLowerCase().includes(needle),
      )
    : options;
  const active = options.find((item) => item.value === selected);

  return (
    <Popover
      open={open}
      onOpenChange={(next) => {
        setOpen(next);
        if (!next) setFilter("");
      }}
    >
      <PopoverTrigger asChild>
        <Button
          id={id}
          type="button"
          variant="outline"
          size="default"
          className="h-8 max-w-64 shrink-0 justify-between gap-2 px-3 font-normal"
          aria-labelledby={labelId}
          aria-expanded={open}
          disabled={disabled}
        >
          <span className="truncate">{active?.label ?? emptyLabel}</span>
          <TriangleDownIcon aria-hidden="true" />
        </Button>
      </PopoverTrigger>
      <PopoverContent align="end" className="w-72 gap-0 p-0">
        <div className="border-b px-3 py-2 text-xs font-semibold text-foreground">
          {pickerTitle}
        </div>
        <div className="relative border-b p-2">
          <SearchIcon
            size={14}
            className="pointer-events-none absolute top-1/2 left-4.5 -translate-y-1/2 text-muted-foreground"
            aria-hidden="true"
          />
          <Input
            value={filter}
            placeholder={searchPlaceholder}
            aria-label={searchPlaceholder}
            className="h-7 pl-7 text-xs"
            autoFocus
            onChange={(event) => setFilter(event.target.value)}
          />
        </div>
        <div
          className="max-h-56 overflow-y-auto p-1"
          role="listbox"
          aria-label={pickerTitle}
        >
          {!needle && (
            <button
              type="button"
              role="option"
              aria-selected={!selected}
              className={cn(
                "flex w-full items-center gap-2 rounded-sm px-2 py-1.5 text-left text-sm transition-colors hover:bg-accent hover:text-accent-foreground",
                !selected && "font-medium",
              )}
              onClick={() => {
                onSelect(undefined);
                setOpen(false);
                setFilter("");
              }}
            >
              <span className="inline-flex w-4 shrink-0 items-center justify-center">
                {!selected && <CheckIcon size={14} aria-hidden="true" />}
              </span>
              <span className="truncate">{emptyLabel}</span>
            </button>
          )}
          {filtered.map((item) => {
            const isSelected = selected === item.value;
            return (
              <button
                key={item.value}
                type="button"
                role="option"
                aria-selected={isSelected}
                className={cn(
                  "flex w-full items-center gap-2 rounded-sm px-2 py-1.5 text-left text-sm transition-colors hover:bg-accent hover:text-accent-foreground",
                  isSelected && "bg-accent/50 font-medium",
                )}
                onClick={() => {
                  onSelect(item.value);
                  setOpen(false);
                  setFilter("");
                }}
              >
                <span className="inline-flex w-4 shrink-0 items-center justify-center">
                  {isSelected && <CheckIcon size={14} aria-hidden="true" />}
                </span>
                <span className="min-w-0 flex-1 wrap-anywhere">
                  {item.label}
                </span>
              </button>
            );
          })}
          {filtered.length === 0 && (
            <p className="px-2 py-3 text-center text-xs text-muted-foreground">
              No matching options
            </p>
          )}
        </div>
      </PopoverContent>
    </Popover>
  );
}

function RepositoryForm({
  destination,
  owner,
  organization,
  endpoint,
  account,
  csrf,
  draft,
  onDraft,
}: {
  destination: Destination;
  owner: ReactNode;
  organization?: string;
  endpoint: string;
  account: string;
  csrf: string;
  draft: Draft;
  onDraft: (draft: Draft) => void;
}) {
  const run = useWalkthrough();
  const key = `crab:repository-creation:${destination.owner}:${account}`;
  const [recovered] = useState(() => {
    try {
      return {
        value: recover(key),
        content: sessionStorage.getItem(key),
        error: undefined as string | undefined,
      };
    } catch (cause) {
      return {
        value: undefined,
        content: null,
        error:
          cause instanceof Error
            ? cause.message
            : "Repository recovery storage is unavailable.",
      };
    }
  });
  const checkpoint = useRef(recovered.content);
  const [attempt, setAttempt] = useState(recovered.value);
  const [name, setName] = useState(attempt?.name ?? draft.name);
  const [description, setDescription] = useState(
    attempt?.description ?? draft.description,
  );
  const [visibility, setVisibility] = useState(
    attempt?.visibility ?? destination.visibilities[0],
  );
  const [addReadme, setAddReadme] = useState(() =>
    attempt
      ? !!attempt.add_readme
      : account === "local" &&
        new URLSearchParams(location.search).get("readme") === "1",
  );
  const [gitignoreTemplate, setGitignoreTemplate] = useState(
    attempt?.gitignore_template,
  );
  const [licenseTemplate, setLicenseTemplate] = useState(
    attempt?.license_template,
  );
  const [properties, setProperties] = useState(attempt?.properties ?? {});
  const [suggestion] = useState(suggestName);
  const definitions = destination.properties ?? [];
  const propertyIds = Object.keys(properties);
  const availableProperties = Object.fromEntries(
    Object.entries(properties).filter(([id]) =>
      definitions.some((definition) => definition.id === id),
    ),
  );
  const hasUnavailable =
    propertyIds.length > Object.keys(availableProperties).length;
  const available = destination.visibilities.includes(visibility);
  const fields = {
    name: repositoryName(name),
    description: description.trim(),
    visibility,
    ...(addReadme ? { add_readme: true } : {}),
    ...(gitignoreTemplate ? { gitignore_template: gitignoreTemplate } : {}),
    ...(licenseTemplate ? { license_template: licenseTemplate } : {}),
  };
  const retry = Boolean(attempt);
  const incomplete =
    !retry && needsExplicitPropertyValues(definitions, availableProperties);
  const named = validName(fields.name);
  const label = organization ?? destination.owner;
  const mutation = useMutation(csrf, null);
  const [storageError, setStorageError] = useState<string | undefined>(
    recovered.error,
  );
  const edit = (next: Draft) => {
    setName(next.name);
    setDescription(next.description);
    onDraft(next);
  };
  return (
    <form
      className="mt-6"
      onSubmit={async (event) => {
        event.preventDefault();
        if (mutation.pending || mutation.rejected) return;
        if (!attempt && (!named || !available || incomplete)) return;
        if (recovered.error) {
          setStorageError(recovered.error);
          return;
        }
        const next = attempt ?? {
          ...fields,
          request_id: crypto.randomUUID(),
          ...(Object.keys(availableProperties).length
            ? { properties: availableProperties }
            : {}),
        };
        try {
          if (sessionStorage.getItem(key) !== checkpoint.current)
            throw new Error(
              "The saved repository submission changed. Reload before continuing.",
            );
          const serialized = JSON.stringify(next);
          sessionStorage.setItem(key, serialized);
          checkpoint.current = serialized;
        } catch {
          setStorageError(
            "The browser could not save this submission. Copy your input or allow site storage, then retry. No new changes were sent.",
          );
          return;
        }
        setAttempt(next);
        setProperties(next.properties ?? {});
        setStorageError(undefined);
        const created = await mutation.run<RepositoryAddress>(
          endpoint,
          "POST",
          next,
        );
        if (created) {
          try {
            if (sessionStorage.getItem(key) !== checkpoint.current)
              throw new Error("The saved repository submission changed.");
            sessionStorage.removeItem(key);
            checkpoint.current = null;
          } catch {
            setStorageError(
              "The repository was created, but its recovery record could not be cleared. Retry the original submission to confirm it.",
            );
            return;
          }
          const guided =
            created.owner === "local" &&
            run !== null &&
            new URLSearchParams(location.search).get("playground") === "1";
          if (guided && run) recordStep(run, "repository", created.name);
          navigate(repoHref(created), guided);
        }
      }}
    >
      <FieldGroup>
        <div className="grid gap-2">
          <div className="flex flex-wrap items-end gap-x-2 gap-y-3">
            {owner}
            <span
              className="hidden pb-1 text-xl leading-6 text-muted-foreground sm:block"
              aria-hidden="true"
            >
              /
            </span>
            <Field className="min-w-56 flex-1">
              <FieldLabel htmlFor="new-repository-name">
                Repository name <span aria-hidden="true">*</span>
              </FieldLabel>
              <Input
                id="new-repository-name"
                required
                autoComplete="off"
                autoFocus
                maxLength={100}
                value={name}
                disabled={mutation.pending || Boolean(attempt)}
                aria-describedby="new-repository-name-help"
                onChange={(event) =>
                  edit({ name: event.target.value, description })
                }
              />
            </Field>
          </div>
          {named && fields.name !== name.trim() && (
            <p className="flex items-center gap-1.5 text-sm text-muted-foreground">
              <InfoIcon aria-hidden="true" />
              <span>
                Your new repository will be created as{" "}
                <strong>{fields.name}</strong>.
              </span>
            </p>
          )}
          {named && (
            <Availability
              owner={destination.owner}
              label={label}
              name={fields.name}
            />
          )}
          {/^user-[0-9a-f]{32}$/i.test(destination.owner) && (
            <p className="flex items-start gap-1.5 text-sm text-muted-foreground">
              <InfoIcon className="mt-0.5" aria-hidden="true" />
              <span>
                Set a username in{" "}
                <Link
                  href="/-/settings/profile"
                  className="font-medium text-foreground underline underline-offset-4"
                >
                  Settings › Profile
                </Link>{" "}
                to create repositories under your username.
              </span>
            </p>
          )}
          <p
            id="new-repository-name-help"
            className="text-sm text-muted-foreground"
          >
            Great repository names are short and memorable. Need inspiration?
            How about{" "}
            <button
              type="button"
              className="font-semibold text-(--success) hover:underline"
              disabled={mutation.pending || Boolean(attempt)}
              onClick={() => edit({ name: suggestion, description })}
            >
              {suggestion}
            </button>
            ?
          </p>
        </div>
        <Field>
          <FieldLabel htmlFor="new-repository-description">
            Description (optional)
          </FieldLabel>
          <Input
            id="new-repository-description"
            maxLength={DESCRIPTION_LIMIT}
            value={description}
            disabled={mutation.pending || Boolean(attempt)}
            aria-describedby="new-repository-description-count"
            onChange={(event) =>
              edit({ name, description: event.target.value })
            }
          />
          <FieldDescription id="new-repository-description-count">
            {description.length}/{DESCRIPTION_LIMIT} characters
          </FieldDescription>
        </Field>
        <FieldSeparator />
        <VisibilityFieldSet
          idPrefix="new-repository"
          visibilities={destination.visibilities}
          value={visibility}
          disabled={mutation.pending || Boolean(attempt)}
          onChange={setVisibility}
          unavailableError={
            !available
              ? "Your saved visibility is no longer available. Choose an allowed visibility to continue."
              : undefined
          }
        />
        <FieldSet>
          <FieldLegend variant="label">
            Initialize this repository with
          </FieldLegend>
          <div className="divide-y rounded-md border">
            <div className="flex flex-wrap items-center justify-between gap-3 px-3 py-3">
              <div className="grid min-w-0 gap-0.5">
                <span
                  id="new-repository-readme-label"
                  className="text-sm font-semibold"
                >
                  Add README
                </span>
                <span className="text-sm text-muted-foreground">
                  READMEs can be used as longer descriptions.
                </span>
              </div>
              <div className="flex shrink-0 items-center gap-2">
                <span className="text-xs font-medium text-muted-foreground">
                  {addReadme ? "On" : "Off"}
                </span>
                <button
                  type="button"
                  role="switch"
                  aria-checked={addReadme}
                  aria-labelledby="new-repository-readme-label"
                  disabled={mutation.pending || Boolean(attempt)}
                  className={cn(
                    "relative inline-flex h-6 w-11 shrink-0 cursor-pointer items-center rounded-full border transition-colors outline-none focus-visible:border-ring focus-visible:ring-2 focus-visible:ring-ring/25 disabled:pointer-events-none disabled:opacity-50",
                    addReadme
                      ? "border-primary bg-primary"
                      : "border-border bg-muted",
                  )}
                  onClick={() => setAddReadme((value) => !value)}
                >
                  <span
                    className={cn(
                      "pointer-events-none inline-block size-4 rounded-full shadow-xs transition-transform",
                      addReadme
                        ? "translate-x-5.5 bg-primary-foreground"
                        : "translate-x-0.5 bg-foreground/60",
                    )}
                  />
                </button>
              </div>
            </div>
            <div className="flex flex-wrap items-center justify-between gap-3 px-3 py-3">
              <div className="grid min-w-0 gap-0.5">
                <span
                  id="new-repository-gitignore-label"
                  className="text-sm font-semibold"
                >
                  Add .gitignore
                </span>
                <span className="text-sm text-muted-foreground">
                  .gitignore tells git which files not to track.
                </span>
              </div>
              <TemplatePicker
                id="new-repository-gitignore"
                labelId="new-repository-gitignore-label"
                emptyLabel="No .gitignore"
                pickerTitle="Choose a .gitignore template"
                searchPlaceholder="Search templates"
                selected={gitignoreTemplate}
                options={GITIGNORE_TEMPLATES.map((name) => ({
                  value: name,
                  label: name,
                }))}
                disabled={mutation.pending || Boolean(attempt)}
                onSelect={setGitignoreTemplate}
              />
            </div>
            <div className="flex flex-wrap items-center justify-between gap-3 px-3 py-3">
              <div className="grid min-w-0 gap-0.5">
                <span
                  id="new-repository-license-label"
                  className="text-sm font-semibold"
                >
                  Add license
                </span>
                <span className="text-sm text-muted-foreground">
                  Licenses explain how others can use your code.
                </span>
              </div>
              <TemplatePicker
                id="new-repository-license"
                labelId="new-repository-license-label"
                emptyLabel="No license"
                pickerTitle="Choose a license"
                searchPlaceholder="Search licenses"
                selected={licenseTemplate}
                options={LICENSE_TEMPLATES.map(({ spdx, name }) => ({
                  value: spdx,
                  label: name,
                }))}
                disabled={mutation.pending || Boolean(attempt)}
                onSelect={setLicenseTemplate}
              />
            </div>
          </div>
        </FieldSet>
        {(definitions.length > 0 || hasUnavailable) && <FieldSeparator />}
        <RepositoryPropertyFields
          definitions={definitions}
          values={properties}
          onChange={setProperties}
          disabled={mutation.pending || Boolean(attempt)}
        />
        {hasUnavailable && (
          <Button
            type="button"
            variant="outline"
            className="self-start"
            disabled={mutation.pending || Boolean(attempt)}
            onClick={() => setProperties(availableProperties)}
          >
            Clear unavailable property values
          </Button>
        )}
        <FieldSeparator />
        <p className="flex items-start gap-2 text-sm text-muted-foreground">
          <InfoIcon className="mt-0.5" aria-hidden="true" />
          <span>
            You are creating a {visibility} repository{" "}
            {organization ? (
              <>
                in the <strong>{organization}</strong> organization
              </>
            ) : (
              "in your personal account"
            )}
            . Its default branch will be{" "}
            <code>{destination.default_branch}</code>
            {(addReadme || gitignoreTemplate || licenseTemplate) && (
              <>
                , initialized with{" "}
                {[
                  addReadme && "README.md",
                  gitignoreTemplate && `.gitignore (${gitignoreTemplate})`,
                  licenseTemplate && `LICENSE (${licenseTemplate})`,
                ]
                  .filter(Boolean)
                  .join(", ")}
              </>
            )}
            .
          </span>
        </p>
      </FieldGroup>
      {(storageError || mutation.error) && (
        <FieldError className="my-3">
          {storageError ?? mutation.error}
        </FieldError>
      )}
      {attempt && (
        <p className="my-3 text-sm" role="status">
          The original repository submission is retained. Retry it to confirm
          its outcome before changing these fields.
        </p>
      )}
      {mutation.rejected && (
        <Button
          type="button"
          variant="outline"
          onClick={() => {
            try {
              if (sessionStorage.getItem(key) !== checkpoint.current)
                throw new Error("The saved submission changed.");
              sessionStorage.removeItem(key);
              checkpoint.current = null;
              setAttempt(undefined);
              mutation.reset();
              setStorageError(undefined);
            } catch {
              setStorageError(
                "The rejected submission could not be cleared. Allow browser storage, then retry.",
              );
            }
          }}
        >
          Review repository inputs
        </Button>
      )}
      {recovered.error && (
        <div className="my-3 flex flex-wrap gap-2">
          <Button asChild variant="outline">
            <a
              download="crab-repository-submission.json"
              href={`data:application/json;charset=utf-8,${encodeURIComponent(savedRepositoryRecord(key))}`}
            >
              Export saved repository submission
            </a>
          </Button>
          <Button
            type="button"
            variant="outline"
            onClick={() => {
              try {
                sessionStorage.removeItem(key);
                window.location.reload();
              } catch {
                setStorageError(
                  "The saved submission could not be discarded. Allow browser storage, then retry.",
                );
              }
            }}
          >
            Discard saved repository submission
          </Button>
        </div>
      )}
      <div className="flex justify-end">
        <Button
          type="submit"
          disabled={
            (!attempt && (!named || !available || incomplete)) ||
            mutation.pending ||
            mutation.rejected
          }
        >
          {mutation.pending ? "Creating…" : "Create repository"}
        </Button>
      </div>
    </form>
  );
}

/** GitHub-style page for creating a repository owned by the viewer or an organization. */
export function NewRepository({
  session,
  avatar,
  url,
}: {
  session: Session;
  avatar: AvatarConfig | null;
  url: URL;
}) {
  const directory = useOrganizationDirectory();
  const organizations = (directory.data?.items ?? []).filter(
    (entry): entry is OrganizationMembershipEntry =>
      entry.kind === "member" && entry.can_create,
  );
  const [chosen, setChosen] = useState(
    () => url.searchParams.get("organization") ?? undefined,
  );
  const organization = organizations.find(
    (entry) => entry.organization.id === chosen,
  );
  // An organization from the URL waits for the directory. An ineligible
  // one falls back to the personal account instead of a failing request.
  const resolving = Boolean(chosen && !organization && directory.loading);
  const personal = useRequest<Destination>("/api/repos/creation");
  const endpoint = organization
    ? `/api/organizations/${encodeURIComponent(organization.organization.id)}/repositories/creation`
    : "/api/repos/creation";
  const owned = useRequest<Destination>(
    organization && !resolving ? endpoint : null,
  );
  const destination = organization ? owned : personal;
  const [draft, setDraft] = useState<Draft>({ name: "", description: "" });
  const personalName =
    personal.data?.owner ?? session.user?.name ?? "Personal account";
  const account =
    organization?.actor ??
    (session.user
      ? JSON.stringify([session.user.issuer, session.user.subject])
      : "local");
  const picker = (
    <OwnerField htmlFor="new-repository-owner">
      <OwnerPicker
        id="new-repository-owner"
        personal={personalName}
        avatar={avatar}
        organizations={organizations}
        selected={organization}
        onSelect={setChosen}
      />
    </OwnerField>
  );
  return (
    <div className="mx-auto w-full max-w-3xl px-4 py-8 sm:px-6">
      <header className="border-b pb-4">
        <h1 className="text-2xl font-semibold">Create a new repository</h1>
        <p className="mt-1 text-sm text-muted-foreground">
          A repository contains all project files, including the revision
          history. Already have a project repository elsewhere?{" "}
          <Link
            href="/-/repositories/import"
            className="font-medium text-foreground underline underline-offset-4"
          >
            Import a repository.
          </Link>
        </p>
      </header>
      <p className="mt-4 text-xs text-muted-foreground italic">
        Required fields are marked with an asterisk (*).
      </p>
      <Result
        state={resolving ? { loading: true, retry: () => {} } : destination}
        timingLabel="Repository owner"
      >
        {(data) => (
          <RepositoryForm
            key={`${data.owner}:${account}`}
            destination={data}
            owner={picker}
            organization={organization?.organization.name}
            endpoint={endpoint}
            account={account}
            csrf={session.csrf ?? ""}
            draft={draft}
            onDraft={setDraft}
          />
        )}
      </Result>
    </div>
  );
}
