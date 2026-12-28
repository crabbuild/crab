// The Python driver verifies every byte before supplying this disposable app.
import { execFileSync } from "node:child_process";
import { once } from "node:events";
import { createServer } from "node:http";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

const ui = createRequire(
  new URL("../../../packages/ui/package.json", import.meta.url),
);
const { chromium, expect } = ui("@playwright/test");
const { build } = await import(pathToFileURL(ui.resolve("vite")));
const [{ output }] = await build({
  configFile: false,
  envFile: false,
  logLevel: "error",
  resolve: {
    alias: {
      "react-dom/client": ui.resolve("react-dom/client"),
      react: ui.resolve("react"),
    },
  },
  define: { "process.env.NODE_ENV": '"production"' },
  build: {
    write: false,
    lib: { entry: resolve("form.jsx"), name: "Form", formats: ["iife"] },
  },
});
const app = output.find((item) => item.type === "chunk" && item.isEntry);
const server = createServer(async (req, res) => {
  if (req.method === "GET" && req.url === "/") {
    res.setHeader("Content-Type", "text/html");
    return res.end('<div id="root"></div><script src="/form.js"></script>');
  }
  if (req.method === "GET" && req.url === "/form.js") {
    res.setHeader("Content-Type", "text/javascript");
    return res.end(app.code);
  }
  if (req.method === "POST" && req.url === "/validate") {
    let name = "";
    for await (const chunk of req) name += chunk;
    const message = execFileSync(resolve("handler"), [name], {
      encoding: "utf8",
      timeout: 5000,
    }).trim();
    res.writeHead(message ? 422 : 200);
    return res.end(message);
  }
  res.writeHead(404).end();
});
const browser = await chromium.launch();
try {
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const page = await browser.newPage();
  const origin = `http://127.0.0.1:${server.address().port}`;
  await page.goto(origin);
  const submit = async (value, status) => {
    await page.getByLabel("Name").fill(value);
    const response = page.waitForResponse(origin + "/validate");
    await page.getByRole("button", { name: "Save" }).click();
    expect((await response).status()).toBe(status);
    return (await response).text();
  };
  const alert = page.getByRole("alert");
  // A successful save first makes completion of the failing submit observable.
  await submit("Crab", 200);
  await expect(page.getByRole("status")).toHaveText("Saved");
  const message = await submit("  ", 422);
  await expect(page.getByRole("status")).toHaveCount(0);
  if (process.argv[2] === "base") {
    expect(message).toBe("Invalid");
    await expect(alert).toHaveCount(0);
  } else {
    expect(message).toBe("Name is required");
    await expect(alert).toHaveText(message);
  }
  await submit("Crab", 200);
  await expect(page.getByRole("status")).toHaveText("Saved");
  await expect(alert).toHaveCount(0);
} finally {
  server.close();
  await browser.close();
}
