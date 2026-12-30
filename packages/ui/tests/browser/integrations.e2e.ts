import { chooseSelectOption } from "./select";
import { expect, test, type Page } from "@playwright/test";
import type { Connection } from "@/features/settings/integrations";
import type { BranchProtection } from "@/lib/contracts";
import { expectNoAccessibilityViolations } from "./accessibility";
import { mockPullRequest } from "./pulls/fixture";

test("a pipeline can be connected, required by a branch, rotated, and disconnected", async ({
  page,
}) => {
  const { lifecycle, pull } = await mockPullRequest(page);
  const binding = "01900000-0000-7000-8000-000000000201";
  const workflow = "01900000-0000-7000-8000-000000000204";
  const nativeRun = "01900000-0000-7000-8000-000000000205";
  const lint = "01900000-0000-7000-8000-000000000206";
  await page.route(
    (url) => url.pathname.endsWith("/actions/workflows"),
    (route) =>
      route.fulfill({
        json: {
          pull_request_workflows: [
            {
              id: workflow,
              path: ".github/workflows/ci.yml",
              reference: "refs/heads/main",
              merge_group: true,
            },
            {
              id: lint,
              path: ".github/workflows/lint.yml",
              reference: "refs/heads/main",
              merge_group: false,
            },
          ],
        },
      }),
  );
  let rules: BranchProtection[] = [];
  let protectionVersion = 0;
  let connection: Connection | undefined;
  let loseSetupReply = true;
  let reported = false;
  let ran = false;
  const actionsUrl = "https://github.com/example/ci/actions/runs/10";
  await page.route(
    (url) => url.pathname.endsWith("/runs"),
    (route) => {
      expect(route.request().headers()["x-crab-repository-id"]).toBe(
        lifecycle.repositoryId,
      );
      expect(route.request().url()).toContain(`/${connection?.id}/runs`);
      return route.fulfill({
        json: ran
          ? [
              {
                id: "01900000-0000-7000-8000-000000000101",
                updated_at_ms: 1770000000000,
                oid: pull().head_oid,
                build: 10,
                attempt: 2,
                status: "completed",
                conclusion: "success",
                details_url: actionsUrl,
              },
            ]
          : [],
      });
    },
  );
  await page.route("**/api/session", (route) =>
    route.fulfill({
      json: {
        authenticated: true,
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
              protection_version: protectionVersion,
              protected_branches: rules,
            },
          ],
        },
      }),
  );
  await page.route(
    (url) =>
      url.pathname.startsWith("/api/repos/") &&
      url.pathname.endsWith("/settings/integrations"),
    (route) => {
      const request = route.request();
      if (request.method() === "GET")
        return route.fulfill({
          json: {
            available: true,
            items: connection ? [connection] : [],
            pipelines: [
              {
                id: binding,
                provider: "github_actions",
                label: "example/ci · workflow 456",
              },
            ],
            reviewers: [],
          },
        });
      expect(request.headers()["x-csrf-token"]).toBe("fixture-csrf");
      expect(request.headers()["x-crab-repository-id"]).toBe(
        lifecycle.repositoryId,
      );
      const change = request.postDataJSON();
      switch (change.kind) {
        case "connect":
          expect(change).toMatchObject({
            name: "ci/test",
            pipeline: { provider: "github_actions", binding, reviewer: null },
          });
          if (connection) expect(change.id).toBe(connection.id);
          connection = {
            id: change.id,
            name: change.name,
            provider: "github_actions",
            credential_version: change.id,
            pipeline: {
              binding,
              label: "example/ci · workflow 456",
              reviewer: null,
            },
          };
          if (loseSetupReply) {
            loseSetupReply = false;
            return route.abort("failed");
          }
          return route.fulfill({
            json: {
              connection,
              ci_token: "fixture-ci-token",
              review_token: null,
            },
          });
        case "rotate":
          expect(change.id).toBe(connection?.id);
          expect(change.expected).toBe(connection?.credential_version);
          connection!.credential_version = change.credential;
          return route.fulfill({
            json: {
              connection,
              ci_token: "fixture-rotated-ci-token",
              review_token: null,
            },
          });
        case "disconnect":
          expect(change.expected).toBe(connection?.credential_version);
          connection = undefined;
          return route.fulfill({ json: { disconnected: true } });
        default:
          throw new Error("Unexpected integration action");
      }
    },
  );
  await page.route(
    (url) => url.pathname.endsWith("/settings/branch-protections"),
    (route) => {
      const input = route.request().postDataJSON();
      expect(input).toEqual({
        expected_version: protectionVersion,
        rules: [
          {
            branch: "main",
            required_approvals: 0,
            require_last_push_approval: true,
            require_conversation_resolution: true,
            require_linear_history: true,
            required_checks: [],
            required_integrations: [connection!.id],
            required_workflows: [workflow, lint],
          },
        ],
      });
      rules = input.rules;
      protectionVersion++;
      return route.fulfill({ json: { rules, version: protectionVersion } });
    },
  );
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/pulls/1",
    (route) => {
      const base = pull();
      return route.fulfill({
        json: {
          ...base,
          merge_methods: ["merge_commit", "squash", "rebase", "fast_forward"],
          merge_requirements: {
            ...base.merge_requirements,
            checks: [
              {
                context: "ci/test",
                state: reported ? "success" : null,
                description: reported
                  ? "GitHub Actions result for the exact Crab checkout."
                  : "Waiting for GitHub Actions on this commit.",
                target_url: reported ? actionsUrl : null,
                author: reported ? "GitHub Actions" : null,
                updated_at: null,
                run_id: reported ? 10 : null,
                provider: "github_actions",
                head_sha: base.head_oid,
                integration_id: connection?.id,
              },
              {
                context: "Actions / PR #1 / ci.yml",
                provider: "crab_actions",
                workflow_id: workflow,
                head_sha: base.head_oid,
                actions_run_id: nativeRun,
                tested_sha: "e".repeat(40),
                state: "success",
                run_id: 11,
                conclusion: "success",
              },
            ],
          },
        },
      });
    },
  );
  const run = () => ({
    id: 10,
    head_sha: pull().head_oid,
    name: "ci/test",
    status: "completed",
    conclusion: "success",
    details_url: actionsUrl,
    output_title: "GitHub Actions · ci/test",
    author: "GitHub Actions",
    provider: "github_actions",
    version: 1,
    output: {
      title: "GitHub Actions · ci/test",
      summary: "GitHub Actions result for the exact Crab checkout.",
      text: null,
      steps: [],
      annotations: [],
    },
  });
  await page.route(
    (url) =>
      /\/api\/repos\/team\/project\/commits\/[a-f\d]+\/check-runs(?:\/10)?$/.test(
        url.pathname,
      ),
    (route) =>
      route.fulfill({
        json: new URL(route.request().url()).pathname.endsWith("/10")
          ? run()
          : { items: [run()], sha: pull().head_oid, next: null },
      }),
  );

  await page.goto("/team/project/settings");
  await page.getByRole("link", { name: "Integrations", exact: true }).click();
  const connect = page.getByRole("form", { name: "Connect pipeline" });
  await chooseSelectOption(connect.getByLabel("Pipeline"), binding);
  await connect.getByLabel("Check name").fill("ci/test");
  await connect.getByRole("button", { name: "Connect pipeline" }).click();
  await expect(page.getByRole("alert")).toContainText("The response was lost");
  await connect.getByRole("button", { name: "Connect pipeline" }).click();
  await expect(page.getByLabel("CI token", { exact: true })).toHaveValue(
    "fixture-ci-token",
  );
  await expect(page.getByLabel(/reporting token/)).toHaveCount(0);
  await expectNoAccessibilityViolations(page);
  await page.getByRole("button", { name: "Hide credentials" }).click();
  await expect(page.getByLabel("CI token", { exact: true })).toHaveCount(0);
  await expect(
    page.getByText("GitHub Actions · example/ci · workflow 456"),
  ).toBeVisible();
  const runs = page.getByRole("button", { name: "Recent runs for ci/test" });
  await runs.click();
  const history = page.getByRole("dialog", { name: "Recent runs" });
  await expect(history.getByText("No runs yet.")).toBeVisible();
  ran = true;
  await history.getByRole("button", { name: "Refresh runs" }).click();
  await expect(history.getByText("Run #10 · Attempt 2")).toBeVisible();
  await expect(
    history.getByRole("link", { name: pull().head_oid }),
  ).toHaveAttribute(
    "href",
    `/team/project/commit/${pull().head_oid}?repository_id=${lifecycle.repositoryId}`,
  );
  await expect(
    history.getByRole("link", { name: "Open GitHub Actions run" }),
  ).toHaveAttribute("href", actionsUrl);
  await expectNoAccessibilityViolations(page);
  await page.keyboard.press("Escape");
  await expect(runs).toBeFocused();

  const settings = page.getByRole("navigation", {
    name: "Repository settings",
  });
  await settings.getByRole("link", { name: "Branches" }).click();
  await page
    .getByRole("button", { name: "Add branch protection rule" })
    .click();
  await page.getByLabel("Branch name").fill("main");
  await page
    .getByRole("checkbox", {
      name: "Require approval of the most recent reviewable push",
    })
    .check();
  await page
    .getByRole("checkbox", { name: "Require conversation resolution" })
    .check();
  await page.getByRole("checkbox", { name: "Require linear history" }).check();
  await page
    .getByRole("button", { name: "Require a Crab Actions workflow" })
    .click();
  await page
    .getByRole("checkbox", { name: ".github/workflows/ci.yml" })
    .check();
  await page
    .getByRole("checkbox", { name: ".github/workflows/lint.yml" })
    .check();
  const queue = page.getByRole("checkbox", { name: "Require merge queue" });
  const unqueued = page.getByText(
    "No queue approval covers .github/workflows/lint.yml.",
  );
  await queue.check();
  await expect(unqueued).toBeVisible();
  await queue.uncheck();
  await expect(unqueued).toHaveCount(0);
  await page.getByRole("button", { name: "Require a CI connection" }).click();
  await page
    .getByRole("checkbox", { name: "ci/test · GitHub Actions" })
    .check();
  await page.getByRole("button", { name: "Save changes" }).click();
  await expect(
    page.getByText("GitHub Actions · ci/test", { exact: true }),
  ).toBeVisible();
  await expect(
    page.getByText("Conversation resolution required", { exact: true }),
  ).toBeVisible();
  await expect(
    page.getByText("Approval of the most recent push required", {
      exact: true,
    }),
  ).toBeVisible();
  await expect(
    page.getByText("Linear history required", { exact: true }),
  ).toBeVisible();
  await page.goto("/team/project/pull/1");
  await expect(
    page.getByText("Required provider · GitHub Actions"),
  ).toBeVisible();
  await expect(
    page.getByText("Waiting for GitHub Actions on this commit."),
  ).toBeVisible();
  await expect(
    page.getByText("Required workflow · Crab Actions"),
  ).toBeVisible();
  await expect(
    page.getByRole("link", { name: /Tested merge/ }),
  ).toHaveAttribute("href", new RegExp(nativeRun));
  reported = true;
  await page.getByRole("button", { name: "Refresh checks" }).click();
  await page.getByRole("link", { name: "Details", exact: true }).click();
  await expect(
    page.getByText("Provider · GitHub Actions", { exact: true }),
  ).toBeVisible();
  await expect(
    page.getByRole("link", { name: "External details" }),
  ).toHaveAttribute("href", actionsUrl);

  await page.goto("/team/project/settings/integrations");
  await page
    .getByRole("button", { name: "Rotate credentials for ci/test" })
    .click();
  await expect(
    page.getByText("Update the GitHub Actions secrets after rotating."),
  ).toBeVisible();
  await page.getByRole("button", { name: "Confirm rotation" }).click();
  await expect(page.getByLabel("CI token", { exact: true })).toHaveValue(
    "fixture-rotated-ci-token",
  );
  await page.getByRole("button", { name: "Disconnect ci/test" }).click();
  await expect(
    page.getByText("Branch rules that require this connection", {
      exact: false,
    }),
  ).toBeVisible();
  await page.getByRole("button", { name: "Confirm disconnect" }).click();
  await expect(page.getByText("No CI connections.")).toBeVisible();
  await settings.getByRole("link", { name: "Branches" }).click();
  await page.getByRole("button", { name: "Edit main" }).click();
  await expect(
    page.getByRole("checkbox", { name: /Disconnected CI connection/ }),
  ).toBeChecked();
});

