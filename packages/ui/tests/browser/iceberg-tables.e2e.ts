import { expect, test, type Page } from "@playwright/test";
import {
  expectNoAccessibilityViolations,
  selectDarkTheme,
} from "./accessibility";
import { chooseSelectOption } from "./select";
import { mockPullRequest } from "./pulls/fixture";

test("table creation pins the displayed branch and retries the same request", async ({
  page,
}) => {
  test.setTimeout(120_000);
  const { lifecycle } = await mockPullRequest(page);
  const branch = "refs/heads/feature/docs";
  let created = false;
  const schemaWrites: unknown[] = [];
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
        if (input.change.kind === "evolve_schema") {
          expect(input).toMatchObject({
            reference: branch,
            expected_head: lifecycle.head,
            change: {
              namespace: "analytics",
              name: "events",
              patches: [
                {
                  op: "add",
                  name: "region",
                  required: false,
                  data_type: "string",
                  parent: null,
                },
              ],
            },
          });
          if (input.preview)
            return route.fulfill({ json: { committed: false, schema_id: 1 } });
          schemaWrites.push(input);
          if (schemaWrites.length === 1) return route.abort("failed");
          expect(input).toEqual(schemaWrites[0]);
          return route.fulfill({ json: { committed: true } });
        }
        if (input.change.kind === "restore_snapshot") {
          expect(input).toMatchObject({
            reference: branch,
            expected_head: lifecycle.head,
            change: {
              kind: "restore_snapshot",
              namespace: "analytics",
              name: "events",
              snapshot: "9007199254740995",
            },
          });
          return route.fulfill({ json: { committed: true } });
        }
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
                uuid: "events",
                alerts: 0,
                sql_restricted: false,
                schema: {
                  fields: [{ id: 1, name: "id", type: "long", required: true }],
                },
                format_version: 2,
                schema_id: 0,
                snapshot_context: [],
                current_snapshot: "712",
                snapshot_count: 2,
                snapshots: [
                  {
                    id: "712",
                    operation: "append",
                    timestamp_ms: 1700000001000,
                    totals: { "total-records": "9007199254740997" },
                  },
                  {
                    id: "9007199254740995",
                    operation: "append",
                    timestamp_ms: 1700000000000,
                    totals: { "total-records": "9007199254740995" },
                  },
                ],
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
  await page.setViewportSize({ width: 320, height: 640 });
  await dialog.getByRole("button", { name: "Add column" }).click();
  await expect(dialog.getByLabel("Column 2 type")).toBeInViewport({ ratio: 1 });
  await dialog.getByRole("button", { name: "Remove column 2" }).click();
  await dialog.getByLabel("Table name").fill("events");
  await dialog.getByLabel("Column 1 name").fill("id");
  await chooseSelectOption(dialog.getByLabel("Column 1 type"), "long");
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
  await page.getByRole("button", { name: "Table actions" }).click();
  await expect(
    page.getByRole("menuitem", { name: "Rename table" }),
  ).toBeVisible();
  await page.getByRole("menuitem", { name: "Edit schema" }).click();
  const schema = page.getByRole("dialog", { name: "Edit schema" });
  await schema.getByLabel("Column name").fill("region");
  await schema.getByRole("button", { name: "Stage change" }).click();
  await schema.getByRole("button", { name: "Preview changes" }).click();
  const review = page.getByRole("dialog", { name: "Review schema changes" });
  await expect(review).toContainText("Schema 0 → 1");
  expect(schemaWrites).toHaveLength(0);
  await expect(
    review.getByRole("button", { name: "Commit schema" }),
  ).toBeInViewport({ ratio: 1 });
  await review.getByRole("button", { name: "Commit schema" }).click();
  await expect(review).toContainText("Write unconfirmed");
  await page.reload({ waitUntil: "domcontentloaded" });
  const recovery = page.getByRole("button", {
    name: /Unconfirmed table write/,
  });
  await recovery.click();
  expect(schemaWrites).toHaveLength(1);
  await page.getByRole("button", { name: "Retry original write" }).click();
  await expect(recovery).toHaveCount(0);
  expect(schemaWrites).toHaveLength(2);
  await page.getByRole("button", { name: "Table actions" }).click();
  await page.getByRole("menuitem", { name: "Data pull request" }).click();
  const proposal = page.getByRole("dialog", { name: "Data pull request" });
  const link = proposal.getByRole("link", { name: "Continue to pull request" });
  await expect(link).toHaveAttribute("href", /body=/);
  const href = new URL(
    await link.evaluate((link: HTMLAnchorElement) => link.href),
  );
  expect(decodeURIComponent(href.pathname)).toBe(
    "/team/project/compare/main...feature/docs",
  );
  expect(href.searchParams.get("title")).toBe("Update analytics.events");
  expect(href.searchParams.get("body")).toContain(
    "Verify row changes and quality checks",
  );
  expect(href.searchParams.get("body")).toContain(lifecycle.head);
  await proposal.getByRole("button", { name: "Cancel" }).click();
  await page.getByRole("button", { name: "Table actions" }).click();
  await page.getByRole("menuitem", { name: "Restore snapshot" }).click();
  const restore = page.getByRole("dialog", { name: "Restore snapshot" });
  await expect(restore.getByLabel("Snapshot to restore")).toBeInViewport({
    ratio: 1,
  });
  const confirm = restore.getByRole("button", { name: "Restore snapshot" });
  await expect(confirm).toBeDisabled();
  await chooseSelectOption(
    restore.getByLabel("Snapshot to restore"),
    "9007199254740995",
  );
  await expect(
    restore.getByRole("region", { name: "Rollback preview" }),
  ).toContainText("(-2)");
  await expect(
    restore.getByRole("link", { name: /Compare rows/ }),
  ).toHaveAttribute("href", /to_snapshot=9007199254740995/);
  await restore.getByLabel("Type events to confirm").fill("events");
  await confirm.click();
  await expect(restore).toHaveCount(0);

  await page.goto(
    `/team/project/tables/${lifecycle.head}?namespace=analytics&table=events`,
    { waitUntil: "domcontentloaded" },
  );
  await expect(
    page.getByRole("heading", { name: "analytics.events" }),
  ).toBeVisible();
  await expect(page.getByRole("button", { name: "Table actions" })).toHaveCount(
    0,
  );
});

test("discarding an unreadable table write protects a newer checkpoint", async ({
  page,
}) => {
  const { lifecycle } = await mockPullRequest(page);
  const scope = JSON.stringify(["local", lifecycle.repositoryId]);
  const key = "crab.tables.submission.v1:" + scope;
  await page.addInitScript((key) => {
    if (!sessionStorage.getItem(key)) sessionStorage.setItem(key, "corrupt");
  }, key);
  let posts = 0;
  await page.route("**/api/repos/team/project/tables*", (route) => {
    if (route.request().method() === "POST") posts++;
    return route.fulfill({
      json: {
        connection: {
          warehouse: "team/project/refs/heads/main",
          reference: "refs/heads/main",
          region: "us-east-1",
        },
        commit: lifecycle.head,
        namespaces: [],
        tables: [],
        table: null,
      },
    });
  });
  await page.goto("/team/project/tables/main", {
    waitUntil: "domcontentloaded",
  });
  const unreadable = page.getByRole("button", {
    name: /Unreadable table write/,
  });
  await unreadable.click();
  await expect(
    page.getByRole("button", { name: "Retry original write" }),
  ).toHaveCount(0);
  await page.getByRole("button", { name: "Discard", exact: true }).click();
  await page.evaluate((key) => sessionStorage.setItem(key, "replaced"), key);
  await page.getByRole("button", { name: "Confirm discard" }).click();
  await expect(page.getByText(/saved submission changed/)).toBeVisible();
  expect(await page.evaluate((key) => sessionStorage.getItem(key), key)).toBe(
    "replaced",
  );
  await expect(
    page.getByRole("button", { name: "Confirm discard" }),
  ).toHaveCount(0);
  await page.getByRole("button", { name: "Discard", exact: true }).click();
  await page.getByRole("button", { name: "Confirm discard" }).click();
  await expect(unreadable).toHaveCount(0);
  expect(
    await page.evaluate((key) => sessionStorage.getItem(key), key),
  ).toBeNull();
  expect(posts).toBe(0);
});

test("table browsing pins later pages and recovers from an invalid cursor", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  const { lifecycle } = await mockPullRequest(page);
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
    (route) => {
      const cursor = new URL(route.request().url()).searchParams.get("cursor");
      if (cursor === "invalid") {
        return route.fulfill({
          status: 400,
          json: { error: { message: "Invalid Iceberg page token" } },
        });
      }
      if (cursor !== null) expect(cursor).toBe("page-two");
      return route.fulfill({
        json: {
          connection: {
            warehouse: "team/project/refs/heads/feature/docs",
            reference: "refs/heads/feature/docs",
            region: "us-east-1",
          },
          commit: lifecycle.head,
          namespaces: cursor ? [] : ["analytics.archive"],
          tables: cursor ? ["events"] : [],
          next_cursor: cursor ? null : "page-two",
          table: null,
        },
      });
    },
  );
  const path = "/team/project/tables/feature%2Fdocs?namespace=analytics";
  await page.goto(path);
  await expect(
    page.getByRole("link", { name: "archive Namespace" }),
  ).toBeVisible();
  const kind = page.getByRole("combobox", { name: "Object type" });
  await kind.press("Enter");
  await expect(page.getByRole("option", { name: "All objects" })).toBeFocused();
  await page.keyboard.press("End");
  await expect(
    page.getByRole("option", { name: "Tables", exact: true }),
  ).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(kind).toBeFocused();
  await expect(
    page.getByText("No matching objects on this page."),
  ).toBeVisible();
  await chooseSelectOption(kind, "");
  await expect(
    page.getByRole("link", { name: "archive Namespace" }),
  ).toBeVisible();
  await chooseSelectOption(kind, "Table");
  await page.getByRole("button", { name: "Clear filters" }).click();
  await page.getByLabel("Filter catalog entries").fill("ARCH");
  await expect(
    page.getByRole("link", { name: "archive Namespace" }),
  ).toBeVisible();
  await page.getByRole("link", { name: "Next page" }).click();
  await expect(page).toHaveURL(/cursor=page-two/);
  await expect(
    page.getByRole("link", { name: "events Table" }),
  ).toHaveAttribute(
    "href",
    `/team/project/tables/${lifecycle.head}?namespace=analytics&table=events`,
  );
  await expect(
    page.getByRole("navigation", { name: "Catalog pages" }),
  ).toContainText("Pinned to");

  await page.goto(`${path}&cursor=invalid`);
  await expect(page.getByRole("alert")).toContainText(
    "Invalid Iceberg page token",
  );
  await page.getByRole("link", { name: "Back to first page" }).click();
  await expect(page).toHaveURL(new URL(path, page.url()).href);
  await expect(
    page.getByRole("link", { name: "archive Namespace" }),
  ).toBeVisible();
});

test("maintenance updates from due to running to a recorded failure", async ({
  page,
}) => {
  const { lifecycle } = await mockPullRequest(page);
  const now = Date.now();
  await page.clock.install({ time: now });
  let reads = 0;
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/tables",
    (route) =>
      route.fulfill({
        json: {
          connection: {
            warehouse: "team/project/refs/heads/main",
            reference: "refs/heads/main",
            region: "us-east-1",
          },
          commit: lifecycle.head,
          namespaces: [],
          tables: [],
          next_cursor: null,
          table: null,
        },
      }),
  );
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/tables/maintenance",
    (route) => {
      reads += 1;
      return route.fulfill({
        json: {
          reference: null,
          retention: null,
          compact: true,
          due_ms: reads < 3 ? now : now + 86_400_000,
          running_since_ms: reads === 2 ? now : null,
          recovering: reads === 2,
          cleanup_due_ms: reads <= 3 ? now + 30000 : null,
          last_cleanup_ms: now - 10000,
          history:
            reads < 3
              ? []
              : [
                  {
                    id: "run-1",
                    started_ms: now,
                    finished_ms: now + 20_000,
                    reference: "refs/heads/main",
                    expired_snapshots: null,
                    compacted_files: null,
                    error:
                      "The scheduling account needs current administrator access",
                  },
                ],
        },
      });
    },
  );
  await page.goto("/team/project/tables/main");
  expect(reads).toBe(0);
  await page.getByText("Table maintenance", { exact: true }).click();
  await expect(page.getByText("Maintenance is due.")).toBeVisible();
  await page.clock.fastForward(10_000);
  await expect(page.getByText(/Running since/)).toBeVisible();
  await expect(
    page.getByRole("region", { name: "Write recovery" }),
  ).toContainText("Resuming interrupted maintenance");
  await page.clock.fastForward(10_000);
  const result = page.getByRole("listitem").filter({ hasText: "Failed" });
  await expect(result).toContainText(
    "The scheduling account needs current administrator access",
  );
  await expect(page.getByText(/Next run /)).toBeVisible();
  const filter = page.getByRole("button", { name: "Failed (1)" });
  await filter.click();
  await expect(filter).toHaveAttribute("aria-pressed", "true");
  await expect(result).toBeVisible();
  await expect(page.getByRole("button", { name: "Edit schedule" })).toHaveCount(
    0,
  );
  await page.clock.fastForward(10_000);
  await expect.poll(() => reads).toBe(4);
  await page.clock.fastForward(60_000);
  expect(reads).toBe(4);
  await page.getByText("Table maintenance", { exact: true }).click();
  await page.clock.fastForward(86_400_000);
  expect(reads).toBe(4);
});

// PyArrow files with Iceberg field IDs. The first has a dropped column,
// the second uses an older name and type, and the third has stored nulls.
const previewFiles = [
  "UEFSMRUEFRAVFEwVAhUAEgAACBwBAAAAAAAgABUAFRIVFiwVAhUQFQYVBhwYCAEAAAAAACAAGAgBAAAAAAAgABYAKAgBAAAAAAAgABgIAQAAAAAAIAAREQAAAAkgAgAAAAIBAQIAFQQVFhUaTBUCFQASAAALKAcAAAB0YWctcm93FQAVEhUWLBUCFRAVBhUGHDYAKAd0YWctcm93GAd0YWctcm93EREAAAAJIAIAAAACAQECABUEFQgVDEwVAhUAEgAABAwGAAAAFQAVEhUWLBUCFRAVBhUGHBgEBgAAABgEBgAAABYAKAQGAAAAGAQGAAAAEREAAAAJIAIAAAACAQECABUEGUw1ABgGc2NoZW1hFQYAFQQlAhgIZXZlbnRfaWRVAgAVDCUCGAdwYXlsb2FkJQA1BBwcAAAAFQIlAhgHcmV0aXJlZFUIABYCGRwZPCYAHBUEGTUABhAZGAhldmVudF9pZBUCFgIWvAEWxAEmOCYIHBgIAQAAAAAAIAAYCAEAAAAAACAAFgAoCAEAAAAAACAAGAgBAAAAAAAgABERABksFQQVABUCABUAFRAVAgA8KQYZJgACAAAAJgAcFQwZNQAGEBkYB3BheWxvYWQVAhYCFpYBFp4BJoICJswBHDYAKAd0YWctcm93GAd0YWctcm93EREAGSwVBBUAFQIAFQAVEBUCADwWDhkGGSYAAgAAACYAHBUCGTUABhAZGAdyZXRpcmVkFQIWAhaUARacASaSAybqAhwYBAYAAAAYBAYAAAAWACgEBgAAABgEBgAAABERABksFQQVABUCABUAFRAVAgA8KQYZJgACAAAAFuYDFgImCBb+AwAoIHBhcnF1ZXQtY3BwLWFycm93IHZlcnNpb24gMjYuMC4xGTwcAAAcAAAcAAAApgEAAFBBUjE=",
  "UEFSMRUEFQgVDEwVAhUAEgAABAwHAAAAFQAVEhUWLBUCFRAVBhUGHBgEBwAAABgEBwAAABYAKAQHAAAAGAQHAAAAEREAAAAJIAIAAAACAQECABUEFRwVIEwVAhUAEgAADjQKAAAAYnJhbmNoLXJvdxUAFRIVFiwVAhUQFQYVBhw2ACgKYnJhbmNoLXJvdxgKYnJhbmNoLXJvdxERAAAACSACAAAAAgEBAgAVBBk8NQAYBnNjaGVtYRUEABUCJQIYCGV2ZW50X2lkVQIAFQwlAhgJb2xkX2xhYmVsJQA1BBwcAAAAFgIZHBksJgAcFQIZNQAGEBkYCGV2ZW50X2lkFQIWAhaUARacASYwJggcGAQHAAAAGAQHAAAAFgAoBAcAAAAYBAcAAAAREQAZLBUEFQAVAgAVABUQFQIAPCkGGSYAAgAAACYAHBUMGTUABhAZGAlvbGRfbGFiZWwVAhYCFqgBFrABJuABJqQBHDYAKApicmFuY2gtcm93GApicmFuY2gtcm93EREAGSwVBBUAFQIAFQAVEBUCADwWFBkGGSYAAgAAABa8AhYCJggWzAIAKCBwYXJxdWV0LWNwcC1hcnJvdyB2ZXJzaW9uIDI2LjAuMRksHAAAHAAAADEBAABQQVIx",
  "UEFSMRUEFSAVJEwVBBUAEgAAEDwGAAAAAAAAAAgAAAAAAAAAFQAVEhUWLBUEFRAVBhUGHBgICAAAAAAAAAAYCAYAAAAAAAAAFgAoCAgAAAAAAAAAGAgGAAAAAAAAABERAAAACSACAAAABAEBAwIVBBVAFURMFQQVABIAACB8CwAAAGRlbGV0ZWQtcm93DQAAAGV4cGxpY2l0LW51bGwVABUSFRYsFQQVEBUGFQYcNgAoDWV4cGxpY2l0LW51bGwYC2RlbGV0ZWQtcm93EREAAAAJIAIAAAAEAQEDAhUEFRAVFEwVAhUAEgAACBwBAAAAAAAAABUAFRIVFiwVBBUQFQYVBhwYCAEAAAAAAAAAGAgBAAAAAAAAABYCKAgBAAAAAAAAABgIAQAAAAAAAAAREQAAAAkgAgAAAAMBAQIAFQQZTDUAGAZzY2hlbWEVBgAVBCUCGAhldmVudF9pZFUCABUMJQIYB3BheWxvYWQlADUEHBwAAAAVBCUCGAVxdW90YVUGABYEGRwZPCYAHBUEGTUABhAZGAhldmVudF9pZBUCFgQWzAEW1AEmSCYIHBgICAAAAAAAAAAYCAYAAAAAAAAAFgAoCAgAAAAAAAAAGAgGAAAAAAAAABERABksFQQVABUCABUAFRAVAgA8KQYZJgAEAAAAJgAcFQwZNQAGEBkYB3BheWxvYWQVAhYEFtQBFtwBJrwCJtwBHDYAKA1leHBsaWNpdC1udWxsGAtkZWxldGVkLXJvdxERABksFQQVABUCABUAFRAVAgA8FjAZBhkmAAQAAAAmABwVBBk1AAYQGRgFcXVvdGEVAhYEFrwBFsQBJugDJrgDHBgIAQAAAAAAAAAYCAEAAAAAAAAAFgIoCAEAAAAAAAAAGAgBAAAAAAAAABERABksFQQVABUCABUAFRAVAgA8KQYZJgICAAAAFtwEFgQmCBb0BAAoIHBhcnF1ZXQtY3BwLWFycm93IHZlcnNpb24gMjYuMC4xGTwcAAAcAAAcAAAAvAEAAFBBUjE=",
].map((encoded) => Buffer.from(encoded, "base64"));

