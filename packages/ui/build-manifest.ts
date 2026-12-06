import { createHash } from "node:crypto";
import { lstat, readFile, readdir, writeFile } from "node:fs/promises";
import { join, resolve } from "node:path";
import type { Plugin } from "vite";

const inputs = [
  "packages/ui/src",
  "packages/ui/.npmrc",
  "packages/ui/index.html",
  "packages/ui/package.json",
  "packages/ui/package-lock.json",
  "packages/ui/tsconfig.json",
  "packages/ui/vite.config.ts",
  "packages/ui/build-manifest.ts",
  "packages/web/crab.optimized.svg",
];
const manifest = ".crab-ui-build.json";

async function hashes(root: string, paths: string[]) {
  const files: Record<string, string> = {};
  async function visit(path: string) {
    const full = join(root, path);
    const stat = await lstat(full);
    if (stat.isSymbolicLink())
      throw new Error(`Build input cannot be a symlink: ${path}`);
    if (stat.isDirectory()) {
      for (const child of (await readdir(full)).sort())
        await visit(join(path, child));
    } else if (stat.isFile()) {
      files[path.split("\\").join("/")] = createHash("sha256")
        .update(await readFile(full))
        .digest("hex");
    } else throw new Error(`Unsupported build input: ${path}`);
  }
  for (const path of paths) await visit(path);
  return Object.fromEntries(
    Object.entries(files).sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)),
  );
}

export function buildManifest(): Plugin {
  let root: string;
  let output: string;
  let captured: Record<string, string>;
  return {
    name: "crab-ui-build-identity",
    apply: "build",
    configResolved(config) {
      root = resolve(config.root, "../..");
      output = resolve(config.root, config.build.outDir);
    },
    async buildStart() {
      captured = await hashes(root, inputs);
    },
    // closeBundle also runs after failed builds. Bind inputs only after Rollup
    // has successfully written the output, so old assets cannot be certified.
    writeBundle: {
      order: "post",
      sequential: true,
      async handler() {
        if ((await lstat(output)).isSymbolicLink())
          throw new Error("Frontend output directory cannot be a symlink.");
        const current = await hashes(root, inputs);
        if (JSON.stringify(current) !== JSON.stringify(captured))
          throw new Error(
            "UI inputs changed during the build. Rebuild before embedding the application.",
          );
        const assets = await hashes(
          output,
          (await readdir(output)).filter((name) => name !== manifest),
        );
        await writeFile(
          join(output, manifest),
          JSON.stringify({ schema: 1, inputs: captured, assets }) + "\n",
        );
      },
    },
  };
}