test("a fresh repository can configure Buildkite and receive separate CI and review credentials", async ({
  page,
}) => {
  const { lifecycle } = await mockPullRequest(page);
  const pipelineId = "01900000-0000-7000-8000-000000000101";
  let connection: Connection | undefined;
  let retried = false;
  const dispatch = "01900000-0000-7000-8000-000000000102";
  await page.route(
    (url) => url.pathname.endsWith("/runs"),
    (route) =>
      route.fulfill({
        json: [
          {
            id: dispatch,
            updated_at_ms: 1770000000000,
            oid: "a".repeat(40),
            build: 14,
            attempt: 1,
            status: "completed",
            conclusion: "failure",
            details_url: "https://buildkite.com/example/crab-ci/builds/14",
            can_retry: !retried,
          },
        ],
      }),
  );
  await page.route(
    (url) => url.pathname.endsWith(`/runs/${dispatch}/retry`),
    (route) => {
      expect(route.request().method()).toBe("POST");
      expect(route.request().postDataJSON().request_id).toEqual(
        expect.any(String),
      );
      retried = true;
      return route.fulfill({ json: { queued: true } });
    },
  );
  await page.route("**/api/session", (route) =>
    route.fulfill({
      json: {
        authenticated: true,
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
              protection_version: 0,
              protected_branches: [],
            },
          ],
        },
      }),
  );
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/settings/integrations",
    (route) =>
      route.fulfill({
        json: {
          available: true,
          items: connection ? [connection] : [],
          pipelines: [],
          reviewers: ["coderabbit"],
        },
      }),
  );
  await page.route(
    (url) =>
      url.pathname ===
      "/api/repos/team/project/settings/integrations/configure",
    (route) => {
      expect(route.request().method()).toBe("POST");
      expect(route.request().headers()["x-crab-repository-id"]).toBe(
        lifecycle.repositoryId,
      );
      expect(route.request().headers()["x-csrf-token"]).toBe("fixture-csrf");
      const request = route.request().postDataJSON();
      expect(request).toEqual({
        id: expect.any(String),
        name: "Build",
        reviewer: "coderabbit",
        configuration: {
          job: {
            provider: "buildkite",
            organization: "example",
            pipeline: "crab-ci",
            pipeline_id: pipelineId,
            branch: "main",
            commit: "a".repeat(40),
          },
          secret: "fixture-provider-token",
        },
      });
      connection = {
        id: request.id,
        name: request.name,
        provider: "buildkite",
        credential_version: request.id,
        pipeline: {
          binding: request.id,
          label: "example/crab-ci",
          reviewer: "coderabbit",
        },
      };
      return route.fulfill({
        json: {
          connection,
          ci_token: "fixture-buildkite-ci",
          review_token: "fixture-coderabbit-report",
        },
      });
    },
  );

  await page.goto("/team/project/settings/integrations");
  await page.getByRole("button", { name: "Add integration" }).click();
  const form = page.getByRole("form", { name: "Add integration" });
  await chooseSelectOption(
    form.getByLabel("Provider", { exact: true }),
    "buildkite",
  );
  await form.getByLabel("Check name").fill("Build");
  await form.getByLabel("Organization slug").fill("example");
  await form.getByLabel("Pipeline slug").fill("crab-ci");
  await form.getByLabel("Pipeline UUID").fill(pipelineId);
  await form.getByLabel("Control branch").fill("main");
  await form.getByLabel("Control commit SHA").fill("a".repeat(40));
  await form.getByLabel("Buildkite API token").fill("fixture-provider-token");
  await chooseSelectOption(form.getByLabel("Advisory review"), "coderabbit");
  await expect(
    form.getByText("The review step sends pull request changes to CodeRabbit."),
  ).toBeVisible();
  await form.getByRole("button", { name: "Save integration" }).click();
  await expect(page.getByLabel("CI token", { exact: true })).toHaveValue(
    "fixture-buildkite-ci",
  );
  await expect(page.getByLabel("CodeRabbit reporting token")).toHaveValue(
    "fixture-coderabbit-report",
  );
  for (const label of ["CI token", "CodeRabbit reporting token"]) {
    await expect(
      page.getByRole("button", { name: `Copy ${label}`, exact: true }),
    ).toBeVisible();
  }
  await expect(
    page.getByText("Buildkite · example/crab-ci · CodeRabbit review"),
  ).toBeVisible();
  await page.getByRole("button", { name: "Recent runs for Build" }).click();
  const history = page.getByRole("dialog", { name: "Recent runs" });
  await expect(
    history.getByRole("link", { name: "Open Buildkite run" }),
  ).toHaveAttribute("href", "https://buildkite.com/example/crab-ci/builds/14");
  await history.getByRole("button", { name: "Rerun check" }).click();
  await expect(
    history.getByRole("button", { name: "Rerun check" }),
  ).toHaveCount(0);
});

