/*
 *  Copyright 2026 Colliery Software
 *  SPDX-License-Identifier: Apache-2.0
 */

import { expect, test, type BrowserContext, type Page } from "@playwright/test";

import { API_KEY, SERVER_URL, TENANT, disconnect } from "./env";

/**
 * CLOACINA-T-1599: the tenants of one OIDC sign-in. The refresh timer asks
 * the server for the memberships of the sign-in, and the tenant switcher
 * follows the answer. Disconnect logs out a key that a sign-in made.
 *
 * The lane has no identity provider. So each test stores a connection that
 * says an OIDC sign-in made its key (`mintedBy`), and answers
 * `POST /v1/auth/memberships` and `POST /v1/auth/logout` for the server. The
 * keys are real keys of the lane, so each page loads its data. No logout
 * goes to the server: it would revoke the key of the lane.
 *
 * The clock of the first tab is a test clock: a test moves it 10 minutes to
 * make the refresh timer run.
 */

const ACME_ADMIN_KEY = process.env.E2E_ACME_ADMIN_KEY ?? "clk_demo_acme_key_0002";
const ACME_TENANT = "acme";

const MEMBERSHIPS = "**/v1/auth/memberships";
const LOGOUT = "**/v1/auth/logout";

type Membership = { key: string; tenant: string; role: string };
type Stored = { label: string; apiKey: string; tenant: string; role?: string; mintedBy?: string };

const PUBLIC: Membership = { key: API_KEY, tenant: TENANT, role: "admin" };
const ACME: Membership = { key: ACME_ADMIN_KEY, tenant: ACME_TENANT, role: "admin" };

/** What the server answers for the memberships of the sign-in. */
type Answer = { status: number; body: unknown };

function members(...list: Membership[]): Answer {
  return { status: 200, body: list };
}

/**
 * Answer the memberships route and the logout route for each tab of the
 * context. Gives the answer to change, and the calls that the tabs made.
 */
async function serveSignIn(
  context: BrowserContext,
  first: Answer,
): Promise<{ answer: { current: Answer }; calls: { memberships: number; logout: string[] } }> {
  const answer = { current: first };
  const calls = { memberships: 0, logout: [] as string[] };
  await context.route(MEMBERSHIPS, async (route) => {
    calls.memberships += 1;
    await route.fulfill({ status: answer.current.status, json: answer.current.body });
  });
  await context.route(LOGOUT, async (route) => {
    calls.logout.push(route.request().headers()["authorization"] ?? "");
    await route.fulfill({ json: { status: "logged_out" } });
  });
  return { answer, calls };
}

/**
 * Store the connections of a tab before the app starts, as a sign-in leaves
 * them. It stores them once: a reload keeps what the app wrote.
 */
async function storeConnections(page: Page, connections: Stored[], active: string): Promise<void> {
  const list = connections.map((c) => ({ serverUrl: SERVER_URL, ...c }));
  await page.addInitScript(
    ([raw, activeLabel]) => {
      const store = window.sessionStorage;
      if (store.getItem("cloacina.connections") || store.getItem("cloacina.disconnected")) {
        return;
      }
      store.setItem("cloacina.connections", raw);
      store.setItem("cloacina.active", activeLabel);
    },
    [JSON.stringify(list), active] as [string, string],
  );
}

function fromSignIn(m: Membership): Stored {
  return { label: m.tenant, apiKey: m.key, tenant: m.tenant, role: m.role, mintedBy: "oidc" };
}

/** Open the first tab with the connections of a sign-in, on a test clock. */
async function openSignedIn(page: Page, connections: Stored[], active = TENANT): Promise<void> {
  await page.clock.install();
  await storeConnections(page, connections, active);
  await page.goto("/workflows");
  await expect(page).toHaveTitle("Workflows | Cloacina");
  await expect(page.locator(".app-tenant__current")).toHaveText(active);
}

/** Make the refresh timer of the tab run one time. */
async function passTenMinutes(page: Page): Promise<void> {
  await page.clock.fastForward("10:01");
}

