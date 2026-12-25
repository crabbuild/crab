// Run only against a newly initialized demo project.
import { chromium, expect } from "@playwright/test";

const browser = await chromium.launch();
try {
  const page = await browser.newPage({
    baseURL: `http://127.0.0.1:${process.env.CRAB_SERVER_PORT ?? 8788}`,
  });
  const repo = "/crab/hello";
  await page.goto("/");
  const guide = page
    .locator("details")
    .filter({ hasText: "Try Crab Server locally" });
  await guide.getByRole("link", { name: "crab/hello" }).click();
  await page
    .getByRole("link", { name: "Start a local field notebook" })
    .first()
    .click();
  await page.getByRole("link", { name: "View file README.md" }).click();
  await expect(page).toHaveURL(/\/blob\/[0-9a-f]{40}\/README\.md$/);
  await expect(
    page.getByRole("heading", { name: "Welcome to Crab" }),
  ).toBeVisible();

  await page.goto(repo + "/issues/new");
  await page.locator("#discussion-title").fill("Review the field notebook");
  await page.getByRole("button", { name: "Create issue", exact: true }).click();
  await page.waitForURL(/\/issues\/\d+$/);
  await page.goto(repo + "/compare/main...sample");
  await page.locator("#discussion-title").fill("Record the lagoon count");
  await page
    .getByRole("button", { name: "Create pull request", exact: true })
    .click();
  await page.waitForURL(/\/pull\/\d+$/);
  const merge = page.getByRole("region", { name: "Merge status" });
  await merge
    .getByRole("button", { name: "Merge pull request", exact: true })
    .click();
  await merge.getByRole("button", { name: "Confirm merge" }).click();
  await page.getByText("Pull request merged", { exact: true }).waitFor();
  console.log(
    "Verified demo navigation, issue creation and pull request merge",
  );
} finally {
  await browser.close();
}
