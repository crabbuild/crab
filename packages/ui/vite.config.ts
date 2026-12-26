import { defineConfig } from "vite";
import { fileURLToPath } from "node:url";
import tailwindcss from "@tailwindcss/vite";
import pyodide from "pyodide/package.json" with { type: "json" };
import { viteStaticCopy } from "vite-plugin-static-copy";
import { buildManifest } from "./build-manifest";
export default defineConfig({
  plugins: [
    tailwindcss(),
    viteStaticCopy({
      targets: [
        ...["brep", "math", "core"].map((name) => ({
          src: ["LICENSE", "NOTICE"].map(
            (file) => `node_modules/@margoengine/${name}/${file}`,
          ),
          dest: `assets/cad/${name}`,
        })),
        {
          src: "node_modules/web-ifc/LICENSE.md",
          dest: "assets/cad/web-ifc",
        },
        {
          src: [
            "pyodide.asm.mjs",
            "pyodide.asm.wasm",
            "pyodide-lock.json",
            "python_stdlib.zip",
          ].map((name) =>
            fileURLToPath(
              new URL(`./node_modules/pyodide/${name}`, import.meta.url),
            ).replaceAll("\\", "/"),
          ),
          dest: `assets/pyodide-${pyodide.version}`,
        },
      ],
    }),
    buildManifest(),
  ],
  resolve: {
    alias: { "@": fileURLToPath(new URL("./src", import.meta.url)) },
  },
  // Workers load independently of the page. Discover their imports up front
  // so opening a preview cannot invalidate modules in another tab.
  optimizeDeps: {
    entries: ["index.html", "src/**/*worker.ts"],
    exclude: ["pyodide"],
  },
  // Preserve the browser Host and Origin: authenticated development uses Vite
  // as Crab's canonical public origin, including the OIDC callback.
  server: {
    proxy: {
      "/api": { target: "http://127.0.0.1:8788", changeOrigin: false },
      "/-/playground.json": {
        target: "http://127.0.0.1:8788",
        changeOrigin: false,
      },
      "/auth": { target: "http://127.0.0.1:8788", changeOrigin: false },
    },
  },
  worker: { format: "es" },
});
