import { devices, defineConfig } from "@playwright/test";

const baseURL = "http://127.0.0.1:4173/subpath/";
export default defineConfig({
  testDir: "./tests",
  testMatch: "**/*.spec.ts",
  reporter: "line",
  use: { baseURL, trace: "retain-on-failure" },
  projects: [
    { name: "desktop-chromium", use: { ...devices["Desktop Chrome"], viewport: { width: 1440, height: 1000 } } },
    { name: "mobile-chromium", use: { ...devices["Pixel 7"] } },
  ],
  webServer: {
    command: "pnpm exec vite preview --host 127.0.0.1 --port 4173 --strictPort --base=/subpath/",
    url: baseURL,
  },
});
