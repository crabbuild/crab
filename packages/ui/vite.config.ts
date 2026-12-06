import { defineConfig } from "vite";
import { fileURLToPath } from "node:url";
import tailwindcss from "@tailwindcss/vite";
import { buildManifest } from "./build-manifest";
export default defineConfig({
  plugins: [tailwindcss(), buildManifest()],
  resolve: {
    alias: { "@": fileURLToPath(new URL("./src", import.meta.url)) },
  },
  // Pre-bundle the worker and chart runtimes so first use in dev doesn't
  // reload the page and discard the user's current query or dataset view.
  optimizeDeps: {
    include: [
      "sql.js",
      "web-tree-sitter",
      "vega",
      "vega-interpreter",
      "vega-lite",
    ],
  },
  // Preserve the browser Host and Origin: authenticated development uses Vite
  // as Crab's canonical public origin, including the OIDC callback.
  server: {
    proxy: {
      "/api": { target: "http://127.0.0.1:8788", changeOrigin: false },
      "/auth": { target: "http://127.0.0.1:8788", changeOrigin: false },
    },
  },
  worker: { format: "es" },
});
