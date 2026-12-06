import RepositorySecurity from "./security";
import {
  SettingsIcon,
  ShieldIcon,
  GitBranchIcon,
  ListChecksIcon,
  SlidersHorizontalIcon,
  UsersIcon,
  PlugIcon,
  WebhookIcon,
  KeyRoundIcon,
  UsersRoundIcon,
  AtSignIcon,
  HistoryIcon,
} from "lucide-react";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import {
  SettingsNav,
  type SettingsNavGroup,
} from "@/components/navigation/settings-nav";
import { Link } from "@/components/navigation/link";
import type { OrganizationView, Session } from "@/lib/contracts";
import { navigate, type Refs, type Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
import { DeployTokens } from "./deploy-tokens";
import RepositoryActivity from "@/features/activity";
import { GeneralSettings } from "./general";
import { MemberSettings } from "./members";
import { MentionSettings } from "./mentions";
import { BranchProtectionSettings } from "./protections";
import { IntegrationSettings } from "./integrations";
import { RepositoryProperties } from "../organizations/repository-properties";
import { RepositoryRulesets } from "./rulesets";
import { RepositoryTeamSettings } from "./team-access";
import { OutboundWebhooks } from "./webhooks";

type Section =
  | "security"
  | "activity"
  | "general"
  | "branches"
  | "properties"
  | "members"
  | "integrations"
  | "webhooks"
  | "deploy-tokens"
  | "rulesets"
  | "mentions"
  | "team-access";

export function Settings({
  repo,
  url,
  ownership,
  refs,
  csrf,
  section,
  identity,
  onDefaultChanged,
  onRepositoryChanged,
}: {
  repo: Repository;
  url: URL;
  ownership?: OrganizationView;
  refs: Refs;
  csrf: string;
  section: Section;
  identity: Session["user"];
  onDefaultChanged: () => void;
  onRepositoryChanged: () => void;
}) {
  const organization =
    identity && repo.can_admin ? repo.organization_id : undefined;
  const teamSection = section === "team-access";
  const items = [
    {
      id: "general",
      label: "General",
      Icon: SettingsIcon,
      show: repo.can_admin || repo.can_maintain,
    },
    { id: "security", label: "Security", Icon: ShieldIcon, show: true },
    { id: "activity", label: "Activity", Icon: HistoryIcon, show: true },
    {
      id: "branches",
      label: "Branches",
      Icon: GitBranchIcon,
      show: repo.can_admin,
    },
    {
      id: "rulesets",
      label: "Rulesets",
      Icon: ListChecksIcon,
      show: repo.can_admin,
    },
    {
      id: "properties",
      label: "Properties",
      Icon: SlidersHorizontalIcon,
      show: repo.can_admin && !!repo.organization_id,
    },
    { id: "members", label: "Members", Icon: UsersIcon, show: repo.can_admin },
    {
      id: "integrations",
      label: "Integrations",
      Icon: PlugIcon,
      show: repo.can_admin,
    },
    {
      id: "webhooks",
      label: "Webhooks",
      Icon: WebhookIcon,
      show: repo.can_admin,
    },
    {
      id: "deploy-tokens",
      label: "Deploy tokens",
      Icon: KeyRoundIcon,
      show: repo.can_admin && !!identity,
    },
    {
      id: "team-access",
      label: "Team access",
      Icon: UsersRoundIcon,
      show: repo.can_admin && ownership?.role === "owner",
    },
    {
      id: "mentions",
      label: "Team mentions",
      Icon: AtSignIcon,
      show: repo.can_admin,
    },
  ] satisfies (Omit<SettingsNavGroup<Section>["items"][number], "href"> & {
    show: boolean | undefined;
  })[];
  const sections = items
    .filter((item) => item.show)
    .map(({ id, label, Icon }) => ({
      id,
      label,
      Icon,
      href: repoHref(repo, {
        view: "settings",
        section: id === "general" ? undefined : id,
      }),
    }));
  const currentSection = sections.find((item) => item.id === section);
  return (
    <div className="settings-layout">
      <div className="settings-section-picker">
        <Select
          value={currentSection?.href ?? ""}
          onValueChange={(href) => {
            if (href) navigate(href);
          }}
        >
          <SelectTrigger
            aria-label="Repository settings section"
            className="w-full justify-between bg-card px-3 text-sm font-medium shadow-xs data-[size=default]:h-11"
          >
            <SelectValue placeholder="Choose a section" />
          </SelectTrigger>
          <SelectContent
            position="popper"
            align="start"
            collisionPadding={4}
            className="w-(--radix-select-trigger-width) border border-border"
          >
            {sections.map(({ id, label, href, Icon }) => (
              <SelectItem
                key={id}
                value={href}
                data-value={href}
                className="min-h-10 py-2 pr-8 pl-2.5"
              >
                <span className="inline-flex min-w-0 items-center gap-2">
                  <Icon
                    aria-hidden="true"
                    size={16}
                    className="size-4 shrink-0 text-muted-foreground"
                  />
                  <span className="truncate">{label}</span>
                </span>
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      </div>
      <div className="settings-nav">
        <strong>Settings</strong>
        <SettingsNav
          label="Repository settings"
          active={section}
          groups={[{ items: sections }]}
        />
      </div>
      {section === "security" ? (
        <RepositorySecurity repo={repo} refs={refs} url={url} />
      ) : section === "activity" ? (
        <RepositoryActivity repo={repo} />
      ) : !repo.can_admin && !(section === "general" && repo.can_maintain) ? (
        <div className="notice error" role="alert">
          Administrator access is required for these settings.
        </div>
      ) : section === "rulesets" ? (
        <RepositoryRulesets key={repo.id} repo={repo} csrf={csrf} />
      ) : section === "properties" && repo.organization_id ? (
        <section className="settings-content grid gap-4">
          <h2 className="text-lg font-semibold">Repository properties</h2>
          <RepositoryProperties key={repo.id} repo={repo} csrf={csrf} />
        </section>
      ) : section === "integrations" ? (
        <IntegrationSettings key={repo.id} repo={repo} csrf={csrf} />
      ) : section === "webhooks" ? (
        <OutboundWebhooks key={repo.id} repo={repo} csrf={csrf} />
      ) : section === "deploy-tokens" ? (
        <DeployTokens key={repo.id} repo={repo} csrf={csrf} />
      ) : teamSection ? (
        organization ? (
          <RepositoryTeamSettings
            repo={repo}
            organization={organization}
            csrf={csrf}
          />
        ) : (
          <div className="notice error" role="alert">
            <p>Team access settings are unavailable.</p>
          </div>
        )
      ) : section === "members" ? (
        repo.fork ? (
          <div className="notice">
            This fork inherits access from the source repository.{" "}
            {repo.forked_from && (
              <Link
                href={repoHref(repo.forked_from, {
                  view: "settings",
                  section: "members",
                })}
              >
                Manage source access
              </Link>
            )}
          </div>
        ) : (
          <MemberSettings
            key={repo.id}
            repo={repo}
            csrf={csrf}
            identity={identity}
          />
        )
      ) : section === "mentions" ? (
        <MentionSettings key={repo.id} repo={repo} csrf={csrf} />
      ) : section === "branches" ? (
        <BranchProtectionSettings
          key={repo.id}
          repo={repo}
          csrf={csrf}
          onRepositoryChanged={onRepositoryChanged}
        />
      ) : (
        <GeneralSettings
          repo={repo}
          refs={refs}
          csrf={csrf}
          onChanged={onDefaultChanged}
          onRepositoryChanged={onRepositoryChanged}
        />
      )}
    </div>
  );
}