const previewSchema = {
  fields: [
    { id: 1, name: "event_id", type: "long", required: true },
    { id: 2, name: "payload", type: "string", required: false },
    {
      id: 3,
      name: "quota",
      type: "long",
      required: false,
      "initial-default": "9007199254740997",
      "write-default": 55,
    },
  ],
};

function frame(
  definition = previewSchema,
  files = previewFiles,
  deletedPositions = [0],
) {
  const schema = Buffer.from(JSON.stringify(definition));
  const header = Buffer.alloc(4);
  header.writeUInt32LE(schema.length);
  return Buffer.concat([
    header,
    schema,
    ...files.flatMap((file, index) => {
      const deleted = index === 2 ? deletedPositions : [];
      const frame = Buffer.alloc(8 + deleted.length * 4);
      frame.writeUInt32LE(file.length);
      frame.writeUInt32LE(deleted.length, 4);
      deleted.forEach((position, index) =>
        frame.writeUInt32LE(position, 8 + index * 4),
      );
      return [frame, file];
    }),
  ]);
}

const scan = {
  manifests: 3,
  selected_manifests: 1,
  manifest_bytes: 123,
  files: 4,
  selected_files: 1,
  groups: 32,
  selected_groups: 2,
  read_bytes: 1024,
  selected_rows: 100,
  reads: 3,
  remote_tasks: 0,
  exchange_bytes: 0,
};

async function mockSnapshots(
  page: Page,
  schema: typeof previewSchema,
  canCompute = false,
  version?: (
    params: URLSearchParams,
  ) =>
    | { commit: string; schema: typeof previewSchema; storage?: string }
    | undefined,
) {
  const { lifecycle } = await mockPullRequest(page);
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/tables",
    (route) => {
      const pinned = version?.(new URL(route.request().url()).searchParams);
      return route.fulfill({
        json: {
          can_compute: canCompute,
          connection: {
            warehouse: "team/project/refs/tags/v1",
            reference: "refs/tags/v1",
            s3_endpoint: pinned?.storage ?? null,
            region: "us-east-1",
          },
          commit: pinned?.commit ?? lifecycle.head,
          namespaces: [],
          tables: ["events"],
          table: {
            name: "analytics.events",
            location: "s3://fixture--tables/events",
            uuid: "events",
            alerts: 0,
            sql_restricted: false,
            schema: pinned?.schema ?? schema,
            format_version: 2,
            schema_id: 0,
            snapshot_context: [],
            current_snapshot: "712",
            snapshot_count: 2,
            snapshots: [
              {
                id: "712",
                operation: "delete",
                timestamp_ms: 1700000001000,
                totals: {
                  "total-records": "9007199254740993",
                  "total-data-files": "3",
                  "total-files-size": "2147483648",
                },
              },
              {
                id: "9007199254740995",
                operation: "append",
                timestamp_ms: 1700000000000,
                totals: {
                  "total-records": "9007199254740992",
                  "total-data-files": "2",
                  "total-files-size": "1073741824",
                },
              },
            ],
          },
        },
      });
    },
  );
  return lifecycle;
}

test("finder bounds catalog reads, resumes a canceled page and keeps links pinned", async ({
  page,
}) => {
  await page.setViewportSize({ width: 375, height: 812 });
  const { lifecycle } = await mockPullRequest(page);
  const reads: string[] = [];
  let resume!: () => void;
  const paused = new Promise<void>((resolve) => {
    resume = resolve;
  });
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/tables",
    async (route) => {
      const params = new URL(route.request().url()).searchParams;
      const cursor = params.get("cursor");
      const pinned = params.get("rev") === lifecycle.head;
      expect(params.has("table")).toBe(false);
      if (pinned) {
        expect(params.has("namespace")).toBe(false);
        reads.push(params.get("find") + "/" + (cursor ?? "first"));
        if (reads.length === 2) await paused;
        if (reads.length === 3) return route.fulfill({ status: 502 });
      }
      return route.fulfill({
        json: {
          commit: lifecycle.head,
          connection: {
            warehouse: "team/project/refs/heads/main",
            reference: "refs/heads/main",
            region: "us-east-1",
          },
          namespaces: pinned ? [] : ["analytics"],
          next_cursor:
            params.get("find") === "event" && !cursor ? "next" : null,
          tables: !pinned
            ? []
            : params.get("find") === "daily"
              ? ["analytics.daily_1", "archive.daily_2"]
              : cursor
                ? ["analytics.archive.events"]
                : [],
          table: null,
        },
      });
    },
  );
  await page.goto("/team/project/tables/main");
  await page.getByRole("button", { name: "Find tables" }).click();
  const dialog = page.getByRole("dialog");
  const query = dialog.getByRole("searchbox");
  await query.fill("EVENT");
  expect(reads).toHaveLength(0);
  await query.press("Enter");
  await expect(dialog.getByText("Partial results")).toBeVisible();
  expect(reads).toEqual(["event/first"]);
  const more = dialog.getByRole("button", { name: "Continue" });
  await more.click();
  await expect.poll(() => reads.length).toBe(2);
  await dialog.getByRole("button", { name: "Cancel" }).click();
  resume();
  await more.click();
  await expect(dialog.getByText("Search complete")).toBeVisible();
  await expect(dialog.getByRole("link")).toHaveAttribute(
    "href",
    "/team/project/tables/" +
      lifecycle.head +
      "?namespace=analytics.archive&table=events",
  );
  await query.fill("archive.events");
  await expect(dialog.getByRole("link")).toHaveCount(1);
  expect(reads).toEqual([
    "event/first",
    "event/next",
    "event/next",
    "event/next",
  ]);
  await query.fill("daily");
  await expect(dialog.getByRole("link")).toHaveCount(0);
  await query.press("Enter");
  await expect(dialog.getByRole("link")).toHaveCount(2);
  expect(reads.at(-1)).toBe("daily/first");
  await expectNoAccessibilityViolations(page);
});

test("client examples pin historical snapshots without rounding IDs", async ({
  page,
}) => {
  await page.setViewportSize({ width: 360, height: 800 });
  const commit = "e".repeat(40);
  await mockSnapshots(page, previewSchema, false, () => ({
    commit,
    schema: previewSchema,
    storage: "http://s3.example.test",
  }));
  const url = "/team/project/tables/main?namespace=analytics&table=events";
  const connect = page.getByRole("button", { name: "Connect", exact: true });
  await page.goto(url);
  await connect.click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("team/project/refs/tags/v1");
  await dialog.getByLabel(/Pin to commit/).check();
  await expect(dialog).toContainText("team/project/" + commit);
  await page.goto(url + "&snapshot=9007199254740995");
  await connect.click();
  await expect(dialog.getByLabel(/Pin to commit/)).toHaveCount(0);
  for (const client of ["PyIceberg", "PySpark"]) {
    await dialog.getByRole("tab", { name: client }).click();
    const example = dialog.getByLabel(client + " example");
    await expect(example).toContainText("team/project/" + commit);
    await expect(example).toContainText(
      client === "PyIceberg"
        ? 'snapshot_id=int("9007199254740995")'
        : '.option("snapshot-id", "9007199254740995")',
    );
    expect(await dialog.evaluate((el) => el.scrollWidth - el.clientWidth)).toBe(
      0,
    );
  }
  await expectNoAccessibilityViolations(page);
});

test("migration, quality scheduling and storage trends stay read-only on phones", async ({
  page,
}) => {
  await page.setViewportSize({ width: 320, height: 812 });
  await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
  const base = structuredClone(previewSchema);
  base.fields[1].name = 'event "type"';
  const older = "9007199254740995";
  const lifecycle = await mockSnapshots(page, previewSchema, true, (params) =>
    params.get("snapshot") === older
      ? { commit: params.get("rev")!, schema: base }
      : undefined,
  );
  const requests: string[] = [];
  page.on("request", (request) => {
    const { pathname } = new URL(request.url());
    if (
      (pathname.includes("/tables/") && pathname.startsWith("/api/")) ||
      request.method() === "POST"
    )
      requests.push(pathname);
  });
  await page.goto(
    "/team/project/tables/main?namespace=analytics&table=events&panel=history",
  );
  const dialog = page.getByRole("dialog");
  const click = (name: string) =>
    page.getByRole("button", { name, exact: true }).click();
  const fits = async () => {
    expect(await dialog.evaluate((el) => el.scrollWidth - el.clientWidth)).toBe(
      0,
    );
    await expectNoAccessibilityViolations(page);
  };
  await click("Storage trends");
  await expect(
    dialog
      .getByRole("list", { name: "File size by snapshot" })
      .getByRole("link"),
  ).toHaveCount(2);
  await dialog.getByRole("tab", { name: "Data files" }).click();
  await expect(dialog.getByRole("link").first()).toHaveAttribute(
    "href",
    new RegExp(lifecycle.head + ".*snapshot=712"),
  );
  await fits();
  await dialog.getByRole("tab", { name: "Delete files" }).click();
  await expect(dialog).toContainText("No delete files reported");
  await page.keyboard.press("Escape");
  await page
    .getByRole("link", { name: /Compare snapshot 9007199254740995/ })
    .click();
  await click("Migration preview");
  await click("Needs review (1)");
  await expect(dialog.getByLabel("Migration SQL")).toContainText(
    '"payload" AS "event ""type"""',
  );
  const target = dialog.getByRole("link", { name: "Open target in SQL" });
  await expect(target).toHaveAttribute(
    "href",
    `/team/project/tables/${lifecycle.head}?namespace=analytics&table=events&panel=sql`,
  );
  await fits();
  await page.keyboard.press("Escape");
  await click("Swap versions");
  await click("Migration preview");
  await expect(target).toHaveAttribute(
    "href",
    new RegExp(lifecycle.head + ".*snapshot=" + older + "&panel=sql"),
  );
  await page.keyboard.press("Escape");
  await click("Swap versions");
  await click("Schedule checks");
  const frequency = dialog.getByRole("combobox", { name: /Choose frequency/ });
  await frequency.click();
  await expect(page.getByRole("listbox")).toBeInViewport({ ratio: 1 });
  await page.keyboard.press("Escape");
  await expect(frequency).toBeFocused();
  await chooseSelectOption(frequency, {
    label: "Hourly at :17",
  });
  await expect(dialog.getByLabel("Cron schedule")).toContainText("17 * * * *");
  await fits();
  await click("Copy rules");
  await expect(dialog.getByRole("button", { name: "Copied" })).toBeVisible();
  const policy = JSON.parse(
    await page.evaluate(() => navigator.clipboard.readText()),
  );
  expect(policy).toMatchObject({
    column: "event_id",
    table: "analytics.events",
    unique: true,
  });
  expect(requests).toEqual([]);
});

test("compares retained snapshots with position deletes and exact 64-bit keys", async ({
  page,
}) => {
  test.setTimeout(120_000);
  const older = "9007199254740995";
  const before = structuredClone(previewSchema);
  before.fields[0].name = 'order "number"';
  before.fields[2]["initial-default"] = "123";
  const lifecycle = await mockSnapshots(page, previewSchema, false, (params) =>
    params.get("snapshot") === older
      ? { commit: params.get("rev")!, schema: before }
      : undefined,
  );
  const requests: (string | null)[] = [];
  await page.route("**/tables/rows*", (route) => {
    const params = new URL(route.request().url()).searchParams;
    expect(params.get("rev")).toBe(lifecycle.head);
    expect(route.request().headers()["x-crab-repository-id"]).toBe(
      lifecycle.repositoryId,
    );
    requests.push(params.get("snapshot"));
    return route.fulfill({
      contentType: "application/octet-stream",
      body: params.has("snapshot") ? frame(before, previewFiles, []) : frame(),
    });
  });
  await page.goto(
    "/team/project/tables/main?namespace=analytics&table=events&panel=history",
  );
  await page
    .getByRole("link", { name: /Compare snapshot 9007199254740995/ })
    .click();
  const region = page.getByRole("region", { name: "Compare versions" });
  const button = (name: string | RegExp) =>
    region.getByRole("button", { name, exact: typeof name === "string" });
  await expect(
    region.getByText('order "number"', { exact: true }),
  ).toBeVisible();
  await expect(
    region.getByText('order "number" → event_id', { exact: true }),
  ).toBeVisible();
  await button("Rows").click();
  await expect(button("Compare rows")).toBeVisible();
  expect(requests).toEqual([]);
  await button("Compare rows").click();
  await expect(region.getByText("deleted-row")).toBeVisible({ timeout: 35000 });
  await expect(button("Removed 1")).toBeVisible();
  await expect(button("Modified 2")).toBeVisible();
  await expect(region.getByText("9007199254740993")).toBeVisible();
  await button("Modified 2").click();
  await expect(region.getByText("123", { exact: true }).first()).toBeVisible();
  await expect(region.getByText("deleted-row")).toHaveCount(0);
  await button("event_id").click();
  await page.getByRole("checkbox", { name: "quota" }).click();
  await page.keyboard.press("Escape");
  await button("Compare rows").click();
  await expect(region.getByRole("alert")).toContainText("null keys");
  expect(requests).toEqual([older, null]);
  await button("Swap versions").click();
  await expect(page).toHaveURL(new RegExp("to_snapshot=" + older));
  await expect(region.getByRole("alert")).toHaveCount(0);
  await button("Compare rows").click();
  await expect(button("Added 1")).toBeVisible({ timeout: 35000 });
  expect(requests).toEqual([older, null, null, older]);
});