/** The tenants that the switcher lists. It leaves the list closed. */
async function switcherTenants(page: Page): Promise<string[]> {
  const trigger = page.locator(".app-tenant__trigger");
  const list = page.locator(".app-tenant__list");
  if (!(await list.isVisible())) {
    await trigger.click();
  }
  await expect(list).toBeVisible();
  const tenants = await page.locator(".app-tenant__item").allTextContents();
  await trigger.click();
  await expect(list).toBeHidden();
  return tenants.map((t) => t.trim());
}

async function switchTo(page: Page, tenant: string): Promise<void> {
  await page.locator(".app-tenant__trigger").click();
  await page.locator(".app-tenant__item", { hasText: tenant }).click();
  await expect(page.locator(".app-tenant__current")).toHaveText(tenant);
}

async function storedConnections(page: Page): Promise<Stored[]> {
  return page.evaluate(
    () => JSON.parse(window.sessionStorage.getItem("cloacina.connections") ?? "[]") as Stored[],
  );
}

async function expectConnectScreen(page: Page): Promise<void> {
  await expect(page.getByLabel("API key")).toBeVisible();
  await expect(page).toHaveURL(/\/connect(\?|$)/);
}

test("the refresh adds a tenant that the sign-in gained, and a switch to it works", async ({
  page,
  context,
}) => {
  const { calls } = await serveSignIn(context, members(PUBLIC, ACME));
  await openSignedIn(page, [fromSignIn(PUBLIC)]);
  expect(await switcherTenants(page)).toEqual([TENANT]);

  await passTenMinutes(page);
  await expect.poll(() => switcherTenants(page)).toEqual([TENANT, ACME_TENANT]);
  expect(calls.memberships).toBe(1);

  // The new connection is one of the sign-in, with the key of its tenant.
  const acme = (await storedConnections(page)).find((c) => c.label === ACME_TENANT);
  expect(acme).toMatchObject({ apiKey: ACME_ADMIN_KEY, tenant: ACME_TENANT, mintedBy: "oidc" });

  // The switch works: the page loads the data of the other tenant.
  await switchTo(page, ACME_TENANT);
  await expect(page).toHaveTitle("Workflows | Cloacina");
  expect(await page.evaluate(() => window.sessionStorage.getItem("cloacina.active"))).toBe(
    ACME_TENANT,
  );

  // One call refreshes each tenant of the sign-in: the next pass asks once.
  await passTenMinutes(page);
  await expect.poll(() => calls.memberships).toBe(2);
});

test("the refresh removes a tenant that the sign-in lost", async ({ page, context }) => {
  const { answer } = await serveSignIn(context, members(PUBLIC));
  await openSignedIn(page, [fromSignIn(PUBLIC), fromSignIn(ACME)], ACME_TENANT);
  expect(await switcherTenants(page)).toEqual([TENANT, ACME_TENANT]);

  // The active tenant is the one that went: the tab goes to the other one.
  await passTenMinutes(page);
  await expect(page.locator(".app-tenant__current")).toHaveText(TENANT);
  expect(await switcherTenants(page)).toEqual([TENANT]);
  expect((await storedConnections(page)).map((c) => c.label)).toEqual([TENANT]);

  // The sign-in gains it again: it comes back.
  answer.current = members(PUBLIC, ACME);
  await passTenMinutes(page);
  await expect.poll(() => switcherTenants(page)).toEqual([TENANT, ACME_TENANT]);
});

