/*
 *  Copyright 2026 Colliery Software
 *  SPDX-License-Identifier: Apache-2.0
 */

import { expect, test, type Page } from "@playwright/test";

import { TENANT, seedConnection } from "./env";

/**
 * CLOACINA-T-1665: a package that built and did not load is marked in the
 * Workflows list and on its page, with the reason. A loaded package has no
 * mark.
 *
 * Each package of the lane loads. So the tests put the load state into the
 * answers of the server.
 */

const PACKAGE = "demo-slow-rust";
const REASON = "the reactor subscriptions of workflow 'demo_slow_workflow' were not written";
const FAILED = { load_status: "failed", load_error: REASON };

/** Marks the load of the package as failed, in the list and in the detail. */
async function failLoad(page: Page) {
  const workflows = `**/v1/tenants/${TENANT}/workflows`;
  await page.route(`${workflows}/${PACKAGE}`, async (route) => {
    const response = await route.fetch();
    await route.fulfill({
      response,
      json: { ...(await response.json()), ...FAILED, not_loaded_reason: REASON },
    });
  });
  await page.route(`${workflows}?*`, async (route) => {
    const response = await route.fetch();
    const body = await response.json();
    for (const item of body.items) {
      if (item.package_name === PACKAGE) {
        Object.assign(item, FAILED);
      }
    }
    await route.fulfill({ response, json: body });
  });
}

test("a package whose load failed has a mark in the list and the reason on its page", async ({
  page,
}) => {
  await failLoad(page);
  await seedConnection(page);
  await page.goto("/workflows");

  const row = page.getByRole("row").filter({ hasText: PACKAGE });
  await expect(row.locator(".cl-pill", { hasText: /^not loaded$/ })).toBeVisible();
  await row.getByRole("link", { name: PACKAGE }).click();

  const alert = page
    .getByRole("alert")
    .filter({ has: page.locator(".cl-alert__title", { hasText: /^Not loaded$/ }) });
  await expect(alert).toHaveCount(1);
  await expect(alert).toContainText(REASON);
  // The page polls the workflow, so a request can still be in the route when
  // the test ends; without this its error lands on the next test.
  await page.unrouteAll({ behavior: "ignoreErrors" });
});

test("a loaded package has no mark", async ({ page }) => {
  await seedConnection(page);
  await page.goto("/workflows");
  const row = page.getByRole("row").filter({ hasText: PACKAGE });
  await expect(row).toHaveCount(1);
  await expect(row.locator(".cl-pill", { hasText: /^(not loaded|loading)$/ })).toHaveCount(0);
});
