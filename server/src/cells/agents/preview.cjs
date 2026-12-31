// Embedded in the signed offline guest command. Repository code runs only
// in a fresh Chromium context. No server listens on the synthetic origin.
const fs = require("node:fs/promises");
const path = require("node:path");
const { setTimeout: sleep } = require("node:timers/promises");
const types = new Map([
  [".html", "text/html"],
  [".htm", "text/html"],
  [".js", "text/javascript"],
  [".mjs", "text/javascript"],
  [".css", "text/css"],
  [".json", "application/json"],
  [".png", "image/png"],
  [".jpg", "image/jpeg"],
  [".jpeg", "image/jpeg"],
  [".webp", "image/webp"],
  [".svg", "image/svg+xml"],
  [".woff2", "font/woff2"],
]);
const policy =
  "default-src 'none'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self'; connect-src 'self'; frame-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'";

async function render(browser, spec, root, mailbox, emit) {
  const origin = "https://" + spec.view + ".preview.invalid";
  const entry =
    origin + "/" + spec.path.split("/").map(encodeURIComponent).join("/");
  const context = await browser.newContext({
    offline: true,
    serviceWorkers: "block",
    acceptDownloads: false,
    viewport: { width: 768, height: 480 },
    reducedMotion: "reduce",
  });
  try {
    const page = await context.newPage();
    const end = Date.now() + 60000;
    const valid = () =>
      Date.now() < end &&
      !page.isClosed() &&
      new URL(page.url()).origin === origin;
    let bytes = 8 * 1024 * 1024;
    let requests = 128;
    let first = true;
    context.on("page", (extra) => {
      if (extra !== page) void extra.close().catch(() => {});
    });
    await context.route("**/*", async (route) => {
      const req = route.request();
      try {
        const url = new URL(req.url());
        const document = req.isNavigationRequest();
        const name = decodeURIComponent(url.pathname.slice(1));
        const type = types.get(path.extname(name).toLowerCase());
        if (
          --requests < 0 ||
          !type ||
          url.origin !== origin ||
          req.method() !== "GET" ||
          (document &&
            (!first ||
              name !== spec.path ||
              req.frame() !== page.mainFrame())) ||
          name.split("/").some((p) => !p || p === ".." || p.startsWith("."))
        ) {
          return await route.abort();
        }
        if (document) first = false;
        const file = path.join(root, name);
        // The checkout is immutable for this guest. Refuse symlink components
        // and account for repeated resources before allocating their bodies.
        if ((await fs.realpath(file)) !== file) return await route.abort();
        const stat = await fs.stat(file);
        if (!stat.isFile() || (bytes -= stat.size) < 0)
          return await route.abort();
        await route.fulfill({
          body: await fs.readFile(file),
          contentType: type,
          headers: {
            "content-security-policy": policy,
            "referrer-policy": "no-referrer",
            "cache-control": "no-store",
            "x-content-type-options": "nosniff",
          },
        });
      } catch {
        await route.abort().catch(() => {});
      }
    });
    await page.goto(entry, { timeout: 10000 });
    let pulse = 0;
    for (let step = 0; step <= 12; step++) {
      if (step > 0) {
        const slot = path.join(mailbox, "crab-preview-" + step);
        for (;;) {
          if (!valid()) return;
          if (Date.now() - pulse >= 4000) {
            pulse = Date.now();
            await emit({ time: pulse });
          }
          const data = await fs.readFile(slot, "utf8").catch((e) => {
            if (e.code !== "ENOENT") throw e;
          });
          if (data) {
            const [x, y] = JSON.parse(data);
            await page.mouse.click(x, y);
            break;
          }
          await sleep(100);
        }
      }
      await sleep(160);
      if (!valid()) return;
      let image;
      for (const quality of [80, 55, 30]) {
        image = await page.screenshot({ type: "jpeg", quality, timeout: 3000 });
        if (image.length <= 24576) break;
      }
      if (image.length > 24576 || !valid()) return;
      pulse = Date.now();
      await emit({ time: pulse, step, jpeg: image.toString("base64") });
      if (step === 12) {
        while (valid()) {
          await sleep(4000);
          if (valid()) await emit({ time: Date.now() });
        }
      }
    }
  } finally {
    await context.close();
  }
}

module.exports = render;
if (!require.main) {
  const { chromium } = require("/opt/node_modules/playwright-core");
  chromium
    .launch({ executablePath: "/opt/chrome/headless_shell" })
    .then(async (browser) => {
      try {
        await render(
          browser,
          JSON.parse(process.argv[1]),
          process.cwd(),
          "/dev/shm",
          (frame) => process.stdout.write(JSON.stringify({ frame }) + "\n"),
        );
      } finally {
        await browser.close();
      }
    })
    .catch(() => {
      process.exitCode = 1;
    });
}
