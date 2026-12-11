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

// Two small PyArrow files with Iceberg field IDs. The second predates a
// metadata-only rename and an int-to-long promotion.
const previewFiles = [
  "UEFSMRUEFRAVFEwVAhUAEgAACBwBAAAAAAAgABUAFQYVCiwVAhUQFQYVBhwYCAEAAAAAACAAGAgBAAAAAAAgABYAKAgBAAAAAAAgABgIAQAAAAAAIAAREQAAAAMIAQIAFQQVFhUaTBUCFQASAAALKAcAAAB0YWctcm93FQAVEhUWLBUCFRAVBhUGHDYAKAd0YWctcm93GAd0YWctcm93EREAAAAJIAIAAAACAQECABUEGTw1ABgGc2NoZW1hFQQAFQQlABgIZXZlbnRfaWRVAgAVDCUCGAdwYXlsb2FkJQA1BBwcAAAAFgIZHBksJgAcFQQZNQAGEBkYCGV2ZW50X2lkFQIWAhawARa4ASY4JggcGAgBAAAAAAAgABgIAQAAAAAAIAAWACgIAQAAAAAAIAAYCAEAAAAAACAAEREAGSwVBBUAFQIAFQAVEBUCAAAAJgAcFQwZNQAGEBkYB3BheWxvYWQVAhYCFpYBFp4BJvYBJsABHDYAKAd0YWctcm93GAd0YWctcm93EREAGSwVBBUAFQIAFQAVEBUCADwWDhkGGSYAAgAAABbGAhYCJggW1gIAKCBwYXJxdWV0LWNwcC1hcnJvdyB2ZXJzaW9uIDI2LjAuMRksHAAAHAAAAC8BAABQQVIx",
  "UEFSMRUEFQgVDEwVAhUAEgAABAwHAAAAFQAVBhUKLBUCFRAVBhUGHBgEBwAAABgEBwAAABYAKAQHAAAAGAQHAAAAEREAAAADCAECABUEFRwVIEwVAhUAEgAADjQKAAAAYnJhbmNoLXJvdxUAFRIVFiwVAhUQFQYVBhw2ACgKYnJhbmNoLXJvdxgKYnJhbmNoLXJvdxERAAAACSACAAAAAgEBAgAVBBk8NQAYBnNjaGVtYRUEABUCJQAYCGV2ZW50X2lkVQIAFQwlAhgJb2xkX2xhYmVsJQA1BBwcAAAAFgIZHBksJgAcFQIZNQAGEBkYCGV2ZW50X2lkFQIWAhaIARaQASYwJggcGAQHAAAAGAQHAAAAFgAoBAcAAAAYBAcAAAAREQAZLBUEFQAVAgAVABUQFQIAAAAmABwVDBk1AAYQGRgJb2xkX2xhYmVsFQIWAhaoARawASbUASaYARw2ACgKYnJhbmNoLXJvdxgKYnJhbmNoLXJvdxERABksFQQVABUCABUAFRAVAgA8FhQZBhkmAAIAAAAWsAIWAiYIFsACACggcGFycXVldC1jcHAtYXJyb3cgdmVyc2lvbiAyNi4wLjEZLBwAABwAAAApAQAAUEFSMQ==",
].map((encoded) => Buffer.from(encoded, "base64"));

function frame(files: Buffer[]) {
  return Buffer.concat(
    files.flatMap((file) => {
      const length = Buffer.alloc(4);
      length.writeUInt32LE(file.length);
      return [length, file];
    }),
  );
}

test("queries the complete pinned Iceberg snapshot in the browser", async ({
  page,
}) => {
  test.setTimeout(120_000);
  const { lifecycle } = await mockPullRequest(page);
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/tables",
    (route) =>
      route.fulfill({
        json: {
          connection: {
            warehouse: "team/project/refs/tags/v1",
            reference: "refs/tags/v1",
            s3_endpoint: null,
            region: "us-east-1",
          },
          commit: lifecycle.head,
          namespaces: [],
          tables: ["events"],
          table: {
            name: "analytics.events",
            location: "s3://fixture--tables/events",
            schema: {
              fields: [
                { id: 1, name: "event_id", type: "long", required: true },
                { id: 2, name: "payload", type: "string", required: false },
              ],
            },
            current_snapshot: "712",
            snapshot_count: 1,
            snapshots: [],
          },
        },
      }),
  );
  let attempts = 0;
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/tables/rows",
    (route) => {
      const request = route.request();
      expect(request.headers()["x-crab-repository-id"]).toBe(
        lifecycle.repositoryId,
      );
      expect(Object.fromEntries(new URL(request.url()).searchParams)).toEqual({
        rev: lifecycle.head,
        namespace: "analytics",
        table: "events",
      });
      attempts += 1;
      if (attempts === 1) {
        return route.fulfill({
          status: 503,
          json: {
            error: { message: "Table previews are busy; retry shortly" },
          },
        });
      }
      return route.fulfill({
        contentType: "application/octet-stream",
        body: frame(previewFiles),
      });
    },
  );
  await page.goto("/team/project/tables/main?namespace=analytics&table=events");
  await page.getByRole("button", { name: "Open rows and SQL" }).click();
  const rows = page.getByRole("region", { name: "Rows and SQL" });
  await expect(rows.getByRole("alert")).toContainText(
    "Table previews are busy",
  );
  await rows.getByRole("button", { name: "Retry", exact: true }).click();
  const workbench = page.getByRole("region", {
    name: "analytics.events query workbench",
  });
  await expect(workbench.getByRole("cell", { name: "tag-row" })).toBeVisible();
  await expect(
    workbench.getByRole("cell", { name: "9007199254740993", exact: true }),
  ).toBeVisible();
  await expect(
    workbench.getByRole("cell", { name: "branch-row" }),
  ).toBeVisible();
  await workbench
    .getByRole("textbox", { name: "SQL query" })
    .fill("SELECT sum(event_id) AS total FROM data");
  await workbench.getByRole("button", { name: "Run query" }).click();
  await expect(
    workbench.getByRole("cell", { name: "9007199254741000", exact: true }),
  ).toBeVisible();
  expect(attempts).toBe(2);
});
