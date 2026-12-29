import { expect, test } from "@playwright/test";
import { expectNoAccessibilityViolations } from "./accessibility";

const commit = "a".repeat(40);
const repositoryId = "00000000-0000-4000-8000-000000000099";

test("dataset catalog looks beyond cold windows, stops at three and preserves the next cursor", async ({
  page,
}) => {
  await page.route("**/api/session", (route) =>
    route.fulfill({ json: { authenticated: false, mode: "oidc" } }),
  );
  let reads = 0;
  await page.route(
    (url) => url.pathname === "/api/datasets",
    (route) => {
      const params = new URL(route.request().url()).searchParams;
      expect(params.getAll("tag")).toEqual(["language:fr", "license:mit"]);
      const after = params.get("after");
      if (after) expect(after).toBe("lab/3");
      const hit = ++reads === 5;
      return route.fulfill({
        json: {
          matches: hit ? 1 : 0,
          partial: true,
          unavailable: 0,
          items: hit
            ? [
                {
                  id: repositoryId,
                  owner: "lab",
                  name: "movies",
                  commit,
                  configurations: 1,
                  splits: 1,
                },
              ]
            : [],
          next: hit ? null : "lab/" + reads,
        },
      });
    },
  );
  await page.goto("/-/datasets?tag=language%3Afr&tag=license%3Amit");
  const next = page.getByRole("link", { name: "Next page" });
  await expect(next).toHaveAttribute("href", /after=lab%2F3$/);
  expect(reads).toBe(3);
  await next.click();
  await expect(page.getByRole("link", { name: "lab/movies" })).toBeVisible();
  expect(reads).toBe(5);
  await expect(page).toHaveURL(/after=lab%2F3$/);
});

test("signed-out readers search the dataset catalog and follow a pinned result", async ({
  page,
}) => {
  await page.route("**/api/session", (route) =>
    route.fulfill({ json: { authenticated: false, mode: "oidc" } }),
  );
  await page.route(
    (url) => url.pathname === "/api/datasets",
    (route) => {
      const { searchParams } = new URL(route.request().url());
      const query = searchParams.get("q");
      const after = searchParams.get("after");
      return route.fulfill({
        json: {
          items:
            query && !after
              ? []
              : [
                  {
                    id: repositoryId,
                    owner: "lab",
                    name: "movie-reviews",
                    description: "Labeled reviews",
                    commit,
                    configurations: 1,
                    splits: 3,
                  },
                ],
          matches: query && !after ? 0 : 1,
          partial: !!query,
          next: query && !after ? "lab/archive" : null,
          unavailable: 0,
        },
      });
    },
  );
  await page.goto("/-/datasets");
  const catalog = page.getByRole("region", { name: "Dataset catalog" });
  const result = catalog.getByRole("link", { name: "lab/movie-reviews" });
  await expect(result).toHaveAttribute(
    "href",
    `/lab/movie-reviews/datasets/${commit}?repository_id=${repositoryId}`,
  );
  await catalog
    .getByRole("searchbox", { name: "Search datasets" })
    .fill("movie");
  await catalog.getByRole("button", { name: "Search", exact: true }).click();
  await expect(catalog.getByText("No datasets on this page.")).toBeVisible();
  await expect(catalog.getByText("0 matches in checked results")).toBeVisible();
  await catalog.getByRole("link", { name: "Next page" }).click();
  await expect(result).toBeVisible();
  await expect(page).toHaveURL(/q=movie&after=lab%2Farchive$/);
});

