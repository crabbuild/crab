import { chooseSelectOption } from "./select";
import { expect, test, type Page } from "@playwright/test";
import {
  expectNoAccessibilityViolations,
  selectDarkTheme,
} from "./accessibility";
import type {
  ReviewRoutingSettings,
  TeamMember,
  TeamHierarchyRequest,
  TeamPolicy,
  TeamSubmission,
  TeamView,
  TeamIdentityGroupRequest,
  TeamIdentityGroupStatus,
  TeamProvisioningDiagnostics,
  TeamProvisioningTarget,
} from "@/lib/contracts";
import { openRecovery, recoveryChip } from "./recovery";
const id = "01900000-0000-7000-8000-000000000010";
const alice = "01900000-0000-7000-8000-000000000011";
const bob = "01900000-0000-7000-8000-000000000012";
const root = `/-/organizations/${id}`;

test("owners can review and change a parent team and browse inherited grants", async ({
  page,
}) => {
  const state = await fixture(page);
  const parent = "01900000-0000-7000-8000-000000000016";
  const child = "01900000-0000-7000-8000-000000000017";
  const other = "01900000-0000-7000-8000-000000000018";
  for (const [id, name, parentId] of [
    [parent, "Engineering", undefined],
    [child, "Infrastructure", parent],
    [other, "Support", undefined],
  ] as const) {
    state.teams.push({
      team: {
        id,
        name,
        parent: parentId,
        description: "",
        visibility: "closed",
        created_at_ms: 1,
        updated_at_ms: 1,
        version: 1,
      },
      role: "maintainer",
      can_manage: true,
    });
    state.members.set(id, []);
  }
  await page.setViewportSize({ width: 390, height: 850 });
  await page.goto(`${root}?tab=teams&team=${parent}&view=children`);
  await page.getByRole("link", { name: "Infrastructure" }).click();
  await expect(
    page.getByRole("link", { name: "Engineering", exact: true }),
  ).toBeVisible();
  const teamNav = page.getByRole("navigation", { name: "Team", exact: true });
  await teamNav.getByRole("link", { name: "Repositories" }).click();
  await expect(page.getByText("Write · Inherited")).toBeVisible();
  await teamNav.getByRole("link", { name: "Settings" }).click();
  await page.getByRole("button", { name: "Parent team", exact: true }).click();
  await page
    .getByRole("searchbox", { name: "Search parent teams" })
    .fill("support");
  await page.getByRole("button", { name: "Support" }).click();
  await page.getByRole("button", { name: "Review parent change" }).click();
  await expect(
    page.getByRole("dialog", { name: "Change parent team" }),
  ).toContainText("inherit repository roles from Support");
  expect(state.writes).toHaveLength(0);
  await page.getByRole("button", { name: "Confirm parent change" }).click();
  await expect(page.getByRole("link", { name: "Support" })).toBeVisible();
  expect(state.writes[0].body.command).toEqual({
    kind: "reparent",
    team: child,
    version: 1,
    parent: other,
  });

  await page.getByRole("link", { name: "All teams" }).click();
  await page.getByRole("button", { name: "New team" }).click();
  await page.getByRole("textbox", { name: "Team name" }).fill("DNS");
  await chooseSelectOption(
    page.getByRole("combobox", { name: "Team visibility" }),
    "closed",
  );
  await page.getByRole("button", { name: "Parent team", exact: true }).click();
  await page.getByRole("button", { name: "Infrastructure" }).click();
  await page.getByRole("button", { name: "Create team", exact: true }).click();
  await page.getByRole("link", { name: "DNS", exact: true }).click();
  await expect(
    page.getByRole("link", { name: "Infrastructure" }),
  ).toBeVisible();
  expect(state.writes[1].body.command).toMatchObject({
    kind: "create",
    name: "DNS",
    parent: child,
  });
});

test("team maintainers send and review hierarchy requests from separate accounts", async ({
  page,
}) => {
  const state = await fixture(page);
  const parent = "01900000-0000-7000-8000-000000000020";
  const child = "01900000-0000-7000-8000-000000000021";
  for (const [id, name] of [
    [parent, "Engineering"],
    [child, "Infrastructure"],
  ]) {
    state.teams.push({
      team: {
        id,
        name,
        version: 1,
        visibility: "closed",
        description: "",
        created_at_ms: 1,
        updated_at_ms: 1,
      },
      role: "maintainer",
      can_manage: true,
    });
    state.members.set(id, []);
  }
  state.bobTeams.add(child);
  state.account = "bob";
  await page.setViewportSize({ width: 390, height: 850 });
  await page.goto(`${root}?tab=teams&team=${child}&view=settings`);
  await page.getByRole("button", { name: "Parent team", exact: true }).click();
  await page
    .getByRole("button", { name: "Engineering Approval required" })
    .click();
  await page.getByRole("button", { name: "Review parent change" }).click();
  await expect(
    page.getByRole("dialog", { name: "Change parent team request" }),
  ).toContainText("A parent team maintainer must approve");
  await page.getByRole("button", { name: "Send request" }).click();
  await page.getByRole("link", { name: "View team requests" }).click();
  await expect(page.getByText("Awaiting approval")).toBeVisible();
  expect(
    state.teams.find(({ team }) => team.id === child)?.team.parent,
  ).toBeUndefined();

  state.account = "alice";
  await page.goto("/-/notifications");
  const teamRequests = page.getByRole("link", {
    name: "Team requests",
    exact: true,
  });
  await teamRequests.click();
  await expect(teamRequests).toHaveAttribute("aria-current", "page");
  await expect(
    page.getByText("Infrastructure under Engineering"),
  ).toBeVisible();
  await page
    .getByRole("link", {
      name: "Review request for Infrastructure in Crab engineering",
    })
    .click();
  await expect(page).toHaveURL(
    new RegExp(`request=${state.writes[0].body.request_id}$`),
  );
  await page.getByRole("button", { name: "Approve", exact: true }).click();
  await expect(
    page.getByText("This team request is no longer pending."),
  ).toBeVisible();
  expect(state.teams.find(({ team }) => team.id === child)?.team.parent).toBe(
    parent,
  );
  expect(state.writes.map(({ body }) => body.command.kind)).toEqual([
    "propose_hierarchy",
    "decide_hierarchy",
  ]);
  expect(state.writes[1].body.command).toEqual({
    kind: "decide_hierarchy",
    team: child,
    request: state.writes[0].body.request_id,
    decision: "approve",
  });
  await page.goto("/-/notifications?tab=team-requests");
  await expect(page.getByText("No incoming team requests.")).toBeVisible();
});

