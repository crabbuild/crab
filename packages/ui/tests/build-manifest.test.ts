import {
  cp,
  mkdir,
  mkdtemp,
  readFile,
  readdir,
  rm,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { build } from "vite";
import { expect, it } from "vitest";
import tailwindcss from "@tailwindcss/vite";

it("CSS generation uses application and entry HTML inputs without browser fixtures", async () => {
  const root = dirname(dirname(fileURLToPath(import.meta.url)));
  const fixture = await mkdtemp(join(root, ".crab-style-source-"));
  try {
    await mkdir(join(fixture, "src"));
    await mkdir(join(fixture, "tests"));
    await cp(join(root, "src/styles"), join(fixture, "src/styles"), {
      recursive: true,
    });
    await writeFile(
      join(fixture, "index.html"),
      '<link rel="stylesheet" href="/src/styles/globals.css"><div class="mt-[31415px]"></div>',
    );
    await writeFile(join(fixture, "src/app.tsx"), '"z-[27182]"');
    await writeFile(join(fixture, "tests/browser.ts"), '"z-[16180]"');
    await build({
      root: fixture,
      configFile: false,
      logLevel: "silent",
      plugins: [tailwindcss()],
    });
    const assets = join(fixture, "dist/assets");
    const sheets = (await readdir(assets)).filter((file) =>
      file.endsWith(".css"),
    );
    const css = (
      await Promise.all(
        sheets.map((file) => readFile(join(assets, file), "utf8")),
      )
    ).join("\n");
    expect({
      application: /z-index:\s*27182/.test(css),
      entry: /margin-top:\s*31415px/.test(css),
      browserFixture: /z-index:\s*16180/.test(css),
    }).toEqual({ application: true, entry: true, browserFixture: false });
  } finally {
    await rm(fixture, { recursive: true, force: true });
  }
});

it("a failed UI build cannot certify assets left by an earlier build", async () => {
  const root = dirname(dirname(fileURLToPath(import.meta.url)));
  const output = await mkdtemp(join(tmpdir(), "crab-ui-failed-build-"));
  try {
    await writeFile(join(output, "index.html"), "old application");
    await expect(
      build({
        root,
        configFile: join(root, "vite.config.ts"),
        logLevel: "silent",
        build: { outDir: output, emptyOutDir: false },
        plugins: [
          {
            name: "qualification-transform-failure",
            enforce: "pre",
            transform() {
              throw new Error("qualification transform failed");
            },
          },
        ],
      }),
    ).rejects.toThrow("qualification transform failed");
    await expect(
      readFile(join(output, ".crab-ui-build.json")),
    ).rejects.toMatchObject({ code: "ENOENT" });
  } finally {
    await rm(output, { recursive: true, force: true });
  }
});
