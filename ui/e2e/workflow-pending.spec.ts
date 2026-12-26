/*
 *  Copyright 2026 Colliery Software
 *  SPDX-License-Identifier: Apache-2.0
 */

import { readFileSync } from "node:fs";

import { expect, test, type Locator, type Page } from "@playwright/test";

import { DOCS_PY_PACKAGE } from "./docs-packages";
import { SERVER_URL, TENANT, seedConnection } from "./env";

/**
 * CLOACINA-T-1617: the workflow page shows why a package is still pending
 * (`pending_reason` of the workflow detail, CLOACINA-T-1604), as a "Pending"
 * alert under the header. A package with no reason shows no such alert.
 *
 * CLOACINA-T-1636: the alert shows the reason as a sentence, with the command
 * in the mono face. A package whose first version is pending is in the
 * Workflows list, and its page opens from there.
 *
 * The server gives the reason only after a package has waited one minute for
 * a compiler. So the tests add the reason to the server's answer.
 */

const PACKAGE = "demo-slow-rust";
/** The reason as the server writes it, for a terminal. */
const reasonOf = (tenant: string) =>
  "no compiler has built this package in 3 minutes. A compiler builds the packages of one " +
  `tenant: make sure that a compiler runs for tenant '${tenant}' ` +
  `(\`cloacinactl compiler start --tenant-schema ${tenant}\`).`;
/** The same reason as the page shows it. */
const shownReasonOf = (tenant: string) =>
  "No compiler has built this package in 3 minutes. A compiler builds the packages of one " +
  `tenant: make sure that a compiler runs for tenant '${tenant}' ` +
  `(cloacinactl compiler start --tenant-schema ${tenant}).`;

// The lane seeds this tenant and its admin key, and starts no compiler for it.
const ACME_ADMIN_KEY = process.env.E2E_ACME_ADMIN_KEY ?? "clk_demo_acme_key_0002";
const ACME_TENANT = "acme";
const FIRST_PACKAGE = "demo-py-workflow";
const FIRST_VERSION = "0.1.0";

/** The alert with the title "Pending". */
function pendingAlert(page: Page): Locator {
  return page
    .getByRole("alert")
    .filter({ has: page.locator(".cl-alert__title", { hasText: /^Pending$/ }) });
}

/** Add `pending_reason` to each answer of the detail route `url`. */
async function addReason(page: Page, url: string, tenant: string) {
  await page.route(url, async (route) => {
    const response = await route.fetch();
    await route.fulfill({
      response,
      json: {
        ...(await response.json()),
        build_status: "pending",
        pending_reason: reasonOf(tenant),
      },
    });
  });
}

/** The alert has the reason as a sentence, and the command in the mono face. */
async function expectReason(page: Page, tenant: string) {
  await expect(pendingAlert(page)).toHaveCount(1);
  await expect(pendingAlert(page)).toContainText(shownReasonOf(tenant));
  await expect(pendingAlert(page)).not.toContainText("`");
  await expect(pendingAlert(page).locator(".app-mono")).toHaveText(
    `cloacinactl compiler start --tenant-schema ${tenant}`,
  );
}

test("a pending package shows the reason of the server as a sentence", async ({ page }) => {
  await addReason(page, `**/v1/tenants/${TENANT}/workflows/${PACKAGE}`, TENANT);
  await seedConnection(page);
  await page.goto(`/workflows/${PACKAGE}`);

  await expectReason(page, TENANT);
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

test("a package whose first version is pending is in the list, and its page opens from there", async ({
  page,
}) => {
  test.skip(!DOCS_PY_PACKAGE, "no docs packages provided by the harness");
  const workflows = `${SERVER_URL}/v1/tenants/${ACME_TENANT}/workflows`;
  const auth = { Authorization: `Bearer ${ACME_ADMIN_KEY}` };

  // No compiler builds the packages of this tenant: the package stays pending.
  const uploaded = await page.request.post(workflows, {
    headers: auth,
    multipart: {
      file: {
        name: `${FIRST_PACKAGE}.cloacina`,
        mimeType: "application/octet-stream",
        buffer: readFileSync(DOCS_PY_PACKAGE),
      },
    },
  });
  expect(uploaded.status(), await uploaded.text()).toBe(201);

  try {
    await addReason(page, `**/v1/tenants/${ACME_TENANT}/workflows/${FIRST_PACKAGE}`, ACME_TENANT);
    await seedConnection(page, { apiKey: ACME_ADMIN_KEY, tenant: ACME_TENANT });
    await page.goto("/workflows");

    // The row has the build state, and no action: nothing can run yet.
    const row = page.getByRole("row").filter({ hasText: FIRST_PACKAGE });
    await expect(row).toHaveCount(1);
    await expect(row.locator(".cl-pill", { hasText: /^pending$/ })).toBeVisible();
    await expect(row.getByRole("button")).toHaveCount(0);

    // The row opens the page by the package name.
    await row.getByRole("link", { name: FIRST_PACKAGE }).click();
    await expect(page).toHaveURL(new RegExp(`/workflows/${FIRST_PACKAGE}$`));
    await expect(page.getByRole("heading", { name: FIRST_PACKAGE })).toBeVisible();
    await expectReason(page, ACME_TENANT);
    // The list beside the page has the package too.
    await expect(
      page.getByTestId("list-pane").locator(`a.app-pane__row[href="/workflows/${FIRST_PACKAGE}"]`),
    ).toHaveAttribute("aria-current", "page");
  } finally {
    await page.unrouteAll({ behavior: "ignoreErrors" });
    // Leave the tenant with no package, as the other specs expect it.
    const removed = await page.request.delete(`${workflows}/${FIRST_PACKAGE}/${FIRST_VERSION}`, {
      headers: auth,
    });
    expect(removed.status(), await removed.text()).toBe(200);
  }
});
