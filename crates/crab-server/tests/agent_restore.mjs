// A new browser must resolve the citation through the restored catalog and Git objects.
import { createRequire } from "node:module";
import assert from "node:assert/strict";

const { chromium } = createRequire(
  new URL("../../../packages/ui/package.json", import.meta.url),
)("playwright");
const [, , origin, session, citation, note] = process.argv;
const browser = await chromium.launch();
try {
  const page = await browser.newPage({ ignoreHTTPSErrors: true });
  await page.goto(
    origin + "/auth/login?return_to=" + encodeURIComponent(citation),
  );
  await page
    .getByText("Blue before maintenance", { exact: false })
    .first()
    .waitFor();
  assert.equal(page.url(), origin + citation);
  const result = await page.request.get(origin + session);
  assert.equal(result.status(), 200);
  const detail = await result.json();
  assert.equal(detail.status, "queued");
  assert.equal(detail.model_execution, false);
  assert.equal(
    citation,
    `/alice/restore/blob/${detail.source.commit}/${note}#L2-L2`,
  );
  await page.goto(origin + "/alice/restore/blob/main/" + note);
  await page
    .getByText("Green after maintenance", { exact: false })
    .first()
    .waitFor();
} finally {
  await browser.close();
}