async function fixture(page: Page, local = false) {
  const state: {
    teams: TeamView[];
    syncEnabled: boolean;
    canLink: boolean;
    groups: Map<string, NonNullable<TeamIdentityGroupStatus["group"]>>;
    groupWrites: {
      body: TeamIdentityGroupRequest;
      wire: string;
      path: string;
    }[];
    lostGroup: boolean;
    groupHolds: Promise<void>[];
    groupReplyCount: number;
    signIn: string;
    provisioning: TeamProvisioningDiagnostics | null;
    appliedRevision?: number;
    provisioningReplies: ("pending" | "lost" | "mismatch")[];
    provisioningWrites: {
      body: TeamProvisioningTarget;
      wire: string;
      path: string;
    }[];
    projectionEffects: Set<string>;
    members: Map<string, TeamMember[]>;
    writes: { body: TeamSubmission; cancel: boolean; path: string }[];
    policy: TeamPolicy;
    reviewRouting: Map<string, ReviewRoutingSettings>;
    lost: boolean;
    denied: boolean;
    revoked: boolean;
    conflict: boolean;
    account: string;
    bobTeams: Set<string>;
    hierarchy: (TeamHierarchyRequest & { sender: string })[];
  } = {
    teams: [],
    syncEnabled: false,
    canLink: true,
    groups: new Map(),
    groupWrites: [],
    lostGroup: false,
    groupHolds: [],
    groupReplyCount: 0,
    signIn: "01900000-0000-7000-8000-000000000090",
    provisioning: null,
    provisioningReplies: [],
    provisioningWrites: [],
    projectionEffects: new Set(),
    members: new Map(),
    writes: [],
    policy: { version: 1, member_creation: true },
    reviewRouting: new Map(),
    lost: false,
    denied: false,
    revoked: false,
    conflict: false,
    account: "alice",
    bobTeams: new Set(),
    hierarchy: [],
  };
  const receipts = new Map<
    string,
    { outcome: "applied" | "cancelled"; id: string }
  >();
  const groupReceipts = new Map<string, string>();
  const profile = (actor: string) => ({
    id: actor,
    name: actor === alice ? "Alice" : "Bob",
    handle: actor === alice ? "alice" : "bob",
  });
  const isBob = () => state.bobTeams.size > 0 && state.account === "bob";
  const currentView = (view: TeamView): TeamView =>
    isBob()
      ? {
          ...view,
          can_manage: state.bobTeams.has(view.team.id),
          role: state.bobTeams.has(view.team.id) ? "maintainer" : null,
        }
      : view;
  const visibleRequests = () =>
    state.hierarchy.map(({ sender, ...request }) => ({
      ...request,
      can_review: sender !== state.account,
      can_approve: sender !== state.account,
      can_withdraw: sender === state.account,
    }));
  await page.route("**/api/**", async (route) => {
    const request = route.request(),
      url = new URL(request.url()),
      path = url.pathname;
    const base = `/api/organizations/${id}`;
    if (path === "/api/session")
      return route.fulfill({
        json: {
          authenticated: true,
          sign_in_id: local ? null : state.signIn,
          mode: local ? "local" : "oidc",
          csrf: local ? null : "csrf",
          user: local
            ? null
            : {
                issuer: "https://identity.example",
                subject: state.account,
                name: state.account,
              },
        },
      });
    if (path === "/api/repos")
      return route.fulfill({ json: { repositories: [] } });
    if (path === "/api/notifications/unread")
      return route.fulfill({ json: { unread: false } });
    if (path === "/api/notifications")
      return route.fulfill({ json: { items: [], next: null } });
    if (path === "/api/notifications/team-requests") {
      if (state.revoked)
        return route.fulfill({ json: { items: [], next: null } });
      const items = visibleRequests()
        .filter((request) => request.can_review)
        .map((request) => ({
          organization: id,
          organization_name: "Crab engineering",
          request,
        }));
      return route.fulfill({ json: { items, next: null } });
    }
    if (path === base) {
      if (state.revoked)
        return route.fulfill({
          status: 404,
          json: { error: { message: "Organization not found" } },
        });
      return route.fulfill({
        json: {
          organization: {
            id,
            name: "Crab engineering",
            description: "Repository collaboration",
            version: 1,
            created_at_ms: 1,
            updated_at_ms: 1,
          },
          actor: isBob() ? bob : alice,
          role: isBob() ? "member" : "owner",
        },
      });
    }
    if (path === `${base}/members`)
      return route.fulfill({
        json: { items: [], next: null, revision: 1, can_manage: true },
      });
    if (path === `${base}/teams/commands` || path === `${base}/teams/cancel`) {
      expect(request.headers()["x-csrf-token"]).toBe(local ? "" : "csrf");
      const body = request.postDataJSON() as TeamSubmission,
        cancel = path.endsWith("/cancel");
      state.writes.push({ body, cancel, path });
      let receipt = receipts.get(body.request_id);
      if (body.command.kind === "edit")
        expect(Object.keys(body.command).sort()).toEqual(
          [
            "kind",
            "team",
            "version",
            "name",
            "description",
            "visibility",
          ].sort(),
        );
      const command = body.command,
        target =
          command.kind === "create"
            ? body.request_id
            : command.kind === "policy"
              ? id
              : command.team;
      if (!receipt && cancel) receipt = { outcome: "cancelled", id: target };
      if (!receipt && state.denied)
        return route.fulfill({
          status: 403,
          json: { error: { message: "Team permission changed" } },
        });
      if (!receipt && state.conflict && command.kind === "edit") {
        const current = state.teams.find(
          (view) => view.team.id === command.team,
        )!;
        current.team = {
          ...current.team,
          name: "Saved elsewhere",
          description: "Another maintainer changed this",
          version: current.team.version + 1,
        };
        state.conflict = false;
        return route.fulfill({
          status: 409,
          headers: { "X-Crab-Write-Outcome": "rejected" },
          json: { error: { code: "conflict", message: "Team changed" } },
        });
      }
      if (!receipt) {
        if (command.kind === "create") {
          state.teams.push({
            team: {
              id: target,
              name: command.name,
              description: command.description,
              visibility: command.visibility,
              parent: command.parent,
              version: 1,
              created_at_ms: 1,
              updated_at_ms: 1,
            },
            role: "maintainer",
            can_manage: true,
          });
          state.members.set(target, [
            {
              actor: alice,
              role: "maintainer",
              version: 1,
              profile: profile(alice),
            },
          ]);
        } else if (command.kind === "edit") {
          const current = state.teams.find((view) => view.team.id === target)!;
          current.team = {
            ...current.team,
            ...command,
            version: current.team.version + 1,
          };
        } else if (command.kind === "reparent") {
          const current = state.teams.find((view) => view.team.id === target)!;
          current.team.parent = command.parent ?? undefined;
          current.team.version += 1;
        } else if (command.kind === "propose_hierarchy") {
          const child = state.teams.find(
            (view) => view.team.id === command.team,
          )!.team;
          const parent = state.teams.find(
            (view) => view.team.id === command.parent,
          )!.team;
          state.hierarchy.push({
            id: body.request_id,
            child: child.id,
            child_name: child.name,
            parent: parent.id,
            parent_name: parent.name,
            side: command.side,
            sender: state.account,
            can_review: false,
            can_approve: false,
            can_withdraw: false,
          });
        } else if (command.kind === "decide_hierarchy") {
          const offered = state.hierarchy.find(
            (request) => request.id === command.request,
          )!;
          state.hierarchy = state.hierarchy.filter(
            (request) => request.id !== offered.id,
          );
          if (command.decision === "approve") {
            const child = state.teams.find(
              (view) => view.team.id === offered.child,
            )!.team;
            child.parent = offered.parent;
            child.version++;
          }
        } else if (command.kind === "member") {
          const members = state.members.get(target)!;
          const current = members.find(
            (member) => member.actor === command.member,
          );
          if (current) {
            current.role = command.role;
            current.version += 1;
          } else
            members.push({
              actor: command.member,
              role: command.role,
              version: 1,
              profile: profile(command.member),
            });
          state.teams.find((view) => view.team.id === target)!.team.version +=
            1;
        } else if (command.kind === "review_routing") {
          state.reviewRouting.set(target, {
            version: command.version + 1,
            algorithm: command.algorithm,
            reviewers: command.reviewers,
            excluded:
              command.excluded ??
              state.reviewRouting.get(target)?.excluded ??
              [],
            options: command.options ??
              state.reviewRouting.get(target)?.options ?? {
                count_existing: false,
                keep_team: false,
              },
          });
        } else if (command.kind === "delete")
          state.teams = state.teams.filter((view) => view.team.id !== target);
        else
          state.policy = {
            member_creation: command.member_creation,
            version: state.policy.version + 1,
          };
        receipt = { outcome: "applied", id: target };
      }
      receipts.set(body.request_id, receipt);
      if (state.lost) {
        state.lost = false;
        return route.abort("failed");
      }
      return route.fulfill({ json: receipt });
    }
    if (
      state.revoked &&
      path.startsWith(`${base}/teams`) &&
      !(request.method() === "PUT" && path.endsWith("/identity-group")) &&
      !(request.method() === "POST" && path.endsWith("/identity-group/retry"))
    )
      return route.fulfill({
        status: 404,
        json: { error: { message: "Team not found" } },
      });
    const routingTeam = new RegExp(
      `^${base}/teams/([^/]+)/review-routing$`,
    ).exec(path)?.[1];
    if (routingTeam) {
      if (!state.teams.some((view) => view.team.id === routingTeam))
        return route.fulfill({
          status: 404,
          json: { error: { message: "Team not found" } },
        });
      return route.fulfill({
        json: state.reviewRouting.get(routingTeam) ?? {
          version: 0,
          algorithm: "disabled",
          reviewers: 1,
          excluded: [],
          options: { count_existing: false, keep_team: false },
        },
      });
    }
    if (path === `${base}/teams/policy`)
      return route.fulfill({ json: state.policy });
    if (path === `${base}/teams/hierarchy-requests`) {
      const team = url.searchParams.get("team");
      const id = url.searchParams.get("request");
      const items = visibleRequests()
        .filter(
          (request) =>
            !team || request.child === team || request.parent === team,
        )
        .filter((request) => !id || request.id === id);
      return route.fulfill({ json: { items, next: null } });
    }
    if (path === `${base}/teams`)
      return route.fulfill({
        json: {
          items: state.teams
            .filter(
              (view) =>
                !url.searchParams.has("parent") ||
                view.team.parent === url.searchParams.get("parent"),
            )
            .filter((view) =>
              view.team.name
                .toLowerCase()
                .includes((url.searchParams.get("search") ?? "").toLowerCase()),
            )
            .map((view) => ({
              ...currentView(view),
              members: state.members
                .get(view.team.id)!
                .filter((member) => member.role).length,
            })),
          next: null,
          revision: 1,
          can_create: true,
        },
      });
    const match = new RegExp(
      `^${base}/teams/([^/]+)(?:/(members|candidates|identity-group(?:/retry)?|repositories))?$`,
    ).exec(path);
    if (match) {
      const team = match[1],
        view = state.teams.find((view) => view.team.id === team);
      if (!view)
        return route.fulfill({
          status: 404,
          json: { error: { message: "Team not found" } },
        });
      if (!match[2]) return route.fulfill({ json: currentView(view) });
      if (match[2] === "repositories") {
        return route.fulfill({
          json: {
            repositories: view.team.parent
              ? [
                  {
                    id: "01900000-0000-7000-8000-000000000015",
                    owner: "engineering",
                    name: "network",
                    description: "",
                    visibility: "private",
                    team_access: "write",
                    team_access_inherited: true,
                  },
                ]
              : [],
            next: null,
          },
        });
      }
      if (match[2] === "identity-group/retry") {
        expect(request.method()).toBe("POST");
        expect(request.headers()["x-csrf-token"]).toBe("csrf");
        const target = request.postDataJSON() as TeamProvisioningTarget;
        state.provisioningWrites.push({
          body: target,
          wire: request.postData()!,
          path,
        });
        if (state.revoked || !state.canLink)
          return route.fulfill({
            status: 403,
            headers: { "X-Crab-Write-Outcome": "rejected" },
            json: { error: { message: "Owner access changed" } },
          });
        const current =
          state.provisioning?.state === "available"
            ? state.provisioning.target
            : null;
        if (JSON.stringify(current) !== JSON.stringify(target))
          return route.fulfill({ json: { state: "superseded", target } });
        const reply = state.provisioningReplies.shift();
        if (reply === "pending")
          return route.fulfill({ json: { state: "pending", target } });
        if (reply === "mismatch")
          return route.fulfill({
            json: {
              state: "applied",
              target: {
                ...target,
                projection_revision: target.projection_revision + 1,
              },
            },
          });
        state.projectionEffects.add(JSON.stringify(target));
        state.appliedRevision = target.projection_revision;
        if (state.provisioning?.state === "available")
          state.provisioning = {
            ...state.provisioning,
            pending: false,
            failure: null,
          };
        if (reply === "lost") return route.abort("failed");
        return route.fulfill({ json: { state: "applied", target } });
      }
      if (match[2] === "identity-group") {
        if (request.method() === "PUT") {
          expect(request.headers()["x-csrf-token"]).toBe("csrf");
          const input = request.postDataJSON() as TeamIdentityGroupRequest;
          const wire = request.postData()!;
          state.groupWrites.push({ body: input, wire, path });
          const prior = groupReceipts.get(input.request_id);
          if (prior) {
            expect(wire).toBe(prior);
            return route.fulfill({ json: { state: "applied" } });
          }
          if (state.denied || state.revoked)
            return route.fulfill({
              status: 403,
              headers: { "X-Crab-Write-Outcome": "rejected" },
              json: { error: { message: "Owner access changed" } },
            });
          expect(input.version).toBe(view.team.version);
          view.team.version += 1;
          if (input.change.kind === "link") {
            state.groups.set(team, {
              id: input.change.group,
              name: "Release engineers",
              generation: input.request_id,
              enrollment: input.change.enrollment,
            });
            state.members.set(team, [
              { actor: bob, role: "member", version: 1, profile: profile(bob) },
            ]);
          } else {
            expect(input.change.generation).toBe(
              state.groups.get(team)?.generation,
            );
            state.groups.delete(team);
            state.members.set(team, []);
          }
          groupReceipts.set(input.request_id, wire);
          const hold = state.groupHolds.shift();
          if (hold) await hold;
          state.groupReplyCount += 1;
          if (state.lostGroup) {
            state.lostGroup = false;
            return route.abort("failed");
          }
          return route.fulfill({ json: { state: "applied" } });
        }
        return route.fulfill({
          json: {
            group: state.groups.get(team) ?? null,
            version: view.team.version,
            can_link: state.canLink,
            enabled: state.syncEnabled,
            applied_revision: state.groups.has(team)
              ? (state.appliedRevision ?? 1)
              : null,
            applied_at_ms: state.groups.has(team) ? 1700000000000 : null,
            diagnostics: state.provisioning ?? {
              state: "available",
              desired_group_revision: state.groups.has(team) ? 1 : null,
              desired_projection_revision: state.groups.has(team) ? 1 : null,
              target: null,
              pending: false,
              failure: null,
            },
          },
        });
      }
      const members = state.members.get(team)!;
      const items =
        match[2] === "members"
          ? members.filter((member) => member.role)
          : [alice, bob].map(
              (actor) =>
                members.find((member) => member.actor === actor) ?? {
                  actor,
                  role: null,
                  version: 0,
                  profile: profile(actor),
                },
            );
      return route.fulfill({
        json: {
          items,
          next: null,
          revision: 1,
          can_manage: !state.groups.has(team),
        },
      });
    }
    return route.fulfill({
      status: 404,
      json: { error: { message: "Missing fixture route" } },
    });
  });
  return state;
}
async function create(page: Page, name = "Platform") {
  await page.getByRole("button", { name: "New team", exact: true }).click();
  await page.getByLabel("Team name", { exact: true }).fill(name);
  await page
    .getByLabel("Description", { exact: true })
    .fill("Repository maintainers");
  await page.getByRole("button", { name: "Create team", exact: true }).click();
}
test("organization owners link and unlink a provisioned group from team settings", async ({
  page,
}) => {
  const state = await fixture(page);
  state.syncEnabled = true;
  await page.goto(`${root}?tab=teams`);
  await create(page);
  await page.getByRole("link", { name: "Open team", exact: true }).click();
  const nav = page.getByRole("navigation", { name: "Team", exact: true });
  await nav.getByRole("link", { name: "Settings" }).click();
  const group = page.getByRole("region", { name: "Identity provider group" });
  await group
    .getByLabel("SCIM group ID")
    .fill("01900000-0000-7000-8000-000000000018");
  await group
    .getByRole("radio", { name: "Sync existing organization members" })
    .check();
  await group
    .getByRole("button", { name: "Link group and replace roster" })
    .click();
  await expect(group.getByText("Release engineers")).toBeVisible();
  await nav.getByRole("link", { name: "Members" }).click();
  await expect(
    page.getByRole("link", { name: "Bob", exact: true }),
  ).toBeVisible();
  await expect(page.getByRole("button", { name: "Add a member" })).toHaveCount(
    0,
  );
  await nav.getByRole("link", { name: "Settings" }).click();
  const first = state.groupWrites[0].body;
  await group
    .getByRole("button", { name: "Enroll group members", exact: true })
    .click();
  state.canLink = false;
  await group.getByRole("button", { name: "Refresh group status" }).click();
  await expect(
    group.getByRole("button", { name: "Confirm managed enrollment" }),
  ).toBeDisabled();
  state.canLink = true;
  state.syncEnabled = false;
  await group.getByRole("button", { name: "Refresh group status" }).click();
  await expect(
    group.getByRole("button", { name: "Confirm managed enrollment" }),
  ).toBeDisabled();
  state.syncEnabled = true;
  await group.getByRole("button", { name: "Refresh group status" }).click();
  await expect(
    group.getByRole("button", { name: "Confirm managed enrollment" }),
  ).toBeEnabled();
  await group
    .getByRole("button", { name: "Confirm managed enrollment" })
    .click();
  await expect(
    group.getByText("Managed enrollment can add group members", {
      exact: false,
    }),
  ).toBeVisible();
  expect(state.groupWrites[1].body.request_id).not.toBe(first.request_id);
  expect(state.groupWrites[1].body.change).toEqual({
    kind: "link",
    group: "01900000-0000-7000-8000-000000000018",
    enrollment: "enroll_members",
  });
  await group.getByRole("button", { name: "Unlink group" }).click();
  await group.getByRole("button", { name: "Clear roster and unlink" }).click();
  await expect(group.getByLabel("SCIM group ID")).toBeVisible();
  expect(state.groupWrites[2].body.change).toEqual({
    kind: "unlink",
    generation: state.groupWrites[1].body.request_id,
  });
  await expectNoAccessibilityViolations(page);
});

