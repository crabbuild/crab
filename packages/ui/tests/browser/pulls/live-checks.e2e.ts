import { expect, test } from "@playwright/test";
import { mockPullRequest } from "./fixture";

test("a native commit check links to its exact Actions run", async ({
  page,
}) => {
  const fixture = await mockPullRequest(page);
  const head = fixture.pull().head_oid;
  const root = `/api/repos/team/project/commits/${head}/check-runs`;
  const id = "01941d40-a8b2-74ee-b639-8d0671d97033";
  const check = {
    id: 12,
    head_sha: head,
    name: "Actions / ci.yml",
    author: "Crab Actions",
    provider: "crab_actions",
    actions_run_id: id,
    status: "completed",
    conclusion: "success",
    version: 3,
  };
  await page.route(
    (url) => url.pathname === root,
    (route) =>
      route.fulfill({ json: { sha: head, items: [check], next: null } }),
  );
  await page.route(
    (url) => url.pathname === root + "/12",
    (route) =>
      route.fulfill({
        json: {
          ...check,
          output: {
            title: "Workflow succeeded",
            summary: "Build and test",
            steps: [],
            annotations: [],
          },
        },
      }),
  );
  await page.goto("/team/project/pull/1/checks");
  await expect(page.getByText("Provider · Crab Actions")).toBeVisible();
  await expect(
    page.getByRole("link", { name: "View workflow run" }),
  ).toHaveAttribute("href", `/team/project/actions/runs/${id}`);
  await expect(page.getByText("External details")).toHaveCount(0);
});

test("live head checks retain the selected log and pause in a hidden tab", async ({
  page,
}) => {
  const fixture = await mockPullRequest(page);
  const root = "/api/repos/team/project";
  const head = fixture.pull().head_oid;
  let version = 1;
  let reads = 0;
  let detailReads = 0;
  let access = true;
  let failure = 404;
  const run = () => ({
    id: 7,
    head_sha: head,
    name: "ci/live",
    status: version === 2 ? "completed" : "in_progress",
    conclusion: version === 2 ? "success" : null,
    provider: "crab",
    author: "CI reporter",
    version,
  });
  await page.route(
    (url) => url.pathname === `${root}/pulls/1`,
    (route) =>
      route.fulfill(
        access
          ? {
              json: {
                ...fixture.pull(),
                merge_requirements: {
                  ...fixture.pull().merge_requirements,
                  checks: [
                    {
                      context: "ci/live",
                      head_sha: head,
                      provider: "crab_check_run",
                      run_id: 7,
                      state: version === 2 ? "success" : "pending",
                    },
                  ],
                },
              },
            }
          : {
              status: failure,
              json: {
                error: {
                  message:
                    failure === 404
                      ? "Pull request unavailable"
                      : "Temporary failure",
                },
              },
            },
      ),
  );
  await page.route(
    (url) => url.pathname === `${root}/commits/${head}/check-runs`,
    (route) => {
      reads += 1;
      expect(route.request().headers()["x-crab-repository-id"]).toBe(
        fixture.lifecycle.repositoryId,
      );
      return route.fulfill({ json: { sha: head, items: [run()], next: null } });
    },
  );
  await page.route(
    (url) => url.pathname === `${root}/commits/${head}/check-runs/7`,
    (route) => {
      detailReads += 1;
      return route.fulfill({
        json: {
          ...run(),
          output: {
            title: "CI output",
            summary: "Build and test",
            annotations: [],
            steps: [
              {
                name: "Test project",
                status: run().status,
                conclusion: run().conclusion,
                log: ["Starting job", "Finished job", "Rerunning job"][
                  version - 1
                ],
              },
            ],
          },
        },
      });
    },
  );
  await page.clock.install();
  await page.goto("/team/project/pull/1/checks?check=7");
  await expect(page.getByText("Required checks are waiting")).toBeVisible();
  const step = page.getByRole("button", { name: /Test project/ });
  await step.click();
  await expect(page.getByText("Starting job")).toBeVisible();
  await page.clock.fastForward(5_000);
  await expect.poll(() => reads).toBeGreaterThan(1);
  expect(detailReads).toBe(1);

  async function visibility(hidden: boolean) {
    await page.evaluate((hidden) => {
      Object.defineProperty(document, "hidden", {
        configurable: true,
        value: hidden,
      });
      document.dispatchEvent(new Event("visibilitychange"));
    }, hidden);
  }
  await visibility(true);
  const hiddenReads = reads;
  version = 2;
  await page.clock.fastForward(20_000);
  expect(reads).toBe(hiddenReads);
  await expect(page.getByText("Starting job")).toBeVisible();

  await visibility(false);
  await expect(page.getByText("All required checks have passed")).toBeVisible();
  await expect(page.getByText("Finished job")).toBeVisible();
  await expect(step).toHaveAttribute("aria-expanded", "true");
  await expect(step).toBeFocused();
  expect(detailReads).toBe(2);

  version = 3;
  await page.clock.fastForward(15_000);
  await expect(page.getByText("Required checks are waiting")).toBeVisible();
  await expect(page.getByText("Rerunning job")).toBeVisible();
  await expect(step).toHaveAttribute("aria-expanded", "true");
  expect(detailReads).toBe(3);

  access = false;
  await page.clock.fastForward(10_000);
  await expect(page.getByRole("alert")).toContainText(
    "Pull request unavailable",
  );
  await expect(page.getByText("Rerunning job")).toHaveCount(0);
  failure = 503;
  await page.getByRole("button", { name: "Try again" }).click();
  await expect(page.getByRole("alert")).toContainText("Temporary failure");
  await expect(page.getByText("Rerunning job")).toHaveCount(0);
});