test("pins Git comparisons on phones and stops at ambiguous keys", async ({
  page,
}) => {
  test.setTimeout(120_000);
  await page.setViewportSize({ width: 320, height: 812 });
  const commit = "c".repeat(40);
  const before = structuredClone(previewSchema);
  before.fields[1].name = "message";
  const lifecycle = await mockSnapshots(page, previewSchema, false, (params) =>
    params.get("rev") === commit ? { commit, schema: before } : undefined,
  );
  const reads: string[] = [];
  await page.route("**/commits?*", (route) => {
    const params = new URL(route.request().url()).searchParams;
    expect(params.get("rev")).toBe(lifecycle.head);
    expect(params.get("limit")).toBe("20");
    return route.fulfill({
      json: {
        items: [{ oid: commit, message: "Rename the payload field" }],
        next: null,
      },
    });
  });
  await page.route("**/tables/rows*", (route) => {
    const rev = new URL(route.request().url()).searchParams.get("rev")!;
    reads.push(rev);
    return route.fulfill({
      contentType: "application/octet-stream",
      body:
        rev === commit
          ? frame(before, [previewFiles[0], previewFiles[0]])
          : frame(),
    });
  });
  await page.goto(
    "/team/project/tables/main?namespace=analytics&table=events&panel=compare",
  );
  const region = page.getByRole("region", { name: "Compare versions" });
  await region.getByRole("button", { name: /Choose From version/ }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("button", { name: "Commits" }).click();
  await dialog.getByLabel("Find version").fill("payload");
  await dialog
    .getByRole("button", { name: /Rename the payload field/ })
    .click();
  await expect(region.getByText("message", { exact: true })).toBeVisible();
  await expect(
    region.getByText("message → payload", { exact: true }),
  ).toBeVisible();
  await expect(page).toHaveURL(new RegExp("from_commit=" + commit));
  await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
  await region.getByRole("button", { name: "Copy link" }).click();
  await expect(region.getByRole("button", { name: "Copied" })).toBeVisible();
  const link = new URL(
    await page.evaluate(() => navigator.clipboard.readText()),
  );
  expect(link.pathname).toBe("/team/project/tables/" + lifecycle.head);
  expect(link.searchParams.get("from_commit")).toBe(commit);
  expect(link.searchParams.get("to_commit")).toBe(lifecycle.head);
  await page.goto(link.href);
  await page.reload();
  await expect(region.getByText("message", { exact: true })).toBeVisible();
  await expect(
    region.getByText("message → payload", { exact: true }),
  ).toBeVisible();
  await expectNoAccessibilityViolations(page);
  await region.getByRole("button", { name: "Rows", exact: true }).click();
  await region.getByRole("button", { name: "Compare rows" }).click();
  await expect(region.getByRole("alert")).toContainText("duplicate keys", {
    timeout: 60_000,
  });
  expect(reads).toEqual([commit, lifecycle.head]);
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(
    320,
  );
});

test("server comparisons cancel the pinned request and page without rescanning", async ({
  page,
}) => {
  test.setTimeout(90_000);
  await page.setViewportSize({ width: 320, height: 812 });
  const lifecycle = await mockSnapshots(page, previewSchema, true);
  await page.route("**/api/session", (route) =>
    route.fulfill({
      json: {
        authenticated: true,
        mode: "oidc",
        csrf: "compare-csrf",
        sign_in_id: "fixture",
        user: { issuer: "fixture", subject: "alice", name: "Alice" },
      },
    }),
  );
  const ids: string[] = [];
  const cancelled: string[] = [];
  let downloads = 0,
    polls = 0;
  let exports = 0;
  const pages: string[] = [];
  let finish: () => void;
  const held = new Promise<void>((resolve) => {
    finish = resolve;
  });
  await page.route("**/tables/rows*", (route) => {
    downloads++;
    return route.abort();
  });
  await page.route("**/tables/compare*", async (route) => {
    const req = route.request(),
      params = new URL(req.url()).searchParams;
    const id = params.get("id");
    expect(req.headers()["x-crab-repository-id"]).toBe(lifecycle.repositoryId);
    if (req.method() !== "GET")
      expect(req.headers()["x-csrf-token"]).toBe("compare-csrf");
    if (req.method() === "DELETE") {
      cancelled.push(id!);
      finish();
      return route.fulfill({ status: 204 });
    }
    if (req.method() === "POST") {
      const input = req.postDataJSON();
      expect(input).toEqual({
        namespace: ["analytics"],
        table: "events",
        from: { commit: lifecycle.head, snapshot: "9007199254740995" },
        to: { commit: lifecycle.head },
        keys: [1],
        request_id: expect.stringMatching(/^[0-9a-f-]{36}$/),
      });
      ids.push(input.request_id);
      if (ids.length === 1) {
        await held;
        return route.abort().catch(() => {});
      }
      return route.fulfill({
        json: {
          id: input.request_id,
          bytes: 402653184,
          counts: { Added: 1, Removed: 0, Modified: 25, Unchanged: 936490 },
        },
      });
    }
    if (params.has("download")) {
      const changes = Array.from({ length: 25 }, (_, i) =>
        JSON.stringify([2, [String(i)], [[2, "before " + i, "after " + i]]]),
      );
      if (exports++)
        changes.push(
          JSON.stringify([0, ["9007199254740993"], [[2, null, "New record"]]]),
        );
      return route.fulfill({
        contentType: "application/x-ndjson",
        body: changes.join("\n") + "\n",
      });
    }
    if (!params.has("page")) {
      polls++;
      return route.fulfill({
        json: { id, stage: "reading", bytes: 125829120, groups: 76 },
      });
    }
    expect(id).toBe(ids[1]);
    const index = Number(params.get("page"));
    const filter = params.get("filter");
    pages.push((filter ?? "All") + index);
    if (filter === "Modified")
      return route.fulfill({
        status: 404,
        json: { error: { message: "This comparison expired. Run it again." } },
      });
    const rows =
      index || filter === "Added"
        ? [[0, ["9007199254740993"], [[2, null, "New record"]]]]
        : Array.from({ length: 25 }, (_, i) => [
            2,
            [String(i)],
            [[2, "before " + i, "after " + i]],
          ]);
    return route.fulfill({ json: { id, page: index, rows } });
  });
  await page.goto(
    "/team/project/tables/main?namespace=analytics&table=events&panel=compare",
  );
  const area = page.getByRole("region", { name: "Compare versions" });
  const button = (name: string) =>
    area.getByRole("button", { name, exact: true }).first();
  await button("Rows").click();
  await expect(button("Server")).toHaveAttribute("aria-pressed", "true");
  expect(ids).toEqual([]);
  await button("Compare rows").click();
  await expect(area.getByRole("progressbar")).toHaveAttribute(
    "aria-valuetext",
    "Reading row groups",
  );
  await expect(area.getByText(/76 groups/)).toBeVisible();
  await button("Cancel").click();
  await expect.poll(() => cancelled).toEqual([ids[0]]);
  await expect(area.getByText(/Comparison cancelled/)).toBeVisible();
  await expect(area.getByRole("progressbar")).toHaveCount(0);
  const stopped = polls;
  await button("Compare rows").click();
  await expect(area.getByText("after 0", { exact: true })).toBeVisible();
  await button("Next page").click();
  await expect(area.getByText("New record")).toBeVisible();
  await expect(area.getByText("9007199254740993")).toBeVisible();
  const jump = area.getByLabel("Go to page").first();
  await jump.fill("1");
  await jump.press("Enter");
  await expect(area.getByText("after 0", { exact: true })).toBeVisible();
  await button("Added 1").click();
  await expect(area.getByText("New record")).toBeVisible();
  await button("Download changes").click();
  await expect(area.getByText(/Incomplete comparison export/)).toBeVisible();
  const download = page.waitForEvent("download");
  await button("Download changes").click();
  expect((await download).suggestedFilename()).toBe("events-changes.ndjson");
  await expect(area.getByText(/Incomplete comparison export/)).toHaveCount(0);
  await expectNoAccessibilityViolations(page);
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(
    320,
  );
  await button("Modified 25").click();
  await expect(area.getByRole("alert")).toContainText("expired");
  await expect(area.getByText("New record")).toHaveCount(0);
  await button("New comparison").click();
  await expect.poll(() => cancelled).toEqual(ids);
  expect(ids).toHaveLength(2);
  expect(pages).toEqual(["All0", "All1", "All0", "Added0", "Modified0"]);
  expect(polls).toBe(stopped);
  expect(downloads).toBe(0);
});

test("queries the complete pinned Iceberg snapshot in the browser", async ({
  page,
}) => {
  test.setTimeout(120_000);
  const lifecycle = await mockSnapshots(page, previewSchema);
  let attempts = 0;
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/tables/rows",
    (route) => {
      const request = route.request();
      expect(request.headers()["x-crab-repository-id"]).toBe(
        lifecycle.repositoryId,
      );
      const query = new URL(request.url()).searchParams;
      if (query.has("snapshot")) {
        expect(Object.fromEntries(query)).toEqual({
          rev: lifecycle.head,
          namespace: "analytics",
          table: "events",
          snapshot: "9007199254740995",
        });
        return route.fulfill({
          contentType: "application/octet-stream",
          body: frame(previewSchema, previewFiles, []),
        });
      }
      expect(Object.fromEntries(query)).toEqual({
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
        body: frame(),
      });
    },
  );
  await page.goto("/team/project/tables/main?namespace=analytics&table=events");
  await page.getByRole("tab", { name: "Preview" }).click();
  await page.getByRole("button", { name: "Open rows and SQL" }).click();
  const rows = page.getByRole("region", { name: "Rows and SQL" });
  await expect(rows.getByRole("alert")).toContainText(
    "Table previews are busy",
  );
  await rows.getByRole("button", { name: "Retry", exact: true }).click();
  const workbench = page.getByRole("region", {
    name: "analytics.events query workbench",
  });
  const run = workbench.getByRole("button", { name: "Run query" });
  await expect(run).toBeEnabled({ timeout: 20_000 });
  await expect(workbench.getByRole("cell", { name: "tag-row" })).toBeVisible();
  await expect(
    workbench.getByRole("cell", { name: "9007199254740993", exact: true }),
  ).toBeVisible();
  await expect(
    workbench.getByRole("cell", { name: "branch-row" }),
  ).toBeVisible();
  const search = workbench.getByLabel("Search rows");
  await search.fill("tag-row");
  await workbench.getByRole("button", { name: "Chart", exact: true }).click();
  await expect(workbench.getByText(/1 of 1 result row charted/)).toBeVisible();
  const download = page.waitForEvent("download");
  await workbench
    .getByRole("button", { name: "Download query result as JSON" })
    .click();
  await page.getByRole("menuitem", { name: "Filtered rows · 1" }).click();
  const { readFile } = await import("node:fs/promises");
  expect(
    JSON.parse(await readFile(await (await download).path(), "utf8")),
  ).toEqual([expect.objectContaining({ payload: "tag-row" })]);
  await workbench.getByRole("button", { name: "Table", exact: true }).click();
  await expect(search).toHaveValue("tag-row");
  await workbench.getByRole("button", { name: "Reset", exact: true }).click();
  await expect(
    workbench.getByRole("cell", { name: "branch-row" }),
  ).toBeVisible();
  await workbench
    .getByRole("textbox", { name: "SQL query" })
    .fill("SELECT sum(event_id) AS total FROM data");
  await run.click();
  await expect(
    workbench.getByRole("cell", { name: "9007199254741008", exact: true }),
  ).toBeVisible();
  await workbench
    .getByRole("textbox", { name: "SQL query" })
    .fill(
      "SELECT count(*) AS old_rows FROM data WHERE quota = 9007199254740997",
    );
  await run.click();
  await expect(
    workbench.getByRole("cell", { name: "2", exact: true }),
  ).toBeVisible();
  await workbench
    .getByRole("textbox", { name: "SQL query" })
    .fill("SELECT payload FROM data WHERE quota IS NULL");
  await run.click();
  await expect(
    workbench.getByRole("cell", { name: "explicit-null" }),
  ).toBeVisible();
  await expect(
    workbench.getByRole("cell", { name: "deleted-row" }),
  ).toHaveCount(0);
  expect(attempts).toBe(2);
  await page.getByRole("tab", { name: /History/ }).click();
  await page
    .getByRole("link", { name: "View snapshot 9007199254740995" })
    .click();
  await expect(page).toHaveURL(
    new RegExp(
      `/tables/${lifecycle.head}\\?namespace=analytics&table=events&snapshot=9007199254740995$`,
    ),
  );
  await expect(
    page.getByRole("heading", { name: "Snapshot schema" }),
  ).toBeVisible();
  await expect(workbench).toHaveCount(0);
  const stats = page.getByRole("region", { name: "Snapshot statistics" });
  await expect(
    stats.getByRole("row", { name: /Physical records/ }),
  ).toContainText("+1");
  await stats.getByText("Estimate storage cost").click();
  await stats.getByLabel(/Storage rate/).fill("0.125");
  await expect(stats.getByRole("status")).toContainText("$0.125 per month");
  await page.getByRole("tab", { name: "Preview" }).click();
  await page.getByRole("button", { name: "Open rows and SQL" }).click();
  await expect(run).toBeEnabled({ timeout: 20_000 });
  await expect(
    workbench.getByRole("cell", { name: "deleted-row" }),
  ).toBeVisible();
  await page.getByRole("link", { name: "Back to current table" }).click();
  await expect(
    page.getByRole("heading", { name: "Current schema" }),
  ).toBeVisible();
  await expect(workbench).toHaveCount(0);
});

test("distinguishes Spark field ID zero from an absent Parquet ID", async ({
  page,
}) => {
  test.setTimeout(120_000);
  const schema = {
    fields: [{ id: 0, name: "renamed", type: "long", required: false }],
  };
  await mockSnapshots(page, schema);
  // PyArrow writes the same spark_key value twice, once with PARQUET:field_id
  // set to 0 and once without a mapping. Only the former can be projected.
  const mapped =
    "UEFSMRUAFRwVHCwVAhUAFQYVBhwAAAACAAAAAgEqAAAAAAAAABUEGSw1ABgGc2NoZW1hFQIAFQQlAhgJc3Bhcmtfa2V5VQAAFgIZHBkcJgAcFQQZJQYAGRgJc3Bhcmtfa2V5FQAWAhZCFkImCEkcFQAVABUCADwpBhkmAAIAAAAWQhYCJggWQgAoIHBhcnF1ZXQtY3BwLWFycm93IHZlcnNpb24gMjYuMC4xGRwcAAAAjAAAAFBBUjE=";
  const unmapped =
    "UEFSMRUAFRwVHCwVAhUAFQYVBhwAAAACAAAAAgEqAAAAAAAAABUEGSw1ABgGc2NoZW1hFQIAFQQlAhgJc3Bhcmtfa2V5ABYCGRwZHCYAHBUEGSUGABkYCXNwYXJrX2tleRUAFgIWQhZCJghJHBUAFQAVAgA8KQYZJgACAAAAFkIWAiYIFkIAKCBwYXJxdWV0LWNwcC1hcnJvdyB2ZXJzaW9uIDI2LjAuMRkcHAAAAIoAAABQQVIx";
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/tables/rows",
    (route) => {
      const historical = new URL(route.request().url()).searchParams.has(
        "snapshot",
      );
      const file = Buffer.from(historical ? unmapped : mapped, "base64");
      return route.fulfill({
        contentType: "application/octet-stream",
        body: frame(schema, [file]),
      });
    },
  );
  await page.goto("/team/project/tables/main?namespace=analytics&table=events");
  const open = page.getByRole("button", { name: "Open rows and SQL" });
  await page.getByRole("tab", { name: "Preview" }).click();
  await open.click();
  await expect(page.getByRole("cell", { name: "42", exact: true })).toBeVisible(
    { timeout: 20000 },
  );
  await page.getByRole("tab", { name: /History/ }).click();
  await page
    .getByRole("link", { name: "View snapshot 9007199254740995" })
    .click();
  await expect(
    page.getByRole("heading", { name: "Snapshot schema" }),
  ).toBeVisible();
  await page.getByRole("tab", { name: "Preview" }).click();
  await open.click();
  await expect(page.getByText(/different Parquet column layout/)).toBeVisible({
    timeout: 20000,
  });
});