async function pendingProjection(page: Page) {
  const state = await fixture(page);
  state.syncEnabled = true;
  await page.goto(`${root}?tab=teams`);
  await create(page);
  await page.getByRole("link", { name: "Platform", exact: true }).click();
  await page
    .getByRole("navigation", { name: "Team", exact: true })
    .getByRole("link", { name: "Settings" })
    .click();
  const group = page.getByRole("region", { name: "Identity provider group" });
  await group
    .getByLabel("SCIM group ID")
    .fill("01900000-0000-7000-8000-000000000018");
  await group
    .getByRole("radio", { name: "Enroll group members", exact: true })
    .check();
  await group
    .getByRole("button", { name: "Link group and replace roster" })
    .click();
  await expect(
    group.getByText("Release engineers", { exact: true }),
  ).toBeVisible();
  const binding = state.groups.get(state.teams[0].team.id)!;
  const target: TeamProvisioningTarget = {
    group: binding.id,
    generation: binding.generation,
    projection_revision: 7,
  };
  state.provisioning = {
    state: "available",
    desired_group_revision: 4,
    desired_projection_revision: 7,
    target,
    pending: true,
    failure: { code: "authority_unavailable", at: 1700000000 },
  };
  await group.getByRole("button", { name: "Refresh group status" }).click();
  await expect(group.getByLabel("Provisioning diagnostics")).toContainText(
    "Desired group revision: 4",
  );
  return { state, group, target };
}

