// Guest-only synthetic application. No HTTP listener, credentials or host profile.
const assert = require("node:assert/strict");
const { execFileSync } = require("node:child_process");
const { chromium } = require("playwright-core");

async function check(cases) {
  const browser = await chromium.launch({
    executablePath: "/opt/chrome/headless_shell",
  });
  try {
    const page = await browser.newPage({
      offline: true,
      serviceWorkers: "block",
      viewport: { width: 320, height: 120 },
    });
    await page.setContent('<main id="result"></main>');
    await page.addScriptTag({ path: "/opt/react.js" });
    await page.addScriptTag({ path: "ui.js" });
    await page.evaluate(() => {
      window.root = createRoot(document.querySelector("main"));
    });
    const render = async (count) => {
      await page.evaluate((count) => {
        flushSync(() => root.render(React.createElement(Summary, { count })));
      }, count);
      return page.getByRole("main").innerText();
    };

    execFileSync("rustc", ["--edition=2024", "api.rs"]);
    const value = JSON.parse(execFileSync("./api", { encoding: "utf8" }));
    const label = await render(value);
    const png = await page.screenshot();
    assert.equal(png.toString("hex", 0, 8), "89504e470d0a1a0a");
    console.log("Rendered", label);
    if (label !== "1 failure") {
      process.exitCode = 7;
      return;
    }
    for (const n of cases) {
      assert.equal(await render(n), n + (n === 1 ? " failure" : " failures"));
    }
    if (cases.length) console.log("Checked", cases.join(","));
  } finally {
    await browser.close();
  }
}

module.exports = check;
if (require.main === module) check([]);
