#!/usr/bin/env node
// The HTTP harness created this private repository through DatasetDict.push_to_hub.
import assert from "node:assert/strict";
import { chromium, expect } from "@playwright/test";

const [base, revision, workflowPath] = process.argv.slice(2);
const origin = new URL(base);
assert.equal(origin.hostname, "127.0.0.1");
const browser = await chromium.launch();
try {
  const page = await browser.newPage({ baseURL: origin.origin });
  const cookie = process.env.CRAB_TEST_SESSION;
  const separator = cookie.indexOf("=");
  assert(separator > 0);
  await page.context().addCookies([
    {
      name: cookie.slice(0, separator),
      value: cookie.slice(separator + 1),
      url: origin.origin,
      httpOnly: true,
      sameSite: "Lax",
    },
  ]);
  await page.goto(`/alice/reviews/datasets/${revision}`);
  const studio = page.getByRole("region", { name: "Data Studio" });
  const select = studio.getByRole("combobox", { name: "Split", exact: true });
  for (const split of ["train", "test"]) {
    await select.click();
    await page.getByRole("option", { name: split, exact: true }).click();
    await expect(
      studio.getByRole("cell", {
        name: split === "train" ? "1" : "3",
        exact: true,
      }),
    ).toBeVisible({ timeout: 45000 });
  }
  const overview = studio.getByRole("region", { name: "Dataset overview" });
  const toggleOverview = overview.getByRole("button", {
    name: /configuration/,
  });
  await toggleOverview.click();
  const comparison = overview.getByRole("table", { name: "Dataset splits" });
  for (const split of ["train", "test"]) {
    const row = comparison
      .getByRole("row")
      .filter({ hasText: "default / " + split });
    await expect(
      row.getByRole("cell", { name: "2", exact: true }),
    ).toBeVisible();
    await expect(row).toContainText(/ready/i);
  }
  await toggleOverview.click();
  await studio
    .getByRole("button", { name: "Inspect row 2", exact: true })
    .click();
  await expect(studio.getByLabel("Row JSON")).toContainText('"id": 4');
  await studio.getByText("Lineage, quality and releases").click();
  await expect(
    studio.getByRole("table", { name: "Schema and distribution comparison" }),
  ).toContainText("number");
  await studio.getByText("Export source rows · JSONL").click();
  await studio.getByRole("button", { name: "Queue export" }).click();
  const download = page.waitForEvent("download", { timeout: 45000 });
  await studio
    .getByRole("button", { name: "Download JSONL" })
    .click({ timeout: 40000 });
  const { readFile, writeFile } = await import("node:fs/promises");
  assert.equal(
    await readFile(await (await download).path(), "utf8"),
    '{"id":3}\n{"id":4}\n',
  );
  await expect(studio.getByText(/1 download authorization/)).toBeVisible();
  await studio.getByRole("button", { name: "Revoke", exact: true }).click();
  await expect(
    studio.getByRole("button", { name: "Download JSONL" }),
  ).toHaveCount(0);
  assert(new URL(page.url()).pathname.endsWith("/datasets/" + revision));

  await studio.getByRole("link", { name: "Profile", exact: true }).click();
  await studio.getByRole("button", { name: "Quality report" }).click();
  const reportDownload = page.waitForEvent("download");
  await studio.getByRole("button", { name: "Download report" }).click();
  const report = JSON.parse(
    await readFile(await (await reportDownload).path(), "utf8"),
  );
  assert.equal(report.commit, revision);
  assert.equal(report.split, "test");
  assert.equal(report.rows, 2);
  assert.equal(report.status, "No findings");
  assert.equal(report.fields[0].name, "id");
  await studio.getByText("Check duplicates").click();
  await expect(
    studio.getByText("Duplicate rows beyond first occurrences · 0"),
  ).toBeVisible();
  await studio
    .getByLabel("Baseline quality report")
    .setInputFiles(await (await reportDownload).path());
  await expect(studio.getByText(/Schema gate passed/).first()).toBeVisible();

  await studio.getByText("Require a quality check").click();
  const workflowFile = page.waitForEvent("download");
  await studio.getByText("Download workflow").click();
  const yaml = await readFile(await (await workflowFile).path(), "utf8");
  assert(yaml.includes("30 5 * * *"));
  const contract = JSON.parse(
    Buffer.from(yaml.match(/python3 -I - '([^']+)'/)[1], "base64").toString(),
  );
  assert.equal(contract.commit, revision);
  assert.equal(contract.unique, null);
  assert(contract.files[0].endsWith(".parquet"));
  await writeFile(workflowPath, yaml);

  // Both compressed shards and their declared types must reach DuckDB.
  await page.goto("/alice/typed/datasets/other-labels");
  const prepare = studio.getByRole("button", {
    name: "Prepare split",
    exact: true,
  });
  const alternate = studio.getByRole("cell", { name: "pos · 0" });
  await expect(prepare.or(alternate)).toBeVisible({ timeout: 45000 });
  if (await prepare.isVisible()) await prepare.click();
  await expect(alternate).toBeVisible({ timeout: 45000 });
  await page.goto("/-/datasets");
  const catalog = page.getByRole("region", { name: "Dataset catalog" });
  await catalog.getByRole("combobox", { name: "Filter datasets" }).click();
  await page
    .getByRole("option", { name: "Language · fr", exact: true })
    .click();
  await catalog
    .getByRole("button", { name: "Filters (1)", exact: true })
    .click();
  const facets = page.getByRole("dialog", { name: "Filter datasets" });
  await facets.getByRole("checkbox", { name: "mit", exact: true }).check();
  await facets.getByRole("checkbox", { name: "CSV", exact: true }).check();
  await facets.getByRole("button", { name: "Apply filters" }).click();
  await expect(
    catalog.getByRole("link", { name: "Remove License · mit" }),
  ).toBeVisible();
  assert.deepEqual(new URL(page.url()).searchParams.getAll("tag"), [
    "language:fr",
    "license:mit",
    "format:csv",
  ]);
  await catalog.getByLabel("List view").click();
  await page.reload();
  await expect(catalog.getByLabel("List view")).toHaveAttribute(
    "data-state",
    "on",
  );
  await expect(
    catalog.getByRole("link", { name: "alice/typed" }),
  ).toBeVisible();
  await expect(
    catalog.getByRole("link", { name: "alice/reviews" }),
  ).toHaveCount(0);
  const typed = catalog.getByRole("link", { name: "alice/typed" });
  const pinned = await typed.getAttribute("href");
  assert(pinned?.match(/\/datasets\/[0-9a-f]{40}\?/));
  await typed.click();

  await expect(overview.getByText("License · mit")).toBeVisible();
  await expect(overview.getByText("Format · CSV")).toBeVisible();
  await overview.getByRole("button", { name: /configuration/ }).click();
  await expect(
    overview.getByRole("link", { name: /default \/ train/ }),
  ).toHaveAttribute("aria-current", "page");
  const rows = studio.getByRole("table", { name: "Dataset rows" });
  await expect(rows.getByRole("cell", { name: "pos · 1" })).toBeVisible({
    timeout: 45000,
  });
  await expect(overview.getByText("2 rows", { exact: true })).toBeVisible();
  await expect(overview.getByText("3 fields", { exact: true })).toBeVisible();
  await expect(
    overview.getByRole("link", { name: /label · 2 labels/ }),
  ).toHaveAttribute(
    "href",
    new RegExp(
      "/datasets/" +
        new URL(pinned, base).pathname.split("/").pop() +
        "\\?.*panel=profile",
    ),
  );
  await rows
    .getByRole("button", { name: "Class distribution for label on this page" })
    .click();
  await expect(
    rows.getByRole("button", { name: /neg · ID 0 · 1 row on this page/ }),
  ).toBeVisible();
  await rows.getByRole("combobox", { name: "Filter label by class" }).click();
  await page.getByRole("option", { name: "neg", exact: true }).click();
  await expect(rows.getByRole("cell", { name: "green pear" })).toBeVisible();
  await expect(rows.getByRole("cell", { name: "neg · 0" })).toBeVisible();
  await expect(rows.getByRole("cell", { name: "red apple" })).toHaveCount(0);
  await studio.getByRole("button", { name: "Analyze & export" }).click();
  const analysis = page.getByRole("dialog", { name: "Analyze & export" });
  await analysis.getByRole("button", { name: "Load all matches" }).click();
  await expect(analysis.getByText(/All matches · 1 row/)).toBeVisible();
  const filteredDownload = page.waitForEvent("download");
  await analysis.getByRole("button", { name: "Download JSONL" }).click();
  const selected = await readFile(
    await (await filteredDownload).path(),
    "utf8",
  );
  assert.equal(selected.trim().split("\n").length, 1);
  assert.deepEqual(JSON.parse(selected), {
    id: 21,
    text: "green pear",
    label: 0,
  });
  await analysis.getByRole("button", { name: "Analyze in SQL" }).click();
  await expect(analysis.getByRole("cell", { name: "green pear" })).toBeVisible({
    timeout: 45000,
  });
  await expect(analysis.getByRole("cell", { name: "red apple" })).toHaveCount(
    0,
  );
  await page.keyboard.press("Escape");
  await studio.getByText("Lineage, quality and releases").click();
  await studio.getByRole("combobox", { name: "Compare with revision" }).click();
  await page.getByRole("option", { name: "Compare with other-labels" }).click();
  await studio.getByRole("checkbox", { name: "Changed fields only" }).check();
  await studio.getByRole("button", { name: "2 class IDs changed" }).click();
  await expect(
    studio.getByText('ID 0 · "pos" → "neg"', { exact: true }),
  ).toBeVisible();
  await expect(
    studio.getByText('ID 1 · "neg" → "pos"', { exact: true }),
  ).toBeVisible();
  await studio.getByRole("link", { name: "SQL workbench" }).click();
  assert.equal(new URL(page.url()).pathname, new URL(pinned, base).pathname);
  const sql = studio.getByRole("region", { name: "SQL workbench" });
  await expect(sql.getByText("2 rows across 2 files")).toBeVisible();
  await expect(sql.getByRole("cell", { name: "green pear" })).toBeVisible({
    timeout: 45000,
  });
  await sql
    .getByRole("textbox", { name: "SQL query" })
    .fill("SELECT sum(id) AS total FROM data");
  await sql.getByRole("button", { name: "Run query" }).click();
  await expect(
    sql.getByRole("cell", { name: "29", exact: true }),
  ).toBeVisible();

  await sql.getByRole("button", { name: "Reproduce analysis" }).click();
  const recordFile = page.waitForEvent("download");
  await sql.getByRole("button", { name: "Download analysis record" }).click();
  const record = JSON.parse(
    await readFile(await (await recordFile).path(), "utf8"),
  );
  assert.equal(record.sql, "SELECT sum(id) AS total FROM data");
  assert.equal(record.commit, new URL(pinned, base).pathname.split("/").pop());
  assert.equal(new URL(record.url).origin, origin.origin);
  await page.goto(record.url);
  const rerun = sql.getByRole("button", { name: "Run query", exact: true });
  await expect(rerun).toBeEnabled({ timeout: 45000 });
  await expect(sql.getByRole("cell", { name: "29", exact: true })).toHaveCount(
    0,
  );
  await rerun.click();
  await expect(sql.getByText(/Analysis matches the shared/)).toBeVisible({
    timeout: 45000,
  });

  // Use a separate private fixture for Git writes, keeping the streamed source
  // unchanged. Check the original large integer directly in the committed bytes.
  const criteria = JSON.stringify([
    { column: "id", op: "eq", value: "9007199254740993" },
  ]);
  await page.goto(
    "/alice/edits/datasets/main?criteria=" + encodeURIComponent(criteria),
  );
  await expect(
    rows.getByRole("cell", { name: "9007199254740993", exact: true }),
  ).toBeVisible({ timeout: 45000 });
  await studio.getByRole("button", { name: "Analyze & export" }).click();

  await analysis.getByText("Background export · All matches").click();
  await analysis
    .getByRole("checkbox", { name: /Partition by source row/ })
    .check();
  await analysis.getByRole("combobox", { name: "Background format" }).click();
  await page.getByRole("option", { name: "Parquet" }).click();
  await analysis.getByText("Queue all matches").click();
  const artifact = page.waitForEvent("download", { timeout: 45000 });
  await analysis
    .getByText("Download part 1 · PARQUET")
    .click({ timeout: 40000 });
  const parquetBytes = await readFile(await (await artifact).path());
  assert.equal(parquetBytes.subarray(0, 4).toString(), "PAR1");
  assert.equal(parquetBytes.subarray(-4).toString(), "PAR1");
  await expect(analysis.getByText(/1 matched/)).toBeVisible();
  await analysis.getByRole("button", { name: "Revoke", exact: true }).click();
  await expect(analysis.getByText("Download part 1 · PARQUET")).toHaveCount(0);
  await page.keyboard.press("Escape");
  await studio.getByRole("button", { name: "Remove condition 1" }).click();
  await studio
    .getByRole("button", { name: "Gallery", exact: true })
    .click({ timeout: 45000 });
  const gallery = studio.getByRole("region", { name: "Media gallery" });
  await expect(gallery.getByRole("img", { name: "img.png" })).toBeVisible();
  await gallery
    .getByRole("button", { name: "Open image img.png from row 1" })
    .click();
  const image = page.getByRole("dialog", { name: "img.png" });
  await expect(
    image.getByRole("img", { name: "Preview of img.png" }),
  ).toBeVisible();
  await image.getByRole("slider", { name: "Image zoom" }).press("ArrowRight");
  await expect(image.getByText("125%")).toBeVisible();
  await page.keyboard.press("Escape");
  await studio.getByRole("button", { name: "Table", exact: true }).click();
  await rows
    .getByRole("button", { name: "Show image · img.png" })
    .click({ timeout: 45000 });
  await expect(rows.getByRole("img", { name: "img.png" })).toBeVisible();
  await studio
    .getByRole("button", { name: "Inspect row 1", exact: true })
    .click({ timeout: 45000 });
  await expect(
    rows.getByRole("cell", { name: "9007199254740993", exact: true }),
  ).toBeVisible();
  await expect(studio.getByLabel("Row JSON")).toContainText(
    '"id": 9007199254740993',
  );
  await expect(studio.getByLabel("messages timeline")).toContainText(
    "Describe the image",
  );
  await studio.getByText("Edit a cell on a new branch").click();
  await expect(studio.getByRole("dialog", { name: "Row 1" })).toContainText(
    "JSON value",
  );
  await studio.getByRole("combobox", { name: "Field", exact: true }).click();
  await page.getByRole("option", { name: "label", exact: true }).click();
  await studio.getByLabel("JSON value").fill('"after"');
  await studio.getByLabel("New branch", { exact: true }).fill("data/review");
  const write = page.waitForResponse(
    (r) =>
      r.request().method() === "PATCH" &&
      new URL(r.url()).pathname.endsWith("/edits/contents"),
  );
  await studio.getByRole("button", { name: "Commit and review" }).click();
  const response = await write;
  assert(response.ok(), "Cell commit returned " + response.status());
  // Navigation can discard the PATCH response body. Resolve the published
  // branch independently and verify its committed bytes and PR preview.
  const refs = await page.request.get("/api/repos/alice/edits/refs");
  assert(refs.ok());
  const edit = (await refs.json()).refs.find(
    (ref) => ref.name === "refs/heads/data/review",
  );
  assert(edit);
  const path = Buffer.from("train.jsonl").toString("hex");
  const blob = await page.request.get(
    "/api/repos/alice/edits/blob?rev=" + edit.oid + "&path_hex=" + path,
  );
  assert.equal(
    await blob.text(),
    '{"label":"after","id":9007199254740993,"photo":"img.png","messages":[{"role":"user","content":"Describe the image"}]}\n',
  );
  await expect(page).toHaveURL(/\/compare\//);
  await page.goto("/alice/edits/datasets/data%2Freview");
  const editedRow = rows.getByRole("cell", { name: "after", exact: true });
  await expect(prepare.or(editedRow)).toBeVisible({ timeout: 45000 });
  if (await prepare.isVisible()) await prepare.click();
  await expect(editedRow).toBeVisible({ timeout: 45000 });
  await studio.getByText("Lineage, quality and releases").click();
  await studio.getByRole("link", { name: "Open dataset pull request" }).click();
  await expect(page).toHaveURL(/\/compare\//);
  await page
    .getByRole("button", { name: "Create pull request", exact: true })
    .click();
  await expect(page).toHaveURL(/\/pull\/\d+/);
  await page.getByText("Dataset changes", { exact: true }).click();
  await expect(
    page
      .getByRole("link", { name: /Selected / })
      .filter({ hasText: edit.oid.slice(0, 7) }),
  ).toBeVisible();
  const reviewRows = page.getByRole("region", { name: "Dataset row review" });
  await reviewRows.getByRole("button", { name: "Compare rows" }).click();
  await expect(reviewRows.getByText("1 field changed")).toBeVisible({
    timeout: 45000,
  });
  await expect(reviewRows.getByText('"after"', { exact: true })).toBeVisible();
  await expect(
    reviewRows.getByRole("link", { name: /Head row 1/ }),
  ).toHaveAttribute("href", new RegExp(edit.oid + ".*row=1"));
  const keyed = page.getByRole("region", { name: "Primary key comparison" });
  await keyed.getByText("Compare by key").click({ timeout: 45000 });
  await expect(keyed.getByRole("status")).toContainText("1 modified");
  await expect(
    keyed.getByText("modified · [9007199254740993]", { exact: true }),
  ).toBeVisible();
  await page.goto("/alice/edits/datasets/main");
  await studio.getByText("Lineage, quality and releases").click();
  await studio
    .getByRole("button", { name: "Draft dataset release tag" })
    .click();
  await page.getByLabel("Tag name").fill("dataset-v1");
  const publish = page.waitForResponse(
    (r) =>
      r.request().method() === "POST" &&
      new URL(r.url()).pathname.endsWith("/edits/releases"),
  );
  await page
    .getByRole("button", { name: "Publish release", exact: true })
    .click();
  const published = await publish;
  assert(published.ok(), "Dataset release returned " + published.status());
  const release = await published.json();
  assert.equal(release.tag_name, "dataset-v1");
  assert.equal(
    release.target_oid,
    response.request().postDataJSON().expected_head,
  );
  assert(release.body.includes(release.target_oid));

  // Publish through the same UI a writer uses. The stock Python client reads
  // both splits from this private repository after Chromium exits.
  await page.goto("/alice/published/datasets/main");
  await page.getByRole("button", { name: "Create dataset" }).click();
  const wizard = page.getByRole("dialog", { name: "Create dataset" });
  await wizard.getByLabel("Dataset title").fill("Wizard qualification");
  await wizard.getByRole("button", { name: "Choose data" }).click();
  await wizard.getByLabel("Choose files to upload").setInputFiles(
    ["train", "test"].map((split) => ({
      name: split + ".jsonl",
      mimeType: "application/x-ndjson",
      buffer: Buffer.from(JSON.stringify({ text: "wizard " + split }) + "\n"),
    })),
  );
  await wizard.getByRole("button", { name: "Review dataset" }).click();
  await wizard.getByText(/Update README.md/).click();
  await expect(wizard.locator("pre")).toContainText("# Original documentation");
  await wizard
    .getByRole("button", { name: "Commit changes", exact: true })
    .click();
  const openDataset = page.getByRole("link", {
    name: "Open dataset",
    exact: true,
  });
  await expect(openDataset).toHaveAttribute(
    "href",
    /\/datasets\/[a-f0-9]{40}/,
    { timeout: 45000 },
  );
  await openDataset.click();
  for (const split of ["train", "test"]) {
    if (split === "test") {
      await select.click();
      await page.getByRole("option", { name: split, exact: true }).click();
    }
    const cell = studio.getByRole("cell", {
      name: "wizard " + split,
      exact: true,
    });
    await expect(prepare.or(cell)).toBeVisible({ timeout: 45000 });
    if (await prepare.isVisible()) await prepare.click();
    await expect(cell).toBeVisible({ timeout: 45000 });
  }
} finally {
  await browser.close();
}