test("native applied state survives unavailable or unprepared issuer diagnostics", async ({
  page,
}) => {
  const { state, group } = await pendingProjection(page);
  for (const diagnostic of [
    "unavailable",
    "preparation_required",
    "not_authorized",
  ] as const) {
    state.provisioning = { state: diagnostic };
    await group.getByRole("button", { name: "Refresh group status" }).click();
    await expect(group).toContainText("Pending status is unknown");
    await expect(
      group.getByText("Release engineers", { exact: true }),
    ).toBeVisible();
    await expect(group.getByLabel("Native applied state")).toContainText(
      "Native applied revision 1",
    );
    await expect(group.getByLabel("Native applied state")).toContainText(
      "Applied at",
    );
    await expect(
      group.getByRole("button", { name: "Retry saved projection" }),
    ).toHaveCount(0);
    await expect(
      group.getByRole("button", { name: "Unlink group", exact: true }),
    ).toBeDisabled();
  }
  expect(state.provisioningWrites).toHaveLength(0);
});

for (const reply of ["pending", "lost", "mismatch"] as const)
  test(`projection ${reply} reply retains the exact target across account and access changes`, async ({
    page,
  }) => {
    const { state, group, target } = await pendingProjection(page);
    state.provisioningReplies = [reply];
    await group.getByRole("button", { name: "Retry saved projection" }).click();
    await expect(
      page.getByText("Team submission needs confirmation", { exact: true }),
    ).toBeVisible();
    if (reply === "pending") {
      await expect(
        page.getByText("The saved projection is still pending.", {
          exact: false,
        }),
      ).toBeVisible();
      await group.getByRole("button", { name: "Refresh group status" }).click();
      await expect(group).toContainText(
        "Last recorded failure: Membership authority was unavailable.",
      );
    }
    if (reply === "mismatch")
      await expect(
        page.getByText("The server returned an invalid acknowledgement.", {
          exact: true,
        }),
      ).toBeVisible();
    const original = structuredClone(state.provisioningWrites[0]);
    expect(original.body).toEqual(target);
    expect(Object.keys(original.body).sort()).toEqual([
      "generation",
      "group",
      "projection_revision",
    ]);
    await expect(
      page.getByRole("button", {
        name: "Cancel or recover submission",
        exact: true,
      }),
    ).toHaveCount(0);
    state.account = "bob";
    await page.reload();
    await expect(
      page.getByText("Original submission", { exact: true }),
    ).toHaveCount(0);
    expect(state.provisioningWrites).toHaveLength(1);
    state.account = "alice";
    state.revoked = true;
    await page.reload();
    await expect(
      page.getByText("Organization not found", { exact: true }),
    ).toBeVisible();
    await page.getByText("Original submission", { exact: true }).click();
    const href = await page
      .getByRole("link", { name: "Export original submission", exact: true })
      .getAttribute("href");
    const saved = JSON.parse(decodeURIComponent(href!.split(",")[1])).intent;
    expect(saved).toMatchObject({
      account: JSON.stringify(["https://identity.example", "alice"]),
      organization: id,
      actor: alice,
      team: state.teams[0].team.id,
      body: target,
      prepared: original.wire,
    });
    expect(state.provisioningWrites).toHaveLength(1);
    await page
      .getByRole("button", { name: "Retry original submission", exact: true })
      .click();
    await expect(
      page.getByText("Owner access changed", { exact: true }),
    ).toBeVisible();
    expect(state.provisioningWrites[1]).toEqual(original);
    state.revoked = false;
    await page
      .getByRole("button", { name: "Retry original submission", exact: true })
      .click();
    await expect(
      page.getByRole("status", { name: "Team submission result" }),
    ).toContainText("The saved projection target is applied.");
    expect(state.provisioningWrites.slice(1)).toEqual([original, original]);
    expect(state.projectionEffects.size).toBe(1);
    expect(state.groupWrites).toHaveLength(1);
    expect(state.teams[0].team.version).toBe(2);
  });

