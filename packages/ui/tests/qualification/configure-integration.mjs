// Called by the Rust native merge fixture against its embedded UI and real Cell.
import { chromium } from "@playwright/test";
import assert from "node:assert/strict";
import { generateKeyPairSync } from "node:crypto";
import { readFile, writeFile } from "node:fs/promises";

const [origin, endpoint, connectorTokenFile, ciTokenFile] =
  process.argv.slice(2);
const browser = await chromium.launch();
try {
  const page = await browser.newPage();
  page.setDefaultTimeout(30_000);
  await page.goto(origin + "/team/private/settings/integrations");
  await page.getByRole("link", { name: "Continue to sign in" }).click();
  const { privateKey } = generateKeyPairSync("rsa", { modulusLength: 2048 });
  const pinned = {
    "Control branch": "main",
    "Control commit SHA": "a".repeat(40),
  };
  const providers = [
    [
      "github_actions",
      "Actions",
      {
        ...pinned,
        "Control repository (owner/name)": "example/ci",
        "Repository ID": "123",
        "Workflow ID": "456",
        "GitHub App ID": "7",
        "Installation ID": "42",
        "GitHub App private key (PEM)": privateKey.export({
          type: "pkcs8",
          format: "pem",
        }),
      },
    ],
    [
      "buildkite",
      "Buildkite",
      {
        ...pinned,
        "Organization slug": "example",
        "Pipeline slug": "ci",
        "Pipeline UUID": "01900000-0000-7000-8000-000000000020",
        "Buildkite API token": "qualification-token",
      },
    ],
    [
      "gitlab",
      "GitLab",
      {
        ...pinned,
        "GitLab.com project ID": "123",
        "GitLab API token": "fixture-api-token",
      },
    ],
    [
      "azure_pipelines",
      "Azure",
      {
        ...pinned,
        "Azure DevOps organization": "example",
        "Project slug or ID": "product",
        "YAML pipeline ID": "456",
        "Azure DevOps personal access token": "fixture-api-token",
      },
    ],
    [
      "external",
      "Runner CI",
      {
        "Connector name": "Local runner",
        "Connector HTTPS endpoint": endpoint,
        Job: "checkout",
        "Pinned revision": "fixture-v1",
        "Connector bearer token": await readFile(connectorTokenFile, "utf8"),
      },
    ],
  ];
  for (const [provider, name, fields] of providers) {
    await page.getByRole("button", { name: "Add integration" }).click();
    const form = page.getByRole("form", { name: "Add integration" });
    await form.getByRole("combobox", { name: "Provider", exact: true }).click();
    await page
      .getByRole("listbox")
      .locator(`[role="option"][data-value="${provider}"]`)
      .click();
    await form.getByLabel("Check name").fill(name);
    for (const [label, value] of Object.entries(fields)) {
      await form.getByLabel(label, { exact: true }).fill(value);
    }
    const [saved] = await Promise.all([
      page.waitForResponse(
        (response) =>
          response.request().method() === "POST" &&
          new URL(response.url()).pathname.endsWith("/integrations/configure"),
      ),
      form.getByRole("button", { name: "Save integration" }).click(),
    ]);
    assert.equal(saved.status(), 200, `Saving ${provider} failed`);
    const token = page.getByLabel("CI token", { exact: true });
    await token.waitFor();
    if (provider === "external") {
      await writeFile(ciTokenFile, await token.inputValue(), { mode: 0o600 });
    }
    await page.reload();
    await page
      .getByRole("button", { name: "Recent runs for " + name })
      .waitFor();
    if (provider !== "external") {
      await page
        .getByRole("button", { name: "Disconnect " + name, exact: true })
        .click();
      await page.getByRole("button", { name: "Confirm disconnect" }).click();
      await page.getByText("No CI connections.", { exact: true }).waitFor();
    }
  }
} finally {
  await browser.close();
}
