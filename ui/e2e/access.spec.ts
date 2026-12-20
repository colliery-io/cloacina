/*
 *  Copyright 2026 Colliery Software
 *  SPDX-License-Identifier: Apache-2.0
 */

import { expect, test, type Page } from "@playwright/test";

import { SERVER_URL, seedConnection } from "./env";

/**
 * CLOACINA-T-1541 — the Access page: API keys, Secrets and Accounts as the
 * tabs of one page, with the tab in the URL. The create, rotate and delete
 * actions of each tab are in tenant-admin.spec.ts, scenarios.spec.ts,
 * wave4-admin.spec.ts and local-auth.spec.ts.
 *
 * Requires `angreal test ui-e2e` or the demo stack (`angreal ui up`), which
 * seed `acme:clk_demo_acme_key_0002:admin`.
 */
const ACME_ADMIN_KEY = process.env.E2E_ACME_ADMIN_KEY ?? "clk_demo_acme_key_0002";
const ACME_TENANT = "acme";

const TABS = ["API keys", "Secrets", "Accounts"];

/** Exactly one tab is selected, and it is `name`. */
async function expectTab(page: Page, name: string) {
  for (const tab of TABS) {
    await expect(page.getByRole("tab", { name: tab, exact: true })).toHaveAttribute(
      "aria-selected",
      tab === name ? "true" : "false",
    );
  }
  await expect(page.getByRole("tabpanel")).toHaveCount(1);
}

test("the Access page has three tabs, and the tab is in the URL @smoke", async ({ page }) => {
  await seedConnection(page);

  // The first tab has no query.
  await page.goto("/access");
  await expect(page.getByRole("heading", { name: "Access", exact: true })).toBeVisible();
  for (const old of ["API Keys", "Secrets", "Local accounts"]) {
    await expect(page.getByRole("heading", { name: old, exact: true })).toHaveCount(0);
  }
  await expect(page.getByRole("tab")).toHaveText(TABS);
  await expectTab(page, "API keys");
  await expect(page.getByRole("button", { name: "+ Create key" })).toBeVisible();

  // The sidebar has one link for the three old pages.
  const nav = page.getByRole("navigation", { name: "Main" });
  await expect(nav.getByRole("link", { name: "Access", exact: true })).toHaveAttribute(
    "aria-current",
    "page",
  );
  for (const old of ["API Keys", "Secrets", "Accounts"]) {
    await expect(nav.getByRole("link", { name: old, exact: true })).toHaveCount(0);
  }

  // A click on a tab changes the URL, and a reload keeps the tab.
  await page.getByRole("tab", { name: "Secrets", exact: true }).click();
  await expect(page).toHaveURL(/\/access\?tab=secrets$/);
  await expectTab(page, "Secrets");
  await expect(page.getByText("Create secret")).toBeVisible();
  await expect(page.getByRole("button", { name: "+ Create key" })).toHaveCount(0);
  await page.reload();
  await expect(page).toHaveURL(/\/access\?tab=secrets$/);
  await expectTab(page, "Secrets");
  await expect(page.getByText("Create secret")).toBeVisible();

  await page.getByRole("tab", { name: "Accounts", exact: true }).click();
  await expect(page).toHaveURL(/\/access\?tab=accounts$/);
  await expectTab(page, "Accounts");
  await expect(page.getByText("Create account")).toBeVisible();
  await page.reload();
  await expect(page).toHaveURL(/\/access\?tab=accounts$/);
  await expectTab(page, "Accounts");
  await expect(page.getByText("Create account")).toBeVisible();

  // Back opens the tab before.
  await page.goBack();
  await expect(page).toHaveURL(/\/access\?tab=secrets$/);
  await expectTab(page, "Secrets");

  await page.getByRole("tab", { name: "API keys", exact: true }).click();
  await expect(page).toHaveURL(/\/access$/);
  await expectTab(page, "API keys");
  await expect(page.getByRole("button", { name: "+ Create key" })).toBeVisible();
});

test("the old paths open the matching tab of the Access page", async ({ page }) => {
  await seedConnection(page);

  const cases: Array<[string, RegExp, string]> = [
    ["/keys", /\/access$/, "API keys"],
    ["/secrets", /\/access\?tab=secrets$/, "Secrets"],
    ["/accounts", /\/access\?tab=accounts$/, "Accounts"],
  ];
  for (const [from, url, tab] of cases) {
    await page.goto(from);
    await expect(page).toHaveURL(url);
    await expect(page.getByRole("heading", { name: "Access", exact: true })).toBeVisible();
    await expectTab(page, tab);
  }
});

test("a key of the role read gets no create, rotate, delete or revoke on any tab", async ({
  page,
}) => {
  // The acme tenant-admin mints a read key through the API.
  const minted = await page.request.post(`${SERVER_URL}/v1/tenants/${ACME_TENANT}/keys`, {
    headers: { Authorization: `Bearer ${ACME_ADMIN_KEY}` },
    data: { name: `e2e-read-${Date.now()}`, role: "read" },
  });
  expect(minted.status()).toBe(201);
  const readKey = (await minted.json()).key as string;

  // Connect with the read key. The connect form reads the role from the server.
  await page.goto("/connect");
  await page.getByLabel("Server URL").fill(SERVER_URL);
  await page.getByLabel("API key").fill(readKey);
  await page.getByLabel("Tenant").fill(ACME_TENANT);
  await page.getByRole("button", { name: "Connect" }).click();
  await expect(page.getByRole("heading", { name: "Overview" })).toBeVisible();

  // API keys: no create button in the header, and no revoke.
  await page.getByRole("link", { name: "Access", exact: true }).click();
  await expect(page).toHaveURL(/\/access$/);
  await expectTab(page, "API keys");
  await expect(page.getByText("Loading keys…")).toHaveCount(0);
  await expect(page.getByRole("button", { name: "+ Create key" })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Revoke" })).toHaveCount(0);

  // Secrets: the alert, with no create form, rotate or delete.
  await page.getByRole("tab", { name: "Secrets", exact: true }).click();
  await expect(page.getByText("You need admin access to manage secrets.")).toBeVisible();
  await expect(page.getByText("Loading secrets…")).toHaveCount(0);
  await expect(page.getByText("Create secret")).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Create", exact: true })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Rotate" })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Delete" })).toHaveCount(0);

  // Accounts: the alert, with no create form, password reset or disable.
  await page.getByRole("tab", { name: "Accounts", exact: true }).click();
  await expect(page.getByText("You need admin access to manage accounts.")).toBeVisible();
  await expect(page.getByText("Loading accounts…")).toHaveCount(0);
  await expect(page.getByText("Create account")).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Create", exact: true })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Reset password" })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Disable" })).toHaveCount(0);

  // The role holds across a reload on a tab.
  await page.reload();
  await expectTab(page, "Accounts");
  await expect(page.getByText("You need admin access to manage accounts.")).toBeVisible();
  await expect(page.getByText("Create account")).toHaveCount(0);
});