test("superseded projection recovery never adopts a newer generation or reports consent failure", async ({
  page,
}) => {
  const { state, group, target } = await pendingProjection(page);
  state.canLink = false;
  await group.getByRole("button", { name: "Refresh group status" }).click();
  await expect(
    group.getByRole("button", { name: "Retry saved projection" }),
  ).toBeDisabled();
  state.canLink = true;
  await group.getByRole("button", { name: "Refresh group status" }).click();
  state.provisioningReplies = ["pending"];
  await group.getByRole("button", { name: "Retry saved projection" }).click();
  await expect(
    page.getByText("Team submission needs confirmation", { exact: true }),
  ).toBeVisible();
  const newer = {
    ...target,
    generation: "01900000-0000-7000-8000-000000000099",
    projection_revision: 8,
  };
  state.provisioning = {
    state: "available",
    desired_group_revision: 5,
    desired_projection_revision: 8,
    target: newer,
    pending: true,
    failure: null,
  };
  await page.reload();
  expect(state.provisioningWrites).toHaveLength(1);
  await page
    .getByRole("button", { name: "Retry original submission", exact: true })
    .click();
  await expect(
    page.getByRole("status", { name: "Team submission result" }),
  ).toContainText(
    "This retry did not adopt a newer target or settle an original consent change.",
  );
  expect(state.provisioningWrites.map(({ body }) => body)).toEqual([
    target,
    target,
  ]);
  expect(state.projectionEffects.size).toBe(0);
  expect(state.provisioning).toMatchObject({ target: newer, pending: true });
  expect(state.groupWrites).toHaveLength(1);
});

for (const failure of ["lost", "denied"] as const)
  test(`identity group ${failure} response retains exact consent across reload and access loss`, async ({
    page,
  }) => {
    const state = await fixture(page);
    state.syncEnabled = true;
    await page.goto(`${root}?tab=teams`);
    await create(page);
    await page.getByRole("link", { name: "Platform", exact: true }).click();
    await page
      .getByRole("navigation", { name: "Team", exact: true })
      .getByRole("link", { name: "Settings" })
      .click();
    const group = page.getByRole("region", { name: "Identity provider group" });
    await group
      .getByLabel("SCIM group ID")
      .fill("01900000-0000-7000-8000-000000000018");
    await group
      .getByRole("radio", { name: "Enroll group members", exact: true })
      .check();
    state.lostGroup = failure === "lost";
    state.denied = failure === "denied";
    await group
      .getByRole("button", { name: "Link group and replace roster" })
      .click();
    await expect(
      page.getByText("Team submission needs confirmation", { exact: true }),
    ).toBeVisible();
    await expect(
      page.getByRole("button", {
        name: "Cancel or recover submission",
        exact: true,
      }),
    ).toHaveCount(0);
    const original = structuredClone(state.groupWrites[0]);
    state.account = "bob";
    await page.reload();
    await expect(
      page.getByText("Original submission", { exact: true }),
    ).toHaveCount(0);
    expect(state.groupWrites).toHaveLength(1);
    state.account = "alice";
    state.revoked = true;
    await page.reload();
    await expect(
      page.getByText("Organization not found", { exact: true }),
    ).toBeVisible();
    await page.getByText("Original submission", { exact: true }).click();
    const exported = await page
      .getByRole("link", { name: "Export original submission", exact: true })
      .getAttribute("href");
    const saved = JSON.parse(decodeURIComponent(exported!.split(",")[1]));
    expect(saved.intent).toMatchObject({
      organization: id,
      actor: alice,
      team: state.teams[0].team.id,
      prepared: original.wire,
      body: original.body,
    });
    expect(state.groupWrites).toHaveLength(1);
    state.denied = false;
    await page
      .getByRole("button", { name: "Retry original submission", exact: true })
      .click();
    if (failure === "denied") {
      await expect(
        page.getByText("Owner access changed", { exact: true }),
      ).toBeVisible();
      expect(state.groupWrites[1]).toEqual(original);
      expect(state.teams[0].team.version).toBe(1);
      state.revoked = false;
      await page
        .getByRole("button", { name: "Retry original submission", exact: true })
        .click();
    }
    await expect(
      page.getByRole("status", { name: "Team submission result" }),
    ).toContainText("Enable managed enrollment completed.");
    expect(state.groupWrites.slice(1)).toEqual(
      Array.from({ length: failure === "denied" ? 2 : 1 }, () => original),
    );
    expect(state.teams[0].team.version).toBe(2);
  });

test("unsent identity enrollment draft survives reload and remains exportable after access loss", async ({
  page,
}) => {
  const state = await fixture(page);
  state.syncEnabled = true;
  await page.goto(`${root}?tab=teams`);
  await create(page);
  await page.getByRole("link", { name: "Platform", exact: true }).click();
  await page
    .getByRole("navigation", { name: "Team", exact: true })
    .getByRole("link", { name: "Settings" })
    .click();
  const group = page.getByRole("region", { name: "Identity provider group" });
  await group
    .getByLabel("SCIM group ID")
    .fill("01900000-0000-7000-8000-000000000018");
  await group
    .getByRole("radio", { name: "Enroll group members", exact: true })
    .check();
  await page.reload();
  await expect(group.getByLabel("SCIM group ID")).toHaveValue(
    "01900000-0000-7000-8000-000000000018",
  );
  await expect(
    group.getByRole("radio", { name: "Enroll group members", exact: true }),
  ).toBeChecked();
  expect(state.groupWrites).toHaveLength(0);
  state.revoked = true;
  await page.reload();
  const recovery = await openRecovery(page, "Saved team drafts");
  await expect(recovery).toContainText("Identity group draft");
  const href = await recovery
    .getByRole("link", { name: "Export saved draft" })
    .getAttribute("href");
  expect(JSON.parse(decodeURIComponent(href!.split(",")[1])).data).toEqual({
    group: "01900000-0000-7000-8000-000000000018",
    enrollment: "enroll_members",
    version: 1,
  });
  expect(state.groupWrites).toHaveLength(0);
});

