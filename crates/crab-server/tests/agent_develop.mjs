// A fresh sign-in must resume the saved question and recover the approved draft.
import { createRequire } from "node:module";

const { chromium, expect } = createRequire(
  new URL("../../../packages/ui/package.json", import.meta.url),
)("@playwright/test");
const [, , origin, id, step, interrupt] = process.argv;
const browser = await chromium.launch();
try {
  const page = await browser.newPage({ ignoreHTTPSErrors: true });
  const path =
    id === "repository" ? "/alice/restore" : "/alice/restore/agents/" + id;
  await page.goto(origin + "/auth/login?return_to=" + encodeURIComponent(path));
  const matches = (url) => url.pathname.endsWith("/" + id + "/publish");
  const pull = page.getByRole("link", {
    name: "Open pull request #1",
    exact: true,
  });
  const commit = page.getByRole("link", { name: /Published commit/ });
  if (id === "repository") {
    const tabs = page.getByRole("navigation", {
      name: "Repository",
      exact: true,
    });
    await expect(tabs).toBeVisible({ timeout: 30000 });
    const agents = tabs.getByRole("link", { name: "Agents", exact: true });
    if (step === "enabled") {
      await agents.click();
      await expect(page.getByLabel("Question", { exact: true })).toBeVisible();
    } else {
      expect(step).toBe("disabled");
      await expect(agents).toHaveCount(0);
    }
  } else if (step === "interrupted") {
    const summary = page.locator("summary").filter({ hasText: "Limits" });
    const message = page.getByRole("alert").filter({
      hasText: "Provider usage could not be confirmed",
    });
    await expect(message).toBeVisible({ timeout: 30000 });
    await expect(message).toContainText("No automatic retry was made");
    await expect(
      page.getByRole("heading", { name: "Changes · revision 1" }),
    ).toBeVisible({ timeout: 30000 });
    await expect(
      page.getByRole("button", {
        name: /Resume from checkpoint|Publish branch/,
      }),
    ).toHaveCount(0);
    await page.setViewportSize({ width: 390, height: 760 });
    await page.reload();
    await expect(message).toBeVisible({ timeout: 30000 });
    await expect(summary).toContainText("$0.000004 recorded of $0.001000");
    await expect(summary).toContainText("Up to $0.000239 unconfirmed");
    await expect(page.getByText(/Tool attempts/)).toContainText("2 of 16 used");
    await expect(summary).toBeInViewport();
    await expect(page.getByLabel("Follow-up", { exact: true })).toHaveCount(0);
  } else if (step === "publish") {
    await expect(page.getByText("Keep the revised note?")).toBeVisible({
      timeout: 30000,
    });
    const answer = page.getByRole("button", { name: "Send answer" });
    await expect(answer).toBeDisabled();
    await page.getByRole("radio", { name: "Keep", exact: true }).check();
    await answer.click();
    await expect(
      page.getByText("Ready for review.", { exact: true }),
    ).toBeVisible({ timeout: 30000 });
    await page.reload();
    await expect(page.getByText("You chose Keep")).toHaveCount(1);
    await expect(
      page.getByText("Revise the release note", { exact: true }),
    ).toBeVisible();
    const contents = page.getByText("Exact contents", { exact: true });
    await contents.click();
    const [before, after] = (
      await contents.locator("..").locator("pre").allTextContents()
    ).map((value) => JSON.parse(value));
    expect(Buffer.byteLength(before)).toBeGreaterThan(4096);
    expect(after).toBe(before.replace("Blue before", "Reviewed after"));
    const publish = page.getByRole("button", {
      name: "Publish branch and open draft PR",
    });
    await expect(publish).toBeDisabled();
    await page.getByLabel(/I reviewed/).check();
    await page.route(
      matches,
      async (route) => {
        const response = await route.fetch();
        const expected = interrupt ? 503 : 200;
        if (response.status() !== expected) {
          const body = await response.json().catch(() => null);
          const code = body?.error?.code;
          console.error(
            "Publish failed",
            response.status(),
            typeof code === "string" && /^[a-z_]{1,64}$/.test(code)
              ? code
              : "unknown",
          );
        }
        expect(response.status()).toBe(expected);
        // Prevent the client from learning the outcome until the servers
        // have all restarted and a fresh browser has signed in.
        await page.route(
          (url) => url.pathname.endsWith("/changes"),
          (route) => route.abort(),
        );
        console.log(JSON.stringify(route.request().postDataJSON()));
        await route.abort("failed");
      },
      { times: 1 },
    );
    await Promise.all([
      page.waitForEvent("requestfailed", (request) =>
        matches(new URL(request.url())),
      ),
      publish.click(),
    ]);
  } else if (step === "check" || step === "retry") {
    // Fresh browser, no local approval ID. Only the restored journal
    // can identify the original request and its reviewed revision.
    const check = page.getByRole("button", { name: "Check publication" });
    const retry = page.getByRole("button", { name: "Retry draft PR" });
    const writes = [];
    page.on("request", (request) => {
      if (matches(new URL(request.url()))) writes.push(request.postDataJSON());
    });
    await expect(check).toBeVisible({ timeout: 30000 });
    await expect(pull).toHaveCount(0);
    await expect(retry).toHaveCount(0);
    const [response] = await Promise.all([
      page.waitForResponse((r) =>
        new URL(r.url()).pathname.endsWith("/" + id + "/publish/check"),
      ),
      check.click(),
    ]);
    expect(response.status()).toBe(200);
    const approval = response.request().postDataJSON();
    const receipt = await response.json();
    await expect(commit).toBeVisible();
    await expect(commit).toContainText(receipt.commit);
    if (receipt.pull === null) {
      await expect(pull).toHaveCount(0);
      await expect(retry).toBeDisabled();
    } else {
      await expect(pull).toBeVisible();
      await expect(check).toHaveCount(0);
      await expect(retry).toHaveCount(0);
    }
    expect(writes).toEqual([]);
    if (step === "retry") {
      expect(receipt.pull).toBeNull();
      await page.getByLabel(/I reviewed/).check();
      await retry.click();
      await expect(pull).toBeVisible({ timeout: 30000 });
      expect(writes).toEqual([approval]);
    }
    console.log(JSON.stringify({ approval, receipt }));
  } else {
    expect(step).toBe("recover");
    await expect(pull).toBeVisible({ timeout: 30000 });
    await page.reload();
    await expect(pull).toHaveAttribute("href", "/alice/restore/pull/1");
    await expect(commit).toBeVisible();
    await expect(page.getByText(/Tool attempts/)).toContainText("4 of 16 used");
  }
} finally {
  await browser.close();
}
