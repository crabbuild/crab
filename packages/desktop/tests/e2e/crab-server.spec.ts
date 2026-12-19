import { _electron as electron, expect, test, type ElectronApplication } from "@playwright/test";
import { mkdtempSync, rmSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { packagedExecutable } from "./packaged-app";

test("bundled Crab Server screens preserve cookies, writes and sign-in redirects without Desktop IPC", async () => {
  test.setTimeout(90_000);
  const root = mkdtempSync(join(tmpdir(), "crab-server-"));
  // Only provide the API. The package must supply all HTML and scripts.
  const server = createServer(async (request, response) => {
    if (request.url === "/api/session") {
      response.writeHead(200, { "Content-Type": "application/json", "Set-Cookie": "fixture=ok; HttpOnly; Path=/" });
      response.end(JSON.stringify({ authenticated: false, mode: "github" }));
    } else if (request.url?.startsWith("/auth/login?")) {
      response.writeHead(302, { Location: "/-/repositories?returned=1" }).end();
    } else if (request.url === "/api/echo") {
      let body = "";
      for await (const chunk of request) body += chunk;
      response.end(JSON.stringify({ body, cookie: request.headers.cookie, origin: request.headers.origin }));
    } else response.writeHead(404).end();
  });
  let app: ElectronApplication | undefined;
  try {
    await new Promise<void>(resolve => server.listen(0, "127.0.0.1", resolve));
    const address = server.address();
    if (!address || typeof address === "string") throw new Error("No server address");
    const origin = "http://127.0.0.1:" + address.port;
    app = await electron.launch({ executablePath: packagedExecutable(), args: ["--user-data-dir=" + root] });
    const desktop = await app.firstWindow();
    const button = (name: string) => desktop.getByRole("button", { name, exact: true });
    await button("Skip").click();
    await button("No thanks").click();
    await button("Crab Server").click();
    await desktop.getByLabel("Server address", { exact: true }).fill(origin);
    const pending = app.waitForEvent("window");
    await button("Repositories").click();
    const screen = await pending;
    const signIn = screen.getByRole("link", { name: "Continue with GitHub" });
    await expect(signIn).toBeVisible();
    expect(await screen.evaluate(() => typeof window.crab)).toBe("undefined");
    expect(await screen.evaluate(async () => {
      const response = await fetch("/api/echo", { method: "POST", body: "demo" });
      return response.json();
    })).toEqual({ body: "demo", cookie: "fixture=ok", origin });
    await signIn.click();
    await expect(screen).toHaveURL(origin + "/-/repositories?returned=1");
    await expect(signIn).toBeVisible();
  } finally {
    await app?.close();
    server.close();
    rmSync(root, { recursive: true, force: true });
  }
});
