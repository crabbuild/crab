// Use the embedded organization settings page to restore the exact deleted root.
import { createRequire } from "node:module";

const { chromium } = createRequire(new URL("../../../packages/ui/package.json", import.meta.url))("playwright");
const origin = process.argv[2];
const browser = await chromium.launch();
try {
  const page = await browser.newPage({ ignoreHTTPSErrors: true });
  const destination = "/engineering?tab=deleted-repositories";
  await page.goto(origin + "/auth/login?return_to=" + encodeURIComponent(destination));
  await page.getByRole("button", { name: "Restore renamed" }).click();
  await page.getByRole("button", { name: "Restore repository" }).click();
  await page.getByText("was restored.", { exact: false }).waitFor();
} finally {
  await browser.close();
}
