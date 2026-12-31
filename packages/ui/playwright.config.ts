import { defineConfig } from "@playwright/test";

const ci = !!process.env.CI;

export default defineConfig({
  testDir: "./tests/browser",
  testMatch: "**/*.e2e.ts",
  forbidOnly: true,
  ...(ci && {
    workers: 2,
    timeout: 90_000,
    expect: { timeout: 15_000 },
  }),
  reporter: "list",
  outputDir: "node_modules/.cache/browser-tests",
  use: {
    baseURL: "http://127.0.0.1:5175",
    trace: "retain-on-failure",
    screenshot: "only-on-failure",
  },
  webServer: {
    // Browser routing disables HTTP caching. Build once per CI shard to avoid
    // reloading the entire development module graph on every navigation.
    command: ci
      ? "npm exec -- vite build --config tests/browser/preview.config.ts && npm exec -- vite preview --config tests/browser/preview.config.ts --host 127.0.0.1 --port 5175 --strictPort"
      : "npm run dev -- --port 5175 --strictPort",
    timeout: ci ? 300_000 : 60_000,
    url: "http://127.0.0.1:5175",
  },
});
