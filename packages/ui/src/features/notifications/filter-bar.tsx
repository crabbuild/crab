import type { RefObject } from "react";
import {
  Building2Icon,
  CircleDotIcon,
  GitForkIcon,
  MailOpenIcon,
  UsersIcon,
  XIcon,
} from "lucide-react";
import { Link } from "@/components/navigation/link";
import { Button } from "@/components/ui/button";
import { FieldSelect } from "@/components/ui/field-select";
import { navigate } from "@/lib/api";
import type { Address } from "./actions";
import { inboxHref, isReason, kinds, reasons, type Criteria } from "./filters";

export function NotificationFilters({
  criteria,
  repositories,
  repositoryRef,
}: {
  criteria: Criteria;
  repositories: Address[];
  repositoryRef: RefObject<HTMLButtonElement | null>;
}) {
  const { view, repository, reason } = criteria;
  function titleOf(repo: Address) {
    return `${repo.owner}/${repo.name}`;
  }
  const filteredRepository = repositories.find(
    (repo) => repo.id === repository,
  );
  const chips = [
    criteria.repository && {
      key: "repository",
      label: filteredRepository
        ? titleOf(filteredRepository)
        : criteria.repository,
      name: "Clear repository filter",
      icon: GitForkIcon,
      href: inboxHref({ ...criteria, repository: undefined }),
    },
    criteria.organization && {
      key: "organization",
      label: criteria.organization,
      name: "Clear organization filter",
      icon: Building2Icon,
      href: inboxHref({ ...criteria, organization: undefined }),
    },
    criteria.kind && {
      key: "kind",
      label: kinds[criteria.kind],
      name: `Clear type filter (${kinds[criteria.kind]})`,
      icon: CircleDotIcon,
      href: inboxHref({ ...criteria, kind: undefined }),
    },
    criteria.author && {
      key: "author",
      label: criteria.author,
      name: "Clear author filter",
      icon: UsersIcon,
      href: inboxHref({ ...criteria, author: undefined }),
    },
    criteria.reason && {
      key: "reason",
      label: reasons[criteria.reason].label,
      name: "Clear reason filter",
      icon: reasons[criteria.reason].icon,
      href: inboxHref({ ...criteria, reason: undefined }),
    },
    criteria.view === "read" && {
      key: "read",
      label: "Read",
      name: "Clear read filter",
      icon: MailOpenIcon,
      href: inboxHref({ ...criteria, view: "all" }),
    },
  ].filter((item) => !!item);
  return (
    <div className="grid min-w-0 gap-3 rounded-lg border bg-muted/30 p-3 sm:p-4">
      <div className="flex min-w-0 flex-wrap items-end gap-3">
        <div className="grid min-w-0 max-w-full flex-1 gap-1.5 sm:max-w-xs">
          <label
            htmlFor="inbox-repository"
            className="text-xs font-medium text-muted-foreground"
          >
            Repository
          </label>
          <FieldSelect
            ref={repositoryRef}
            className="w-full"
            id="inbox-repository"
            value={repository ?? ""}
            onValueChange={(value) =>
              navigate(
                inboxHref({
                  ...criteria,
                  repository: value || undefined,
                }),
              )
            }
            options={[
              { value: "", label: "All repositories" },
              ...repositories.map((repo) => ({
                value: repo.id,
                label: titleOf(repo),
              })),
            ]}
          />
        </div>
        <div className="grid min-w-0 max-w-full flex-1 gap-1.5 sm:max-w-xs">
          <label
            htmlFor="inbox-reason"
            className="text-xs font-medium text-muted-foreground"
          >
            Reason
          </label>
          <FieldSelect
            id="inbox-reason"
            className="w-full"
            value={reason ?? ""}
            onValueChange={(value) => {
              navigate(
                inboxHref({
                  ...criteria,
                  reason: isReason(value) ? value : undefined,
                }),
              );
            }}
            options={[
              { value: "", label: "All reasons" },
              ...Object.entries(reasons).map(([value, { label }]) => ({
                value: value,
                label: label,
              })),
            ]}
          />
        </div>
      </div>
      {chips.length > 0 && (
        <div
          role="group"
          aria-label="Active notification filters"
          className="flex min-w-0 flex-wrap items-center gap-2 border-t pt-3"
        >
          {chips.map(({ key, label, name, icon: Icon, href }) => (
            <Button
              key={key}
              asChild
              variant="outline"
              size="sm"
              className="h-auto min-h-7 max-w-full gap-1.5 text-left"
            >
              <Link href={href} aria-label={name}>
                <Icon data-icon="inline-start" />
                <span className="min-w-0 truncate">{label}</span>
                <XIcon data-icon="inline-end" />
              </Link>
            </Button>
          ))}
          <Button asChild variant="ghost" size="sm" className="sm:ml-auto">
            <Link href={inboxHref({ view: view === "read" ? "all" : view })}>
              <XIcon data-icon="inline-start" />
              Clear filters
            </Link>
          </Button>
        </div>
      )}
    </div>
  );
}
