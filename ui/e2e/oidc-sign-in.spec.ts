/*
 *  Copyright 2026 Colliery Software
 *  SPDX-License-Identifier: Apache-2.0
 */

import { expect, test, type APIRequestContext, type Page } from "@playwright/test";

import { SERVER_URL, disconnect } from "./env";

/**
 * CLOACINA-T-1644: a sign-in through an OIDC identity provider, from the
 * connect screen to Disconnect, with no answer made in the browser.
 *
 * The lane starts Dex (`.angreal/dex-config.yaml`) and gives its server the
 * OIDC settings. The allowlist of the lane maps the user of Dex to two
 * tenants: `public` with the role `write`, and `acme` with the role `read`.
 *
 * The test moves the clock of the tab 10 minutes to make the refresh timer
 * run. The call that the timer makes, `POST /v1/auth/memberships`, goes to
 * the server (CLOACINA-A-0027).
 */

const DEX_USER = process.env.E2E_OIDC_USER ?? "alice@acme.com";
const DEX_PASSWORD = process.env.E2E_OIDC_PASSWORD ?? "password";

type Stored = { label: string; apiKey: string; tenant: string; role?: string; mintedBy?: string };

async function storedConnections(page: Page): Promise<Stored[]> {
  return page.evaluate(
    () => JSON.parse(window.sessionStorage.getItem("cloacina.connections") ?? "[]") as Stored[],
  );
}

/** The key that the tab holds for each tenant. */
async function keysByTenant(page: Page): Promise<Record<string, string>> {
  const out: Record<string, string> = {};
  for (const c of await storedConnections(page)) {
    out[c.tenant] = c.apiKey;
  }
  return out;
}

/** What the server says about a key: the status, the tenant and the role. */
async function whoami(
  request: APIRequestContext,
  key: string,
): Promise<{ status: number; tenant?: string; role?: string; isAdmin?: boolean }> {
  const res = await request.get(`${SERVER_URL}/v1/auth/whoami`, {
    headers: { Authorization: `Bearer ${key}` },
  });
  if (!res.ok()) {
    return { status: res.status() };
  }
  const body = (await res.json()) as { tenant_id?: string; role?: string; is_admin?: boolean };
  return { status: res.status(), tenant: body.tenant_id, role: body.role, isAdmin: body.is_admin };
}

/** Start the sign-in on the connect screen, and sign in at Dex. */
async function signInThroughDex(page: Page): Promise<void> {
  await page.goto("/connect");
  await page.getByLabel("Server URL").fill(SERVER_URL);
  await page.getByText("SSO", { exact: true }).click();
  await page.getByRole("button", { name: "Continue with SSO" }).click();

  // The login page of Dex.
  await expect(page).toHaveURL(/\/dex\/auth/);
  await page.locator('input[name="login"]').fill(DEX_USER);
  await page.locator('input[name="password"]').fill(DEX_PASSWORD);
  await page.locator('button[type="submit"]').click();
}

async function switchTo(page: Page, tenant: string): Promise<void> {
  await page.locator(".app-tenant__trigger").click();
  await page.locator(".app-tenant__item", { hasText: tenant }).click();
  await expect(page.locator(".app-tenant__current")).toHaveText(tenant);
}

test("a sign-in through the identity provider gives each tenant, keeps them alive, and ends at Disconnect", async ({
  page,
  request,
}) => {
  await page.clock.install();
  await signInThroughDex(page);

  // The identity has two tenants: the connect screen asks which one to enter.
  await expect(page.getByText("Choose a tenant")).toBeVisible();
  const picks = page.locator(".app-tenant-pick");
  await expect(picks).toHaveCount(2);
  await expect(picks.filter({ hasText: "public" })).toContainText("write");
  await expect(picks.filter({ hasText: "acme" })).toContainText("read");
  // The keys came in the fragment of the URL. The page removed it.
  expect(page.url()).not.toContain("memberships=");

  await picks.filter({ hasText: "public" }).click();
  await expect(page.getByRole("heading", { name: "Overview" })).toBeVisible();
  await expect(page.locator(".app-tenant__current")).toHaveText("public");

  // The tab holds one key for each tenant, and knows that a sign-in made them.
  const stored = await storedConnections(page);
  expect(stored.map((c) => c.tenant).sort()).toEqual(["acme", "public"]);
  for (const c of stored) {
    expect(c.mintedBy, c.tenant).toBe("oidc");
  }
  const first = await keysByTenant(page);
  expect(first.public).not.toBe(first.acme);
  expect(await whoami(request, first.public)).toEqual({
    status: 200,
    tenant: "public",
    role: "write",
    isAdmin: false,
  });
  expect(await whoami(request, first.acme)).toEqual({
    status: 200,
    tenant: "acme",
    role: "read",
    isAdmin: false,
  });

  // A key of one tenant gets no data of the other tenant.
  const crossed = await request.get(`${SERVER_URL}/v1/tenants/acme/workflows`, {
    headers: { Authorization: `Bearer ${first.public}` },
  });
  expect(crossed.status()).toBe(403);

  // The refresh timer runs: the server gives a new key for each tenant, the
  // one that is not active too, and revokes the old keys.
  await page.clock.fastForward("10:01");
  await expect
    .poll(async () => {
      const now = await keysByTenant(page);
      return now.public !== first.public && now.acme !== first.acme;
    })
    .toBe(true);
  const second = await keysByTenant(page);
  expect((await whoami(request, first.public)).status).toBe(401);
  expect((await whoami(request, first.acme)).status).toBe(401);
  expect(await whoami(request, second.public)).toMatchObject({ status: 200, tenant: "public", role: "write" });
  expect(await whoami(request, second.acme)).toMatchObject({ status: 200, tenant: "acme", role: "read" });

  // The switch to the other tenant works with its new key.
  await switchTo(page, "acme");
  await page.goto("/workflows");
  await expect(page).toHaveTitle("Workflows | Cloacina");
  await expect(page.locator(".app-tenant__current")).toHaveText("acme");
  const listed = await request.get(`${SERVER_URL}/v1/tenants/acme/workflows`, {
    headers: { Authorization: `Bearer ${second.acme}` },
  });
  expect(listed.status()).toBe(200);

  // Disconnect logs out at the server: no key of the sign-in works after.
  await disconnect(page);
  await expect(page).toHaveURL(/\/connect(\?|$)/);
  await expect
    .poll(async () => [
      (await whoami(request, second.public)).status,
      (await whoami(request, second.acme)).status,
    ])
    .toEqual([401, 401]);
});
