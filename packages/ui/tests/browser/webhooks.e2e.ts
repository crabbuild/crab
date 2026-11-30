import { expect, test } from "@playwright/test";
import { expectNoAccessibilityViolations } from "./accessibility";
import { mockPullRequest } from "./pulls/fixture";
import { chooseSelectOption } from "./select";

const operationCopy: Record<string, readonly [string, string]> = {
  branch: ["Branch", "A branch change is recorded."],
  tag: ["Tag", "A tag change is recorded."],
  opened: ["Opened", "A new issue is created."],
  edited: ["Details edited", "The title or description changes."],
  closed: [
    "Closed",
    "An open issue is closed, including by a related commit or pull request.",
  ],
  reopened: ["Reopened", "A closed issue is opened again."],
  synchronize: [
    "Commits updated",
    "The source branch receives commits or the pull request switches source branches.",
  ],
  demilestoned: [
    "Removed from milestone",
    "The issue is removed from its milestone.",
  ],
  parent_assigned: [
    "Parent issue set",
    "This issue is placed under another issue as a sub-issue.",
  ],
  created: ["Created", "A new record is created."],
  deleted: ["Deleted", "The record is deleted."],
  submitted: ["Review submitted", "A review is published."],
  dismissed: ["Review dismissed", "A review is explicitly dismissed."],
  resolved: [
    "Marked resolved",
    "An inline review conversation is marked resolved.",
  ],
  unresolved: ["Reopened", "A resolved review conversation is reopened."],
  published: [
    "Published",
    "The release becomes visible to repository readers.",
  ],
  unpublished: [
    "Returned to draft",
    "A published release is changed back to a draft.",
  ],
  error: ["Error reported", "A new commit status report indicates an error."],
  failure: [
    "Failure reported",
    "A new commit status report indicates failure.",
  ],
  pending: [
    "Pending reported",
    "A new commit status report indicates work is pending.",
  ],
  success: [
    "Success reported",
    "A new commit status report indicates success.",
  ],
  in_progress: ["Started running", "A check starts running."],
  completed: ["Finished", "A check finishes with a result."],
  updated: ["Details or progress updated", "Another check update is recorded."],
};

const eventTypes = (
  [
    ["push", "Git pushes", []],
    ["create", "Branch and tag creation", ["branch", "tag"]],
    ["delete", "Branch and tag deletion", ["branch", "tag"]],
    ["pull_request", "Pull requests", ["opened", "closed", "synchronize"]],
    [
      "issues",
      "Issues",
      [
        "opened",
        "edited",
        "closed",
        "reopened",
        "demilestoned",
        "parent_assigned",
      ],
    ],
    ["issue_comment", "Issue and pull request comments", ["created", "edited"]],
    [
      "pull_request_review",
      "Pull request reviews",
      ["submitted", "edited", "dismissed"],
    ],
    [
      "pull_request_review_comment",
      "Inline review comments",
      ["created", "edited"],
    ],
    [
      "pull_request_review_thread",
      "Review conversations",
      ["resolved", "unresolved"],
    ],
    [
      "release",
      "Releases",
      ["created", "published", "edited", "unpublished", "deleted"],
    ],
    ["release_asset", "Release files", ["created", "deleted"]],
    ["label", "Label definitions", ["created", "edited", "deleted"]],
    ["milestone", "Milestones", ["created", "edited", "closed", "opened"]],
    [
      "status",
      "Commit status reports",
      ["error", "failure", "pending", "success"],
    ],
    [
      "check_run",
      "Check runs",
      ["created", "in_progress", "completed", "updated"],
    ],
  ] as const
).map(([id, label, operations]) => ({
  id,
  label,
  delivery_label: label,
  operations,
  operation_details: operations.map((id) => ({
    id,
    label: operationCopy[id][0],
    description: operationCopy[id][1],
  })),
  description: `${label} from this repository.`,
}));