test("server workbench pins both inputs, saves SQL and receives only Arrow results", async ({
  page,
}) => {
  const { tableFromArrays, tableToIPC } = await import("apache-arrow");
  const lifecycle = await mockSnapshots(page, previewSchema);
  const snapshot = "9007199254740995";
  const sql = "SELECT event_id FROM data";
  let files = 0;
  let attempts = 0;
  await page.route("**/api/session", (route) =>
    route.fulfill({
      json: {
        authenticated: true,
        mode: "oidc",
        csrf: "sql-csrf",
        sign_in_id: "sql-session",
        user: { issuer: "fixture", subject: "alice", name: "Alice" },
      },
    }),
  );
  await page.route("**/tables/rows*", (route) => {
    files++;
    return route.abort();
  });
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/tables",
    (route) => {
      const url = new URL(route.request().url());
      const second = url.searchParams.get("table") === "dim";
      if (second) expect(url.searchParams.get("rev")).toBe(lifecycle.head);
      return route.fulfill({
        json: {
          can_compute: true,
          commit: lifecycle.head,
          connection: {
            warehouse: "team/project/main",
            reference: "refs/heads/main",
            region: "us-east-1",
          },
          namespaces: [],
          tables: [],
          table: {
            name: second ? "analytics.dim" : "analytics.events",
            location: "s3://fixture--tables/events",
            uuid: "events",
            alerts: 0,
            sql_restricted: false,
            schema: previewSchema,
            format_version: 2,
            schema_id: 0,
            snapshot_context: [],
            current_snapshot: "712",
            snapshot_count: 0,
            snapshots: [],
          },
        },
      });
    },
  );
  const requests = new Set<string>();
  let release!: () => void;
  const blocked = new Promise<void>((resolve) => {
    release = resolve;
  });
  await page.route(
    (url) => url.pathname.endsWith("/tables/query"),
    async (route) => {
      const request = route.request();
      const payload = request.postDataJSON();
      expect(request.headers()["x-csrf-token"]).toBe("sql-csrf");
      expect(request.headers()["x-crab-repository-id"]).toBe(
        lifecycle.repositoryId,
      );
      expect(payload.request_id).toMatch(
        /^[\da-f]{8}-[\da-f]{4}-7[\da-f]{3}-[89ab][\da-f]{3}-[\da-f]{12}$/,
      );
      requests.add(payload.request_id);
      expect(payload).toMatchObject({
        rev: lifecycle.head,
        sql,
        inputs: [
          {
            alias: "data",
            namespace: ["analytics"],
            table: "events",
            snapshot,
          },
          {
            alias: "other",
            namespace: ["analytics"],
            table: "dim",
            snapshot: null,
          },
        ],
      });
      attempts++;
      if (attempts === 1) await blocked;
      if (attempts === 2)
        return route.fulfill({
          status: 503,
          json: { error: { message: "Busy" } },
        });
      return route.fulfill({
        contentType: "application/vnd.apache.arrow.stream",
        headers: {
          "X-Crab-Commit": attempts === 4 ? "a".repeat(40) : lifecycle.head,
          "X-Crab-Table-Inputs": JSON.stringify([
            { alias: "data", snapshot, schema: 1, uuid: "first", scan },
            {
              alias: "other",
              snapshot: "712",
              schema: 2,
              uuid: "second",
              scan,
            },
          ]),
        },
        body: Buffer.from(
          tableToIPC(
            tableFromArrays({
              event_id: BigInt64Array.from([9007199254740993n]),
            }),
          ),
        ),
      });
    },
  );
  await page.goto(
    "/team/project/tables/main?namespace=analytics&table=events&snapshot=" +
      snapshot,
  );
  await page.getByRole("tab", { name: "SQL", exact: true }).click();
  const bench = page.getByRole("region", { name: "SQL workbench" });
  const editor = bench.getByRole("textbox", { name: "SQL query" });
  await bench.getByText("Add a second table", { exact: false }).click();
  await bench.getByLabel("Second table").fill("analytics.dim");
  await bench.getByRole("button", { name: "Add as other" }).click();
  await expect(bench.getByText(/analytics[.]dim.*Snapshot 712/)).toBeVisible();
  await editor.fill("SELECT even");
  await editor.press("Control+Space");
  // CodeMirror keeps stale options visible while refreshing the list.
  const completion = page.getByRole("option", {
    name: /event_id/,
    selected: true,
  });
  await expect(completion).toBeVisible();
  await expect(page.locator(".cm-tooltip-autocomplete-disabled")).toHaveCount(
    0,
  );
  await editor.press("Enter");
  await expect(editor).toHaveText("SELECT event_id");
  await editor.fill(sql);
  await page.getByRole("tab", { name: "Overview" }).click();
  await expect(bench).toBeHidden();
  await page.getByRole("tab", { name: "SQL", exact: true }).click();
  await expect(editor).toHaveText(sql);
  await bench.getByLabel("Query name").fill("Event IDs");
  await bench.getByRole("button", { name: "Save SQL" }).click();
  await bench.getByLabel("New query").click();
  await expect(editor).toContainText("LIMIT 100");
  await bench.getByRole("button", { name: "Event IDs", exact: true }).click();
  await expect(editor).toContainText(sql);
  const run = bench.getByRole("button", { name: "Run on server" });
  await run.click();
  await expect.poll(() => attempts).toEqual(1);
  await bench.getByRole("button", { name: "Stop query" }).click();
  release();
  await expect(bench.getByText("Query cancelled.")).toBeVisible();
  await run.click();
  await expect(bench.getByRole("alert")).toContainText("Wait for capacity");
  await run.click();
  await expect(
    bench.getByRole("cell", { name: "9007199254740993" }),
  ).toBeVisible();
  await bench.getByText(/Query profile/).click();
  await expect(bench.getByText("1 of 4").first()).toBeVisible();
  await expect(
    bench.getByRole("button", { name: "Download query result as JSON" }),
  ).toBeVisible();
  await bench.getByRole("button", { name: "Chart", exact: true }).click();
  const chart = bench.getByRole("region", { name: "Query result chart" });
  await expect(chart).toBeVisible();
  const viewport = page.viewportSize()!;
  await page.setViewportSize({ width: 390, height: 844 });
  await bench.getByRole("button", { name: "Chart", exact: true }).click();
  await expect(chart).toBeVisible();
  const jsonButton = bench.getByRole("button", {
    name: "Download query result as JSON",
  });
  const bottom = await jsonButton.evaluate(
    (button) => button.getBoundingClientRect().bottom,
  );
  expect(
    await chart.evaluate((region) => region.getBoundingClientRect().top),
  ).toBeGreaterThanOrEqual(bottom);
  await page.setViewportSize(viewport);
  const download = page.waitForEvent("download");
  await jsonButton.click();
  const { readFile } = await import("node:fs/promises");
  expect(
    JSON.parse(await readFile(await (await download).path(), "utf8")),
  ).toEqual([{ event_id: "9007199254740993" }]);
  await page.route(
    (url) => url.pathname.endsWith("/contents"),
    (route) => {
      const { request_id, branch, path_hex, content, expected_head } = route
        .request()
        .postDataJSON();
      expect({ branch, content, expected_head }).toEqual({
        branch: "refs/heads/main",
        content: sql,
        expected_head: lifecycle.head,
      });
      expect(Buffer.from(path_hex, "hex").toString()).toBe(
        "queries/Event IDs.sql",
      );
      return route.fulfill({
        json: {
          request_id,
          repository_id: lifecycle.repositoryId,
          branch,
          path_hex,
          commit: "c".repeat(40),
        },
      });
    },
  );
  await bench.getByRole("button", { name: "Commit new SQL file" }).click();
  await expect(
    bench.getByRole("link", { name: "Committed cccccccc" }),
  ).toBeVisible();
  const pinned = bench.getByRole("link", { name: "Pinned revision" });
  await expect(pinned).toHaveAttribute(
    "href",
    `/team/project/tables/${lifecycle.head}?namespace=analytics&table=events&snapshot=${snapshot}&other=analytics.dim&panel=sql`,
  );
  await pinned.click();
  await bench.getByRole("button", { name: /Saved SQL \(/ }).click();
  await page.getByRole("menuitem", { name: "Event IDs", exact: true }).click();
  await expect(editor).toContainText(sql);
  await run.click();
  await expect(bench.getByRole("alert")).toContainText(
    "different or incomplete query inputs",
  );
  await expect(bench.getByRole("cell")).toHaveCount(0);
  expect(requests.size).toBe(4);
  expect(files).toBe(0);
});

async function grantAdmin(page: Page, repositoryId: string) {
  await page.route("**/api/session", (route) =>
    route.fulfill({
      json: {
        authenticated: true,
        mode: "oidc",
        csrf: "admin-csrf",
        sign_in_id: "admin",
        user: { issuer: "fixture", subject: "alice", name: "Alice" },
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
              id: repositoryId,
              owner: "team",
              name: "project",
              access: "write",
              can_admin: true,
              archived: false,
              protected_branches: [],
            },
          ],
        },
      }),
  );
}

test("rule preview pins branch columns and recalculates thresholds without another scan", async ({
  page,
}) => {
  const { tableFromArrays, tableToIPC } = await import("apache-arrow");
  const commit = "c".repeat(40);
  const lifecycle = await mockSnapshots(page, previewSchema, true, (params) =>
    params.get("rev") === "refs/heads/main"
      ? {
          commit,
          schema: {
            fields: [{ ...previewSchema.fields[0], name: "customer_id" }],
          },
        }
      : undefined,
  );
  await grantAdmin(page, lifecycle.repositoryId);
  let writes = 0;
  await page.route(
    (url) => url.pathname.endsWith("/tables/controls"),
    (route) => {
      if (route.request().method() === "PUT") writes++;
      return route.fulfill({
        json: {
          revision: "initial",
          policy: {
            owner: "Data platform",
            classification: "internal",
            admin_sql_only: false,
            share_results: false,
            rule: null,
          },
          history: [],
          audit: [],
          next_ms: null,
          running_until_ms: null,
        },
      });
    },
  );
  let scans = 0;
  let resume!: () => void;
  const paused = new Promise<void>((resolve) => {
    resume = resolve;
  });
  await page.route(
    (url) => url.pathname.endsWith("/tables/query"),
    async (route) => {
      scans++;
      const query = route.request().postDataJSON();
      expect(query).toMatchObject({
        rev: commit,
        inputs: [
          {
            alias: "data",
            table: "events",
            namespace: ["analytics"],
            snapshot: null,
          },
        ],
      });
      const unique = scans === 3;
      expect(query.sql).toBe(
        unique
          ? 'SELECT count(*) AS total_rows, count("customer_id") AS present_rows, count(DISTINCT "customer_id") AS distinct_values FROM data'
          : 'SELECT count(*) AS total_rows, count("customer_id") AS present_rows FROM data',
      );
      if (scans === 1) await paused;
      return route.fulfill({
        contentType: "application/vnd.apache.arrow.stream",
        headers: {
          "X-Crab-Commit": commit,
          "X-Crab-Table-Inputs": JSON.stringify([
            { alias: "data", uuid: "events", schema: 1, snapshot: "712", scan },
          ]),
        },
        body: Buffer.from(
          tableToIPC(
            tableFromArrays({
              total_rows: [12400],
              present_rows: [12090],
              ...(unique ? { distinct_values: [12073] } : {}),
            }),
          ),
        ),
      });
    },
  );
  await page.goto(
    "/team/project/tables/main?namespace=analytics&table=events&snapshot=9007199254740995",
  );
  await page.getByRole("button", { name: /Quality & access/ }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("button", { name: "Set up monitoring" }).click();
  await dialog
    .getByRole("checkbox", { name: "Schedule server checks" })
    .check();
  const save = dialog.getByRole("button", { name: "Save settings" });
  await expect(save).toBeDisabled();
  await expect(
    dialog.getByText("Choose a branch to load its columns."),
  ).toBeVisible();
  await chooseSelectOption(
    dialog.getByLabel("Branch", { exact: true }),
    "refs/heads/main",
  );
  await chooseSelectOption(
    dialog.getByLabel("Column", { exact: true }),
    "customer_id",
  );
  await dialog.getByLabel("Minimum rows").fill("10000");
  await dialog.getByLabel("Max nulls (%)").fill("1");
  await expect(save).toBeEnabled();
  expect(scans).toBe(0);
  const preview = dialog.getByRole("region", { name: "Rule preview" });
  const testRule = preview.getByRole("button", { name: "Test rule" });
  await testRule.click();
  await expect.poll(() => scans).toBe(1);
  await preview.getByRole("button", { name: "Cancel test" }).click();
  resume();
  await expect(testRule).toBeVisible();
  await testRule.click();
  await expect(preview.getByText("Fail")).toBeVisible();
  await expect(preview.getByText("2.5%")).toBeVisible();
  await expectNoAccessibilityViolations(page);
  await dialog.getByLabel("Max nulls (%)").fill("2.5");
  await expect(preview.getByText("Pass")).toHaveCount(2);
  await dialog.getByRole("checkbox", { name: /Require unique/ }).check();
  await expect(preview.getByText("Pass")).toHaveCount(0);
  expect(scans).toBe(2);
  await testRule.click();
  await expect(preview.getByText("17", { exact: true })).toBeVisible();
  await expect(preview.getByText("Fail")).toBeVisible();
  await page.setViewportSize({ width: 320, height: 720 });
  await expect
    .poll(() =>
      page.evaluate(() => document.documentElement.scrollWidth - innerWidth),
    )
    .toBe(0);
  await page.route(
    (url) =>
      url.pathname === "/api/repos/team/project/tables" &&
      url.searchParams.get("rev") === "refs/heads/main",
    (route) =>
      route.fulfill({
        json: {
          commit,
          table: {
            uuid: "replacement",
            name: "analytics.events",
            schema: previewSchema,
          },
        },
      }),
  );
  await preview.getByRole("button", { name: "Refresh branch" }).click();
  await expect(
    dialog.getByText("This branch does not contain the same table."),
  ).toBeVisible();
  await expect(save).toBeDisabled();
  await expect(preview).toHaveCount(0);
  expect(scans).toBe(3);
  expect(writes).toBe(0);
});

test("policy drafts survive tab changes and refuse stale saves after a concurrent edit", async ({
  page,
}) => {
  const lifecycle = await mockSnapshots(page, previewSchema, true);
  await grantAdmin(page, lifecycle.repositoryId);
  let changed = false;
  const revisions: string[] = [];
  await page.route(
    (url) => url.pathname.endsWith("/tables/controls"),
    (route) => {
      if (route.request().method() === "PUT") {
        revisions.push(route.request().postDataJSON().revision);
        changed = true;
        return route.fulfill({
          status: 409,
          json: { error: { message: "Settings changed." } },
        });
      }
      return route.fulfill({
        json: {
          revision: changed ? "second" : "first",
          policy: {
            owner: changed ? "Engineering" : "Data platform",
            classification: "internal",
            admin_sql_only: false,
            share_results: false,
            rule: null,
          },
          history: [],
          audit: [],
          next_ms: null,
          running_until_ms: null,
        },
      });
    },
  );
  await page.goto("/team/project/tables/main?namespace=analytics&table=events");
  const open = page.getByRole("button", { name: /Quality & access/ });
  await open.click();
  const dialog = page.getByRole("dialog");
  const settings = dialog.getByRole("tab", { name: "Settings" });
  await settings.click();
  const owner = dialog.getByLabel("Table owner");
  await owner.fill("Analytics");
  await dialog.getByRole("tab", { name: "Audit" }).click();
  await settings.click();
  await expect(owner).toHaveValue("Analytics");
  const save = dialog.getByRole("button", { name: "Save settings" });
  await save.click();
  await expect(save).toBeDisabled();
  await page.keyboard.press("Escape");
  await open.click();
  await expect(owner).toHaveValue("Analytics");
  await expect(save).toBeDisabled();
  await dialog
    .getByRole("button", { name: "Discard draft and reload" })
    .click();
  await expect(owner).toHaveValue("Engineering");
  expect(revisions).toEqual(["first"]);
  changed = false;
  await owner.fill("New draft");
  await dialog.getByRole("tab", { name: "Checks" }).click();
  await settings.click();
  await expect(owner).toHaveValue("New draft");
  await dialog.getByRole("button", { name: "Review saved settings" }).click();
  await expect(dialog.getByText("Owner · Data platform")).toBeVisible();
  await expect(save).toBeDisabled();
});

test("table admins schedule checks, audit changes and inspect file savings on mobile", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  const lifecycle = await mockSnapshots(page, previewSchema, true);
  await grantAdmin(page, lifecycle.repositoryId);
  let policy: import("../../src/lib/contracts").IcebergPolicy = {
    owner: "Data platform",
    admin_sql_only: false,
    classification: "internal",
    rule: {
      reference: "refs/heads/main",
      namespace: "analytics",
      table: "events",
      column: "event_id",
      hours: 24,
      min_rows: 10000,
      max_null_percent: 1,
      unique: true,
    },
    share_results: false,
  };
  let saved = false;
  let analyses = 0;
  const now = Date.now();
  await page.clock.install({ time: now });
  let reads = 0;
  await page.route(
    (url) => url.pathname.endsWith("/tables/controls"),
    (route) => {
      const request = route.request();
      if (request.method() === "PUT") {
        const body = request.postDataJSON();
        expect(body).toMatchObject({
          revision: "first",
          rev: "refs/heads/main",
          namespace: "analytics",
          table: "events",
          policy: {
            owner: "Analytics",
            share_results: true,
            rule: { column: "event_id", hours: 24, unique: true },
          },
        });
        policy = body.policy;
        saved = true;
        return route.fulfill({ json: true });
      }
      reads++;
      const revision = saved ? "second" : "first";
      const check = {
        commit: lifecycle.head,
        revision: "first",
        checked_ms: Date.now() - 1800000,
        rows: "142302",
        nulls: "0",
        duplicates: "12",
        alerts: ["event_id has 12 repeated non-null values"],
      };
      return route.fulfill({
        json: {
          revision,
          policy,
          next_ms: now + reads * 3600000,
          running_until_ms: null,
          history: [
            check,
            {
              ...check,
              checked_ms: check.checked_ms - 86400000,
              rows: "136844",
              duplicates: "0",
              alerts: [],
            },
          ],
          audit: [
            { revision, actor: "Alice", at_ms: Date.now() - 90000000, policy },
          ],
        },
      });
    },
  );
  await page.route(
    (url) => url.pathname.endsWith("/tables/optimization"),
    (route) => {
      analyses++;
      expect(new URL(route.request().url()).searchParams.get("rev")).toBe(
        lifecycle.head,
      );
      return route.fulfill({
        json: {
          buckets: [84, 36, 12, 4, 2],
          inputs: 120,
          outputs: 2,
          rewrite_bytes: 158720000,
        },
      });
    },
  );
  await page.goto("/team/project/tables/main?namespace=analytics&table=events");
  await page.getByRole("button", { name: /Quality & access/ }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog.getByText(/12 repeated/)).toBeVisible();
  await expect(
    dialog.getByRole("link", { name: /Open checked revision/ }).first(),
  ).toHaveAttribute(
    "href",
    `/team/project/tables/${lifecycle.head}?namespace=analytics&table=events`,
  );
  await expectNoAccessibilityViolations(page);
  await page.clock.fastForward(3_600_100);
  await expect.poll(() => reads).toBe(2);
  await dialog.getByRole("tab", { name: "Settings" }).click();
  await expect(dialog.getByLabel("Table owner")).toHaveValue("Data platform");
  await dialog.getByLabel("Table owner").fill("Analytics");
  await dialog.getByRole("checkbox", { name: /Share check history/ }).check();
  await expectNoAccessibilityViolations(page);
  await dialog.getByRole("button", { name: "Save settings" }).click();
  await expect(dialog.getByText("Previous policy").first()).toBeVisible();
  await dialog.getByRole("tab", { name: "Audit" }).click();
  await expect(dialog.getByText(/Owner · Analytics/)).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(dialog).not.toBeVisible();
  const closed = reads;
  await page.clock.fastForward(4 * 3_600_000);
  await page.getByRole("tab", { name: /History/ }).click();
  expect(reads).toBe(closed);
  expect(analyses).toBe(0);
  await page.getByRole("button", { name: "Analyze files" }).click();
  await expect(dialog.getByText(/120 files/)).toBeVisible();
  await dialog.getByLabel("Full scans / month").fill("1000");
  await dialog.getByLabel("USD / 1,000 GETs").fill("0.001");
  await expect(dialog.getByText(/118,000 fewer file opens/)).toContainText(
    "$0.118",
  );
  await expectNoAccessibilityViolations(page);
  expect(analyses).toBe(1);
});

