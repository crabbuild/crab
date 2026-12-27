import { expect, test, type Page } from "@playwright/test";
import type { MergeQueueItem } from "../../../src/lib/contracts";
import { chooseSelectOption } from "../select";
import { mockPullRequest } from "./fixture";

const path = "/api/repos/team/project/pulls";
const queue = "/team/project/pulls/queue";
function entry(pull: number, state: MergeQueueItem["state"]): MergeQueueItem {
  return {
    pull,
    title: "Search improvements " + pull,
    request_id: "entry-" + pull,
    head_oid: String(pull).repeat(40),
    state,
    can_remove: false,
    can_prioritize: false,
  };
}
async function setup(page: Page, items: MergeQueueItem[]) {
  await mockPullRequest(page);
  const reads: URL[] = [];
  await page.route(
    (url) => url.pathname === path + "/queue",
    (route) => {
      reads.push(new URL(route.request().url()));
      return route.fulfill({ json: { items, next: null } });
    },
  );
  const panel = page.getByRole("region", { name: "Merge queue", exact: true });
  const order = panel.getByRole("list", { name: "Queued pull requests" });
  return { reads, panel, order };
}
test("queue watches one expanded candidate and drops stale results as the order changes", async ({
  page,
}) => {
  const items = [
    entry(1, "candidate_scheduled"),
    entry(2, "candidate_scheduled"),
    entry(3, "waiting"),
  ];
  const { panel, order, reads } = await setup(page, items);
  const candidates: string[] = [];
  let current = true;
  await page.route(
    (url) => url.pathname.endsWith("/merge-candidate"),
    (route) => {
      const url = new URL(route.request().url());
      candidates.push(url.pathname);
      return route.fulfill({
        json: {
          candidate: {
            current,
            head_oid: "2".repeat(40),
            base_oid: "b".repeat(40),
            commit: "c".repeat(40),
            grouped: true,
            required_checks: [{ context: "browser tests", state: "failure" }],
          },
        },
      });
    },
  );
  await page.clock.install();
  await page.goto(queue + "?focus=2");
  await expect(order.getByRole("link")).toHaveText([
    "#1 Search improvements 1",
    "#2 Search improvements 2",
    "#3 Search improvements 3",
  ]);
  await expect(order.locator('[aria-current="true"]')).toContainText(
    "After #1",
  );
  await expect(panel.getByRole("list", { name: "Queue stages" })).toContainText(
    "2Candidate checks",
  );
  await expect(
    order.getByRole("button", { name: /Queue actions/ }),
  ).toHaveCount(0);
  expect(candidates).toEqual([]);
  await panel.getByRole("button", { name: "Inspect checks for #2" }).click();
  await expect(panel).toContainText("Required checks failed");
  await expect(panel).toContainText("Includes earlier queue entries");
  await expect(
    panel.getByRole("link", { name: "Candidate checks" }),
  ).toHaveAttribute("href", "/team/project/pull/2/checks?candidate=1");
  current = false;
  await page.clock.fastForward(15000);
  await expect(panel).toContainText("No current candidate");
  await expect(panel).not.toContainText("Required checks failed");
  expect(candidates).toEqual([
    path + "/2/merge-candidate",
    path + "/2/merge-candidate",
  ]);
  expect(reads).toHaveLength(2);
  items.shift();
  items[0].state = "preparing";
  await page.clock.fastForward(15000);
  await expect(order.locator('[aria-current="true"]')).toContainText(
    "First in line",
  );
  await expect(panel).not.toContainText("No current candidate");
  await expect(
    panel.getByRole("button", { name: /Inspect checks/ }),
  ).toHaveCount(0);
});
test("later pages keep the branch cursor, omit global positions and reset on branch change", async ({
  page,
}) => {
  await mockPullRequest(page);
  const requests: URLSearchParams[] = [];
  await page.route(
    (url) => url.pathname === path + "/queue",
    (route) => {
      const query = new URL(route.request().url()).searchParams;
      requests.push(query);
      const continued = query.has("before");
      return route.fulfill({
        json: {
          items: [
            entry(continued ? 3 : 1, continued ? "waiting" : "publishing"),
          ],
          next: continued ? null : "older",
        },
      });
    },
  );
  await page.goto(queue);
  await expect(page.getByText("First in line")).toBeVisible();
  await page.getByRole("link", { name: "Next page" }).click();
  await expect(
    page.getByText("Continued from the previous page"),
  ).toBeVisible();
  await expect(page.getByText("First in line")).toHaveCount(0);
  await chooseSelectOption(
    page.getByRole("combobox", { name: "Target branch" }),
    "refs/heads/feature/docs",
  );
  await expect(page.getByText("First in line")).toBeVisible();
  expect(requests.map((query) => Object.fromEntries(query))).toEqual([
    { branch: "refs/heads/main" },
    { branch: "refs/heads/main", before: "older" },
    { branch: "refs/heads/feature/docs" },
  ]);
});
test("a replacement entry cannot be removed by an old confirmation", async ({
  page,
}) => {
  const items = [{ ...entry(1, "candidate_scheduled"), can_remove: true }];
  const { panel } = await setup(page, items);
  await page.clock.install();
  await page.goto(queue);
  await panel.getByRole("button", { name: "Queue actions for #1" }).click();
  await page.getByRole("menuitem", { name: "Remove from queue" }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("#1 Search improvements");
  items[0].request_id = "replacement";
  await page.clock.fastForward(15000);
  await expect(dialog).toContainText("The queue changed");
  await expect(
    dialog.getByRole("button", { name: "Remove from queue" }),
  ).toBeDisabled();
});
test("moving an entry retries the exact request and refreshes merge order", async ({
  page,
}) => {
  const items = [
    entry(1, "preparing"),
    { ...entry(2, "waiting"), can_prioritize: true },
  ];
  const { panel, order } = await setup(page, items);
  await page.clock.install();
  const writes: unknown[] = [];
  await page.route(
    (url) => url.pathname === path + "/2/merge-queue/priority",
    (route) => {
      const request = route.request();
      expect(request.method()).toBe("PUT");
      const body = request.postDataJSON();
      writes.push(body);
      if (writes.length === 1) {
        items.reverse();
        items[0].can_prioritize = false;
        return route.abort("failed");
      }
      return route.fulfill({ json: { request_id: body.request_id } });
    },
  );
  await page.goto(queue);
  await panel.getByRole("button", { name: "Queue actions for #2" }).click();
  await page.getByRole("menuitem", { name: "Move to front" }).click();
  const dialog = page.getByRole("dialog");
  const confirm = dialog.getByRole("button", { name: "Confirm move to front" });
  await confirm.click();
  await expect(dialog.getByRole("alert")).toBeVisible();
  await page.clock.fastForward(15000);
  await expect(
    page.locator('[aria-label="Queued pull requests"] a').first(),
  ).toContainText("#2");
  await dialog.getByRole("button", { name: "Retry move to front" }).click();
  await expect(
    page.getByText("Saved priority for pull request #2."),
  ).toBeVisible();
  await expect(order.getByRole("link").first()).toContainText("#2");
  expect(writes).toEqual([
    { queue_id: "entry-2", request_id: expect.any(String) },
    writes[0],
  ]);
});

test("a rejected priority write must still pass current queue eligibility", async ({
  page,
}) => {
  const items = [
    entry(1, "preparing"),
    { ...entry(2, "waiting"), can_prioritize: true },
  ];
  const { panel } = await setup(page, items);
  await page.clock.install();
  await page.route("**/2/merge-queue/priority*", (route) =>
    route.fulfill({
      status: 409,
      headers: { "X-Crab-Write-Outcome": "rejected" },
      json: { error: { message: "Rejected move" } },
    }),
  );
  await page.goto(queue);
  await panel.getByRole("button", { name: "Queue actions for #2" }).click();
  await page.getByRole("menuitem", { name: "Move to front" }).click();
  const confirm = page.getByRole("button", { name: "Confirm move to front" });
  await confirm.click();
  await expect(page.getByText("Rejected move")).toBeVisible();
  items[1].can_prioritize = false;
  await page.clock.fastForward(15000);
  await expect(confirm).toBeDisabled();
});

test("both PR links open the actual target queue and highlight the source PR", async ({
  page,
}) => {
  const fixture = await mockPullRequest(page);
  const pull = fixture.pull();
  await page.route(
    (url) => url.pathname === path + "/1",
    (route) =>
      route.fulfill({
        json: {
          ...pull,
          base_ref: "refs/heads/release/next",
          merge_queued: true,
        },
      }),
  );
  await page.route(
    (url) => url.pathname === path + "/1/auto-merge",
    (route) =>
      route.fulfill({
        json: {
          can_disable: false,
          can_enable: false,
          request: {
            request_id: "entry-1",
            method: "squash",
            head_oid: pull.head_oid,
            scheduled_by: "Alice",
            queue: true,
            first: false,
            testing: true,
            stopped: null,
          },
        },
      }),
  );
  await page.route(
    (url) => url.pathname === path + "/queue",
    (route) =>
      route.fulfill({
        json: {
          items: [entry(2, "publishing"), entry(1, "candidate_scheduled")],
          next: null,
        },
      }),
  );
  await page.goto("/team/project/pull/1");
  const progress = page.getByRole("list", { name: "Merge queue progress" });
  await expect(progress).toContainText("Merge into release/next");
  const href = queue + "?branch=refs%2Fheads%2Frelease%2Fnext&focus=1";
  const view = page.getByRole("link", { name: "View queue", exact: true });
  await expect(view).toHaveAttribute("href", href);
  await expect(
    page.getByRole("link", { name: "View merge queue" }),
  ).toHaveAttribute("href", href);
  await view.click();
  await expect(
    page
      .getByRole("list", { name: "Queued pull requests" })
      .locator('[aria-current="true"]'),
  ).toContainText("#1 Search improvements 1");
});

test("paused and empty queues do not poll", async ({ page }) => {
  const items = [entry(1, "waiting")];
  const { panel, reads } = await setup(page, items);
  await page.clock.install();
  await page.goto(queue);
  await panel.getByRole("button", { name: "Pause updates" }).click();
  await expect(panel).toContainText("Updates paused");
  const paused = reads.length;
  await page.clock.fastForward(60000);
  expect(reads).toHaveLength(paused);
  items.pop();
  await panel.getByRole("button", { name: "Resume updates" }).click();
  await expect(panel).toContainText("No pull requests are queued");
  const empty = reads.length;
  await page.clock.fastForward(60000);
  expect(reads).toHaveLength(empty);
});

test("a failed queue candidate is distinct from the successful head checks after removal", async ({
  page,
}) => {
  const fixture = await mockPullRequest(page);
  const pull = fixture.pull();
  await page.route(
    (url) => url.pathname === path + "/1",
    (route) =>
      route.fulfill({
        json: {
          ...pull,
          merge_queue_required: true,
          merge_requirements: {
            ...pull.merge_requirements,
            satisfied: true,
            required_approvals: 0,
            checks: [{ context: "build", state: "success" }],
          },
        },
      }),
  );
  await page.route(
    (url) => url.pathname === path + "/1/auto-merge",
    (route) =>
      route.fulfill({
        json: {
          can_disable: false,
          can_enable: false,
          can_enqueue: true,
          request: {
            request_id: "entry-1",
            method: "merge_commit",
            head_oid: pull.head_oid,
            scheduled_by: "Alice",
            queue: true,
            stopped: "checks_failed",
          },
        },
      }),
  );
  await page.goto("/team/project/pull/1");
  const panel = page.getByRole("region", { name: "Merge status", exact: true });
  await expect(panel).toContainText("Required checks passed on the PR head");
  await expect(panel).toContainText(
    "Removed from the merge queue because a required candidate check failed",
  );
  await expect(
    panel.getByRole("button", { name: "Add to merge queue" }),
  ).toBeEnabled();
});
