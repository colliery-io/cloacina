/*
 *  Copyright 2026 Colliery Software
 *  SPDX-License-Identifier: Apache-2.0
 */

import { existsSync, readFileSync } from "node:fs";
import path from "node:path";

import { expect, test, type Locator, type Page } from "@playwright/test";

import { DOCS_PY_PACKAGE, upload } from "./docs-packages";
import { API_KEY, SERVER_URL, TENANT, VALID_PACKAGE, seedConnection } from "./env";

/**
 * CLOACINA-T-1617: the workflow page shows why a package is still pending
 * (`pending_reason` of the workflow detail, CLOACINA-T-1604), as a "Pending"
 * alert under the header. A package with no reason shows no such alert.
 *
 * CLOACINA-T-1636: the alert shows the reason as a sentence, with the command
 * in the mono face. A package whose first version is pending is in the
 * Workflows list, and its page opens from there.
 *
 * CLOACINA-T-1659: the link of the upload page has the package id. The page it
 * opens shows the package name, and Delete removes the package. A package with
 * no build has no Run and no Pause, and its kind can be not known yet.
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
/** A package that is a graph and no workflow. The lane packs it for the seed. */
const GRAPH_PACKAGE = "demo-py-graph";
const GRAPH_ARCHIVE = VALID_PACKAGE
  ? path.join(path.dirname(VALID_PACKAGE), `${GRAPH_PACKAGE}.cloacina`)
  : "";
const ACME_WORKFLOWS = `${SERVER_URL}/v1/tenants/${ACME_TENANT}/workflows`;
const ACME_AUTH = { Authorization: `Bearer ${ACME_ADMIN_KEY}` };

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

/** Upload `archive` to the tenant `acme`. No compiler builds its packages: the
 *  package stays pending. */
async function uploadToAcme(page: Page, name: string, archive: string) {
  const uploaded = await page.request.post(ACME_WORKFLOWS, {
    headers: ACME_AUTH,
    multipart: {
      file: {
        name: `${name}.cloacina`,
        mimeType: "application/octet-stream",
        buffer: readFileSync(archive),
      },
    },
  });
  expect(uploaded.status(), await uploaded.text()).toBe(201);
}

/** Remove the package from the tenant `acme`, when it is there. */
async function removeFromAcme(page: Page, name: string) {
  const removed = await page.request.delete(`${ACME_WORKFLOWS}/${name}/${FIRST_VERSION}`, {
    headers: ACME_AUTH,
  });
  expect([200, 404], await removed.text()).toContain(removed.status());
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
  await uploadToAcme(page, FIRST_PACKAGE, DOCS_PY_PACKAGE);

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
    await removeFromAcme(page, FIRST_PACKAGE);
  }
});

test("the page after an upload shows the package name, and Delete removes the package", async ({
  page,
}) => {
  test.skip(!DOCS_PY_PACKAGE, "no docs packages provided by the harness");
  await seedConnection(page, { apiKey: ACME_ADMIN_KEY, tenant: ACME_TENANT });
  await upload(page, DOCS_PY_PACKAGE);
  try {
    await page.getByRole("link", { name: "View", exact: true }).click();
    await expect(page).toHaveURL(/\/workflows\/[0-9a-f-]{36}$/);

    await expect(page.getByRole("heading", { level: 1 })).toHaveText(new RegExp(`^${FIRST_PACKAGE}`));
    await expect(page.locator(".app-crumbs__item--current")).toHaveText(
      new RegExp(`^${FIRST_PACKAGE}`),
    );
    // Nothing can run yet.
    await expect(page.getByRole("button", { name: "Delete" })).toBeVisible();
    await expect(page.getByRole("button", { name: /Run|Pause|Resume/ })).toHaveCount(0);

    await page.getByRole("button", { name: "Delete" }).click();
    const dialog = page.getByRole("dialog");
    await expect(dialog).toContainText(`Delete ${FIRST_PACKAGE} v${FIRST_VERSION}?`);
    await dialog.getByRole("button", { name: "Delete" }).click();
    await expect(page).toHaveURL(/\/workflows$/);
    const gone = await page.request.get(`${ACME_WORKFLOWS}/${FIRST_PACKAGE}`, {
      headers: ACME_AUTH,
    });
    expect(gone.status(), await gone.text()).toBe(404);
  } finally {
    await removeFromAcme(page, FIRST_PACKAGE);
  }
});

test("a built package keeps Run and Pause on the page of its id", async ({ page }) => {
  const list = await page.request.get(`${SERVER_URL}/v1/tenants/${TENANT}/workflows/${PACKAGE}`, {
    headers: { Authorization: `Bearer ${API_KEY}` },
  });
  const { id } = await list.json();
  await seedConnection(page);
  await page.goto(`/workflows/${id}`);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText(new RegExp(`^${PACKAGE}`));
  await expect(page.getByRole("button", { name: "Run", exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: /Pause/ })).toBeVisible();
});

test("a graph package with no build has the mark that its kind is not known", async ({ page }) => {
  test.skip(!existsSync(GRAPH_ARCHIVE), "no graph package provided by the harness");
  await uploadToAcme(page, GRAPH_PACKAGE, GRAPH_ARCHIVE);
  try {
    await seedConnection(page, { apiKey: ACME_ADMIN_KEY, tenant: ACME_TENANT });
    await page.goto("/workflows");
    const row = page.getByRole("row").filter({ hasText: GRAPH_PACKAGE });
    await expect(row.locator(".cl-pill", { hasText: /^pending$/ })).toBeVisible();
    await expect(row.locator(".cl-pill", { hasText: /^kind not known yet$/ })).toBeVisible();
  } finally {
    await removeFromAcme(page, GRAPH_PACKAGE);
  }
});