async function mockTableAdmin(page: Page) {
  const { lifecycle } = await mockPullRequest(page);
  await grantAdmin(page, lifecycle.repositoryId);
  await page.route(
    (url) => url.pathname.endsWith("/members"),
    (route) =>
      route.fulfill({
        json: {
          members: [{ name: "Bob", subject: "bob", access: "read" }],
        },
      }),
  );
  await page.route(
    (url) => url.pathname.endsWith("/tables"),
    (route) =>
      route.fulfill({
        json: {
          connection: {
            warehouse: "team/project/main",
            reference: "refs/heads/main",
            region: "us-east-1",
          },
          namespaces: ["analytics"],
          tables: [],
          commit: lifecycle.head,
        },
      }),
  );
  return lifecycle;
}

test("admins review the maintenance branch, validate retention and explicitly stop future runs", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  const lifecycle = await mockTableAdmin(page);
  let saved: unknown;
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/tables/maintenance",
    (route) => {
      const request = route.request();
      if (request.method() === "PUT") {
        expect(request.headers()["x-crab-repository-id"]).toBe(
          lifecycle.repositoryId,
        );
        saved = request.postDataJSON();
      }
      return route.fulfill({
        json: {
          running_since_ms: null,
          history: [],
          due_ms: Date.now() + 86400000,
          ...(saved ?? {
            reference: "refs/heads/main",
            compact: true,
            retention: null,
          }),
        },
      });
    },
  );
  await page.goto("/team/project/tables/main");
  await page.getByText("Table maintenance", { exact: true }).click();
  const edit = page.getByRole("button", { name: "Edit schedule" });
  await edit.click();
  const dialog = page.getByRole("dialog");
  await chooseSelectOption(
    dialog.getByRole("combobox", { name: "Branch" }),
    "refs/heads/feature/docs",
  );
  await dialog.getByRole("checkbox", { name: /Expire snapshots/ }).check();
  await expect(dialog.getByRole("status")).toContainText("feature/docs");
  const minimum = dialog.getByLabel("Minimum snapshots");
  const save = dialog.getByRole("button", { name: "Save schedule" });
  await minimum.fill("0");
  await save.click();
  await expect(minimum).toBeFocused();
  expect(saved).toBeUndefined();
  await minimum.fill("3");
  await expectNoAccessibilityViolations(page);
  await save.click();
  await expect(page.getByText(/Keep at least 3 snapshots/)).toBeVisible();
  expect(saved).toEqual({
    reference: "refs/heads/feature/docs",
    compact: true,
    retention: { min_snapshots: 3, max_snapshot_age_hours: 120 },
  });
  await edit.click();
  await dialog.getByRole("checkbox", { name: /Expire snapshots/ }).uncheck();
  await dialog.getByRole("checkbox", { name: /Compact small/ }).uncheck();
  await dialog.getByRole("button", { name: "Turn off schedule" }).click();
  await expect(dialog).toHaveCount(0);
  expect(saved).toEqual({ reference: null, compact: false, retention: null });
});

test("admins grant and revoke compute independently of membership", async ({
  page,
}) => {
  const lifecycle = await mockTableAdmin(page);
  let revision = 0;
  let granted = false;
  await page.route(
    (url) => url.pathname.endsWith("/tables/compute"),
    (route) => {
      const request = route.request();
      if (request.method() === "PUT") {
        expect(request.headers()["x-csrf-token"]).toBe("admin-csrf");
        expect(request.headers()["x-crab-repository-id"]).toBe(
          lifecycle.repositoryId,
        );
        expect(request.postDataJSON()).toEqual({
          revision: String(revision),
          grant: revision !== 2,
          ...(revision === 1 ? { weight: 3 } : {}),
          subject: "bob",
        });
        granted = revision !== 2;
        revision++;
      }
      return route.fulfill({
        json: {
          revision: String(revision),
          subjects: granted ? ["bob"] : [],
          weights: revision === 2 ? { bob: 3 } : {},
        },
      });
    },
  );
  await page.goto("/team/project/tables/main");
  await page.getByText("SQL compute access", { exact: true }).click();
  const grant = page.getByRole("button", { name: "Grant compute" });
  await grant.click();
  const weight = page.getByLabel("SQL weight for bob");
  await weight.selectOption("3");
  await expect(weight).toHaveValue("3");
  await page.getByRole("button", { name: "Revoke grant" }).click();
  await expect(grant).toBeVisible();
  expect(revision).toBe(3);
});

async function backgroundHistory(
  page: Page,
  cancelled = false,
  initial = "running",
  large = false,
) {
  const { lifecycle } = await mockPullRequest(page);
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
  const { tableFromArrays, tableToIPC } = await import("apache-arrow");
  const arrow = (orders: number[]) =>
    Buffer.from(tableToIPC(tableFromArrays({ orders })));
  const body = arrow([42, 43]);
  const id = "019a4aad-1d00-70a0-99b9-955beb9d40e7";
  const inputs = JSON.stringify([
    {
      alias: "data",
      uuid: "events",
      snapshot: "712",
      schema: 2,
      scan: { read_bytes: 2048 },
    },
  ]);
  const run = {
    id,
    request_id: id,
    commit: lifecycle.head,
    started_ms: 1700000000000,
    finished_ms: 1700000000501,
    background: true,
    state: "completed",
    inputs,
    result_bytes: large ? 24 * 1024 * 1024 : body.byteLength,
    statement_hash: "fingerprint",
  };
  const counts = { lists: 0, downloads: 0, submitted: 0, cancellations: 0 };
  const terminal = cancelled
    ? { ...run, state: "cancelled", inputs: null, result_bytes: 0 }
    : run;
  await page.route(
    (url) => url.pathname.endsWith("/tables/queries/" + id),
    (route) => {
      const request = route.request();
      expect(request.method()).toBe("DELETE");
      expect(request.headers()["x-crab-repository-id"]).toBe(
        lifecycle.repositoryId,
      );
      expect(request.headers()["x-csrf-token"]).toBe("fixture-csrf");
      counts.cancellations++;
      if (counts.cancellations === 1) return route.fulfill({ status: 503 });
      return route.fulfill({ json: terminal });
    },
  );
  await page.route(
    (url) => url.pathname.endsWith("/tables"),
    (route) =>
      route.fulfill({
        json: {
          connection: {
            warehouse: "team/project/main",
            reference: "refs/heads/main",
            region: "us-east-1",
          },
          commit: lifecycle.head,
          can_compute: true,
          namespaces: [],
          tables: [],
          table: {
            name: "analytics.events",
            schema: previewSchema,
            location: "s3://fixture--tables/events",
            uuid: "events",
            alerts: 0,
            sql_restricted: false,
            format_version: 2,
            schema_id: 0,
            snapshot_context: [],
            current_snapshot: "712",
            snapshots: [],
            snapshot_count: 0,
          },
        },
      }),
  );
  await page.route(
    (url) => url.pathname.endsWith("/tables/query"),
    (route) => {
      counts.submitted++;
      expect(
        new URL(route.request().url()).searchParams.get("background"),
      ).toBe("true");
      expect(route.request().postDataJSON().rev).toBe(lifecycle.head);
      return route.fulfill({ status: 202, json: { id } });
    },
  );
  await page.route(
    (url) => url.pathname.endsWith("/tables/queries"),
    (route) => {
      const result = new URL(route.request().url()).searchParams.get("result");
      if (result) {
        counts.downloads++;
        expect(result).toBe(id);
        const cursor = new URL(route.request().url()).searchParams.get("page");
        expect(cursor).toBe(
          ["first", "next-token", "first", null][counts.downloads - 1],
        );
        const bytes = cursor ? arrow([cursor === "first" ? 42 : 43]) : body;
        return route.fulfill({
          contentType: "application/vnd.apache.arrow.stream",
          headers: {
            "X-Crab-Commit": lifecycle.head,
            "X-Crab-Table-Inputs": inputs,
            "X-Crab-Result-Bytes": String(bytes.byteLength),
            ...(cursor === "first" ? { "X-Crab-Next-Page": "next-token" } : {}),
          },
          body: bytes,
        });
      }
      counts.lists++;
      return route.fulfill({
        json: [
          counts.lists === 1
            ? { ...run, state: initial, finished_ms: null, inputs: null }
            : counts.lists === 2
              ? terminal
              : { ...run, state: "result_expired" },
          {
            ...run,
            id: "other-revision",
            commit: "a".repeat(40),
            state: "failed",
            background: false,
            inputs: null,
            result_bytes: 0,
          },
        ],
      });
    },
  );
  await page.goto("/team/project/tables/main?namespace=analytics&table=events");
  await page.getByRole("tab", { name: "SQL", exact: true }).click();
  const bench = page.getByRole("region", { name: "SQL workbench" });
  const submit = bench.getByRole("button", { name: "Run in background" });
  await expect(submit).toBeVisible();
  expect(counts.lists).toBe(0);
  await submit.click();
  await expect(bench.getByText(initial, { exact: true })).toBeVisible();
  return { bench, counts };
}

test("background history offers a direct Arrow download for a large result", async ({
  page,
}) => {
  const { bench, counts } = await backgroundHistory(
    page,
    false,
    "running",
    true,
  );
  await bench.getByRole("button", { name: "Refresh history" }).click();
  await bench.getByRole("button", { name: "View result" }).click();
  const download = bench.getByRole("link", { name: /Download Arrow/ });
  await expect(download).toHaveAttribute(
    "href",
    /tables\/queries\?result=019a4aad/,
  );
  await expect(download).toHaveAttribute("download", /\.arrow$/);
  await expect(
    bench.getByRole("button", { name: /Load all rows/ }),
  ).toHaveCount(0);
  expect(counts.downloads).toBe(1);
});

test("background history allows queued cancellation before a worker starts", async ({
  page,
}) => {
  const { bench, counts } = await backgroundHistory(page, true, "queued");
  const cancel = bench.getByRole("button", { name: "Cancel run" });
  await expect(bench.getByRole("button", { name: "View result" })).toHaveCount(
    0,
  );
  await cancel.click();
  await expect(bench.getByText(/Could not confirm cancellation/)).toBeVisible();
  await cancel.click();
  await expect(bench.getByText("cancelled", { exact: true })).toBeVisible();
  expect(counts.submitted).toBe(1);
  expect(counts.downloads).toBe(0);
});

test("background history separates pinned results and never polls while closed", async ({
  page,
}) => {
  const { bench, counts } = await backgroundHistory(page);
  await bench.getByRole("button", { name: "Refresh history" }).click();
  await expect(bench.getByText(/schema 2 · snapshot 712/)).toBeVisible();
  const search = bench.getByRole("searchbox", { name: "Search query history" });
  await search.fill("missing");
  await expect(bench.getByText(/No matching runs/)).toBeVisible();
  await search.fill("712");
  await expect(bench.getByText("1 run", { exact: true })).toBeVisible();
  await search.clear();
  await expect(bench.getByText("2 runs")).toBeVisible();
  await bench.getByRole("button", { name: "This commit", exact: true }).click();
  await expect(bench.getByText("1 run", { exact: true })).toBeVisible();
  await expect(
    bench.getByRole("button", { name: "View result" }),
  ).toBeVisible();
  expect(counts.lists).toBe(2);
  expect(counts.downloads).toBe(0);
  await bench.getByRole("button", { name: "View result" }).click();
  await expect(
    bench.getByRole("cell", { name: "42", exact: true }),
  ).toBeVisible();
  expect(counts.downloads).toBe(1);
  const second = bench.getByRole("cell", { name: "43", exact: true });
  await expect(second).toHaveCount(0);
  await bench.getByRole("button", { name: "Next page", exact: true }).click();
  await expect(second).toBeVisible();
  await expect(
    bench.getByRole("button", { name: "Next page", exact: true }),
  ).toBeDisabled();
  await bench
    .getByRole("button", { name: "Previous page", exact: true })
    .click();
  await expect(bench.getByText("Page 1", { exact: true })).toBeVisible();
  await bench.getByRole("button", { name: /Load all rows/ }).click();
  await expect(second).toBeVisible();
  await expect(
    bench.getByRole("cell", { name: "42", exact: true }),
  ).toBeVisible();
  await bench.getByRole("button", { name: "Refresh history" }).click();
  await expect(
    bench.getByText("result expired", { exact: true }),
  ).toBeVisible();
  await expect(second).toHaveCount(0);
  await expect(bench.getByRole("button", { name: "View result" })).toHaveCount(
    0,
  );
  expect(counts.downloads).toBe(4);
  expect(counts.submitted).toBe(1);
});

for (const cancelled of [false, true]) {
  const winner = cancelled ? "cancellation" : "completion";
  test(
    "background history preserves the winning " +
      winner +
      " after a failed cancel",
    async ({ page }) => {
      const { bench, counts } = await backgroundHistory(page, cancelled);
      const cancel = bench.getByRole("button", { name: "Cancel run" });
      await cancel.click();
      await expect(
        bench.getByText(/Could not confirm cancellation/),
      ).toBeVisible();
      await expect(bench.getByText("running", { exact: true })).toBeVisible();
      await cancel.click();
      await expect(cancel).toHaveCount(0);
      expect(counts.cancellations).toBe(2);
      await expect(
        bench.getByText(/Could not confirm cancellation/),
      ).toHaveCount(0);
      await expect(
        bench.getByText(cancelled ? "cancelled" : "completed", { exact: true }),
      ).toBeVisible();
      await expect(
        bench.getByRole("button", { name: "View result" }),
      ).toHaveCount(cancelled ? 0 : 1);
      expect(counts.lists).toBe(2);
      expect(counts.downloads).toBe(0);
    },
  );
}

test("overview searches wide schemas without starting compute or file reads", async ({
  page,
}) => {
  await page.emulateMedia({ reducedMotion: "reduce" });
  const schema = {
    fields: Array.from({ length: 85 }, (_, id) => ({
      id,
      name: "event_field_" + id,
      type: id === 0 ? "long" : "string",
      required: id === 0,
      doc: id === 84 ? "External order reference" : "",
    })),
  };
  await mockSnapshots(page, schema);
  const unexpected: string[] = [];
  page.on("request", (req) => {
    const path = new URL(req.url()).pathname;
    if (/\/tables\/(query|rows|maintenance)$/.test(path)) unexpected.push(path);
  });
  await page.goto("/team/project/tables/main?namespace=analytics&table=events");
  const search = page.getByRole("searchbox", { name: "Search columns" });
  await expect(search).toBeVisible();
  await expectNoAccessibilityViolations(page);
  await page.getByRole("button", { name: "Next", exact: true }).click();
  await expect(page.getByRole("row", { name: /event_field_84/ })).toBeVisible();
  await search.fill("LONG");
  await expect(page.getByRole("row", { name: /event_field_0/ })).toBeVisible();
  await search.fill("order reference");
  await page.getByRole("tab", { name: "Preview" }).click();
  await page.getByRole("tab", { name: "Overview" }).click();
  await expect(search).toHaveValue("order reference");
  await expect(page.getByText("1 of 85 columns")).toBeVisible();
  await expect(page.getByRole("row", { name: /event_field_84/ })).toBeVisible();
  await search.fill("absent");
  await expect(page.getByText("No matching columns.")).toBeVisible();
  await search.clear();
  await page.getByRole("button", { name: "Connect", exact: true }).click();
  await expect(page.getByRole("dialog")).toContainText(
    "team/project/refs/tags/v1",
  );
  await page.keyboard.press("Escape");
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await selectDarkTheme(page);
  await page.setViewportSize({ width: 375, height: 812 });
  await page.reload();
  await expect(search).toBeVisible();
  await expectNoAccessibilityViolations(page);
  await page.getByRole("tab", { name: "Overview" }).focus();
  await page.keyboard.press("End");
  await expect(page.getByRole("tab", { name: /History/ })).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(/panel=history/);
  await expectNoAccessibilityViolations(page);
  expect(
    await page.evaluate(() => document.documentElement.scrollWidth),
  ).toBeLessThanOrEqual(375);
  expect(unexpected).toEqual([]);
});