for (const mobile of [false, true])
  test(`native team controls support membership, conflict review and deletion ${mobile ? "on mobile" : "on desktop"}`, async ({
    page,
  }) => {
    if (mobile) await page.setViewportSize({ width: 390, height: 844 });
    const state = await fixture(page);
    await page.goto(`${root}?tab=teams&powerbar=1`);
    if (mobile) await selectDarkTheme(page);
    await create(page);
    await expect(
      page.getByRole("status", { name: "Team submission result" }),
    ).toContainText("Create team completed.");
    await page.getByRole("link", { name: "Open team", exact: true }).click();
    await expect(
      page.getByRole("heading", { name: "Team members", exact: true }),
    ).toBeVisible();
    await page
      .getByRole("button", { name: "Add a member", exact: true })
      .click();
    await page
      .getByRole("region", { name: "Add organization members" })
      .getByRole("button", { name: "Add member", exact: true })
      .click();
    await expect(
      page.getByRole("status", { name: "Team submission result" }),
    ).toContainText("Add team member completed.");
    await page.getByRole("combobox", { name: "Team role for Bob" }).click();
    await page.getByRole("option", { name: "Maintainer", exact: true }).click();
    await page
      .getByRole("listitem")
      .filter({ has: page.getByRole("link", { name: "Bob", exact: true }) })
      .filter({
        has: page.getByRole("button", { name: "Save role", exact: true }),
      })
      .getByRole("button", { name: "Save role", exact: true })
      .click();
    await expect(
      page.getByRole("status", { name: "Team submission result" }),
    ).toContainText("Update team member role completed.");
    await page
      .getByRole("navigation", { name: "Team", exact: true })
      .getByRole("link", { name: "Settings", exact: true })
      .click();
    await page.getByLabel("Team name", { exact: true }).fill("My draft");
    state.conflict = true;
    await page
      .getByRole("button", { name: "Save team changes", exact: true })
      .click();
    await expect(
      page.getByText("Your draft is preserved.", { exact: false }),
    ).toBeVisible();
    await expect(page.getByLabel("Team name", { exact: true })).toHaveValue(
      "My draft",
    );
    await page
      .getByRole("button", { name: "Continue with my draft", exact: true })
      .click();
    await page
      .getByRole("button", { name: "Save team changes", exact: true })
      .click();
    await expect(
      page.getByRole("status", { name: "Team submission result" }),
    ).toContainText("Update team completed.");
    await expect(
      page.getByRole("heading", { name: "My draft", exact: true }),
    ).toBeVisible();
    await chooseSelectOption(page.getByLabel("Assignment method"), {
      label: "Load balance",
    });
    await page.getByLabel("Reviewers per request").fill("2");
    const excluded = page.getByRole("checkbox", {
      name: "Bob (@bob)",
      exact: true,
    });
    await excluded.check();
    const countExisting = page.getByRole("checkbox", {
      name: "Count existing review requests",
    });
    const keepTeam = page.getByRole("checkbox", {
      name: "Keep the team requested after assignment",
    });
    await countExisting.check();
    await keepTeam.check();
    await page.getByRole("button", { name: "Save review assignment" }).click();
    await expect(
      page.getByRole("status", { name: "Team submission result" }),
    ).toContainText("Update review assignment completed.");
    await expect(page.getByLabel("Assignment method")).toHaveText(
      "Load balance",
    );
    await expect(page.getByLabel("Reviewers per request")).toHaveValue("2");
    await expect(excluded).toBeChecked();
    await expect(countExisting).toBeChecked();
    await expect(keepTeam).toBeChecked();
    await expectNoAccessibilityViolations(page);
    expect(
      await page.evaluate(
        () => document.documentElement.scrollWidth <= window.innerWidth,
      ),
    ).toBe(true);
    await page
      .getByRole("button", { name: "Delete team", exact: true })
      .click();
    await page
      .getByRole("button", { name: "Confirm delete team", exact: true })
      .click();
    await expect(
      page.getByRole("status", { name: "Team submission result" }),
    ).toContainText("Delete team completed.");
    await expect(page).toHaveURL(/[?&]tab=teams(?:&powerbar=1)?$/);
    await expect(
      page.getByText("No teams to show.", { exact: false }),
    ).toBeVisible();
    expect(state.teams).toEqual([]);
  });
test("lost acknowledgements retain the exact submission across navigation and access removal", async ({
  page,
}) => {
  const state = await fixture(page);
  await page.goto(`${root}?tab=teams`);
  state.lost = true;
  await create(page, "Secret draft");
  await expect(
    page.getByText("Team submission needs confirmation", { exact: true }),
  ).toBeVisible();
  const original = state.writes[0].body;
  await page.getByRole("link", { name: "People", exact: true }).click();
  state.revoked = true;
  // Leave and return in the same document so the organization is read again.
  await page
    .getByRole("link", { name: "Crab repositories", exact: true })
    .first()
    .click();
  await page.goBack();
  await expect(
    page.getByText("Organization not found", { exact: true }),
  ).toBeVisible();
  await page
    .getByRole("link", { name: "Crab repositories", exact: true })
    .first()
    .click();
  await page
    .getByRole("button", { name: "Cancel or recover submission", exact: true })
    .click();
  // Resolve on another route without unmounting the app-level submission owner.
  await expect(
    page.getByRole("status", { name: "Team submission result" }),
  ).toContainText("Create team completed.");
  expect(state.writes.at(-1)).toEqual({
    body: original,
    cancel: true,
    path: `/api/organizations/${id}/teams/cancel`,
  });
  expect(state.teams).toHaveLength(1);
});
test("unproven denials retain the draft until atomic cancellation confirms it", async ({
  page,
}) => {
  const state = await fixture(page);
  await page.goto(`${root}?tab=teams`);
  state.denied = true;
  await create(page, "Cancelled secret");
  await expect(
    page.getByText("Team submission needs confirmation", { exact: true }),
  ).toBeVisible();
  await expect(page.getByLabel("Team name", { exact: true })).toBeDisabled();
  await page.reload();
  await page
    .getByRole("button", { name: "Cancel or recover submission", exact: true })
    .click();
  await expect(
    page.getByRole("status", { name: "Team submission result" }),
  ).toContainText("Submission cancelled.");
  await expect(page.getByLabel("Team name", { exact: true })).toBeEnabled();
  expect(state.writes[1].body).toEqual(state.writes[0].body);
  expect(state.teams).toHaveLength(0);
});

test("an applied team submission survives reload without exposing it to another account", async ({
  page,
}) => {
  const state = await fixture(page);
  await page.goto(`${root}?tab=teams`);
  state.lost = true;
  await create(page, "Reload recovery");
  await expect(
    page.getByText("Team submission needs confirmation", { exact: true }),
  ).toBeVisible();
  const original = structuredClone(state.writes[0]);
  state.account = "bob";
  await page.reload();
  await expect(
    page.getByRole("button", {
      name: "Retry original submission",
      exact: true,
    }),
  ).toHaveCount(0);
  await expect(
    page.getByText("Original submission", { exact: true }),
  ).toHaveCount(0);
  expect(state.writes).toHaveLength(1);
  await expect(page.getByLabel("Team name", { exact: true })).toHaveCount(0);
  state.account = "alice";
  await page.reload();
  await page
    .getByRole("button", { name: "Retry original submission", exact: true })
    .click();
  await expect(
    page.getByRole("status", { name: "Team submission result" }),
  ).toContainText("Create team completed.");
  expect(state.writes[1]).toEqual(original);
  expect(state.teams).toHaveLength(1);
  await page.reload();
  await expect(
    page.getByRole("button", {
      name: "Retry original submission",
      exact: true,
    }),
  ).toHaveCount(0);
});

