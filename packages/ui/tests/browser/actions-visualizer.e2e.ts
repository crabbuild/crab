import { expect, test } from "@playwright/test";

const REPO_ID = "00000000-0000-4000-8000-000000000123";
const RUN_ID = "00000000-0000-7000-8000-000000000456";
const COMMIT = "9a1e1cbd9d4a0ec6f1c1c572fc1b082c97572697";

const RICH_JOBS = [
  {
    id: "lint[0]",
    workflow: ".github/workflows/ci-pipeline.yml",
    state: "success",
    runner: "ubuntu-latest",
    needs: [],
    matrix: {},
  },
  {
    id: "security-audit[0]",
    workflow: ".github/workflows/ci-pipeline.yml",
    state: "success",
    runner: "ubuntu-latest",
    needs: [],
    matrix: {},
  },
  {
    id: "build[0]",
    workflow: ".github/workflows/ci-pipeline.yml",
    state: "success",
    runner: "ubuntu-latest",
    needs: ["lint[0]"],
    matrix: { target: "linux-x86_64" },
  },
  {
    id: "build[1]",
    workflow: ".github/workflows/ci-pipeline.yml",
    state: "failure",
    runner: "ubuntu-latest",
    needs: ["lint[0]"],
    matrix: { target: "linux-aarch64" },
  },
  {
    id: "build[2]",
    workflow: ".github/workflows/ci-pipeline.yml",
    state: "success",
    runner: "macos-14",
    needs: ["lint[0]"],
    matrix: { target: "macos-aarch64" },
  },
  {
    id: "build[3]",
    workflow: ".github/workflows/ci-pipeline.yml",
    state: "success",
    runner: "windows-latest",
    needs: ["lint[0]"],
    matrix: { target: "windows-x86_64" },
  },
  {
    id: "test[0]",
    workflow: ".github/workflows/ci-pipeline.yml",
    state: "success",
    runner: "ubuntu-latest",
    needs: ["build[0]", "build[1]", "build[2]", "build[3]"],
    matrix: { suite: "unit" },
  },
  {
    id: "test[1]",
    workflow: ".github/workflows/ci-pipeline.yml",
    state: "running",
    runner: "ubuntu-latest",
    needs: ["build[0]", "build[1]", "build[2]", "build[3]"],
    matrix: { suite: "integration" },
  },
  {
    id: "docs-check[0]",
    workflow: ".github/workflows/ci-pipeline.yml",
    state: "skipped",
    runner: "ubuntu-latest",
    needs: ["lint[0]"],
    matrix: {},
  },
  {
    id: "release-gate[0]",
    workflow: ".github/workflows/ci-pipeline.yml",
    state: "blocked",
    runner: "ubuntu-latest",
    needs: ["test[0]", "test[1]", "security-audit[0]", "docs-check[0]"],
    matrix: {},
  },
];

const BASE_MS = 1_798_800_000_000;
const RICH_TIMINGS = {
  0: { started_ms: BASE_MS, finished_ms: BASE_MS + 24_000 },
  1: { started_ms: BASE_MS, finished_ms: BASE_MS + 18_000 },
  2: { started_ms: BASE_MS + 24_000, finished_ms: BASE_MS + 92_000 },
  3: { started_ms: BASE_MS + 24_000, finished_ms: BASE_MS + 138_000 },
  4: { started_ms: BASE_MS + 24_000, finished_ms: BASE_MS + 104_000 },
  5: { started_ms: BASE_MS + 24_000, finished_ms: BASE_MS + 116_000 },
  6: { started_ms: BASE_MS + 138_000, finished_ms: BASE_MS + 182_000 },
  7: { started_ms: BASE_MS + 138_000, finished_ms: BASE_MS + 205_000 },
};