test("schema selections open a pinned SQL draft without running or replacing edits", async ({
  page,
}) => {
  await mockSnapshots(
    page,
    {
      fields: [
        ...previewSchema.fields,
        { id: 4, name: 'order "name"', type: "string", required: false },
      ],
    },
    true,
  );
  const requests: string[] = [];
  page.on("request", (request) => {
    const path = new URL(request.url()).pathname;
    if (/\/tables\/(query|rows)$/.test(path)) requests.push(path);
  });
  await page.goto(
    "/team/project/tables/main?namespace=analytics&table=events&snapshot=9007199254740995",
  );
  await page.getByRole("button", { name: "Query columns" }).click();
  const open = page.getByRole("button", { name: "Open in SQL" });
  await expect(open).toBeDisabled();
  await page.getByRole("checkbox", { name: "Select event_id" }).check();
  await page.getByLabel("Search columns").fill("order");
  await page.getByRole("checkbox", { name: 'Select order "name"' }).check();
  await open.click();
  const editor = page.getByRole("textbox", { name: "SQL query" });
  await expect(editor).toContainText('SELECT "event_id", "order ""name"""');
  await expect(
    page.getByRole("link", { name: "Pinned revision" }),
  ).toHaveAttribute("href", /snapshot=9007199254740995/);
  await editor.fill("SELECT 42");
  await page.getByRole("tab", { name: "Overview" }).click();
  await page.getByRole("checkbox", { name: 'Select order "name"' }).uncheck();
  await open.click();
  await expect(editor).toContainText('SELECT "event_id"');
  await page.getByRole("button", { name: "Query 1", exact: true }).click();
  await expect(editor).toHaveText("SELECT 42");
  expect(requests).toEqual([]);
});

test("phone layouts keep schema and snapshot values in view", async ({
  page,
}) => {
  await page.setViewportSize({ width: 320, height: 812 });
  await mockSnapshots(page, previewSchema, true);
  await page.goto("/team/project/tables/main?namespace=analytics&table=events");
  const schema = page.getByRole("table", { name: "Table schema" });
  await expect(
    schema.getByRole("columnheader", { name: "Required" }),
  ).toBeInViewport({ ratio: 1 });
  await page.getByRole("tab", { name: /History/ }).click();
  const history = page.getByRole("table", { name: "Snapshots" });
  await expect(history.getByText("9,007,199,254,740,993")).toBeInViewport({
    ratio: 1,
  });
  await expect(history.getByText("2 GB")).toBeInViewport({ ratio: 1 });
  await page.getByRole("tab", { name: "Preview" }).click();
  await expect(
    page.getByRole("button", { name: "Open rows and SQL" }),
  ).toBeInViewport({ ratio: 1 });
  await page.getByRole("tab", { name: "SQL", exact: true }).click();
  await expect(
    page.getByRole("button", { name: "Run on server" }),
  ).toBeInViewport({ ratio: 1 });
  await expectNoAccessibilityViolations(page);
  const columns = page.getByRole("button", { name: "Schema", exact: true });
  await expect(columns).toHaveAttribute("aria-expanded", "false");
  await columns.click();
  const editor = page.getByRole("textbox", { name: "SQL query" });
  await editor.fill("SELECT ");
  await editor.press("End");
  await page.getByRole("button", { name: /event_id/ }).click();
  await expect(editor).toHaveText('SELECT "event_id"');

  await page.getByRole("tab", { name: /History/ }).click();
  await history
    .getByRole("link", { name: "View snapshot 9007199254740995" })
    .click();
  const records = page.getByRole("row", { name: /Physical records/ });
  await records.getByRole("cell", { name: "+1" }).scrollIntoViewIfNeeded();
  await expect(records.getByRole("rowheader")).toBeInViewport({ ratio: 1 });
});

test("history pins older pages and compares snapshots outside the first page", async ({
  page,
}) => {
  const { lifecycle } = await mockPullRequest(page);
  const older = "9007199254740995";
  const snapshots = ["12", "11", older].map((id, i) => ({
    id,
    operation: "append",
    timestamp_ms: 1700000000000 - i,
    totals: { "total-records": String(12 - i) },
  }));
  let requests = 0;
  await page.route(
    (url) => url.pathname.endsWith("/tables"),
    (route) => {
      const params = new URL(route.request().url()).searchParams;
      const offset = params.get("snapshot_offset");
      if (offset) {
        requests++;
        expect(offset).toBe("2");
        expect(params.get("rev")).toBe(lifecycle.head);
        if (requests <= 5)
          return route.fulfill({
            status: 503,
            json: { error: { message: "Busy" } },
          });
      }
      return route.fulfill({
        json: {
          commit: lifecycle.head,
          connection: {
            warehouse: "team/project/main",
            reference: params.get("rev"),
            region: "us-east-1",
          },
          tables: [],
          namespaces: [],
          can_compute: false,
          table: {
            format_version: 3,
            schema_id: 0,
            name: "analytics.events",
            location: "s3://fixture--tables/events",
            uuid: "events",
            alerts: 0,
            sql_restricted: false,
            schema: offset ? null : previewSchema,
            current_snapshot: "12",
            snapshot_count: 3,
            snapshots: offset ? snapshots.slice(2) : snapshots.slice(0, 2),
            snapshot_context: params.has("snapshot") ? snapshots.slice(2) : [],
          },
        },
      });
    },
  );
  await page.goto(
    "/team/project/tables/main?namespace=analytics&table=events&panel=history",
  );
  await page.getByRole("button", { name: "Older" }).click();
  await expect(page.getByRole("alert")).toContainText("Busy", {
    timeout: 15_000,
  });
  expect(requests).toBe(5);
  await page.getByRole("button", { name: "Try again" }).click();
  await expect(page.getByRole("button", { name: "Older" })).toBeDisabled();
  await page.getByRole("link", { name: "View snapshot " + older }).click();
  await expect(
    page.getByRole("row", { name: /Physical records/ }),
  ).toContainText("+2");
  expect(requests).toBe(6);
});

test("filters, inspects and copies the sorted sample without rerunning SQL", async ({
  page,
  context,
}) => {
  const { tableFromArrays, tableToIPC } = await import("apache-arrow");
  const lifecycle = await mockSnapshots(page, previewSchema, true);
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  let runs = 0;
  await page.route(
    (url) => url.pathname.endsWith("/tables/query"),
    (route) => {
      runs++;
      return route.fulfill({
        contentType: "application/vnd.apache.arrow.stream",
        headers: {
          "X-Crab-Commit": lifecycle.head,
          "X-Crab-Table-Inputs": JSON.stringify([
            { alias: "data", uuid: "table", schema: 1, snapshot: "712", scan },
          ]),
        },
        body: Buffer.from(
          tableToIPC(
            tableFromArrays({
              event_id: BigInt64Array.from([9007199254740993n, 2n, 3n, 4n]),
              payload: ["a,b", "a,b", null, "a,bc"],
            }),
          ),
        ),
      });
    },
  );
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto(
    "/team/project/tables/main?namespace=analytics&table=events&panel=preview",
  );
  await page.getByRole("button", { name: "Preview on server" }).click();
  const sample = page.getByRole("region", { name: "Server preview" });
  await sample.getByRole("combobox", { name: "Filter column" }).click();
  await page.getByRole("option", { name: "payload" }).click();
  const mode = sample.getByRole("combobox", { name: "Match values" });
  await mode.click();
  await page.getByRole("option", { name: "Is null", exact: true }).click();
  await expect(sample.getByRole("cell", { name: "NULL" })).toBeVisible();
  await expect(sample.getByText(/1 of 4 loaded/)).toBeVisible();
  await mode.click();
  await page.getByRole("option", { name: "Equals" }).click();
  await sample.getByLabel("Search rows").fill("a,b");
  await sample.getByRole("button", { name: "event_id" }).click();
  await expect(sample.getByText(/2 of 4 loaded/)).toBeVisible();
  const inspect = sample.getByRole("button", { name: "Inspect row 2" });
  await inspect.click();
  const dialog = page.getByRole("dialog", { name: "Row 2" });
  await expect(dialog).toContainText("9007199254740993");
  await expectNoAccessibilityViolations(page);
  await page.keyboard.press("Escape");
  await expect(inspect).toBeFocused();
  await sample.getByRole("button", { name: "Copy CSV" }).click();
  await expect(sample.getByRole("button", { name: "Copied" })).toBeVisible();
  expect(
    (await page.evaluate(() => navigator.clipboard.readText())).replaceAll(
      "\r",
      "",
    ),
  ).toBe('event_id,payload\n2,"a,b"\n9007199254740993,"a,b"');
  expect(runs).toBe(1);
});

test("server preview is explicit, pinned, searchable and rejects stale results", async ({
  page,
}) => {
  const { tableFromArrays, tableToIPC } = await import("apache-arrow");
  const lifecycle = await mockSnapshots(page, previewSchema, true);
  const snapshot = "9007199254740995";
  let previews = 0;
  let files = 0;
  await page.route("**/tables/rows*", (route) => {
    files++;
    return route.abort();
  });
  await page.route(
    (url) => url.pathname.endsWith("/tables/query"),
    (route) => {
      previews++;
      expect(route.request().postDataJSON()).toMatchObject({
        rev: lifecycle.head,
        sql: "SELECT * FROM data LIMIT 100",
        inputs: [
          {
            alias: "data",
            namespace: ["analytics"],
            table: "events",
            snapshot,
          },
        ],
      });
      return route.fulfill({
        contentType: "application/vnd.apache.arrow.stream",
        headers: {
          "X-Crab-Commit": lifecycle.head,
          "X-Crab-Table-Inputs": JSON.stringify([
            {
              alias: "data",
              uuid: "table",
              schema: 1,
              snapshot: previews === 1 ? snapshot : "712",
              scan,
            },
          ]),
        },
        body: Buffer.from(
          tableToIPC(
            tableFromArrays({
              event_id: BigInt64Array.from([9007199254740993n, 2n]),
            }),
          ),
        ),
      });
    },
  );
  await page.goto(
    "/team/project/tables/main?namespace=analytics&table=events&snapshot=" +
      snapshot,
  );
  await page.getByRole("tab", { name: "Preview" }).click();
  const sample = page.getByRole("region", { name: "Server preview" });
  const preview = sample.getByRole("button", { name: "Preview on server" });
  await expect(preview).toBeVisible();
  expect(previews).toBe(0);
  await preview.click();
  const cell = sample.getByRole("cell", { name: "9007199254740993" });
  await expect(cell).toBeVisible();
  await sample.getByRole("button", { name: "event_id" }).click();
  await expect(sample.getByRole("cell").first()).toHaveText("2");
  await sample.getByLabel("Search rows").fill("900719");
  await expect(sample.getByRole("cell")).toHaveCount(1);
  await page.getByRole("tab", { name: "Overview" }).click();
  await page.getByRole("tab", { name: "Preview" }).click();
  await expect(cell).toBeVisible();
  await sample.getByRole("button", { name: "Refresh preview" }).click();
  await expect(sample.getByRole("alert")).toContainText(
    "different or incomplete query inputs",
  );
  await expect(cell).toHaveCount(0);
  expect(previews).toBe(2);
  expect(files).toBe(0);
});

test("reopens the catalog through handoff but never retries denied reads", async ({
  page,
}) => {
  await mockSnapshots(page, previewSchema, true);
  let reads = 0;
  await page.route(
    (url) => url.pathname.endsWith("/tables"),
    (route) => {
      reads++;
      if (reads <= 4) return route.fulfill({ status: 503 });
      if (reads === 5) return route.fallback();
      return route.fulfill({
        status: 403,
        json: { error: { message: "No table access" } },
      });
    },
  );
  await page.goto("/team/project/tables/main?namespace=analytics&table=events");
  await expect(page.getByRole("button", { name: "Find tables" })).toBeVisible({
    timeout: 15000,
  });
  expect(reads).toBe(5);
  await page.reload();
  await expect(page.getByText("No table access")).toBeVisible();
  expect(reads).toBe(6);
});

test("monitors repository quality and notifies only when a new check fails", async ({
  page,
}) => {
  const lifecycle = await mockSnapshots(page, previewSchema, true);
  await grantAdmin(page, lifecycle.repositoryId);
  const now = new Date("2026-12-28T10:30:00Z");
  await page.clock.install({ time: now });
  let reads = 0;
  await page.route(
    (url) => url.pathname.endsWith("/tables/monitors"),
    (route) => {
      reads++;
      return route.fulfill({
        json: ["events", "orders", "sessions"].map((table, i) => [
          table,
          {
            policy: {
              owner: i === 1 ? "Commerce" : "Data platform",
              rule: {
                reference: "refs/heads/main",
                namespace: "analytics",
                table,
                column: ["event_id", "order_id", "user_id"][i],
                hours: 1,
              },
            },
            history:
              i === 2
                ? []
                : [
                    {
                      commit: lifecycle.head,
                      checked_ms: now.getTime() + reads * 60000,
                      alerts: i ? [] : ["12 repeated values in event_id"],
                    },
                  ],
          },
        ]),
      });
    },
  );
  await page.goto("/team/project/tables/main?namespace=analytics&table=events");
  const open = page.getByRole("button", { name: "Quality dashboard" });
  await expect(open).toBeVisible();
  expect(reads).toBe(0);
  await open.click();
  const dialog = page.getByRole("dialog", { name: "Quality dashboard" });
  const tables = dialog.getByRole("link", { name: /^(Alerts|Passed|Pending)/ });
  await expect(tables).toHaveCount(3);
  await expect(tables.first()).toContainText("analytics.events");
  await page.setViewportSize({ width: 390, height: 844 });
  await expectNoAccessibilityViolations(page);
  await expect(
    dialog.getByRole("link", {
      name: "Open checked revision of analytics.events",
    }),
  ).toHaveAttribute(
    "href",
    new RegExp(
      "/tables/" + lifecycle.head + "\\?namespace=analytics&table=events",
    ),
  );
  await dialog.getByRole("button", { name: "Refresh monitors" }).click();
  await expect.poll(() => reads).toBe(2);
  const search = dialog.getByRole("searchbox");
  await search.fill("commerce");
  await expect(tables).toHaveCount(1);
  await expect(tables).toContainText("analytics.orders");
  await search.fill("");
  await dialog.getByRole("button", { name: "Watch alerts" }).click();
  await page.keyboard.press("Escape");
  const alerts = page.getByRole("button", { name: "View alerts" });
  await expect(alerts).toBeVisible();
  await page.getByRole("button", { name: "Dismiss alerts" }).click();
  await expect(alerts).toBeHidden();
  await page.clock.fastForward(60_001);
  await alerts.click();
  await expect(tables).toHaveCount(1);
  await expect(tables).toHaveAttribute(
    "href",
    /namespace=analytics&table=events/,
  );
  await dialog.getByRole("button", { name: "Watch alerts" }).click();
  await page.keyboard.press("Escape");
  const stopped = reads;
  await page.clock.fastForward(61_000);
  expect(reads).toBe(stopped);
});

