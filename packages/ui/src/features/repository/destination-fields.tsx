import { useEffect, useState, type ReactNode } from "react";
import {
  CheckIcon,
  GlobeIcon,
  LockIcon,
  TriangleDownIcon,
  XIcon,
} from "@primer/octicons-react";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import {
  Field,
  FieldError,
  FieldLabel,
  FieldLegend,
  FieldSet,
} from "@/components/ui/field";
import { RadioGroup, RadioGroupItem } from "@/components/ui/radio-group";
import { OrganizationAvatar, UserAvatar } from "@/components/ui/user-avatar";
import type { OrganizationMembershipEntry } from "@/features/organizations/choices";
import type { PropertyDefinition } from "@/features/organizations/property-fields";
import {
  useRequest,
  type Repository,
  type RepositoryVisibility,
} from "@/lib/api";
import type { AvatarConfig } from "@/lib/contracts";
import { cn } from "@/lib/utils";

export type Destination = {
  owner: string;
  default_branch: string;
  visibilities: [RepositoryVisibility, ...RepositoryVisibility[]];
  properties?: PropertyDefinition[];
};

export const DESCRIPTION_LIMIT = 350;

export const visibilityOptions = {
  public: {
    Icon: GlobeIcon,
    label: "Public",
    help: "Anyone can see and clone this repository. You choose who can commit.",
  },
  private: {
    Icon: LockIcon,
    label: "Private",
    help: "You choose who can see and commit to this repository.",
  },
} as const;

// Like GitHub, replace characters the server rejects instead of refusing them.
export function repositoryName(value: string) {
  return value.trim().replace(/[^A-Za-z0-9._-]+/g, "-");
}

export function validName(name: string) {
  return name.length > 0 && name.length <= 100 && name !== "." && name !== "..";
}