test("a queued Checks tab follows the current candidate as it is rebuilt", async ({
  page,
}) => {
  const fixture = await mockPullRequest(page);
  const pull = fixture.pull();
  const root = "/api/repos/team/project";
  const first = "d".repeat(40);
  const second = "e".repeat(40);
  let commit: string | undefined;
  const inspected: string[] = [];
  await page.route(
    (url) => url.pathname === `${root}/pulls/1`,
    (route) =>
      route.fulfill({
        json: { ...pull, merge_queued: true, merge_queue_required: true },
      }),
  );
  await page.route(
    (url) => url.pathname === `${root}/pulls/1/merge-candidate`,
    (route) =>
      route.fulfill({
        json: {
          preview: null,
          candidate: commit
            ? {
                commit,
                base_oid: pull.base_oid,
                head_oid: pull.head_oid,
                ref_name: "refs/crab/merge-queue/1",
                current: true,
                can_remove: false,
                required_checks: [
                  {
                    context: "ci/candidate",
                    provider: "github_actions",
                    head_sha: commit,
                    state: commit === first ? "pending" : "success",
                  },
                ],
              }
            : null,
        },
      }),
  );
  await page.route(
    (url) => url.pathname.endsWith("/check-runs"),
    (route) => {
      const oid = new URL(route.request().url()).pathname.split("/").at(-2)!;
      inspected.push(oid);
      return route.fulfill({ json: { sha: oid, items: [], next: null } });
    },
  );
  await page.clock.install();
  await page.goto("/team/project/pull/1/checks?candidate=1");
  await expect(page.getByText(/reaches a build slot/)).toBeVisible();
  expect(inspected).toEqual([]);

  commit = first;
  await page.clock.fastForward(5_000);
  const summary = page.locator(".required-checks");
  await expect(summary.getByTitle(first)).toBeVisible();
  await expect(summary).toContainText("Required checks are waiting");
  await expect.poll(() => inspected).toContain(first);

  commit = second;
  await page.clock.fastForward(5_000);
  await expect(summary.getByTitle(second)).toBeVisible();
  await expect(summary).toContainText("All required checks have passed");
  await expect(summary.getByTitle(first)).toHaveCount(0);
  await expect.poll(() => inspected).toContain(second);
  expect(inspected).not.toContain(pull.head_oid);
});

test("Checks opens the blocking report and keeps the inspected log while filtering runs", async ({
  page,
}) => {
  const fixture = await mockPullRequest(page);
  const pull = fixture.pull();
  const root = "/api/repos/team/project";
  const runs = [
    { id: 9, name: "docs", status: "completed", conclusion: "success" },
    { id: 8, name: "build", status: "in_progress", conclusion: null },
    { id: 7, name: "test", status: "completed", conclusion: "failure" },
    { id: 6, name: "test", status: "completed", conclusion: "success" },
    { id: 5, name: "deploy", status: "completed", conclusion: "skipped" },
    { id: 4, name: "optional", status: "completed", conclusion: "skipped" },
  ].map((run) => ({
    ...run,
    head_sha: pull.head_oid,
    author: "CI",
    version: 1,
  }));
  const checks = [
    { context: "docs", state: "success", run_id: 9 },
    { context: "build", state: "pending", run_id: 8 },
    {
      context: "test",
      state: "success",
      additional_report: { state: "failure", run_id: 7 },
    },
    {
      context: "deploy",
      state: "failure",
      run_id: 5,
      provider: "github_actions",
      conclusion: "skipped",
    },
  ];
  await page.route(
    (url) => url.pathname === root + "/pulls/1",
    (route) =>
      route.fulfill({
        json: {
          ...pull,
          merge_requirements: { ...pull.merge_requirements, checks },
        },
      }),
  );
  const details: number[] = [];
  await page.route(rootMatcher, (route) => {
    const last = new URL(route.request().url()).pathname.split("/").at(-1);
    if (last === "check-runs")
      return route.fulfill({
        json: { sha: pull.head_oid, items: runs, next: null },
      });
    const run = runs.find((item) => item.id === Number(last))!;
    details.push(run.id);
    return route.fulfill({
      json: {
        ...run,
        output: {
          title: "Result",
          summary: "Run summary",
          annotations: [],
          steps: [{ ...run, name: "Execute tests", log: "Run " + run.id }],
        },
      },
    });
  });
  function rootMatcher(url: URL) {
    return url.pathname.startsWith(
      root + "/commits/" + pull.head_oid + "/check-runs",
    );
  }
  await page.goto("/team/project/pull/1/checks");
  const summary = page.locator(".required-checks");
  await expect(summary).toContainText("2 failed · 1 pending · 1 passed");
  await expect(summary.getByText("docs", { exact: true })).toHaveCount(0);
  await summary.getByRole("button", { name: "Show passed" }).click();
  await expect(summary.getByText("docs", { exact: true })).toBeVisible();
  const list = page.getByRole("complementary", { name: "Check runs" });
  await expect(list.getByRole("link").first()).toContainText(
    "Failure · Required",
  );
  await expect(list.getByRole("link").last()).not.toContainText("Required");
  const log = page.locator(".check-steps pre");
  await expect(log).toBeVisible();
  await expect(log).toHaveText("Run 7");
  const step = page.getByRole("button", { name: /Execute tests/ });
  await step.click();
  await page.getByRole("button", { name: "Jump to failed step" }).click();
  await expect(step).toBeFocused();
  await expect(log).toBeVisible();
  await list.getByRole("button", { name: "Failed 2" }).click();
  await expect(list.getByRole("link")).toHaveText([
    /test.*Failure/,
    /deploy.*Skipped/,
  ]);
  await list.getByRole("button", { name: "Active 1" }).click();
  await list.getByRole("searchbox").fill("test");
  await expect(list.getByText("No matching runs on this page.")).toBeVisible();
  await list.getByRole("button", { name: "Clear filters" }).click();
  await expect(log).toBeVisible();
  expect(details).toEqual([7]);
  await list.getByRole("link", { name: /build/ }).click();
  await expect(page.locator(".check-run-heading h3")).toHaveText("build");
  await page.reload();
  await expect(page.locator(".check-run-heading h3")).toHaveText("build");
});