test("recovers private SQL after reload, traces results and reruns edits with a fresh request", async ({
  page,
}) => {
  const lifecycle = await mockSnapshots(page, previewSchema, true);
  const { tableFromArrays, tableToIPC } = await import("apache-arrow");
  const table = tableFromArrays({ id: [42] });
  table.schema.metadata.set(
    "crab.lineage",
    JSON.stringify({
      outputs: [[["data", "event_id"]]],
      controls: [["data", "payload"]],
    }),
  );
  const inputs = JSON.stringify([
    { alias: "data", uuid: "events", schema: 1, snapshot: "712", scan },
  ]);
  const statements: import("../../src/lib/contracts").IcebergQuery[] = [];
  await page.route(
    (url) => url.pathname.endsWith("/tables/query"),
    (route) => {
      const request = route.request();
      expect(new URL(request.url()).searchParams.has("recover")).toBe(
        !statements.length,
      );
      statements.push(request.postDataJSON());
      return route.fulfill({
        headers: {
          "X-Crab-Commit": lifecycle.head,
          "X-Crab-Table-Inputs": inputs,
        },
        body: Buffer.from(tableToIPC(table)),
      });
    },
  );
  await page.route(
    (url) => url.pathname.endsWith("/tables/queries"),
    (route) => {
      expect(
        new URL(route.request().url()).searchParams.get("statements"),
      ).toBe("true");
      return route.fulfill({
        json: [
          {
            id: "recovered",
            commit: lifecycle.head,
            started_ms: 1,
            finished_ms: 5,
            background: false,
            state: "completed",
            statement: statements[0],
            inputs,
            result_bytes: 30,
          },
          {
            id: "previous",
            commit: "a".repeat(40),
            started_ms: 1,
            finished_ms: 5,
            state: "failed",
            statement: statements[0],
          },
        ],
      });
    },
  );
  await page.goto(
    "/team/project/tables/main?namespace=analytics&table=events&panel=sql",
  );
  const editor = page.getByRole("textbox", { name: "SQL query" });
  const sql = "SELECT event_id AS id FROM data WHERE payload IS NOT NULL";
  await editor.fill(sql);
  const run = page.getByRole("button", { name: "Run on server" });
  await run.click();
  await page.getByText(/Column lineage/).click();
  await expect(
    page.getByRole("code").filter({ hasText: "analytics.events.event_id" }),
  ).toBeVisible();
  await page
    .getByRole("button", { name: "Trace source analytics.events.event_id" })
    .click();
  await expect(
    page.getByText("1 affected output", { exact: true }),
  ).toBeVisible();
  const impact = page.getByRole("region", { name: "Downstream impact" });
  const path = "queries/Report.dashboard.json";
  const oid = "d".repeat(40);
  await page.route(
    (url) => url.pathname.endsWith("/tree"),
    (route) => {
      expect(new URL(route.request().url()).searchParams.get("rev")).toBe(
        lifecycle.head,
      );
      return route.fulfill({
        json: {
          commit: lifecycle.head,
          items: [
            {
              path,
              oid,
              path_hex: Buffer.from(path).toString("hex"),
              kind: "Blob",
              size: 150,
            },
          ],
        },
      });
    },
  );
  await page.route(
    (url) => url.pathname.endsWith("/file-preview"),
    (route) =>
      route.fulfill({
        json: {
          commit: lifecycle.head,
          oid,
          preview: {
            state: "inline",
            text: JSON.stringify({
              inputs: [{ table: "analytics.events" }],
              panels: [
                { name: "Daily activity", sql: "SELECT event_id FROM data" },
              ],
            }),
          },
        },
      }),
  );
  await impact.getByRole("button", { name: "Check impact" }).click();
  await expect(impact.getByRole("link")).toContainText("Daily activity");
  expect(statements).toHaveLength(1);
  await page
    .getByRole("button", { name: "analytics.events.payload", exact: true })
    .click();
  await expect(impact).toContainText("0 direct outputs");
  await expect(impact.getByRole("link")).toHaveCount(0);
  await page
    .getByRole("button", { name: "analytics.events.payload", exact: true })
    .click();
  await page.getByRole("button", { name: "Trace result id" }).click();
  await expect(
    page.getByText("1 source column", { exact: true }),
  ).toBeVisible();
  await page.getByRole("button", { name: "Reset trace" }).click();
  await page.reload();
  await page.getByText(/Query history/).click();
  await page
    .getByRole("searchbox", { name: "Search query history" })
    .fill("payload");
  const href = await page
    .getByRole("link", { name: "Open original revision" })
    .getAttribute("href");
  expect(href).toContain("recover=previous");
  expect(href).not.toContain("SELECT");
  await page.getByRole("button", { name: "Reopen", exact: true }).click();
  await expect(editor).toContainText(sql);
  expect(statements).toHaveLength(1);
  await editor.fill(sql + " LIMIT 1");
  await page
    .getByRole("checkbox", { name: "Keep SQL in my private server history" })
    .uncheck();
  await run.click();
  await expect(page.getByRole("cell", { name: "42" })).toBeVisible();
  expect(statements[1]).toMatchObject({
    rev: lifecycle.head,
    sql: sql + " LIMIT 1",
    inputs: statements[0].inputs,
  });
  expect(statements[1].request_id).not.toBe(statements[0].request_id);
  await page.getByRole("button", { name: "Query 1", exact: true }).click();
  await expect(editor).toContainText("LIMIT 100");
});

test("profiles a pinned column only on request and resets when changing fields", async ({
  page,
}) => {
  const lifecycle = await mockSnapshots(page, previewSchema, true);
  const { tableFromArrays, tableToIPC } = await import("apache-arrow");
  const queries: string[] = [];
  await page.route(
    (url) => url.pathname.endsWith("/tables/query"),
    (route) => {
      const { sql, inputs, rev } = route.request().postDataJSON();
      expect(rev).toBe(lifecycle.head);
      expect(inputs[0].snapshot).toBe("9007199254740995");
      queries.push(sql);
      const dataset =
        queries.length === 1
          ? tableFromArrays({
              total_rows: [5],
              present_rows: [4],
              distinct_values: [2],
              low_value: ["A"],
              high_value: ["B"],
            })
          : tableFromArrays({ field_value: ["A", "B"], frequency: [3, 1] });
      return route.fulfill({
        headers: {
          "X-Crab-Commit": lifecycle.head,
          "X-Crab-Table-Inputs": JSON.stringify([
            {
              alias: "data",
              uuid: "events",
              schema: 1,
              snapshot: "9007199254740995",
              scan,
            },
          ]),
        },
        body: Buffer.from(tableToIPC(dataset)),
      });
    },
  );
  await page.setViewportSize({ width: 375, height: 812 });
  await page.goto(
    "/team/project/tables/main?namespace=analytics&table=events&panel=profile&snapshot=9007199254740995",
  );
  const column = page.getByLabel("Column to profile");
  await chooseSelectOption(column, "payload");
  expect(queries).toHaveLength(0);
  await page.getByRole("button", { name: "Profile column" }).click();
  await expect(page.getByText("80% populated")).toBeVisible();
  expect(queries[0]).toContain('count(DISTINCT "payload")');
  expect(queries[1]).toContain('GROUP BY "payload"');
  await expectNoAccessibilityViolations(page);
  await chooseSelectOption(column, "quota");
  await expect(page.getByText("80% populated")).toHaveCount(0);
  expect(queries).toHaveLength(2);
});

test("team dashboard requires review, checks bindings and runs selected Git queries", async ({
  page,
}) => {
  const lifecycle = await mockSnapshots(page, previewSchema, true);
  const { tableFromArrays, tableToIPC } = await import("apache-arrow");
  const panels = [
    { name: "Events", sql: "SELECT event_id FROM data LIMIT 1", view: "table" },
    { name: "Totals", sql: "SELECT count(*) AS n FROM data", view: "table" },
  ];
  const dashboard = "queries/Report.dashboard.json";
  const path = "queries/Events.sql";
  const different = "queries/Other.dashboard.json";
  const hex = (name: string) => Buffer.from(name).toString("hex");
  const runs: string[] = [];
  await page.route(
    (url) =>
      url.pathname.endsWith("/tree") &&
      url.searchParams.get("path_hex") === hex("queries"),
    (route) =>
      route.fulfill({
        json: {
          commit: lifecycle.head,
          items: [dashboard, path, different].map((path) => ({
            path,
            path_hex: hex(path),
            kind: "Blob",
          })),
        },
      }),
  );
  await page.route(
    (url) => url.pathname.endsWith("/file-preview"),
    (route) => {
      const id = new URL(route.request().url()).searchParams.get("path_hex");
      const text =
        id === hex(path)
          ? panels[0].sql
          : JSON.stringify({
              version: 1,
              inputs: [
                {
                  alias: "data",
                  table:
                    id === hex(different)
                      ? "analytics.other"
                      : "analytics.events",
                  snapshot: null,
                },
              ],
              panels,
            });
      return route.fulfill({
        json: {
          commit: lifecycle.head,
          classification: "OrdinaryGit",
          preview: { state: "inline", text },
        },
      });
    },
  );
  await page.route(
    (url) => url.pathname.endsWith("/tables/query"),
    (route) => {
      runs.push(route.request().postDataJSON().sql);
      return route.fulfill({
        headers: {
          "X-Crab-Commit": lifecycle.head,
          "X-Crab-Table-Inputs": JSON.stringify([
            { alias: "data", uuid: "events", schema: 1, snapshot: "712", scan },
          ]),
        },
        body: Buffer.from(tableToIPC(tableFromArrays({ n: [42] }))),
      });
    },
  );
  await page.goto(
    "/team/project/tables/main?namespace=analytics&table=events&panel=sql&shared=" +
      encodeURIComponent(dashboard),
  );
  const refresh = page.getByRole("button", { name: "Refresh dashboard" });
  await expect(refresh).toBeVisible();
  expect(runs).toHaveLength(0);
  await refresh.click();
  await expect(page.getByRole("cell", { name: "42" })).toHaveCount(2);
  expect(runs).toEqual(panels.map((p) => p.sql));
  await page.getByRole("button", { name: "Other", exact: true }).click();
  await expect(page.getByText(/different tables or snapshots/)).toBeVisible();
  await expect(refresh).toHaveCount(0);
  await page.getByRole("button", { name: "Events.sql" }).click();
  await page.getByRole("button", { name: "Open in new tab" }).click();
  await expect(page.getByRole("textbox", { name: "SQL query" })).toContainText(
    panels[0].sql,
  );
  expect(runs).toHaveLength(2);
});

test("Explain pins the current SQL, rejects stale plans and estimates cost without running", async ({
  page,
}) => {
  const lifecycle = await mockSnapshots(page, previewSchema, true);
  let attempts = 0;
  await page.route(
    (url) => url.pathname.endsWith("/tables/query"),
    (route) => {
      const req = route.request();
      expect(new URL(req.url()).search).toBe("?explain=true");
      expect(req.postDataJSON()).toMatchObject({
        sql: "SELECT count(*) FROM data",
        rev: lifecycle.head,
      });
      attempts++;
      return route.fulfill({
        json: {
          commit: attempts === 1 ? "stale" : lifecycle.head,
          steps: [
            [0, "AggregateExec"],
            [1, "StreamingTableExec"],
          ],
          inputs: [
            {
              alias: "data",
              snapshot: "712",
              columns: [],
              filters: 0,
              estimate: {
                rows: "9007199254740993",
                files: 30,
                bytes: "500000000000",
                manifests: 5,
                selected_manifests: 3,
              },
            },
          ],
        },
      });
    },
  );
  await page.setViewportSize({ width: 320, height: 812 });
  await page.goto(
    "/team/project/tables/main?namespace=analytics&table=events&panel=sql",
  );
  const editor = page.getByRole("textbox", { name: "SQL query" });
  await editor.fill("SELECT count(*) FROM data");
  await page.getByRole("button", { name: "Explain", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Query plan" });
  await expect(dialog.getByRole("alert")).toContainText("Plan inputs changed");
  await dialog.getByRole("button", { name: "Retry" }).click();
  await expect(dialog.getByText("AggregateExec")).toBeVisible();
  await expect(dialog.getByText("9,007,199,254,740,993")).toBeVisible();
  await dialog.getByRole("tab", { name: "Scan cost" }).click();
  const rate = dialog.getByLabel("USD per TB");
  await rate.fill("-1");
  await expect(dialog.getByText("Invalid rate")).toBeVisible();
  await rate.fill("5");
  await expect(dialog.getByText("$2.50")).toBeVisible();
  expect(await dialog.evaluate((el) => el.scrollWidth - el.clientWidth)).toBe(
    0,
  );
  await dialog.getByRole("button", { name: "Edit SQL" }).click();
  await expect(editor).toContainText("SELECT count(*) FROM data");
  expect(attempts).toBe(2);
});

test("background comparison survives navigation and reopens without resubmission", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  const lifecycle = await mockSnapshots(page, previewSchema, true);
  const run = "0195fae0-fa1d-778f-af4e-abcdfedcba98";
  const starts: string[] = [];
  let cancelled = false;
  let finished = false;
  await page.route("**/tables/compare*", (route) => {
    const request = route.request();
    if (request.method() === "POST") {
      const body = request.postDataJSON();
      expect(body.background).toBe(true);
      starts.push(body.request_id);
      return route.fulfill({ status: 202, json: { id: run } });
    }
    if (request.method() === "DELETE") {
      cancelled = true;
      return route.fulfill({ status: 204 });
    }
    const params = new URL(request.url()).searchParams;
    expect(params.get("run")).toBe(run);
    const id = starts[0];
    expect(params.get("id")).toBe(id);
    if (!finished)
      return route.fulfill({
        json: { id, stage: "reading", groups: 12, bytes: 1024 },
      });
    if (params.has("page"))
      return route.fulfill({
        json: { id, page: 0, rows: [[0, ["901"], [[2, null, "Saved row"]]]] },
      });
    return route.fulfill({
      json: {
        id,
        counts: { Added: 1, Removed: 0, Modified: 0, Unchanged: 42 },
        bytes: 1024,
      },
    });
  });
  await page.route("**/tables/queries*", (route) =>
    route.fulfill({
      json: [
        {
          id: run,
          request_id: starts[0],
          state: "completed",
          background: true,
          started_ms: Date.now(),
          comparison: JSON.stringify([
            { base: lifecycle.head, keys: [1] },
            {
              rev: lifecycle.head,
              inputs: [
                {
                  namespace: ["analytics"],
                  table: "events",
                  snapshot: "9007199254740995",
                },
                { namespace: ["analytics"], table: "events", snapshot: null },
              ],
            },
          ]),
        },
      ],
    }),
  );
  await page.goto(
    "/team/project/tables/main?namespace=analytics&table=events&panel=compare",
  );
  const area = page.getByRole("region", { name: "Compare versions" });
  const button = (name: string) =>
    area.getByRole("button", { name, exact: true }).first();
  await button("Rows").click();
  await area.getByRole("checkbox", { name: "Run in background" }).check();
  await button("Compare rows").click();
  await expect(area.getByText(/12 groups/)).toBeVisible();
  await page.reload();
  finished = true;
  await button("Rows").click();
  await button("Saved comparisons").click();
  await button("Open result").click();
  await expect(area.getByText("Saved row")).toBeVisible();
  await expect(area.getByText("Reopened saved comparison")).toBeVisible();
  expect(starts).toHaveLength(1);
  expect(cancelled).toBe(false);
  await expectNoAccessibilityViolations(page);
  await button("New comparison").click();
  await expect.poll(() => cancelled).toBe(true);
  await button("Saved comparisons").click();
  await button("Open result").click();
  await expect(area.getByText("Saved row")).toBeVisible();
  expect(starts).toHaveLength(1);
});

test("lost background SQL acknowledgement recovers the private receipt without posting twice", async ({
  page,
}) => {
  const { head } = await mockSnapshots(page, previewSchema, true);
  let posts = 0;
  let request = "";
  await page.route("**/tables/query?*", (route) => {
    posts++;
    request = route.request().postDataJSON().request_id;
    return route.abort("connectionclosed");
  });
  const reads: boolean[] = [];
  await page.route("**/tables/queries*", (route) => {
    reads.push(new URL(route.request().url()).searchParams.has("statements"));
    return route.fulfill({
      json: [
        {
          id: "0195fae0-fa1d-778f-af4e-abcdfedcba98",
          request_id: request,
          background: true,
          state: "running",
          commit: head,
          started_ms: Date.now(),
          finished_ms: null,
          inputs: null,
          result_bytes: 0,
        },
      ],
    });
  });
  await page.goto(
    "/team/project/tables/main?namespace=analytics&table=events&panel=sql",
  );
  await page.getByRole("button", { name: "Run in background" }).click();
  await expect(page.getByText("running", { exact: true })).toBeVisible();
  expect(reads).toEqual([false, true]);
  expect(posts).toBe(1);
});

test("unconfirmed background SQL stops after three history reads without resubmission", async ({
  page,
}) => {
  await mockSnapshots(page, previewSchema, true);
  let posts = 0;
  let reads = 0;
  await page.route("**/tables/query?*", (route) => {
    posts++;
    return route.fulfill({ status: 503 });
  });
  await page.route("**/tables/queries*", (route) => {
    reads++;
    if (reads === 1) return route.fulfill({ body: "[" });
    return route.fulfill({ json: [] });
  });
  await page.goto(
    "/team/project/tables/main?namespace=analytics&table=events&panel=sql",
  );
  await page.getByRole("button", { name: "Run in background" }).click();
  await expect(page.getByRole("alert")).toContainText(
    "Submission unconfirmed. Check Query history before retrying.",
  );
  expect(reads).toBe(3);
  expect(posts).toBe(1);
});

test("an interrupted comparison retries the exact snapshots and key and recovers lost replies", async ({
  page,
}) => {
  await page.setViewportSize({ width: 320, height: 812 });
  const { head } = await mockSnapshots(page, previewSchema, true);
  const original = "0195fae0-fa1d-778f-af4e-abcdfedcba98";
  const replacement = "0195fae0-fa1d-778f-af4e-abcdfedcba99";
  const snapshot = "9007199254740995";
  const input = { namespace: ["analytics"], table: "events" };
  const interrupted = {
    id: original,
    request_id: original,
    background: true,
    state: "interrupted",
    started_ms: Date.now(),
    comparison: JSON.stringify([
      { base: head, keys: [3, 1] },
      {
        rev: head,
        inputs: [
          { ...input, snapshot },
          { ...input, snapshot: null },
        ],
      },
    ]),
  };
  const starts: string[] = [];
  let polls = 0;
  await page.route("**/tables/queries*", (route) =>
    route.fulfill({
      json: starts.length
        ? [
            interrupted,
            {
              ...interrupted,
              id: replacement,
              request_id: starts[0],
              state: "running",
            },
          ]
        : [
            interrupted,
            { ...interrupted, id: "expired", state: "result_expired" },
          ],
    }),
  );
  await page.route("**/tables/compare*", (route) => {
    const req = route.request();
    if (req.method() === "POST") {
      const body = req.postDataJSON();
      starts.push(body.request_id);
      expect(body.request_id).not.toBe(original);
      expect(body).toMatchObject({
        ...input,
        from: { commit: head, snapshot },
        to: { commit: head },
        keys: [3, 1],
        background: true,
      });
      return route.fulfill({ status: 502 });
    }
    if (req.method() === "DELETE") return route.fulfill({ status: 204 });
    const params = new URL(req.url()).searchParams;
    expect(params.get("run")).toBe(replacement);
    expect(params.get("id")).toBe(starts[0]);
    if (++polls === 1) return route.fulfill({ status: 503 });
    return route.fulfill({
      json: {
        id: starts[0],
        counts: { Added: 0, Removed: 0, Modified: 0, Unchanged: 17 },
        bytes: 1024,
      },
    });
  });
  await page.goto(
    "/team/project/tables/main?namespace=analytics&table=events&panel=compare",
  );
  const area = page.getByRole("region", { name: "Compare versions" });
  const click = (name: string) =>
    area.getByRole("button", { name, exact: true }).click();
  await click("Rows");
  await click("Saved comparisons");
  await expect(area.getByText(/Retry starts a new scan/)).toBeVisible();
  await expect(area.getByText("Key · quota + event_id").first()).toBeVisible();
  await expect(area.getByText("result expired", { exact: true })).toBeVisible();
  await click("Reuse key");
  expect(starts).toHaveLength(0);
  expect(polls).toBe(0);
  await click("Saved comparisons");
  expect(
    await page.evaluate(
      () => document.documentElement.scrollWidth - innerWidth,
    ),
  ).toBe(0);
  expect(starts).toHaveLength(0);
  await click("Retry comparison");
  await expect(area.getByText("Reconnecting…")).toBeVisible();
  await expect(area.getByText("17 unchanged")).toBeVisible();
  expect(starts).toHaveLength(1);
  expect(polls).toBe(2);
});

test("explorer keeps saved searches and immutable pins across desktop and phone navigation", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1430, height: 880 });
  const lifecycle = await mockSnapshots(page, previewSchema, true);
  const lookups: string[] = [];
  await page.route(
    (url) => url.pathname.endsWith("/tables") && !url.searchParams.has("table"),
    (route) => {
      const p = new URL(route.request().url()).searchParams;
      expect(p.get("rev")).toBe(lifecycle.head);
      lookups.push(p.get("find") ?? p.get("namespace") ?? "");
      return route.fulfill({
        json: {
          commit: lifecycle.head,
          connection: { reference: lifecycle.head },
          namespaces: [],
          tables: p.has("find") ? ["analytics.events"] : ["events"],
          next_cursor: null,
          table: null,
        },
      });
    },
  );
  const path = "/team/project/tables/main?namespace=analytics&table=events";
  await page.goto(path);
  const sidebar = page.getByRole("complementary", { name: "Table explorer" });
  await sidebar
    .getByRole("button", { name: "Pin this table revision" })
    .click();
  await sidebar.getByRole("button", { name: "Browse namespace" }).click();
  await expect(
    sidebar.getByRole("link", { name: "Open analytics.events" }),
  ).toHaveAttribute("href", path.replace("main", lifecycle.head));
  await sidebar.getByRole("searchbox").fill("events");
  await sidebar.getByRole("button", { name: "Save search" }).click();
  await page.reload();
  await expect(sidebar.getByRole("searchbox")).toHaveValue("events");
  expect(lookups).toEqual(["analytics"]);
  await sidebar.getByRole("button", { name: "Clear table search" }).click();
  await sidebar
    .getByRole("region", { name: "Saved searches" })
    .getByRole("button", { name: "events", exact: true })
    .click();
  await expect(sidebar.getByText("Search complete")).toBeVisible();
  expect(lookups).toEqual(["analytics", "events"]);
  await page.setViewportSize({ width: 320, height: 640 });
  await page.getByRole("button", { name: "Find tables" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("button", { name: "Clear table search" }).click();
  await expect(
    dialog.getByRole("button", { name: "Search", exact: true }),
  ).toBeDisabled();
  await dialog.getByRole("searchbox").press("Enter");
  expect(lookups).toEqual(["analytics", "events"]);
  await expect(
    dialog.getByRole("region", { name: "Pinned tables" }).getByRole("link"),
  ).toHaveAttribute("href", path.replace("main", lifecycle.head));
  await expectNoAccessibilityViolations(page);
  expect(await dialog.evaluate((el) => el.scrollWidth - el.clientWidth)).toBe(
    0,
  );
  await page.keyboard.press("Escape");
  await expect(page.getByRole("button", { name: "Find tables" })).toBeFocused();
});

