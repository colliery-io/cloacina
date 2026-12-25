/*
 *  Copyright 2026 Colliery Software
 *  SPDX-License-Identifier: Apache-2.0
 */

import { expect, test, type Locator, type Page } from "@playwright/test";

import { TENANT, seedConnection } from "./env";

/**
 * CLOACINA-T-1617: the workflow page shows why a package is still pending
 * (`pending_reason` of the workflow detail, CLOACINA-T-1604), as a "Pending"
 * alert under the header. A package with no reason shows no such alert.
 *
 * The server gives the reason only after a package has waited one minute for
 * a compiler, and each package of the lane is built. So the first test adds
 * the reason to the server's answer for the seeded package.
 */

const PACKAGE = "demo-slow-rust";
const DETAIL = `**/v1/tenants/${TENANT}/workflows/${PACKAGE}`;
const REASON =
  "no compiler has built this package in 3 minutes. A compiler builds the packages of one " +
  "tenant: make sure that a compiler runs for tenant 'public' (cloacinactl compiler start).";

/** The alert with the title "Pending". */
function pendingAlert(page: Page): Locator {
  return page
    .getByRole("alert")
    .filter({ has: page.locator(".cl-alert__title", { hasText: /^Pending$/ }) });
}

test("a pending package shows the reason of the server", async ({ page }) => {
  await page.route(DETAIL, async (route) => {
    const response = await route.fetch();
    await route.fulfill({
      response,
      json: { ...(await response.json()), build_status: "pending", pending_reason: REASON },
    });
  });
  await seedConnection(page);
  await page.goto(`/workflows/${PACKAGE}`);

  await expect(pendingAlert(page)).toHaveCount(1);
  await expect(pendingAlert(page)).toContainText(REASON);
  // The page polls the workflow, so a request can still be in the route when
  // the test ends; without this its error lands on the next test.
  await page.unrouteAll({ behavior: "ignoreErrors" });
});

test("a package with no pending reason shows no alert", async ({ page }) => {
  // The app is at `/workflows/{name}` too, so match the path of the API.
  const detail = page.waitForResponse(
    (r) => new URL(r.url()).pathname === `/v1/tenants/${TENANT}/workflows/${PACKAGE}` && r.ok(),
  );
  await seedConnection(page);
  await page.goto(`/workflows/${PACKAGE}`);

  // The built package of the lane has no reason.
  expect((await (await detail).json()).pending_reason ?? null).toBeNull();
  await expect(page.getByRole("heading", { name: PACKAGE })).toBeVisible();
  await expect(page.getByRole("tablist", { name: "Workflow views" })).toBeVisible();
  await expect(pendingAlert(page)).toHaveCount(0);
});