async function repositoryAdmin(page: Page) {
  const { lifecycle } = await mockPullRequest(page);
  await page.route("**/api/session", (route) =>
    route.fulfill({
      json: {
        authenticated: true,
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
              protection_version: 0,
              protected_branches: [],
            },
          ],
        },
      }),
  );
  return lifecycle;
}

test("repository admins reuse a shared pipeline without receiving credentials", async ({
  page,
}) => {
  const lifecycle = await repositoryAdmin(page);
  const job = {
    id: "01900000-0000-7000-8000-000000000101",
    name: "Linux",
    provider: "azure_pipelines",
    label: "org/project #5 · main",
  };
  const path = "/api/repos/team/project/settings/integrations";
  let attached: string | undefined;
  await page.route(
    (url) => url.pathname === path,
    (route) =>
      route.fulfill({
        json: {
          available: true,
          items: attached
            ? [
                {
                  name: job.name,
                  id: attached,
                  credential_version: attached,
                  provider: job.provider,
                  pipeline: {
                    binding: job.id,
                    label: job.label,
                    reviewer: null,
                    organization: "org",
                  },
                },
              ]
            : [],
          pipelines: [],
          shared: [job],
          reviewers: [],
        },
      }),
  );
  await page.route(
    (url) => url.pathname === path + "/attach",
    (route) => {
      expect(route.request().headers()["x-crab-repository-id"]).toBe(
        lifecycle.repositoryId,
      );
      const body = route.request().postDataJSON();
      expect(body).toEqual({ id: expect.any(String), binding: job.id });
      attached = body.id;
      return route.fulfill({ json: { attached: true } });
    },
  );
  await page.goto("/team/project/settings/integrations");
  await page.getByRole("button", { name: "Use Linux" }).click();
  await expect(page.getByText(/Organization · Azure Pipelines/)).toBeVisible();
  await expect(page.getByLabel("CI token")).toHaveCount(0);
  await expect(
    page.getByRole("button", { name: /Rotate credentials|Use Linux/ }),
  ).toHaveCount(0);
  await expect(
    page.getByRole("button", { name: "Disconnect Linux" }),
  ).toBeVisible();
});