test("advanced grid stacks filters, sorts ties and saves a layout without replaying SQL", async ({
  page,
}) => {
  const { tableFromArrays, tableToIPC } = await import("apache-arrow");
  const lifecycle = await mockSnapshots(page, previewSchema, true);
  let requests = 0;
  await page.route(
    (url) => url.pathname.endsWith("/tables/query"),
    (route) => {
      requests++;
      return route.fulfill({
        contentType: "application/vnd.apache.arrow.stream",
        headers: {
          "X-Crab-Commit": lifecycle.head,
          "X-Crab-Table-Inputs": JSON.stringify([
            { alias: "data", uuid: "events", schema: 0, snapshot: "712", scan },
          ]),
        },
        body: Buffer.from(
          tableToIPC(
            tableFromArrays({
              event_id: BigInt64Array.from([
                9007199254740993n,
                9007199254740992n,
                7n,
                88n,
              ]),
              region: ["US", "US", "US", "EU"],
            }),
          ),
        ),
      });
    },
  );
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto(
    "/team/project/tables/main?namespace=analytics&table=events&panel=preview",
  );
  const preview = page.getByRole("region", { name: "Server preview" });
  const run = preview.getByRole("button", { name: "Preview on server" });
  await run.click();
  const column = preview.getByRole("combobox", { name: "Filter column" });
  await chooseSelectOption(column, { label: "region" });
  await preview.getByLabel("Search rows").fill("US");
  await preview.getByRole("button", { name: "Keep filter" }).click();
  await chooseSelectOption(column, { label: "event_id" });
  await chooseSelectOption(
    preview.getByRole("combobox", { name: "Match values" }),
    { label: "Greater than" },
  );
  await preview.getByLabel("Search rows").fill("9007199254740992");
  await expect(
    preview.getByText("1 of 4 loaded", { exact: false }),
  ).toBeVisible();
  await expect(
    preview.getByRole("cell", { name: "9007199254740993" }),
  ).toBeVisible();
  await preview.getByLabel("Search rows").fill("10");
  await preview.getByRole("button", { name: "region", exact: true }).click();
  await preview.getByRole("button", { name: "Sort rows" }).click();
  await chooseSelectOption(
    page.getByRole("combobox", { name: "Add sort column" }),
    { label: "event_id" },
  );
  await expect(
    page.getByRole("button", { name: "event_id ascending" }),
  ).toBeVisible();
  await page.getByRole("button", { name: "Move event_id up" }).click();
  await expect(
    page.getByRole("combobox", { name: "Sort column 1" }),
  ).toHaveText("event_id");
  await page.getByRole("button", { name: "Move region up" }).click();
  await expect(
    page.getByRole("combobox", { name: "Sort column 1" }),
  ).toHaveText("region");
  await page.keyboard.press("Escape");
  await expect(preview.locator("tbody tr").first()).toContainText(
    "9007199254740992",
  );
  await preview.getByRole("button", { name: "Grid settings" }).click();
  await page.getByRole("checkbox", { name: "Compact rows" }).check();
  await page.getByRole("button", { name: "Save layout" }).click();
  await page.keyboard.press("Escape");
  await expectNoAccessibilityViolations(page);
  await page.reload();
  await expect(run).toBeVisible();
  expect(requests).toBe(1);
  await run.click();
  await expect(preview.getByRole("table")).toHaveClass(/compact-grid/);
  await expect(preview.locator("tbody tr")).toHaveCount(4);
});

test("SQL tabs restore only on request and a selection runs independently of its draft", async ({
  page,
}) => {
  const { tableFromArrays, tableToIPC } = await import("apache-arrow");
  const lifecycle = await mockSnapshots(page, previewSchema, true);
  const queries: string[] = [];
  await page.route(
    (url) => url.pathname.endsWith("/tables/query"),
    (route) => {
      queries.push(route.request().postDataJSON().sql);
      return route.fulfill({
        contentType: "application/vnd.apache.arrow.stream",
        headers: {
          "X-Crab-Commit": lifecycle.head,
          "X-Crab-Table-Inputs": JSON.stringify([
            { alias: "data", uuid: "events", schema: 0, snapshot: "712", scan },
          ]),
        },
        body: Buffer.from(tableToIPC(tableFromArrays({ n: [42] }))),
      });
    },
  );
  await page.goto(
    "/team/project/tables/main?namespace=analytics&table=events&panel=sql",
  );
  const bench = page.getByRole("region", { name: "SQL workbench" });
  const editor = bench.getByRole("textbox", { name: "SQL query" });
  const remember = bench.getByRole("checkbox", { name: /Keep SQL tabs/ });
  await expect(remember).not.toBeChecked();
  await editor.fill("SELECT 42 AS n");
  await remember.check();
  await bench.getByRole("button", { name: "Duplicate query" }).click();
  await bench.getByLabel("Query name").fill("Shipping");
  await editor.fill("SELECT 42 AS n; SELECT 43 AS n");
  await page.reload();
  await expect(bench.getByLabel("Query name")).toHaveValue("Shipping");
  await expect(editor).toHaveText("SELECT 42 AS n; SELECT 43 AS n");
  expect(queries).toEqual([]);
  await bench.getByRole("button", { name: "Expand SQL editor" }).click();
  await editor.press("Home");
  for (let i = 0; i < 14; i++) await editor.press("Shift+ArrowRight");
  await bench.getByRole("button", { name: "Run selection" }).click();
  await expect(bench.getByRole("cell", { name: "42" })).toBeVisible();
  expect(queries).toEqual(["SELECT 42 AS n"]);
  await bench.getByRole("button", { name: "Open executed SQL" }).click();
  await expect(editor).toHaveText("SELECT 42 AS n");
  await bench.getByRole("button", { name: "Shipping", exact: true }).click();
  await expect(editor).toContainText("SELECT 43");
  await remember.uncheck();
  await page.reload();
  await expect(editor).toContainText("LIMIT 100");
  expect(queries).toHaveLength(1);
});

test("changing accounts hides private table pins, search terms and SQL drafts", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1366, height: 900 });
  await mockSnapshots(page, previewSchema, true);
  let subject = "alice";
  await page.route("**/api/session", (route) =>
    route.fulfill({
      json: {
        authenticated: true,
        mode: "oidc",
        sign_in_id: subject,
        user: { issuer: "fixture", subject, name: subject },
      },
    }),
  );
  await page.goto(
    "/team/project/tables/main?namespace=analytics&table=events&panel=sql",
  );
  const sidebar = page.getByRole("complementary", { name: "Table explorer" });
  const input = sidebar.getByRole("searchbox");
  const sql = page.getByRole("textbox", { name: "SQL query" });
  const pin = sidebar.getByRole("button", { name: "Pin this table revision" });
  await pin.click();
  await input.fill("private");
  await sidebar.getByRole("button", { name: "Save search" }).click();
  await sql.fill("SELECT 'personal draft'");
  await page.getByRole("checkbox", { name: /Keep SQL tabs/ }).check();
  subject = "bob";
  await page.reload();
  await expect(input).toHaveValue("");
  await expect(pin).toHaveAttribute("aria-pressed", "false");
  await expect(
    sidebar.getByRole("region", { name: "Saved searches" }),
  ).toHaveCount(0);
  await expect(sql).toContainText("LIMIT 100");
  subject = "alice";
  await page.reload();
  await expect(input).toHaveValue("private");
  await expect(sql).toHaveText("SELECT 'personal draft'");
  await sidebar.getByRole("button", { name: "Clear table search" }).click();
  await expect(pin).toHaveAttribute("aria-pressed", "true");
});

test("table operations keeps live recovery, measured storage and run history together", async ({
  page,
}) => {
  await mockTableAdmin(page);
  const now = Date.now();
  await page.clock.install({ time: now });
  let reads = 0;
  let offline = false;
  let denied = false;
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/tables/operations",
    (route) => {
      reads++;
      if (offline)
        return route.fulfill({ status: 500, json: { message: "Unavailable" } });
      if (denied)
        return route.fulfill({
          status: 403,
          json: { message: "Administrator access required" },
        });
      return route.fulfill({
        json: {
          observed_ms: now,
          append_turns: 2,
          running_queries: 3,
          queued_queries: 2,
          awaiting_recovery: 1,
          pending_compactions: 4,
          reserved_bytes: 384 << 20,
          result_limit: 1 << 30,
          monitors: 12,
          failing: 2,
          unchecked: 1,
          retired_requests: 417,
          maintenance: {
            compact: true,
            reference: "refs/heads/main",
            retention: null,
            recovering: true,
            due_ms: now + 45_000,
            running_since_ms: now - 20_000,
            last_cleanup_ms: now - 40_000,
            cleanup_due_ms: now + 90_000,
            history: [
              {
                id: "run-2",
                reference: "refs/heads/main",
                started_ms: now - 360_000,
                finished_ms: now - 300_000,
                error: null,
                compacted_files: 32,
                expired_snapshots: 2,
                rewrite: {
                  snapshot: "9182828051645920096",
                  input_bytes: 112 << 20,
                  output_bytes: 96 << 20,
                  outputs: 2,
                },
              },
              {
                id: "run-1",
                reference: "refs/heads/analytics",
                started_ms: now - 960_000,
                finished_ms: now - 910_000,
                error: "Branch changed during maintenance",
                compacted_files: null,
                expired_snapshots: null,
                rewrite: null,
              },
            ],
          },
        },
      });
    },
  );
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/tables/monitors",
    (route) => route.fulfill({ json: [] }),
  );
  await page.goto("/team/project/tables/main");
  const trigger = page.getByRole("button", { name: "Table operations" });
  await expect(trigger).toBeVisible();
  expect(reads).toBe(0);
  await trigger.click();
  const dialog = page.getByRole("dialog", { name: "Table operations" });
  await expect(dialog).toContainText("1 query waiting to resume");
  await expect(dialog).toContainText("9 passed");
  await expect(dialog).toContainText("2 failing");
  await expectNoAccessibilityViolations(page);
  offline = true;
  await page.clock.fastForward(15_001);
  await expect(dialog).toContainText("Showing the last successful update");
  await expect(dialog).toContainText("2 failing");
  offline = false;
  await page.clock.fastForward(15_001);
  await expect(dialog).not.toContainText("Refresh failed");
  await page.setViewportSize({ width: 390, height: 844 });
  for (const tab of ["Activity", "Storage", "Runs"]) {
    await dialog.getByRole("tab", { name: tab, exact: true }).click();
    await expect(dialog.getByRole("tabpanel")).toBeVisible();
    expect(
      await dialog.evaluate((node) => node.scrollWidth <= node.clientWidth + 1),
    ).toBeTruthy();
    if (tab === "Storage") {
      await expect(dialog).toContainText("384 MB of 1 GB reserved");
      await expect(dialog).toContainText("16 MB");
      await expect(dialog).toContainText("417");
    }
  }
  await expect(dialog).toContainText("Snapshot 9182828051645920096");
  await dialog.getByRole("button", { name: "Failed (1)" }).click();
  await expect(dialog).not.toContainText("Snapshot 9182828051645920096");
  await expect(dialog).toContainText("Branch changed during maintenance");
  await dialog.getByRole("tab", { name: "Activity" }).click();
  await dialog.getByRole("button", { name: "View checks" }).click();
  await expect(
    page.getByRole("dialog", { name: "Quality dashboard" }),
  ).toBeVisible();
  await page.keyboard.press("Escape");
  await trigger.click();
  await expect(dialog).toContainText("2 failing");
  denied = true;
  await dialog.getByRole("button", { name: "Refresh", exact: true }).click();
  await expect(dialog).toContainText("Unable to load this view");
  await expect(dialog).not.toContainText("2 failing");
});
