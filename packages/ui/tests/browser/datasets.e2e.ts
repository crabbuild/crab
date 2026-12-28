import { expect, test } from "@playwright/test";
import { expectNoAccessibilityViolations } from "./accessibility";

const commit = "a".repeat(40);
const repositoryId = "00000000-0000-4000-8000-000000000099";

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
