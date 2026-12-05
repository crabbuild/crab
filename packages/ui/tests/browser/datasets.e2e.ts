import { expect, test } from "@playwright/test";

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
