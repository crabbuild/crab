import { chooseSelectOption } from "./select";
import { expect, test } from "@playwright/test";
import {
  expectNoAccessibilityViolations,
  selectDarkTheme,
} from "./accessibility";

test("Git tokens require a repository and keep secrets tied to that selection", async ({
  page,
}) => {
  let fail = true;
  let pendingAudit = true;
  let issued = 0;
  let revoked = 0;
  let requestedAccess = "read";
  let closeRelatedIssues = false;
  await page.route("**/api/**", async (route) => {
    const request = route.request();
    const path = new URL(request.url()).pathname;
    if (path === "/api/notifications/unread")
      return route.fulfill({ json: { unread: false } });
    if (path === "/api/profile")
      return route.fulfill({ json: { profile: null } });
    if (path === "/api/session")
      return route.fulfill({
        json: {
          authenticated: true,
          mode: "oidc",
          csrf: "test-csrf",
          user: { issuer: "test", subject: "alice", name: "Alice" },
        },
      });
    if (path === "/api/repos") {
      const query = new URL(request.url()).searchParams;
      const exact = query.get("name");
      if (exact) expect(query.get("owner")).toBe("team");
      else expect(query.has("limit")).toBe(true);
      return route.fulfill({
        json: {
          repositories: ["first", "second"]
            .map((name, index) => ({
              id: `00000000-0000-4000-8000-${String(index + 1).padStart(12, "0")}`,
              owner: "team",
              name,
              description: "",
              access: exact ? (name === "first" ? "write" : "read") : undefined,
              organization_id: exact
                ? "00000000-0000-4000-8000-000000000003"
                : undefined,
              archive_version: 0,
              archived: false,
              protection_version: 0,
              protected_branches: [],
            }))
            .filter((repo) => !exact || repo.name === exact),
        },
      });
    }
    expect(path).toBe("/api/git-token");
    expect(request.headers()["x-csrf-token"]).toBe("test-csrf");
    if (request.method() === "DELETE") {
      revoked++;
      return route.fulfill({ status: 204 });
    }
    expect(request.postDataJSON()).toEqual({
      owner: "team",
      repository: "first",
      access: requestedAccess,
      ...(closeRelatedIssues ? { close_related_issues: true } : {}),
    });
    if (fail) return route.fulfill({ status: 403 });
    if (pendingAudit) {
      pendingAudit = false;
      return route.fulfill({
        status: 503,
        headers: { "Retry-After": "1" },
        json: { error: { code: "security_audit_pending" } },
      });
    }
    issued++;
    return route.fulfill({
      json: {
        username: "crab",
        token: "fixture-token",
        expires_in: 600,
        owner: "team",
        repository: "first",
        access: requestedAccess,
      },
    });
  });
  await page.goto("/-/repositories");
  await page
    .getByRole("button", { name: "Open user menu", exact: true })
    .click();
  await page.getByRole("menuitem", { name: "Git access", exact: true }).click();
  await expect(page).toHaveURL(/\/-\/settings\/git-access$/);
  await expectNoAccessibilityViolations(page);
  await selectDarkTheme(page);
  await page.getByText("Credential manager setup", { exact: true }).click();
  await expect(page.locator(".credential-setup code")).toHaveText(
    `git config --global 'credential.${new URL(page.url()).origin}.useHttpPath' true`,
  );
  const generate = page.getByRole("button", {
    name: "Generate token",
    exact: true,
  });
  await expect(generate).toBeDisabled();
  const repository = page.getByLabel("Repository", { exact: true });
  const scope = page.getByRole("checkbox", {
    name: /Allow commit messages to close issues/,
  });
  await chooseSelectOption(repository, "team/first");
  await expect(scope).toHaveCount(0);
  await generate.click();
  await expect(page.getByRole("status")).toContainText(
    "Could not update Git access",
  );
  await expect(generate).toBeEnabled();
  fail = false;
  await generate.click();
  await expect(page.getByRole("status")).toContainText(
    "Waiting for the sign-in audit",
  );
  const token = page.getByLabel("Read token for team/first", { exact: false });
  await expect(token).toHaveValue("fixture-token");
  await expect(token).toHaveAttribute("type", "password");
  await expectNoAccessibilityViolations(page);
  requestedAccess = "write";
  await chooseSelectOption(page.getByLabel("Access", { exact: true }), "write");
  await expect(token).toHaveCount(0);
  await expect(scope).not.toBeChecked();
  await expectNoAccessibilityViolations(page);
  await scope.check();
  closeRelatedIssues = true;
  await generate.click();
  await expect(
    page.getByLabel("Write token for team/first", { exact: false }),
  ).toHaveValue("fixture-token");
  await chooseSelectOption(repository, "team/second");
  await expect(scope).toHaveCount(0);
  await expect(page.getByLabel("Access", { exact: true })).toHaveText(
    "Read (clone and fetch)",
  );
  await expect(
    page.locator("#git-token-access option[value=write]"),
  ).toHaveCount(0);
  await expect(token).toHaveCount(0);
  await page
    .getByRole("button", { name: "Revoke tokens", exact: true })
    .click();
  await expect(page.getByRole("status")).toContainText("have been revoked");
  expect({ issued, revoked }).toEqual({ issued: 2, revoked: 1 });
});
