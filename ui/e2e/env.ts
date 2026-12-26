/*
 *  Copyright 2026 Colliery Software
 *  SPDX-License-Identifier: Apache-2.0
 */

import type { BrowserContext, Locator, Page } from "@playwright/test";

// Wiring from `angreal test ui-e2e` (which stands up its own stack and sets
// these). The defaults let a developer also point the specs at any running
// server — e.g. the compose demo stack (`angreal ui up`).
export const SERVER_URL = process.env.E2E_SERVER_URL ?? "http://localhost:8080";
export const API_KEY = process.env.E2E_API_KEY ?? "clk_dev_ui_bootstrap_key_0001";
export const TENANT = process.env.E2E_TENANT ?? "public";

// Execution IDs the seed harness produced (written to its summary file and
// forwarded by the orchestrator). Empty → the dependent spec skips.
export const INFLIGHT_ID = process.env.E2E_INFLIGHT_EXECUTION_ID ?? "";
export const FAILED_ID = process.env.E2E_FAILED_EXECUTION_ID ?? "";

// Package paths for the upload scenario.
export const VALID_PACKAGE = process.env.E2E_VALID_PACKAGE ?? "";
export const BAD_PACKAGE = process.env.E2E_BAD_PACKAGE ?? "";

const STORAGE_KEY = "cloacina.connection";

/**
 * Pre-seed the SPA's connection into sessionStorage so authenticated specs
 * skip the connect form. AuthContext restores from this key on load without
 * re-validating, so this lands the app authenticated. addInitScript re-runs
 * on every navigation, so it survives reloads of the page. It seeds this
 * page only: a tab that a test opens from a link has its own sessionStorage,
 * and takes the connection from this page as in a served build
 * (CLOACINA-T-1569). `connection` names another key and tenant than those of
 * the lane.
 */
export async function seedConnection(
  page: Page,
  connection: { apiKey: string; tenant: string } = { apiKey: API_KEY, tenant: TENANT },
): Promise<void> {
  await page.addInitScript(
    ([key, value]) => {
      window.sessionStorage.setItem(key, value);
    },
    [STORAGE_KEY, JSON.stringify({ serverUrl: SERVER_URL, ...connection })] as [string, string],
  );
}

/** The health control of the top bar (CLOACINA-T-1542). */
export function healthControl(page: Page): Locator {
  return page.getByTestId("health-control");
}

/** Open the menu of the health control, and give it. */
export async function openHealthMenu(page: Page): Promise<Locator> {
  await healthControl(page).locator(".app-health__trigger").click();
  const menu = healthControl(page).getByRole("menu");
  await menu.waitFor();
  return menu;
}

/** Disconnect this tab from the health menu. */
export async function disconnect(page: Page): Promise<void> {
  const menu = await openHealthMenu(page);
  await menu.getByRole("menuitem", { name: "Disconnect" }).click();
}

/** Cmd-click (Ctrl-click) `target`, and give the tab that opens. */
export async function openInNewTab(context: BrowserContext, target: Locator): Promise<Page> {
  const [tab] = await Promise.all([
    context.waitForEvent("page"),
    target.click({ modifiers: ["ControlOrMeta"], force: true }),
  ]);
  return tab;
}
