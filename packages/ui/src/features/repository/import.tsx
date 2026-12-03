import { useState } from "react";
import { Link } from "@/components/navigation/link";
import { Input } from "@/components/ui/input";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { GitImport, type ImportDraft } from "@/features/imports";
import type { OrganizationMembershipEntry } from "@/features/organizations/choices";
import { useOrganizationDirectory } from "@/features/organizations/directory";
import { navigate, useRequest } from "@/lib/api";
import type { AvatarConfig, Session } from "@/lib/contracts";
import { repoHref } from "@/lib/repository-route";
import {
  OwnerField,
  OwnerPicker,
  type Destination,
} from "./destination-fields";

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
  const [chosen, setChosen] = useState(requestedOrganization);
  const directory = useOrganizationDirectory();
  const memberships = (directory.data?.items ?? []).filter(
    (entry): entry is OrganizationMembershipEntry => entry.kind === "member",
  );
  const selected = memberships.find(
    (entry) => entry.organization.id === chosen,
  );
  const shared = Boolean(requestedJob);
  const organization = shared ? requestedOrganization : chosen;
  const personalAccount =
    session.mode === "local" || !session.user
      ? "local"
      : JSON.stringify([session.user.issuer, session.user.subject]);
  const account = selected?.actor ?? personalAccount;
  const [handoff, setHandoff] = useState<{
    organization?: string;
    account: string;
    draft: ImportDraft;
  }>();
  const personal = useRequest<Destination>(
    organization ? null : "/api/repos/creation",
  );
  const createHref = organization
    ? `/-/repositories/new?${new URLSearchParams({ organization })}`
    : "/-/repositories/new";
  return (
    <div className="mx-auto w-full max-w-3xl px-4 py-8 sm:px-6">
      <header className="border-b pb-4">
        <h1 id="import-repository-title" className="text-2xl font-semibold">
          Import a repository
        </h1>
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
      {directory.error && (
        <div role="alert">
          <p>{directory.error}</p>
          <Button variant="outline" onClick={directory.retry}>
            Retry repository owners
          </Button>
        </div>
      )}
      {organization && !directory.loading && !selected && (
        <p role="alert">
          Organization owner {organization} could not be verified. No new import
          can be started.
        </p>
      )}
      {organization && directory.loading ? (
        <p role="status" className="mt-6">
          <Spinner /> Loading repository owner…
        </p>
      ) : (
        <GitImport
          key={`${account}:${organization ?? "personal"}:${requestedJob ?? ""}`}
          account={account}
          csrf={session.csrf ?? ""}
          personal={!organization}
          standalone
          requestedJob={requestedJob}
          organization={
            organization
              ? {
                  id: organization,
                  name: selected?.organization.name ?? "Organization",
                  canStart: selected?.can_create ?? false,
                }
              : undefined
          }
          initialDraft={
            handoff &&
            handoff.account === account &&
            handoff.organization === organization
              ? handoff.draft
              : undefined
          }
          destinationPicker={(locked, draft) => (
            <OwnerField htmlFor="import-repository-owner">
              {organization && !selected ? (
                <Input
                  id="import-repository-owner"
                  value={`Organization ${organization}`}
                  readOnly
                  disabled
                />
              ) : (
                <OwnerPicker
                  id="import-repository-owner"
                  personal={
                    personal.data?.owner ??
                    session.user?.name ??
                    "Personal account"
                  }
                  avatar={avatar}
                  organizations={memberships.filter(
                    (entry) => entry.can_create,
                  )}
                  selected={selected}
                  disabled={shared || locked}
                  onSelect={(next) => {
                    if (next === chosen) return;
                    // The new owner must load its own policy and recovery record.
                    // Carry only the editable fields common to both destinations.
                    const nextAccount =
                      memberships.find(
                        (entry) => entry.organization.id === next,
                      )?.actor ?? personalAccount;
                    setHandoff({
                      organization: next,
                      account: nextAccount,
                      draft,
                    });
                    setChosen(next);
                  }}
                />
              )}
            </OwnerField>
          )}
          onImported={(repo) => navigate(repoHref(repo))}
        />
      )}
    </div>
  );
}