export function OwnerPicker({
  id,
  personal,
  avatar,
  organizations,
  selected,
  disabled = false,
  onSelect,
}: {
  id: string;
  personal: string;
  avatar: AvatarConfig | null;
  organizations: OrganizationMembershipEntry[];
  selected?: OrganizationMembershipEntry;
  disabled?: boolean;
  onSelect: (organization?: string) => void;
}) {
  const label = selected?.organization.name ?? personal;
  return (
    <DropdownMenu modal={false}>
      <DropdownMenuTrigger asChild>
        <Button
          id={id}
          type="button"
          variant="outline"
          disabled={disabled}
          aria-describedby={`${id}-value`}
          className="h-8 max-w-[min(100%,16rem)] justify-start gap-2 px-2.5"
        >
          {selected ? (
            <OrganizationAvatar
              id={selected.organization.id}
              avatar={selected.organization.avatar}
              size={18}
            />
          ) : (
            <UserAvatar name={personal} avatar={avatar} size={18} />
          )}
          <span id={`${id}-value`} className="min-w-0 truncate">
            {label}
          </span>
          <TriangleDownIcon aria-hidden="true" />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent
        align="start"
        className="w-64 max-w-(--radix-dropdown-menu-content-available-width)"
      >
        <DropdownMenuLabel>Choose an owner</DropdownMenuLabel>
        <DropdownMenuItem onSelect={() => onSelect(undefined)}>
          <UserAvatar name={personal} avatar={avatar} size={20} />
          <span className="min-w-0 flex-1 wrap-anywhere">{personal}</span>
          {!selected && <CheckIcon aria-label="Selected" />}
        </DropdownMenuItem>
        {organizations.length > 0 && (
          <>
            <DropdownMenuSeparator />
            <DropdownMenuLabel>Organizations</DropdownMenuLabel>
            {organizations.map((entry) => (
              <DropdownMenuItem
                key={entry.organization.id}
                onSelect={() => onSelect(entry.organization.id)}
              >
                <OrganizationAvatar
                  id={entry.organization.id}
                  avatar={entry.organization.avatar}
                  size={20}
                />
                <span className="min-w-0 flex-1 wrap-anywhere">
                  {entry.organization.name}
                </span>
                {selected?.organization.id === entry.organization.id && (
                  <CheckIcon aria-label="Selected" />
                )}
              </DropdownMenuItem>
            ))}
          </>
        )}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

export function OwnerField({
  htmlFor,
  children,
}: {
  htmlFor: string;
  children: ReactNode;
}) {
  return (
    <Field className="w-auto min-w-0 [&>button]:w-fit">
      <FieldLabel htmlFor={htmlFor}>
        Owner <span aria-hidden="true">*</span>
      </FieldLabel>
      {children}
    </Field>
  );
}

export function Availability({
  owner,
  label,
  name,
}: {
  owner: string;
  label: string;
  name: string;
}) {
  const [checked, setChecked] = useState(name);
  useEffect(() => {
    const timer = setTimeout(() => setChecked(name), 300);
    return () => clearTimeout(timer);
  }, [name]);
  const lookup = useRequest<{ repositories: Repository[] }>(
    validName(checked)
      ? `/api/repos?${new URLSearchParams({ owner, name: checked })}`
      : null,
  );
  if (checked !== name || !lookup.data) return null;
  const taken = lookup.data.repositories.length > 0;
  return (
    <p
      role="status"
      className={cn(
        "m-0 flex items-center gap-1.5 text-sm",
        taken ? "text-destructive" : "text-(--success)",
      )}
    >
      {taken ? <XIcon aria-hidden="true" /> : <CheckIcon aria-hidden="true" />}
      {taken ? (
        <span>
          The repository{" "}
          <strong>
            {label}/{name}
          </strong>{" "}
          already exists on this account.
        </span>
      ) : (
        <span>
          <strong>
            {label}/{name}
          </strong>{" "}
          is available.
        </span>
      )}
    </p>
  );
}

export function VisibilityFieldSet({
  idPrefix,
  visibilities,
  value,
  disabled,
  onChange,
  helpOverrides,
  unavailableError,
}: {
  idPrefix: string;
  visibilities: ReadonlyArray<RepositoryVisibility>;
  value?: RepositoryVisibility;
  disabled: boolean;
  onChange: (value: RepositoryVisibility) => void;
  helpOverrides?: Partial<Record<RepositoryVisibility, string>>;
  unavailableError?: string;
}) {
  const legendId = `${idPrefix}-visibility`;
  return (
    <FieldSet>
      <FieldLegend id={legendId} variant="label">
        Visibility <span aria-hidden="true">*</span>
      </FieldLegend>
      <RadioGroup
        aria-labelledby={legendId}
        value={value}
        disabled={disabled}
        className="gap-0 divide-y overflow-hidden rounded-md border"
        onValueChange={(next) => {
          onChange(next === "public" ? "public" : "private");
        }}
      >
        {visibilities.map((option) => {
          const id = `${idPrefix}-${option}`;
          const { Icon, label, help } = visibilityOptions[option];
          return (
            <label
              key={option}
              htmlFor={id}
              className={cn(
                "flex cursor-pointer items-start gap-3 px-3 py-3 transition-colors",
                value === option ? "bg-accent/50" : "hover:bg-accent/30",
                disabled && "cursor-not-allowed opacity-70",
              )}
            >
              <RadioGroupItem
                id={id}
                value={option}
                className="mt-1"
                aria-labelledby={`${id}-label`}
                aria-describedby={`${id}-help`}
              />
              <Icon
                size={24}
                className="shrink-0 text-muted-foreground"
                aria-hidden="true"
              />
              <span className="grid gap-0.5">
                <span id={`${id}-label`} className="text-sm font-semibold">
                  {label}
                </span>
                <span
                  id={`${id}-help`}
                  className="text-sm text-muted-foreground"
                >
                  {helpOverrides?.[option] ?? help}
                </span>
              </span>
            </label>
          );
        })}
      </RadioGroup>
      {unavailableError && <FieldError>{unavailableError}</FieldError>}
    </FieldSet>
  );
}
