// Run only against a newly initialized demo project.
import { chromium, expect } from "@playwright/test";

const browser = await chromium.launch();
try {
  const page = await browser.newPage({
    baseURL: `http://127.0.0.1:${process.env.CRAB_SERVER_PORT ?? 8788}`,
  });
  page.setDefaultTimeout(30000);
  const repo = "/crab/hello";
  await page.goto("/");
  const guide = page.getByRole("region", { name: "Crab Playground" });
  const trail = page.getByRole("navigation", { name: "Playground guide" });
  const back = () =>
    trail.getByRole("link", { name: "Back to Playground" }).click();
  const link = (name) => guide.getByRole("link", { name, exact: true }).click();
  const button = (name) =>
    page.getByRole("button", { name, exact: true }).click();
  await expect(guide).toContainText("1 of 5 complete");
  await button("Skip walkthrough");
  await page.reload();
  await button("Show walkthrough");
  await page.setViewportSize({ width: 375, height: 812 });
  await link("Open survey");
  await button("Count rows");
  await button("Run query");
  await expect(page.getByText(/reopen the original query/)).toBeVisible({
    timeout: 30000,
  });
  await back();
  await expect(guide).toContainText("1 of 5 complete");
  await link("Open survey");
  await expect(
    page.getByRole("button", { name: "Run query", exact: true }),
  ).toBeInViewport();
  await button("Run query");
  await expect(
    page.getByRole("row").filter({ hasText: "Harbour" }),
  ).toContainText("20", { timeout: 30000 });
  await expect(
    page.getByText(/Full-day sightings · Harbour leads/),
  ).toBeVisible();
  const resume = page.getByRole("link", { name: "Continue your walkthrough" });
  await expect(resume).toBeInViewport();
  await resume.click();
  await page.setViewportSize({ width: 1280, height: 900 });
  await expect(guide).toContainText("2 of 5 complete");
  await link("crab/hello");
  await page
    .getByRole("link", { name: "Start a local field notebook" })
    .first()
    .click();
  await page.getByRole("link", { name: "View file README.md" }).click();
  await expect(page).toHaveURL(/\/blob\/[0-9a-f]{40}\/README\.md$/);
  await expect(
    page.getByRole("heading", { name: "Welcome to Crab" }),
  ).toBeVisible();

  await page.goto("/");
  await link("New issue");
  await expect(page.locator("#discussion-title")).toHaveValue(
    "Harbour recorded the most sightings",
  );
  await page.locator("#discussion-title").fill("Review the field notebook");
  await page.getByRole("button", { name: "Create issue", exact: true }).click();
  await page.waitForURL(/\/issues\/\d+$/);
  await expect(trail).toContainText("Observation saved");
  await page.goBack();
  await expect(guide).toContainText("3 of 5 complete");
  await link("Compare sample");
  await expect(page.locator("#discussion-title")).toHaveValue(
    "Include the Lagoon count",
  );
  await page
    .getByRole("button", { name: "Create pull request", exact: true })
    .click();
  await page.waitForURL(/\/pull\/\d+$/);
  async function mergePull() {
    const merge = page.getByRole("region", { name: "Merge status" });
    await merge
      .getByRole("button", { name: "Merge pull request", exact: true })
      .click();
    await merge.getByRole("button", { name: "Confirm merge" }).click();
    await page.getByText("Pull request merged", { exact: true }).waitFor();
  }
  await back();
  await link("Review changes");
  await mergePull();
  await trail.getByRole("link", { name: "See merged CSV" }).click();
  await expect(page).toHaveURL(/blob\/[a-f0-9]{40}\/observations\.csv#L4$/);
  const line = page.locator('.file-source-code [data-line="4"]');
  await expect(line).toContainText("Lagoon,4");
  await expect(line).toBeInViewport();
  await back();
  await expect(guide).toContainText("4 of 5 complete");
  await link("Edit the README");
  await page.getByLabel("File content").fill("# Reviewed in Crab");
  await page.locator("#commit-pull").click();
  await page.getByLabel("New branch name").fill("review-readme");
  await page.getByLabel("Commit message").fill("Review the README");
  await button("Propose changes");
  await page.waitForURL(/\/compare\//);
  await button("Create pull request");
  await page.waitForURL(/\/pull\/\d+$/);
  await mergePull();
  await page.goto(repo);
  await expect(
    page.getByRole("heading", { name: "Reviewed in Crab" }),
  ).toBeVisible();
  await page.goto("/");
  await link("Start with README");
  await page.locator("#new-repository-name").fill("notebook");
  await button("Create repository");
  await page.waitForURL(/\/local\/notebook$/);
  await expect(
    page.getByText("README.md", { exact: true }).first(),
  ).toBeVisible();
  await back();
  await expect(guide).toContainText("5 of 5 complete");
  await guide.getByText("Push a change with Git").click();
  await expect(guide).toContainText("/git/local/notebook.git");
  await link("Upload a file or dataset");
  await page.waitForURL(/local\/notebook\/upload\/main/);
  await page.goBack();
  const fresh = await browser.newPage();
  await fresh.goto(new URL("/", page.url()).href);
  await expect(
    fresh.getByRole("region", { name: "Crab Playground" }),
  ).toContainText("1 of 5 complete");
  await fresh.close();
  await expect(guide).toContainText("Contributor");
  const path = (name) => guide.getByRole("tab", { name }).click();
  const answer = async (question, value) => {
    const input = guide.getByRole("textbox", { name: question });
    await input.fill(value);
    await input.press("Enter");
  };
  await button("Continue to Data · 10 min");
  await guide.getByRole("textbox", { name: /lack a temperature/ }).fill("8000");
  await link("Open quality query");
  await button("Run query");
  await expect(page.getByRole("cell", { name: "80", exact: true })).toBeVisible(
    { timeout: 30000 },
  );
  await page.getByRole("link", { name: "Check your answer" }).click();
  await expect(
    guide.getByRole("textbox", { name: /lack a temperature/ }),
  ).toHaveValue("8000");
  await answer(/lack a temperature/, "8000");
  await expect(guide.getByRole("alert")).toContainText("Try again");
  await answer(/lack a temperature/, "80");
  await expect(guide).toContainText("1 of 2 correct");
  await link("Inspect the chart");
  await expect(
    page.getByRole("img", { name: /sightings.svg/ }).first(),
  ).toBeVisible();
  await expect(trail).toContainText("Reef 18");
  await back();
  await answer(/full-day chart/, "2");
  await expect(guide).toContainText("Data detective");
  await path("AI · 15 min");
  await link("Open test query");
  await button("Run query");
  await expect(
    page.getByRole("cell", { name: "950", exact: true }),
  ).toBeVisible({ timeout: 30000 });
  await page.goto("/");
  await link("Open weights and select Preview");
  await button("Preview");
  await expect(
    page.getByText("classifier.weight", { exact: true }).first(),
  ).toBeVisible();
  await page.goto("/");
  await answer(/labels match/, "950");
  await expect(guide.getByRole("table")).toContainText("71.8%");
  await answer(/additional cases/, "232");
  await expect(guide).toContainText("23.2 percentage points");
  await page.reload();
  await expect(guide).toContainText("3 of 3 badges earned");
  await button("Retry this path");
  await button("Cancel");
  await expect(guide).toContainText("3 of 3 badges earned");
  await button("Retry this path");
  await button("Clear answers");
  await expect(guide).toContainText("0 of 2 correct");
  await expect(guide).toContainText("2 of 3 badges earned");
  await path("Data · 10 min");
  await expect(guide).toContainText("2 of 2 correct");
  console.log(
    "Verified walkthrough, merges, browser edit, personal repository, survey and model queries, chart, weights, feedback and badges",
  );
} finally {
  await browser.close();
}