test("repository deployment lookup retries token errors and keeps IDs as strings", async ({
  page,
}) => {
  const lifecycle = await repositoryAdmin(page);
  const path = "/api/repos/team/project/settings/integrations";
  let connection: Connection | undefined;
  await page.route(
    (url) => url.pathname === path,
    (route) =>
      route.fulfill({
        json: {
          available: true,
          items: connection ? [connection] : [],
          shared: [],
          pipelines: [],
          reviewers: [],
        },
      }),
  );
  await page.route(
    (url) => url.pathname === path + "/resources",
    (route) => {
      expect(route.request().headers()["x-crab-repository-id"]).toBe(
        lifecycle.repositoryId,
      );
      const body = route.request().postDataJSON();
      if (body.secret === "old-token")
        return route.fulfill({
          status: 400,
          json: { error: { message: "Check the account and token access." } },
        });
      expect(body).toEqual({ provider: "render", secret: "replacement-token" });
      return route.fulfill({ json: [{ id: "srv-web", name: "web" }] });
    },
  );
  await page.route(
    (url) => url.pathname === path + "/configure",
    (route) => {
      const { id, name, configuration } = route.request().postDataJSON();
      expect(configuration).toEqual({
        job: { provider: "render", service_id: "srv-web" },
        secret: "replacement-token",
      });
      connection = {
        id,
        name,
        provider: "render",
        credential_version: id,
        pipeline: { binding: id, label: "srv-web", reviewer: null },
      };
      return route.fulfill({ json: { attached: true } });
    },
  );
  await page.goto("/team/project/settings/integrations");
  await page.getByRole("button", { name: "Add integration" }).click();
  const form = page.getByRole("form", { name: "Add integration" });
  await chooseSelectOption(
    form.getByLabel("Provider", { exact: true }),
    "render",
  );
  await form.getByLabel("Check name").fill("Deploy");
  const key = form.getByLabel("Render API key");
  const find = form.getByRole("button", { name: "Find Render services" });
  await key.fill("old-token");
  await find.click();
  await expect(
    page.getByText("Check the account and token access.", { exact: true }),
  ).toBeVisible();
  await key.fill("replacement-token");
  await find.click();
  await chooseSelectOption(form.getByLabel("Select a service"), {
    label: "web (#srv-web)",
  });
  await form.getByRole("button", { name: "Save integration" }).click();
  await expect(
    page.getByRole("button", { name: "Disconnect Deploy" }),
  ).toBeVisible();
  await expect(
    page.getByRole("button", { name: /Rotate credentials/ }),
  ).toHaveCount(0);
  await expect(page.getByLabel("CI token")).toHaveCount(0);
});

