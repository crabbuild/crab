// An independent OIDC browser session must see the CLI-created board and its draft.
import { createRequire } from "node:module";

const { chromium } = createRequire(new URL("../../../packages/ui/package.json", import.meta.url))("playwright");
const [origin, destination] = process.argv.slice(2);
const browser = await chromium.launch();
try {
  const page = await browser.newPage({ ignoreHTTPSErrors: true });
  await page.goto(origin + "/auth/login?return_to=" + encodeURIComponent(destination));
  await page.getByRole("heading", { name: "Release board", exact: true }).waitFor();
  await page.getByText("Publish release notes", { exact: true }).first().waitFor();
} finally {
  await browser.close();
}
