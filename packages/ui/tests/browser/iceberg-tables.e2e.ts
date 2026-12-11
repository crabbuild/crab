import { expect, test } from "@playwright/test";
import { mockPullRequest } from "./pulls/fixture";

test("table creation pins the displayed branch and retries the same request", async ({
  page,
}) => {
  test.setTimeout(120_000);
  const { lifecycle } = await mockPullRequest(page);
  const branch = "refs/heads/feature/docs";
  let created = false;
  const writes: unknown[] = [];
  await page.route("**/api/session", (route) =>
    route.fulfill({
      json: {
        authenticated: true,
        mode: "oidc",
        csrf: "fixture-csrf",
        sign_in_id: "iceberg-session",
        user: { issuer: "fixture", subject: "alice", name: "Alice" },
      },
    }),
  );
  await page.route("**/api/repos/team/project/tables/maintenance", (route) =>
    route.fulfill({
      json: {
        reference: null,
        retention: null,
        due_ms: null,
        running_since_ms: null,
        history: [],
      },
    }),
  );
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/tables",
    async (route) => {
      const request = route.request();
      const rev = new URL(request.url()).searchParams.get("rev");
      if (request.method() === "POST") {
        expect(request.headers()["x-csrf-token"]).toBe("fixture-csrf");
        expect(request.headers()["x-crab-repository-id"]).toBe(
          lifecycle.repositoryId,
        );
        const input = request.postDataJSON();
        writes.push(input);
        expect(input).toMatchObject({
          reference: branch,
          expected_head: lifecycle.head,
          change: {
            kind: "create_table",
            namespace: "analytics",
            name: "events",
            schema: {
              type: "struct",
              fields: [{ id: 1, name: "id", type: "long", required: true }],
            },
          },
        });
        if (writes.length === 1) {
          return route.abort("failed");
        }
        expect(writes[0]).toEqual(input);
        created = true;
        return route.fulfill({ json: { committed: true } });
      }
      return route.fulfill({
        json: {
          connection: {
            warehouse: `team/project/${branch}`,
            reference: rev === lifecycle.head ? lifecycle.head : branch,
            s3_endpoint: "http://s3.example.test",
            region: "us-east-1",
          },
          commit: lifecycle.head,
          namespaces: [],
          tables: created ? ["events"] : [],
          table: created
            ? {
                name: "analytics.events",
                location: "s3://fixture--tables/events",
                schema: {
                  fields: [{ name: "id", type: "long", required: true }],
                },
                current_snapshot: null,
                snapshot_count: 0,
                snapshots: [],
              }
            : null,
        },
      });
    },
  );
  await page.goto("/team/project/tables/feature%2Fdocs?namespace=analytics", {
    waitUntil: "domcontentloaded",
  });
  await page.getByRole("button", { name: "Create table", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Create table" });
  await dialog.getByLabel("Table name").fill("events");
  await dialog.getByLabel("Column 1 name").fill("id");
  await dialog.getByLabel("Column 1 type").selectOption("long");
  await dialog.getByLabel("Required", { exact: true }).check();
  await dialog
    .getByRole("button", { name: "Create table", exact: true })
    .click();
  await expect(dialog.getByRole("alert")).toContainText(
    "The response was lost",
  );
  await dialog
    .getByRole("button", { name: "Create table", exact: true })
    .click();
  await expect(
    page.getByRole("heading", { name: "analytics.events" }),
  ).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Rename table" }),
  ).toBeVisible();
  await page.goto(
    `/team/project/tables/${lifecycle.head}?namespace=analytics&table=events`,
    { waitUntil: "domcontentloaded" },
  );
  await expect(
    page.getByRole("heading", { name: "analytics.events" }),
  ).toBeVisible();
  await expect(page.getByRole("button", { name: "Drop table" })).toHaveCount(0);
});