test("unsubmitted team drafts restore only for their account and keep stale edit revisions", async ({
  page,
}) => {
  const state = await fixture(page);
  await page.goto(`${root}?tab=teams`);
  await page.getByRole("button", { name: "New team", exact: true }).click();
  await page
    .getByLabel("Team name", { exact: true })
    .fill("Unsubmitted platform");
  await page
    .getByLabel("Description", { exact: true })
    .fill("Private planning text");
  await chooseSelectOption(
    page.getByRole("combobox", { name: "Team visibility" }),
    "closed",
  );
  state.account = "bob";
  await page.reload();
  await expect(page.getByLabel("Team name", { exact: true })).toHaveCount(0);
  state.account = "alice";
  await page.reload();
  await expect(page.getByLabel("Team name", { exact: true })).toHaveValue(
    "Unsubmitted platform",
  );
  await expect(page.getByLabel("Description", { exact: true })).toHaveValue(
    "Private planning text",
  );
  await page.getByRole("button", { name: "Create team", exact: true }).click();
  await page.getByRole("link", { name: "Open team", exact: true }).click();
  await page
    .getByRole("navigation", { name: "Team", exact: true })
    .getByRole("link", { name: "Settings", exact: true })
    .click();
  await page.getByLabel("Team name", { exact: true }).fill("Original edit");
  const oldVersion = state.teams[0].team.version;
  state.teams[0].team.name = "A teammate's edit";
  state.teams[0].team.version += 1;
  await page.reload();
  await expect(page.getByLabel("Team name", { exact: true })).toHaveValue(
    "Original edit",
  );
  await expect(
    page.getByRole("button", { name: "Save team changes", exact: true }),
  ).toBeDisabled();
  expect(state.writes).toHaveLength(1);
  await page
    .getByRole("button", { name: "Continue with my draft", exact: true })
    .click();
  await page
    .getByRole("button", { name: "Save team changes", exact: true })
    .click();
  await expect(
    page.getByRole("status", { name: "Team submission result" }),
  ).toContainText("Update team completed.");
  expect(state.writes[1].body.command).toMatchObject({
    kind: "edit",
    name: "Original edit",
    version: oldVersion + 1,
  });
  await page.reload();
  await expect(
    page.getByRole("link", { name: "Export team draft", exact: true }),
  ).toHaveCount(0);
  await page
    .getByLabel("Team name", { exact: true })
    .fill("Discarded local edit");
  state.teams[0].team.name = "Current shared team";
  state.teams[0].team.version += 1;
  await page.reload();
  await page
    .getByRole("button", { name: "Use saved team", exact: true })
    .click();
  await page.reload();
  await expect(page.getByLabel("Team name", { exact: true })).toHaveValue(
    "Current shared team",
  );
  await expect(
    page.getByRole("link", { name: "Export team draft", exact: true }),
  ).toHaveCount(0);
  expect(state.writes).toHaveLength(2);
});

test("an unsupported team draft stays exportable until explicitly discarded", async ({
  page,
}) => {
  const state = await fixture(page);
  const account = JSON.stringify(["https://identity.example", "alice"]);
  const key = `crab.teams.draft.v1:${encodeURIComponent(account)}:${id}:new`;
  const raw = JSON.stringify({ format: 99, private_text: "Retain this text" });
  await page.addInitScript(({ key, raw }) => sessionStorage.setItem(key, raw), {
    key,
    raw,
  });
  await page.goto(`${root}?tab=teams`);
  await expect(
    page.getByText("Team draft recovery is blocked", { exact: true }),
  ).toBeVisible();
  await expect(
    page.getByRole("link", { name: "Export team draft", exact: true }),
  ).toHaveAttribute(
    "href",
    `data:application/json;charset=utf-8,${encodeURIComponent(raw)}`,
  );
  await expect(
    page.getByRole("button", { name: "New team", exact: true }),
  ).toBeDisabled();
  expect(await page.evaluate((key) => sessionStorage.getItem(key), key)).toBe(
    raw,
  );
  await page
    .getByRole("button", { name: "Discard team draft", exact: true })
    .click();
  await expect(
    page.getByRole("button", { name: "New team", exact: true }),
  ).toBeEnabled();
  expect(state.writes).toHaveLength(0);
});

test("team checkpoint failure retains the form and prevents an untracked write", async ({
  page,
}) => {
  const state = await fixture(page);
  await page.addInitScript(() => {
    const setItem = Storage.prototype.setItem;
    let full = true;
    window.addEventListener("qualification-storage-available", () => {
      full = false;
    });
    Storage.prototype.setItem = function (key: string, value: string) {
      if (full && key.startsWith("crab.teams.submission."))
        throw new DOMException("Storage full", "QuotaExceededError");
      setItem.call(this, key, value);
    };
  });
  await page.goto(`${root}?tab=teams`);
  await create(page, "Unsent team");
  await expect(
    page.getByText("Team recovery is blocked", { exact: true }),
  ).toBeVisible();
  await expect(page.getByLabel("Team name", { exact: true })).toHaveValue(
    "Unsent team",
  );
  expect(state.writes).toHaveLength(0);
  await page.evaluate(() =>
    window.dispatchEvent(new Event("qualification-storage-available")),
  );
  await page
    .getByRole("button", { name: "Retry recovery storage", exact: true })
    .click();
  await expect(
    page.getByRole("button", { name: "Create team", exact: true }),
  ).toBeDisabled();
  expect(state.writes).toHaveLength(0);
  await page
    .getByRole("button", { name: "Retry original submission", exact: true })
    .click();
  await expect(
    page.getByRole("status", { name: "Team submission result" }),
  ).toContainText("Create team completed.");
  expect(state.writes).toHaveLength(1);
});

test("a different signed-in account cannot inspect or retarget an uncertain submission", async ({
  page,
}) => {
  const state = await fixture(page);
  await page.goto(`${root}?tab=teams`);
  state.lost = true;
  await create(page, "Private original draft");
  await expect(
    page.getByText("Team submission needs confirmation", { exact: true }),
  ).toBeVisible();
  // Bob maintains this team but is an organization member, so Alice's owner
  // controls must disappear when the session changes without navigation.
  state.bobTeams.add(state.teams[0].team.id);
  state.account = "bob";
  await page.evaluate(() =>
    window.dispatchEvent(new Event("crab-session-expired")),
  );
  await expect(
    page.getByText(
      "Sign in with the account that started the team submission",
      { exact: false },
    ),
  ).toBeVisible();
  await expect(
    page.getByRole("searchbox", { name: "Find a team", exact: true }),
  ).toBeVisible();
  await expect(
    page
      .getByRole("navigation", { name: "Organization", exact: true })
      .getByRole("link", { name: "Settings", exact: true }),
  ).toHaveCount(0);
  await expect(
    page.getByRole("button", {
      name: "Retry original submission",
      exact: true,
    }),
  ).not.toBeVisible();
  await expect(
    page.getByText("Original submission", { exact: true }),
  ).not.toBeVisible();
  expect(state.writes).toHaveLength(1);
  state.account = "alice";
  await page.evaluate(() =>
    window.dispatchEvent(new Event("crab-session-expired")),
  );
  await page
    .getByRole("button", { name: "Retry original submission", exact: true })
    .click();
  await expect(
    page.getByRole("status", { name: "Team submission result" }),
  ).toContainText("Create team completed.");
  expect(state.writes[1].body).toEqual(state.writes[0].body);
});