test("a tenant that the user removes from the switcher stays removed", async ({ page, context }) => {
  await serveSignIn(context, members(PUBLIC, ACME));
  await openSignedIn(page, [fromSignIn(PUBLIC), fromSignIn(ACME)]);

  await page.locator(".app-tenant__trigger").click();
  // The list stays open after a remove.
  await page.getByRole("button", { name: `Remove ${ACME_TENANT}` }).click();
  expect(await switcherTenants(page)).toEqual([TENANT]);

  await passTenMinutes(page);
  await page.waitForTimeout(300);
  expect(await switcherTenants(page)).toEqual([TENANT]);

  // It holds across a reload.
  await page.reload();
  await expect(page.locator(".app-tenant__current")).toHaveText(TENANT);
  await passTenMinutes(page);
  await page.waitForTimeout(300);
  expect(await switcherTenants(page)).toEqual([TENANT]);
});

test("a pasted key is not part of the sign-in", async ({ page, context }) => {
  const { calls } = await serveSignIn(context, members(ACME));
  // `public` is a pasted key, and the active one. `acme` is of the sign-in.
  const pasted: Stored = { label: TENANT, apiKey: API_KEY, tenant: TENANT, role: "admin" };
  await openSignedIn(page, [pasted, fromSignIn(ACME)]);

  // The sign-in is refreshed though its tenant is not the active one.
  await passTenMinutes(page);
  await expect.poll(() => calls.memberships).toBe(1);
  expect(await switcherTenants(page)).toEqual([TENANT, ACME_TENANT]);
  const stored = await storedConnections(page);
  expect(stored.find((c) => c.label === TENANT)?.mintedBy).toBeUndefined();

  // Disconnect logs out the key of the sign-in only.
  await disconnect(page);
  await expectConnectScreen(page);
  await expect.poll(() => calls.logout).toEqual([`Bearer ${ACME_ADMIN_KEY}`]);
});

test("a refused refresh ends the sign-in", async ({ page, context }) => {
  await serveSignIn(context, {
    status: 401,
    body: { error: "login session has expired — sign in again", code: "unauthorized" },
  });
  await openSignedIn(page, [fromSignIn(PUBLIC), fromSignIn(ACME)]);

  await passTenMinutes(page);
  // The tab waits a short time for the keys of another tab, then it ends.
  await page.clock.fastForward("00:04");
  await expectConnectScreen(page);
  expect(await storedConnections(page)).toEqual([]);
});

test("another request that changes the sign-in leaves the tab as it is", async ({ page, context }) => {
  const { calls } = await serveSignIn(context, {
    status: 409,
    body: { error: "another request changed the keys of this login", code: "login_changed" },
  });
  await openSignedIn(page, [fromSignIn(PUBLIC), fromSignIn(ACME)]);

  await passTenMinutes(page);
  await expect.poll(() => calls.memberships).toBe(1);
  await page.clock.fastForward("00:04");
  await expect(page).toHaveTitle("Workflows | Cloacina");
  expect(await switcherTenants(page)).toEqual([TENANT, ACME_TENANT]);
});

test("the other tabs take the memberships, and a Disconnect of the sign-in", async ({ page, context }) => {
  const { calls } = await serveSignIn(context, members(PUBLIC, ACME));
  await openSignedIn(page, [fromSignIn(PUBLIC)]);

  // A second tab takes the connection of the first, with its `mintedBy`.
  const other = await context.newPage();
  await other.goto("/executions");
  await expect(other).toHaveTitle("Executions | Cloacina");
  expect((await storedConnections(other))[0]).toMatchObject({ label: TENANT, mintedBy: "oidc" });

  // The first tab refreshes the sign-in: the second tab gets the new tenant.
  await passTenMinutes(page);
  await expect.poll(() => switcherTenants(page)).toEqual([TENANT, ACME_TENANT]);
  await expect.poll(() => switcherTenants(other)).toEqual([TENANT, ACME_TENANT]);

  // Disconnect logs out with one key for each connection of the sign-in,
  // and the second tab forgets the sign-in too.
  await disconnect(page);
  await expectConnectScreen(page);
  await expect
    .poll(() => [...calls.logout].sort())
    .toEqual([`Bearer ${ACME_ADMIN_KEY}`, `Bearer ${API_KEY}`].sort());
  await expectConnectScreen(other);
  expect(await storedConnections(other)).toEqual([]);
});