test("retrieval judgments link the first relevant hit to each tested snapshot", async ({
  page,
}) => {
  const fixture = await mockPullRequest(page);
  const head = fixture.pull().head_oid;
  const base = "b".repeat(40);
  const root = `/api/repos/team/project/commits/${head}/check-runs`;
  const check = {
    id: 12,
    head_sha: head,
    name: "Search",
    author: "Crab CI",
    provider: "external",
    status: "completed",
    conclusion: "failure",
    version: 1,
  };
  const report = {
    repository: fixture.lifecycle.repositoryId,
    config: "default",
    split: "train",
    base,
    candidate: head,
    policy_sha256: "d".repeat(64),

    k: 10,
    queries: [
      {
        id: "near-five",
        slice: "survey",
        scores: [1000000, 630930],
        hits: [
          [1, 3],
          [2, 5],
        ],
      },
      {
        id: "deleted",
        slice: "survey",
        scores: [1000000, 0],
        hits: [[1, 0], null],
      },
    ],
  };
  await page.route(
    (url) => url.pathname === root,
    (route) =>
      route.fulfill({
        json: { sha: head, items: [check], next: null },
      }),
  );
  await page.route(
    (url) => url.pathname === root + "/12",
    (route) =>
      route.fulfill({
        json: {
          ...check,
          output: {
            title: "Comparison",
            summary: "Review changed results",
            annotations: [],
            steps: [
              {
                name: "Retrieval quality",
                status: "completed",
                conclusion: "failure",
                log: JSON.stringify(report),
              },
              {
                name: "Retrieval release",
                status: "completed",
                conclusion: "failure",
                log: JSON.stringify({
                  ...report,
                  policy_sha256: "a".repeat(64),
                  release: {
                    action: "rollback",
                    source: "c".repeat(40),
                    tree: "e".repeat(40),
                  },
                }),
              },
            ],
          },
        },
      }),
  );
  await page.goto("/team/project/pull/1/checks?check=12");
  const toggle = page.getByRole("button", { name: /Retrieval quality/ });
  await expect(toggle).toBeVisible();
  if ((await toggle.getAttribute("aria-expanded")) !== "true")
    await toggle.click();
  const table = page.getByRole("table", { name: /First relevant result/ });
  await expect(page.getByText("dddddddddddd")).toBeVisible();
  await expect(table.getByText("Regressed")).toHaveCount(2);
  await expect(table.getByText("No relevant hit")).toBeVisible();
  for (const [side, rev, row] of [
    ["base", base, "4"],
    ["candidate", head, "6"],
  ]) {
    const hit = table.getByRole("link", {
      name: new RegExp(`near-five ${side}`),
    });
    await expect(hit).toHaveAttribute("href", new RegExp(`${rev}.*row=${row}`));
    await hit.focus();
    await expect(hit).toBeFocused();
  }
  await toggle.click();
  const release = page.getByRole("button", { name: /Retrieval release/ });
  if ((await release.getAttribute("aria-expanded")) !== "true")
    await release.click();
  await expect(page.getByText(/Restore ccc/)).toBeVisible();
  await expect(page.getByText("aaaaaaaaaaaa")).toBeVisible();
  await expect(table.getByText("Regressed")).toHaveCount(2);
});
