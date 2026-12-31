import { expect, test } from "@playwright/test";
import type { mount } from "./fork-lifecycle-harness";
type Harness = ReturnType<typeof mount>;
for (const kind of ["mutation", "fork"] as const)
  for (const scope of ["route", "account"] as const)
    for (const status of [401, 200] as const)
      test(`${kind} ignores ${scope} response ${status} released before passive disposal`, async ({
        page,
      }) => {
        await page.route("**/api/**", (route) =>
          route.fulfill({
            json:
              new URL(route.request().url()).pathname === "/api/session"
                ? { authenticated: true, mode: "local", csrf: "csrf" }
                : { repositories: [] },
          }),
        );
        await page.goto("/-/repositories");
        await page.evaluate(
          async ({ kind, scope, status, path }) => {
            const module = (await import(path)) as { mount: typeof mount };
            Reflect.set(
              window,
              "transitionHarness",
              module.mount(kind, scope, status),
            );
          },
          {
            kind,
            scope,
            status,
            path: process.env.CI
              ? "/fork-lifecycle-harness.js"
              : "/tests/browser/fork-lifecycle-harness.tsx",
          },
        );
        const read = () =>
          page.evaluate(() =>
            (Reflect.get(window, "transitionHarness") as Harness).read(),
          );
        const harness = page.getByRole("region", {
          name: "Transition lifecycle harness",
        });
        await expect.poll(async () => (await read()).ready).toBe(true);
        await harness.getByRole("button", { name: "Send old request" }).click();
        await expect.poll(async () => (await read()).sent).toBe(true);
        await harness.getByRole("button", { name: "Switch owner" }).click();
        await expect.poll(async () => (await read()).finished).toBe(true);
        const result = await read();
        expect(result.releasedBeforePassive).toBe(true);
        expect(result.expired).toBe(0);
        expect(result.callbacks).toBe(0);
        await page.evaluate(() =>
          (Reflect.get(window, "transitionHarness") as Harness).dispose(),
        );
      });