test("webhook setup recovers its secret and redelivery keeps the delivery ID", async ({
  page,
}) => {
  const { lifecycle } = await mockPullRequest(page);
  const deliveryId = "01900000-0000-7000-8000-000000000101";
  const destination = "https://ci.example.test/hooks/repository-events";
  let subscription: {
    id: string;
    create: boolean;
    delete: boolean;
    push: boolean;
    pull_request: boolean;
    issues: boolean;
    issue_comment: boolean;
  } | null = null;
  let setup: unknown;
  let status = "failed";
  await page.route("**/api/session", (route) =>
    route.fulfill({
      json: {
        authenticated: true,
        account: null,
        mode: "local",
        user: null,
        csrf: "fixture-csrf",
      },
    }),
  );
  await page.route(
    (url) => url.pathname === "/api/repos",
    (route) =>
      route.fulfill({
        json: {
          repositories: [
            {
              id: lifecycle.repositoryId,
              owner: "team",
              name: "project",
              description: "",
              can_admin: true,
              access: "write",
              archived: false,
              archive_version: 0,
              protection_version: 0,
              protected_branches: [],
            },
          ],
        },
      }),
  );
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/settings/webhooks",
    async (route) => {
      const request = route.request();
      expect(request.headers()["x-crab-repository-id"]).toBe(
        lifecycle.repositoryId,
      );
      if (request.method() === "GET")
        return route.fulfill({
          json: {
            event_types: eventTypes,
            destinations: [
              { id: "ci", url: destination },
              { id: "audit", url: "https://audit.example.test/events" },
            ],
            selected: "ci",
            destination,
            subscription,
            active: subscription !== null,
            deliveries: subscription
              ? [
                  {
                    id: deliveryId,
                    event: "issue_comment",
                    action: "created",
                    issue: 1,
                    pull: null,
                    comment: 2,
                    head_change: null,
                    queued_at: 1770000000000,
                    status,
                    attempts: 3,
                    version: 7,
                    can_redeliver: status !== "queued",
                    recent_attempts: [{ at: 1770000000000, http_status: 503 }],
                  },
                ]
              : [],
          },
        });
      expect(request.headers()["x-csrf-token"]).toBe("fixture-csrf");
      const change = request.postDataJSON();
      if (change.kind === "configure") {
        if (!setup) {
          setup = change;
          expect(change).toMatchObject({
            expected: null,
            push: false,
            pull_request: false,
            issues: true,
            issue_comment: true,
            id: expect.any(String),
          });
          subscription = {
            id: change.id,
            create: change.create,
            delete: change.delete,
            push: change.push,
            pull_request: change.pull_request,
            issues: change.issues,
            issue_comment: change.issue_comment,
          };
          return route.abort("failed");
        }
        expect(change).toEqual(setup);
        return route.fulfill({ json: { secret: "fixture-outbound-secret" } });
      }
      if (change.kind === "redeliver") {
        expect(change).toEqual({
          kind: "redeliver",
          id: deliveryId,
          version: 7,
        });
        status = "queued";
        return route.fulfill({ json: { queued: true } });
      }
      expect(change).toEqual({ kind: "disable", expected: subscription?.id });
      subscription = null;
      return route.fulfill({ json: { secret: null } });
    },
  );

  await page.goto("/team/project/settings/webhooks");
  await expect(page.getByRole("heading", { name: "Webhooks" })).toBeVisible();
  await page.setViewportSize({ width: 390, height: 844 });
  await expect(page.getByLabel("Webhook destination")).toHaveText(destination);
  const receiver = await page
    .getByRole("region", { name: "Destination", exact: true })
    .boundingBox();
  const deliveries = await page
    .getByRole("region", { name: "Recent deliveries" })
    .boundingBox();
  expect(deliveries!.y - (receiver!.y + receiver!.height)).toBeGreaterThan(12);
  await page.getByRole("checkbox", { name: "Git pushes" }).uncheck();
  await page
    .getByRole("checkbox", { name: "Pull requests", exact: true })
    .uncheck();
  await page.getByRole("checkbox", { name: "Issues", exact: true }).check();
  await page
    .getByRole("checkbox", { name: "Issue and pull request comments" })
    .check();
  const enable = page.getByRole("button", { name: "Enable webhook" });
  await enable.click();
  await expect(page.getByRole("alert")).toContainText("The response was lost.");
  await enable.click();
  await expect(
    page.getByRole("textbox", { name: "Copy this secret to your receiver." }),
  ).toHaveValue("fixture-outbound-secret");
  await page.getByRole("button", { name: "Hide secret" }).click();
  await expect(
    page.getByRole("link", { name: "Issue #1 · Comment #2" }),
  ).toHaveAttribute(
    "href",
    `/team/project/issues/1?repository_id=${lifecycle.repositoryId}#issuecomment-2`,
  );
  await page.getByText("Delivery details · 3 attempts").click();
  await expect(page.getByText(deliveryId)).toBeVisible();
  await expect(page.getByText("HTTP 503", { exact: false })).toBeVisible();
  await expectNoAccessibilityViolations(page);
  await page.getByRole("button", { name: "Redeliver" }).click();
  await expect(page.getByText("queued", { exact: true })).toBeVisible();
  await page.reload();
  await expect(page.getByText("queued", { exact: true })).toBeVisible();
  await page.getByRole("button", { name: "Disable webhook" }).click();
  await expect(enable).toBeVisible();
});

