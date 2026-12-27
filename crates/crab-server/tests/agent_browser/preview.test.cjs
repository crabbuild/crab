// Only synthetic inputs here. The signed Linux trial owns real checkouts.
const assert = require("node:assert/strict");
const fs = require("node:fs/promises");
const os = require("node:os");
const path = require("node:path");
const { test } = require("node:test");
const { chromium } = require("../../../../packages/ui/node_modules/playwright");
const render = require("../../src/cells/agents/preview.cjs");

test("only the selected page and bounded local assets reach the offline context", async (t) => {
  const root = await fs.realpath(
    await fs.mkdtemp(path.join(os.tmpdir(), "crab-view-")),
  );
  t.after(() => fs.rm(root, { recursive: true, force: true }));
  const browser = await chromium.launch();
  t.after(() => browser.close());
  const spec = { view: crypto.randomUUID(), path: "check page.html" };
  await fs.writeFile(
    path.join(root, spec.path),
    `
    <script src="./app.js"></script>
    <button style="width:200px;height:200px" onclick="clicked()">Start</button>
    <iframe src="other.html"></iframe>
  `,
  );
  await fs.writeFile(
    path.join(root, "app.js"),
    `
    function clicked() {document.querySelector('button').textContent = 'Done'}
    window.loaded = Promise.all(
      ["app.js", ".hidden.js", "link.js", "https://other.invalid/app.js"]
        .map(url => fetch(url).then(r => r.ok, () => false))
    )
  `,
  );
  await fs.writeFile(path.join(root, ".hidden.js"), "");
  await fs.symlink("app.js", path.join(root, "link.js"));
  await fs.writeFile(path.join(root, "other.html"), "not served");
  await fs.writeFile(path.join(root, "crab-preview-1"), "[100,100]");
  const steps = [];
  let loaded;
  await render(browser, spec, root, root, async (frame) => {
    if (!frame.jpeg) return;
    steps.push(frame);
    if (frame.step === 1) {
      const page = browser.contexts()[0].pages()[0];
      loaded = await page.evaluate(async () => [
        await window.loaded,
        document.querySelector("button").textContent,
        location.origin,
        document.cookie,
      ]);
      await page.close();
    }
  });
  assert.deepEqual(
    steps.map((f) => f.step),
    [0, 1],
  );
  assert.deepEqual(loaded, [
    [true, false, false, false],
    "Done",
    "https://" + spec.view + ".preview.invalid",
    "",
  ]);
  assert.notEqual(steps[0].jpeg, steps[1].jpeg);
  assert.equal(browser.contexts().length, 0);
});
