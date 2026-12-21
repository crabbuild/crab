import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import path from "node:path";

export default defineConfig({
  base: "./",
  plugins: [react()],
  resolve: {
    dedupe: ["vega", "vega-lite", "vega-interpreter"],
    alias: {
      "@": path.resolve(__dirname, "src"),
    },
  },
  build: {
    outDir: "dist",
    license: { fileName: "THIRD-PARTY-LICENSES.md" },
    emptyOutDir: true,
    target: ["chrome120", "safari16.4"],
    rolldownOptions: {
      output: {
        codeSplitting: {
          // Keep Vite's shared preload helper out of the editor chunk.
          // Otherwise every dynamic import pulls Monaco into startup.
          groups: [{ name: "monaco", includeDependenciesRecursively: false, test: /[\\/]node_modules[\\/]monaco-editor[\\/]/ }],
        },
      },
    },
  },
  server: {
    fs: {allow: [__dirname, path.resolve(__dirname, "../workflow-results"), path.resolve(__dirname, "../../crates/crab-workflow/assets")]},
    port: 5173,
    strictPort: true,
  },
});