test("local operator identity can create teams and search the native listing", async ({
  page,
}) => {
  await fixture(page, true);
  await page.goto(`${root}?tab=teams`);
  await create(page, "Platform team");
  await expect(
    page.getByRole("status", { name: "Team submission result" }),
  ).toContainText("Create team completed.");
  await page.getByLabel("Find a team", { exact: true }).fill("Security");
  await page.getByRole("button", { name: "Search", exact: true }).click();
  await expect(
    page.getByText("No teams match your search.", { exact: true }),
  ).toBeVisible();
  await page.getByLabel("Find a team", { exact: true }).fill("PLATFORM");
  await page.getByRole("button", { name: "Search", exact: true }).click();
  await expect(
    page.getByRole("link", { name: "Platform team", exact: true }),
  ).toBeVisible();
});

for (const kind of ["create", "edit"] as const)
  test(`root recovers an unsubmitted team ${kind} after organization access loss`, async ({
    page,
  }) => {
    const state = await fixture(page);
    await page.goto(`${root}?tab=teams`);
    if (kind === "edit") {
      await create(page);
      await page.getByRole("link", { name: "Open team", exact: true }).click();
      await page
        .getByRole("navigation", { name: "Team", exact: true })
        .getByRole("link", { name: "Settings", exact: true })
        .click();
    } else
      await page.getByRole("button", { name: "New team", exact: true }).click();
    await page
      .getByLabel("Team name", { exact: true })
      .fill("Retained team text");
    const records = await page.evaluate(() =>
      Object.entries(sessionStorage).filter(([key]) =>
        key.startsWith("crab.teams.draft.v1:"),
      ),
    );
    expect(records).toHaveLength(1);
    state.revoked = true;
    await page.reload();
    const recovery = await openRecovery(page, "Saved team drafts");
    await expect(
      recovery.getByRole("link", { name: "Export saved draft" }),
    ).toHaveAttribute(
      "href",
      `data:application/json;charset=utf-8,${encodeURIComponent(records[0][1])}`,
    );
    expect(state.writes).toHaveLength(kind === "edit" ? 1 : 0);
    state.account = "bob";
    await page.reload();
    await expect(recoveryChip(page, "Saved team drafts")).toHaveCount(0);
    state.account = "alice";
    await page.reload();
    await openRecovery(page, "Saved team drafts");
    await recovery.getByRole("button", { name: "Discard saved draft" }).click();
    expect(
      await page.evaluate((key) => sessionStorage.getItem(key), records[0][0]),
    ).toBeNull();
  });

test("root preserves malformed team drafts without hiding readable siblings", async ({
  page,
}) => {
  const state = await fixture(page);
  await page.goto(`${root}?tab=teams`);
  await page.getByRole("button", { name: "New team", exact: true }).click();
  await page.getByLabel("Team name", { exact: true }).fill("Readable sibling");
  const record = await page.evaluate(
    () =>
      Object.entries(sessionStorage).find(([key]) =>
        key.startsWith("crab.teams.draft.v1:"),
      )!,
  );
  const malformedKey = record[0].replace(
    /:new$/,
    ":01900000-0000-7000-8000-000000000099",
  );
  const raw = JSON.stringify({ format: 99, draft: "Retain every byte" });
  await page.evaluate(({ key, raw }) => sessionStorage.setItem(key, raw), {
    key: malformedKey,
    raw,
  });
  state.revoked = true;
  await page.reload();
  const recovery = await openRecovery(page, "Saved team drafts");
  await expect(
    recovery.getByRole("link", { name: "Export saved draft" }),
  ).toHaveCount(2);
  await expect(
    recovery.getByRole("link", { name: "Open saved draft" }),
  ).toHaveCount(1);
  await recovery
    .getByText("Unreadable team draft", { exact: true })
    .locator("..")
    .getByRole("button", { name: "Discard saved draft" })
    .click();
  expect(
    await page.evaluate((key) => sessionStorage.getItem(key), record[0]),
  ).toBe(record[1]);
  await expect(
    recovery.getByRole("link", { name: "Export saved draft" }),
  ).toHaveCount(1);
  await page.evaluate(() => {
    const key = Storage.prototype.key;
    Storage.prototype.key = () => {
      throw new DOMException("Read denied", "SecurityError");
    };
    Reflect.set(window, "restoreDraftReads", () => {
      Storage.prototype.key = key;
    });
    window.dispatchEvent(new Event("crab-team-drafts-changed"));
  });
  await expect(recovery).toContainText("Team draft storage could not be read");
  await page.evaluate(() =>
    (Reflect.get(window, "restoreDraftReads") as () => void)(),
  );
  await recovery.getByRole("button", { name: "Retry saved drafts" }).click();
  await expect(
    recovery.getByRole("link", { name: "Export saved draft" }),
  ).toHaveAttribute(
    "href",
    `data:application/json;charset=utf-8,${encodeURIComponent(record[1])}`,
  );
});

test("a new sign-in keeps the original Team journal and an old finally cannot unlock its newer request", async ({
  page,
}) => {
  const state = await fixture(page);
  state.syncEnabled = true;
  await page.goto(`${root}?tab=teams`);
  await create(page);
  await page.getByRole("link", { name: "Platform", exact: true }).click();
  await page
    .getByRole("navigation", { name: "Team", exact: true })
    .getByRole("link", { name: "Settings" })
    .click();
  const group = page.getByRole("region", { name: "Identity provider group" });
  await group
    .getByLabel("SCIM group ID")
    .fill("01900000-0000-7000-8000-000000000018");
  await group
    .getByRole("radio", { name: "Enroll group members", exact: true })
    .check();
  let finishOld = () => {};
  state.groupHolds.push(
    new Promise<void>((resolve) => {
      finishOld = resolve;
    }),
  );
  await group
    .getByRole("button", { name: "Link group and replace roster" })
    .click();
  await expect.poll(() => state.groupWrites.length).toBe(1);
  const original = structuredClone(state.groupWrites[0]);
  const journal = await page.evaluate(() =>
    Object.entries(sessionStorage).filter(([key]) =>
      key.startsWith("crab.teams.submission.v1:"),
    ),
  );
  state.signIn = "01900000-0000-7000-8000-000000000091";
  await page.evaluate(() =>
    window.dispatchEvent(new Event("crab-session-expired")),
  );
  await expect(
    page.getByText("Team submission needs confirmation", { exact: true }),
  ).toBeVisible();
  expect(
    await page.evaluate(() =>
      Object.entries(sessionStorage).filter(([key]) =>
        key.startsWith("crab.teams.submission.v1:"),
      ),
    ),
  ).toEqual(journal);
  await page
    .getByRole("button", { name: "Retry original submission", exact: true })
    .click();
  await expect(
    page.getByRole("status", { name: "Team submission result" }),
  ).toContainText("Enable managed enrollment completed.");
  expect(state.groupWrites[1]).toEqual(original);
  let finishNew = () => {};
  state.groupHolds.push(
    new Promise<void>((resolve) => {
      finishNew = resolve;
    }),
  );
  await group
    .getByRole("button", { name: "Unlink group", exact: true })
    .click();
  await group.getByRole("button", { name: "Clear roster and unlink" }).click();
  await expect(
    page.getByText("Unlink identity group…", { exact: true }),
  ).toBeVisible();
  finishOld();
  await expect.poll(() => state.groupReplyCount).toBe(1);
  await expect(
    page.getByText("Unlink identity group…", { exact: true }),
  ).toBeVisible();
  finishNew();
  await expect(
    page.getByRole("status", { name: "Team submission result" }),
  ).toContainText("Unlink identity group completed.");
  expect(state.groupWrites).toHaveLength(3);
  expect(state.teams[0].team.version).toBe(3);
});
