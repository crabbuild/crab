import { defineConfig, mergeConfig } from "vite";
import app from "../../vite.config";

// Keep the dynamically imported test harness out of the server's embedded UI.
export default mergeConfig(
  app,
  defineConfig({
    build: {
      outDir: "node_modules/.cache/browser-preview",
      rollupOptions: {
        input: ["index.html", "tests/browser/fork-lifecycle-harness.tsx"],
        preserveEntrySignatures: "strict",
        output: { entryFileNames: "[name].js" },
      },
    },
  }),
);