test("repository admin creates, edits, rotates secret, and deletes a managed webhook", async ({
  page,
}) => {
  const { lifecycle } = await mockPullRequest(page);
  const slot = "a".repeat(64);
  type ManagedSub = {
    id: string;
    active: boolean;
    push: boolean;
    pull_request: boolean;
    issues: boolean;
    issue_comment: boolean;
    pull_request_review: boolean;
    create: boolean;
    delete: boolean;
  };
  let stored: {
    url: string;
    subscription: ManagedSub;
  } | null = null;
  let secretCounter = 0;

  await page.route("**/api/session", (route) =>
    route.fulfill({
      json: {
        authenticated: true,
        account: null,
        mode: "local",
        user: null,
        csrf: "fixture-csrf",
      },
    }),
  );
  await page.route(
    (url) => url.pathname === "/api/repos",
    (route) =>
      route.fulfill({
        json: {
          repositories: [
            {
              id: lifecycle.repositoryId,
              owner: "team",
              name: "project",
              description: "",
              can_admin: true,
              access: "admin",
              archived: false,
              archive_version: 0,
              protection_version: 0,
              protected_branches: [],
            },
          ],
        },
      }),
  );
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/settings/webhooks",
    async (route) => {
      const request = route.request();
      if (request.method() === "GET") {
        return route.fulfill({
          json: {
            event_types: eventTypes,
            can_manage: true,
            allow_http: true,
            destinations: stored
              ? [
                  {
                    id: slot,
                    url: stored.url,
                    managed: true,
                    active: stored.subscription.active,
                    subscription: stored.subscription,
                  },
                ]
              : [],
            selected: stored ? slot : null,
            destination: stored ? stored.url : null,
            subscription: stored ? stored.subscription : null,
            active: stored ? stored.subscription.active : false,
            failed_deliveries: stored ? 2 : 0,
            circuit_cooldown_seconds: stored ? 30 : null,
            deliveries: stored
              ? [
                  {
                    id: "01900000-0000-7000-8000-000000000202",
                    event: "pull_request_review_comment",
                    action: "created",
                    issue: null,
                    pull: 1,
                    thread: 7,
                    comment: null,
                    review: null,
                    head_change: null,
                    detail: null,
                    queued_at: 1770000000000,
                    status: "delivered",
                    attempts: 1,
                    version: 1,
                    can_redeliver: false,
                    recent_attempts: [],
                  },
                  {
                    id: "01900000-0000-7000-8000-000000000203",
                    event: "issues",
                    action: "demilestoned",
                    issue: 1,
                    pull: null,
                    comment: null,
                    review: null,
                    thread: null,
                    head_change: null,
                    queued_at: 1770000000000,
                    status: "delivered",
                    attempts: 1,
                    version: 1,
                    can_redeliver: false,
                    recent_attempts: [],
                  },
                ]
              : [],
          },
        });
      }
      const change = request.postDataJSON();
      if (change.kind === "redeliver_failed") {
        expect(change).toEqual({
          kind: "redeliver_failed",
          since_hours: 6,
        });
        return route.fulfill({ json: { requeued: 2 } });
      }
      if (change.kind === "create") {
        expect(change).toMatchObject({
          push: true,
          create: true,
          delete: true,
          pull_request: true,
          issues: true,
          issue_comment: true,
          pull_request_review: true,
        });
        secretCounter += 1;
        stored = {
          url: change.url,
          subscription: change,
        };
        return route.fulfill({
          json: {
            destination: slot,
            secret: `managed-secret-${secretCounter}`,
          },
        });
      }
      if (change.kind === "update") {
        expect(change.expected).toBe(stored?.subscription.id);
        expect(change.operations).toEqual({
          issues: ["closed", "reopened", "demilestoned"],
        });
        stored = {
          url: change.url,
          subscription: change,
        };
        if (change.rotate_secret) secretCounter += 1;
        return route.fulfill({
          json: {
            destination: slot,
            secret: change.rotate_secret
              ? `managed-secret-${secretCounter}`
              : null,
          },
        });
      }
      expect(change).toEqual({
        kind: "delete",
        expected: stored?.subscription.id,
      });
      stored = null;
      return route.fulfill({ json: { deleted: true } });
    },
  );

  await page.goto("/team/project/settings/webhooks");
  await expect(
    page.getByRole("heading", { name: "Add webhook" }),
  ).toBeVisible();
  await page.getByLabel("Payload URL").fill("http://127.0.0.1:9090/events");
  await page.getByRole("radio", { name: "Send all supported events" }).check();
  await page.getByRole("radio", { name: "Just Git pushes" }).check();
  await page
    .getByRole("radio", { name: "Let me select individual events" })
    .check();
  await expect(
    page.getByRole("checkbox", { name: "Git pushes", exact: true }),
  ).toBeChecked();
  await expect(
    page.getByRole("checkbox", { name: "Pull requests", exact: true }),
  ).not.toBeChecked();
  await page
    .getByRole("checkbox", { name: "Git pushes", exact: true })
    .uncheck();
  await expect(page.getByRole("status")).toContainText(
    "Choose at least one event.",
  );
  await expect(
    page.getByRole("button", { name: "Create webhook" }),
  ).toBeDisabled();
  await page.getByRole("radio", { name: "Send all supported events" }).check();
  await page
    .getByRole("radio", { name: "Let me select individual events" })
    .check();
  for (const { label } of eventTypes) {
    await expect(
      page.getByRole("checkbox", { name: label, exact: true }),
    ).toBeChecked();
  }
  await expectNoAccessibilityViolations(page);
  await page.screenshot({
    path: test.info().outputPath("webhook-events-desktop.png"),
    fullPage: true,
  });
  await page.setViewportSize({ width: 390, height: 844 });
  await page.screenshot({
    path: test.info().outputPath("webhook-events-mobile.png"),
    fullPage: true,
  });
  await page.getByRole("button", { name: "Create webhook" }).click();

  await expect(
    page.getByRole("radio", { name: "Send all supported events" }),
  ).toBeChecked();
  await expect(
    page.getByRole("textbox", { name: "Copy this secret to your receiver." }),
  ).toHaveValue("managed-secret-1");
  await expect(
    page.getByText("2 failed deliveries retained in dead-letter storage."),
  ).toBeVisible();
  await expect(page.getByText("Circuit open:")).toBeVisible();
  await chooseSelectOption(
    page.getByRole("combobox", { name: "Failed delivery window" }),
    { label: "Last 6 hours" },
  );
  await page.getByRole("button", { name: "Redeliver failed" }).click();
  await expect(
    page.getByText("Queued 2 failed deliveries for redelivery."),
  ).toBeVisible();
  await expect(
    page.getByRole("region", { name: "Configured webhooks" }),
  ).toContainText("http://127.0.0.1:9090/events");
  await expect(
    page.getByText("Issues · Removed from milestone", { exact: true }),
  ).toBeVisible();
  const inlineHref = await page
    .getByRole("link", { name: "Pull request #1 · Thread #7" })
    .getAttribute("href");
  expect(inlineHref).toContain("/pull/1/files?");
  const inlineUrl = new URL(inlineHref!, "http://localhost");
  expect(inlineUrl.searchParams.get("thread")).toBe("7");
  expect(inlineUrl.hash).toBe("#review-thread-7");
  await expectNoAccessibilityViolations(page);

  await page
    .getByRole("radio", { name: "Let me select individual events" })
    .check();
  await chooseSelectOption(
    page.getByRole("combobox", {
      name: "Issues: changes to send",
      exact: true,
    }),
    { label: "Choose specific changes" },
  );
  const issueOperations = page.getByRole("group", {
    name: "Issues: Send for these changes",
    exact: true,
  });
  await expect(
    issueOperations.getByRole("checkbox", {
      name: "Parent issue set",
      exact: true,
    }),
  ).toHaveAccessibleDescription(
    "This issue is placed under another issue as a sub-issue.",
  );
  await expect(
    issueOperations.getByRole("checkbox", {
      name: "Removed from milestone",
      exact: true,
    }),
  ).toHaveAccessibleDescription("The issue is removed from its milestone.");
  await expect(
    issueOperations.getByText("demilestoned", { exact: true }),
  ).toHaveCount(0);
  await page
    .getByRole("button", { name: "Issues: clear selection", exact: true })
    .click();
  await expect(
    page.getByRole("button", { name: "Save changes" }),
  ).toBeDisabled();
  await expect(page.getByRole("status")).toContainText(
    "Select at least one change for issues.",
  );
  for (const operation of ["Closed", "Reopened", "Removed from milestone"]) {
    await issueOperations
      .getByRole("checkbox", { name: operation, exact: true })
      .check();
  }
  await expect(
    issueOperations.getByText("3 of 6 selected", { exact: true }),
  ).toBeVisible();
  await expectNoAccessibilityViolations(page);
  await page.setViewportSize({ width: 1100, height: 1000 });
  await page
    .getByRole("checkbox", { name: "Issues", exact: true })
    .locator("..")
    .locator("..")
    .screenshot({
      path: test.info().outputPath("readable-operations-desktop.png"),
    });
  await page.setViewportSize({ width: 390, height: 844 });
  await expect(page.locator("html")).toHaveJSProperty("scrollWidth", 390);
  await page
    .getByRole("checkbox", { name: "Issues", exact: true })
    .locator("..")
    .locator("..")
    .screenshot({
      path: test.info().outputPath("readable-operations-mobile.png"),
    });
  await page
    .getByRole("textbox", { name: "Payload URL" })
    .fill("http://127.0.0.1:9091/hooks");
  await page
    .getByRole("checkbox", { name: "Active (deliver events to this webhook)" })
    .uncheck();
  await page.getByRole("button", { name: "Save changes" }).click();
  await expect(
    page
      .getByRole("group", {
        name: "Issues: Send for these changes",
        exact: true,
      })
      .getByRole("checkbox", { name: "Closed", exact: true }),
  ).toBeChecked();
  await expect(
    page
      .getByRole("group", {
        name: "Issues: Send for these changes",
        exact: true,
      })
      .getByRole("checkbox", { name: "Opened", exact: true }),
  ).not.toBeChecked();
  await expect(
    page.getByRole("region", { name: "Configured webhooks" }),
  ).toContainText("Removed from milestone");
  await expect(
    page.getByRole("region", { name: "Configured webhooks" }),
  ).toContainText("Paused");
  await expect(
    page.getByRole("textbox", { name: "Copy this secret to your receiver." }),
  ).toHaveCount(0);

  await page
    .getByRole("checkbox", { name: "Active (deliver events to this webhook)" })
    .check();
  await page.getByRole("checkbox", { name: "Rotate signing secret" }).check();
  await page.getByRole("button", { name: "Save with new secret" }).click();
  await expect(
    page.getByRole("textbox", { name: "Copy this secret to your receiver." }),
  ).toHaveValue("managed-secret-2");

  await page.getByRole("button", { name: "Delete webhook" }).click();
  await expect(
    page.getByRole("heading", { name: "Add webhook" }),
  ).toBeVisible();
});