async function setupRoutes(page: import("@playwright/test").Page) {
  await page.route("**/api/**", async (route) => {
    const req = route.request();
    const url = new URL(req.url());
    const path = url.pathname;
    if (path === "/api/session") {
      return route.fulfill({
        json: {
          authenticated: true,
          mode: "oidc",
          csrf: "test-csrf",
          sign_in_id: "00000000-0000-4000-8000-000000000001",
          user: { issuer: "test", subject: "alice", name: "Alice Developer" },
          can_sign_up: false,
        },
      });
    }
    if (path === "/api/profile") {
      return route.fulfill({
        json: {
          id: "00000000-0000-4000-8000-000000000011",
          handle: "alice",
          name: "Alice Developer",
          version: 1,
        },
      });
    }
    if (path === "/api/repos") {
      return route.fulfill({
        json: {
          repositories: [
            {
              id: REPO_ID,
              owner: "acme",
              name: "ripgrep",
              description: "Fast regex search tool",
              visibility: "private",
              default_branch: "main",
              access: "write",
              archive_version: 0,
              archived: false,
              protection_version: 0,
              protected_branches: [],
            },
          ],
        },
      });
    }
    if (path.endsWith("/actions/workflows")) {
      return route.fulfill({
        json: {
          commit: COMMIT,
          diagnostic: null,
          workflows: [
            { path: ".github/workflows/ci-pipeline.yml", diagnostic: null },
            { path: ".github/workflows/smoke.yml", diagnostic: null },
          ],
          dispatch_forms: {
            ".github/workflows/ci-pipeline.yml": { inputs: [] },
            ".github/workflows/smoke.yml": { inputs: [] },
          },
        },
      });
    }
    if (path.endsWith("/actions/workflows/ci-pipeline.yml/plan")) {
      return route.fulfill({
        json: {
          commit: COMMIT,
          matched: true,
          plan_digest: "sha256:demo",
          jobs: RICH_JOBS.map((j) => ({
            ...j,
            state: j.needs.length === 0 ? "queued" : "blocked",
          })),
        },
      });
    }
    if (path.endsWith("/actions/skipped")) {
      return route.fulfill({ json: { items: [], next: null } });
    }
    if (path.endsWith(`/actions/runs/${RUN_ID}`)) {
      return route.fulfill({
        json: {
          revision: {
            title: "ci: add multi-stage matrix pipeline",
            author: "Alice Developer",
          },
          actor: {
            profile: {
              id: "00000000-0000-4000-8000-000000000011",
              handle: "alice",
              name: "Alice Developer",
            },
          },
          timings: RICH_TIMINGS,
          source: "retained",
          run: {
            key: { run: RUN_ID, attempt: 1 },
            path: ".github/workflows/ci-pipeline.yml",
            reference: "refs/heads/main",
            commit: COMMIT,
            queued_ms: BASE_MS,
            source_expires_ms: BASE_MS + 86_400_000,
            push: null,
          },
          status: "failure",
          jobs: RICH_JOBS,
          executor_jobs: ["test[1]"],
          artifacts: [],
          finished_ms: BASE_MS + 205_000,
          execution_enabled: false,
        },
      });
    }
    if (path.endsWith("/actions/runs")) {
      return route.fulfill({
        json: { runs: [], next: null },
      });
    }
    if (path.endsWith("/refs")) {
      return route.fulfill({
        json: {
          refs: [{ name: "refs/heads/main", target: COMMIT, kind: "branch" }],
          default_branch: "refs/heads/main",
          truncated: false,
        },
      });
    }
    if (path.endsWith("/blob")) {
      const pathHex = url.searchParams.get("path_hex") ?? "";
      if (pathHex.endsWith("63692d706970656c696e652e796d6c")) {
        return route.fulfill({
          contentType: "text/plain",
          body: `name: CI Pipeline
on:
  workflow_dispatch:
  push:
    branches: [main]
jobs:
  lint:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - name: Check formatting
        run: |
          cargo fmt --check
          cargo clippy -- -D warnings
  test:
    needs: lint
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - name: Run unit tests
        run: cargo test --workspace
`,
        });
      }
      return route.fulfill({ status: 404, body: "" });
    }
    if (path.endsWith("/star")) {
      return route.fulfill({
        json: { count: 0, starred: false, version: 0 },
      });
    }
    if (path === "/api/notifications/unread") {
      return route.fulfill({ json: { unread: false } });
    }
    if (path === "/api/organizations") {
      return route.fulfill({ json: { items: [] } });
    }
    return route.fulfill({ json: {} });
  });
}

test("workflow visualizer renders matrix groups, critical path, filters, and timeline", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 960 });
  await setupRoutes(page);

  await page.goto(`/acme/ripgrep/actions/runs/${RUN_ID}`);
  const graph = page.getByRole("region", { name: "Job graph" });
  await expect(graph).toBeVisible();

  // Matrix cards show aggregate counts and auto-expand the failing build matrix.
  const buildMatrix = graph.getByRole("button", {
    name: "Matrix build (4 jobs)",
  });
  await expect(buildMatrix).toHaveAttribute("aria-expanded", "true");
  await expect(graph.getByRole("button", { name: "build[1]" })).toBeVisible();

  // Expand all matrices opens the test matrix and flips the toggle label.
  await graph.getByRole("button", { name: "Expand all matrices" }).click();
  await expect(graph.getByRole("button", { name: "test[1]" })).toBeVisible();
  await expect(
    graph.getByRole("button", { name: "Collapse matrices" }),
  ).toBeVisible();

  // Toggle critical path highlight.
  await graph.getByRole("button", { name: /Critical path/ }).click();
  await expect(
    graph.getByRole("button", { name: /Critical path/ }),
  ).toHaveAttribute("aria-pressed", "true");

  // Switch to Timeline waterfall view and verify timed and untimed rows.
  await graph.getByRole("tab", { name: "Timeline" }).click();
  const timeline = graph.getByRole("region", { name: "Execution timeline" });
  await expect(timeline).toBeVisible();
  await expect(timeline.getByText("build (linux-aarch64)")).toBeVisible();
  await expect(timeline.getByText("docs-check")).toBeVisible();
  await expect(timeline.getByText("release-gate")).toBeVisible();

  // Switch back to Graph and verify status filter pill and zoom controls.
  await graph.getByRole("tab", { name: "Graph" }).click();
  await graph.getByRole("button", { name: /Failed/ }).click();
  await expect(graph.getByRole("button", { name: /Failed/ })).toHaveAttribute(
    "aria-pressed",
    "true",
  );
  await graph.getByRole("button", { name: "Zoom in" }).click();
  await expect(graph.getByRole("button", { name: "Reset zoom" })).toBeVisible();
});

test("workflow detail page automatically visualizes YAML definition and steps", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 960 });
  await setupRoutes(page);

  await page.goto(
    "/acme/ripgrep/actions?workflow=.github%2Fworkflows%2Fci-pipeline.yml",
  );
  const graph = page.getByRole("region", { name: "Job graph" });
  await expect(graph).toBeVisible();
  await expect(graph.getByText("Definition")).toBeVisible();

  const steps = graph.getByRole("region", { name: "Job steps" });
  await expect(steps).toBeVisible();
  await expect(steps.getByText("Check formatting")).toBeVisible();

  // Expand a multi-line run step to inspect its full script.
  await steps.getByRole("button", { name: /Check formatting/ }).click();
  await expect(steps.getByText("cargo clippy -- -D warnings")).toBeVisible();

  // Clicking another job in the DAG switches the step flow panel.
  await graph.getByRole("button", { name: "test" }).click();
  await expect(steps.getByText("Run unit tests")).toBeVisible();
});