test("a repository retrieval policy requires the trusted runner pin", async ({
  page,
}) => {
  await repositoryAdmin(page);
  const path = "/api/repos/team/project/settings/integrations";
  await page.route(
    (url) => url.pathname === path,
    (route) =>
      route.fulfill({
        json: {
          available: true,
          items: [],
          shared: [],
          pipelines: [],
          reviewers: [],
          policies: [
            { id: "retrieval", name: "Retrieval quality", category: "Data" },
          ],
        },
      }),
  );
  await page.route(
    (url) => url.pathname === path + "/configure",
    (route) =>
      route.fulfill({
        status: 409,
        json: { error: { message: "Stop after recording the request." } },
      }),
  );
  await page.goto("/team/project/settings/integrations");
  await page.getByRole("button", { name: "Add integration" }).click();
  const form = page.getByRole("form", { name: "Add integration" });
  await chooseSelectOption(
    form.getByLabel("Provider", { exact: true }),
    "external",
  );
  for (const [name, value] of Object.entries({
    "Check name": "Quality",
    "Connector name": "Trusted CI",
    "Connector HTTPS endpoint": "https://ci.example.org",
    Job: "verify",
    "Pinned revision": "v1",
    "Connector bearer token": "fixture-token",
  }))
    await form.getByLabel(name, { exact: true }).fill(value);
  await form.getByText("Required policy results", { exact: false }).click();
  await form.getByLabel("Retrieval quality").check();
  const pin = form.getByLabel("Retrieval policy pin");
  await pin.fill("{");
  const save = form.getByRole("button", { name: "Save integration" });
  await save.click();
  await expect(pin).toHaveJSProperty(
    "validationMessage",
    "Paste the JSON output from --print-pin.",
  );
  const policy = {
    policy_sha256: "a".repeat(64),
    runner_sha256: "b".repeat(64),
    roster_sha256: "c".repeat(64),
    min_score_ppm: 900000,
    max_drop_ppm: 20000,
  };
  await pin.fill(JSON.stringify(policy));
  const request = page.waitForRequest(
    (req) => new URL(req.url()).pathname === path + "/configure",
  );
  await save.click();
  expect((await request).postDataJSON()).toMatchObject({
    retrieval: policy,
    configuration: { policies: ["retrieval"] },
  });
});
