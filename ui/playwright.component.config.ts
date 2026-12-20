/*
 *  Copyright 2026 Colliery Software
 *  SPDX-License-Identifier: Apache-2.0
 */

import { defineConfig, devices } from "@playwright/test";

/**
 * Playwright config for the component tests (CLOACINA-T-1532): no server, no
 * database. `trunk serve` builds the UI with the `e2e-fixtures` feature,
 * which adds test pages (e.g. /e2e/markdown), into its own dist dir.
 *
 *   npx playwright test -c playwright.component.config.ts
 */
const PORT = 4180;

export default defineConfig({
  testDir: "./e2e-component",
  fullyParallel: false,
  workers: 1,
  forbidOnly: !!process.env.CI,
  retries: process.env.CI ? 1 : 0,
  timeout: 60_000,
  expect: { timeout: 15_000 },
  reporter: "list",
  use: {
    baseURL: `http://127.0.0.1:${PORT}`,
    headless: true,
    screenshot: "only-on-failure",
  },
  webServer: {
    command: `trunk serve --features e2e-fixtures --dist dist-e2e --port ${PORT} --no-autoreload`,
    url: `http://127.0.0.1:${PORT}/e2e/markdown`,
    reuseExistingServer: !process.env.CI,
    // The first build compiles the whole UI.
    timeout: 900_000,
  },
  projects: [{ name: "chromium", use: { ...devices["Desktop Chrome"] } }],
});
