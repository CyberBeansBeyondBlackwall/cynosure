import { defineConfig } from "@playwright/test";

export default defineConfig({
  testDir: "./e2e",
  outputDir: "../tmp/web-playwright",
  use: {
    baseURL: process.env.CYNOSURE_SYNTHETIC_WEB_URL,
    browserName: "chromium",
  },
});