test("catalog filters persist across empty windows and reset from mobile", async ({
  page,
}) => {
  await page.setViewportSize({ width: 375, height: 812 });
  await page.route("**/api/session", (route) =>
    route.fulfill({ json: { authenticated: false, mode: "oidc" } }),
  );
  await page.route(
    (url) => url.pathname === "/api/datasets",
    (route) => {
      const params = new URL(route.request().url()).searchParams;
      const filtered = params.get("tag") === "language:fr";
      const empty = filtered && !params.has("after");
      return route.fulfill({
        json: {
          items: empty
            ? []
            : [
                {
                  id: repositoryId,
                  owner: "lab",
                  name: "reviews",
                  description: "French reviews",
                  commit,
                  configurations: 1,
                  splits: 2,
                  tags: ["language:fr", "license:mit"],
                },
              ],
          facets: ["language:fr", "license:mit"],
          matches: empty ? 0 : 1,
          partial: filtered,
          next: empty ? "lab/archive" : null,
          unavailable: 0,
        },
      });
    },
  );
  await page.goto("/-/datasets?q=reviews");
  const catalog = page.getByRole("region", { name: "Dataset catalog" });
  await catalog
    .getByRole("link", { name: "Find datasets · Language · fr" })
    .click();
  await expect(catalog.getByText("No datasets on this page.")).toBeVisible();
  await expect(catalog.getByText("0 matches in checked results")).toBeVisible();
  await catalog.getByRole("link", { name: "Next page" }).click();
  await expect(page).toHaveURL(
    /q=reviews&tag=language%3Afr&after=lab%2Farchive/,
  );
  await page.reload();
  const filter = catalog.getByRole("combobox", { name: "Filter datasets" });
  await expect(filter).toHaveText("Language · fr");
  await expect(
    catalog.getByRole("link", { name: "lab/reviews" }),
  ).toHaveAttribute(
    "href",
    "/lab/reviews/datasets/" + commit + "?repository_id=" + repositoryId,
  );
  expect(await catalog.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(
    true,
  );
  await expectNoAccessibilityViolations(page);
  await filter.click();
  await page.getByRole("option", { name: "All metadata" }).click();
  await expect(page).toHaveURL(/\/-\/datasets\?q=reviews$/);
  await expect(filter).toHaveText("All metadata");
  await catalog.getByRole("link", { name: "Clear filters" }).click();
  await expect(page).toHaveURL(/\/-\/datasets$/);
  await expect(catalog.getByRole("searchbox")).toHaveValue("");
});

test("dataset catalog applies multiple facets once and restores a saved list on mobile", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.route("**/api/session", (route) =>
    route.fulfill({ json: { authenticated: false, mode: "oidc" } }),
  );
  const requests: string[][] = [];
  await page.route(
    (url) => url.pathname === "/api/datasets",
    (route) => {
      const params = new URL(route.request().url()).searchParams;
      expect(params.has("view")).toBe(false);
      requests.push(params.getAll("tag"));
      return route.fulfill({
        json: {
          items: [
            {
              id: repositoryId,
              owner: "lab",
              name: "reviews",
              description: "French reviews",
              commit,
              configurations: 1,
              splits: 2,
              tags: ["language:fr", "license:mit"],
            },
          ],
          facets: ["language:en", "language:fr", "license:mit"],
          partial: false,
          matches: 1,
          counts: { "language:en": 0, "language:fr": 1, "license:mit": 1 },
          next: null,
          unavailable: 0,
        },
      });
    },
  );
  await page.goto("/-/datasets?q=reviews");
  const catalog = page.getByRole("region", { name: "Dataset catalog" });
  await catalog.getByRole("button", { name: "Filters", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Filter datasets" });
  await expect(dialog).toContainText("across the catalog");
  await dialog.getByRole("checkbox", { name: "fr" }).check();
  await dialog.getByRole("checkbox", { name: "mit" }).check();
  await expect(
    dialog.getByText("fr", { exact: true }).locator(".."),
  ).toContainText("1");
  await expectNoAccessibilityViolations(page);
  expect(requests).toHaveLength(1);
  await dialog.getByRole("button", { name: "Apply filters" }).click();
  await expect(
    catalog.getByRole("link", { name: "Remove Language · fr" }),
  ).toBeVisible();
  await expect
    .poll(() => requests)
    .toEqual([[], ["language:fr", "license:mit"]]);
  await catalog.getByRole("combobox", { name: "Sort datasets" }).click();
  await page.getByRole("option", { name: "Relevance" }).click();
  await catalog.getByLabel("List view").click();
  await expect(page).toHaveURL(/sort=relevance&view=list/);
  await catalog
    .getByRole("button", { name: "Save search", exact: true })
    .click();
  const saved = page.url();
  await catalog.getByRole("link", { name: "Remove Language · fr" }).click();
  await expect(page).toHaveURL(/q=reviews&tag=license%3Amit&sort=relevance/);
  await catalog.getByRole("link", { name: "Clear filters" }).click();
  await page.reload();
  await catalog
    .getByRole("combobox", { name: "Saved dataset searches" })
    .click();
  await page
    .getByRole("option", { name: /reviews.*Language.*License/ })
    .click();
  await expect(page).toHaveURL(saved);
  await expect(catalog.getByLabel("List view")).toHaveAttribute(
    "data-state",
    "on",
  );
  await expect(
    catalog.getByRole("link", { name: "lab/reviews" }),
  ).toBeVisible();
  expect(await catalog.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(
    true,
  );
  await catalog.getByRole("button", { name: "Unsave search" }).click();
  await expect(
    catalog.getByRole("combobox", { name: "Saved dataset searches" }),
  ).toHaveCount(0);
  await expectNoAccessibilityViolations(page);
});
