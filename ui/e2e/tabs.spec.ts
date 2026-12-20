/*
 *  Copyright 2026 Colliery Software
 *  SPDX-License-Identifier: Apache-2.0
 */

import { expect, test, type BrowserContext, type Page } from "@playwright/test";

import { API_KEY, FAILED_ID, SERVER_URL, TENANT, disconnect, openInNewTab } from "./env";

/**
 * CLOACINA-T-1569: a tab that starts with no connection takes it from a
 * connected tab of the same origin, so a Cmd-click or a pasted link opens
 * connected. The API key stays in `sessionStorage`.
 *
 * Each test has its own browser context, with real tabs. No test seeds a
 * connection: the first tab signs in through the connect screen, and each
 * other tab starts with an empty `sessionStorage`.
 */

const ACME_ADMIN_KEY = process.env.E2E_ACME_ADMIN_KEY ?? "clk_demo_acme_key_0002";
const ACME_TENANT = "acme";

const CHANNEL = "cloacina.connection";
const LINK = "/workflows/demo-slow-rust?tab=history";

/** Fill the connect screen and submit. */
async function signIn(page: Page, key = API_KEY, tenant = TENANT): Promise<void> {
  await page.getByLabel("Server URL").fill(SERVER_URL);
  await page.getByLabel("API key").fill(key);
  await page.getByLabel("Tenant").fill(tenant);
  await page.getByRole("button", { name: "Connect" }).click();
}

/** Open the app in the first tab and sign in. */
async function connectFirstTab(page: Page): Promise<void> {
  await page.goto("/connect");
  await signIn(page);
  await expect(page.getByRole("heading", { name: "Overview" })).toBeVisible();
}

/** The tab shows the page `name`, inside the shell of a connected tab. */
async function expectPage(page: Page, name: string): Promise<void> {
  await expect(page).toHaveTitle(`${name} | Cloacina`);
  await expect(page.locator(".app-tenant__current")).toBeVisible();
}

async function expectConnectScreen(page: Page): Promise<void> {
  await expect(page.getByLabel("API key")).toBeVisible();
  await expect(page).toHaveURL(/\/connect(\?|$)/);
}

/** The tenant the tab is connected to: the stored one and the shown one. */
async function expectTenant(page: Page, tenant: string): Promise<void> {
  await expect(page.locator(".app-tenant__current")).toHaveText(tenant);
  expect(await page.evaluate(() => window.sessionStorage.getItem("cloacina.active"))).toBe(tenant);
}

/** The key is in `sessionStorage`, and not in `localStorage` or a cookie. */
async function expectKeyInSessionStorageOnly(context: BrowserContext, page: Page): Promise<void> {
  const stored = await page.evaluate(() => ({
    session: JSON.stringify({ ...window.sessionStorage }),
    local: JSON.stringify({ ...window.localStorage }),
    cookie: document.cookie,
  }));
  expect(stored.session).toContain(API_KEY);
  expect(stored.local).not.toContain(API_KEY);
  expect(stored.cookie).not.toContain(API_KEY);
  expect(JSON.stringify(await context.cookies())).not.toContain(API_KEY);
}

type Answer = {
  type: string;
  to: string;
  active: string;
  connections: { apiKey: string; tenant: string }[];
};

/** Ask for the connection as a tab does, and give the answers of 500 ms. */
async function ask(page: Page): Promise<Answer[]> {
  return page.evaluate(
    (name) =>
      new Promise<Answer[]>((resolve) => {
        const channel = new BroadcastChannel(name);
        const answers: Answer[] = [];
        channel.onmessage = (event) => {
          const message = JSON.parse(event.data as string) as Answer;
          if (message.type === "answer" && message.to === "probe") answers.push(message);
        };
        channel.postMessage(JSON.stringify({ type: "request", id: "probe" }));
        setTimeout(() => {
          channel.close();
          resolve(answers);
        }, 500);
      }),
    CHANNEL,
  );
}

test("a Cmd-click opens a tab connected to the tenant of the tab it came from", async ({
  page,
  context,
}) => {
  test.skip(!FAILED_ID, "no failed execution id provided by the harness");

  await connectFirstTab(page);

  // A second tab takes the connection, then adds the tenant acme and is on it.
  const other = await context.newPage();
  await other.goto("/connect?add=1");
  await signIn(other, ACME_ADMIN_KEY, ACME_TENANT);
  await expect(other.getByRole("heading", { name: "Overview" })).toBeVisible();
  await expectTenant(other, ACME_TENANT);
  await expectTenant(page, TENANT);

  // A row of the first tab: the new tab is on the tenant of the first tab.
  await page.goto("/executions");
  const execution = page.getByRole("link", { name: new RegExp(FAILED_ID) });
  const row = page.locator("tbody tr", { has: execution });
  let tab = await openInNewTab(context, row.locator("td").nth(2));
  await expect(tab).toHaveURL(new RegExp(`/executions/${FAILED_ID}$`));
  await expect(tab.getByTestId("execution-status")).toBeVisible();
  await expectTenant(tab, TENANT);
  await expectKeyInSessionStorageOnly(context, tab);
  await tab.close();

  // A link of the second tab: the new tab is on acme.
  tab = await openInNewTab(
    context,
    other.getByRole("navigation", { name: "Main" }).getByRole("link", { name: "Executions" }),
  );
  await expect(tab).toHaveURL(/\/executions$/);
  await expectPage(tab, "Executions");
  await expectTenant(tab, ACME_TENANT);
  // It has the saved tenants of the tab it came from.
  const labels = await tab.evaluate(() =>
    (
      JSON.parse(window.sessionStorage.getItem("cloacina.connections") ?? "[]") as {
        label: string;
      }[]
    ).map((c) => c.label),
  );
  expect(labels.sort()).toEqual([ACME_TENANT, TENANT].sort());
});

test("a link opened in a new tab opens connected while another tab is connected", async ({
  page,
  context,
}) => {
  await connectFirstTab(page);

  const tab = await context.newPage();
  await tab.goto(LINK);
  await expect(tab.getByRole("tab", { name: "Operational history" })).toHaveAttribute(
    "aria-selected",
    "true",
  );
  await expect(tab).toHaveURL(new RegExp(`${LINK.replace("?", "\\?")}$`));
  await expectTenant(tab, TENANT);
  await expectKeyInSessionStorageOnly(context, tab);
  await expectKeyInSessionStorageOnly(context, page);
});

test("with no connected tab, the connect screen shows and the sign-in returns to the link", async ({
  page,
  context,
}) => {
  await page.goto(LINK);
  await expectConnectScreen(page);
  await expect(page).toHaveURL(`/connect?next=${encodeURIComponent(LINK)}`);

  await signIn(page);
  await expect(page.getByRole("tab", { name: "Operational history" })).toHaveAttribute(
    "aria-selected",
    "true",
  );
  await expect(page).toHaveURL(new RegExp(`${LINK.replace("?", "\\?")}$`));
  await expectKeyInSessionStorageOnly(context, page);
});

test("after every tab closes, a new tab shows the connect screen", async ({ page, context }) => {
  await connectFirstTab(page);
  const second = await context.newPage();
  await second.goto("/executions");
  await expectPage(second, "Executions");

  await page.close();
  await second.close();
  expect(context.pages()).toHaveLength(0);

  const tab = await context.newPage();
  await tab.goto("/executions");
  await expectConnectScreen(tab);
  expect(await tab.evaluate(() => window.sessionStorage.getItem("cloacina.connections"))).toBeNull();
});

test("a tab that is not connected does not answer", async ({ page, context }) => {
  // Two tabs with no connection: the second asks, and the first is silent.
  await page.goto("/executions");
  await expectConnectScreen(page);
  const second = await context.newPage();
  await second.goto("/workflows");
  await expectConnectScreen(second);
  expect(await ask(second)).toEqual([]);

  // The first tab signs in: now it answers, with its key and its tenant.
  await signIn(page);
  await expectPage(page, "Executions");
  const answers = await ask(second);
  expect(answers).toHaveLength(1);
  expect(answers[0].active).toBe(TENANT);
  expect(answers[0].connections.map((c) => c.apiKey)).toEqual([API_KEY]);

  // The second tab asked once, at its start. A reload asks again, and the
  // tab opens the link it was opened at.
  await expectConnectScreen(second);
  await second.reload();
  await expectPage(second, "Workflows");
  await expect(second).toHaveURL(/\/workflows$/);
});

test("Disconnect is for one tab, and holds across a reload", async ({ page, context }) => {
  await connectFirstTab(page);
  const other = await context.newPage();
  await other.goto("/executions");
  await expectPage(other, "Executions");

  await disconnect(page);
  await expectConnectScreen(page);
  await expect(page).toHaveURL(/\/connect$/);

  // The tab does not take the connection back from the other tab.
  await page.reload();
  await expectConnectScreen(page);
  await page.waitForTimeout(600);
  await expectConnectScreen(page);
  expect(await page.evaluate(() => window.sessionStorage.getItem("cloacina.connections"))).toBeNull();

  // The other tab is still connected, and still gives its connection.
  await other.reload();
  await expectPage(other, "Executions");
  const third = await context.newPage();
  await third.goto("/workflows");
  await expectPage(third, "Workflows");

  // A sign-in connects the first tab again.
  await signIn(page);
  await expect(page.getByRole("heading", { name: "Overview" })).toBeVisible();
  await page.reload();
  await expect(page.getByRole("heading", { name: "Overview" })).toBeVisible();
});

test("a tab takes the key that another tab got from a refresh", async ({ page, context }) => {
  await connectFirstTab(page);
  const other = await context.newPage();
  await other.goto("/executions");
  await expectPage(other, "Executions");

  const keysOf = (tab: Page) =>
    tab.evaluate(() =>
      (
        JSON.parse(window.sessionStorage.getItem("cloacina.connections") ?? "[]") as {
          apiKey: string;
        }[]
      ).map((c) => c.apiKey),
    );
  const say = (tab: Page, oldKey: string, newKey: string) =>
    tab.evaluate(
      ([name, old_key, new_key]) => {
        const channel = new BroadcastChannel(name);
        channel.postMessage(JSON.stringify({ type: "key_changed", old_key, new_key }));
        channel.close();
      },
      [CHANNEL, oldKey, newKey] as [string, string, string],
    );

  // A key that no tab holds changes nothing.
  await say(other, "clk_not_held", "clk_other");
  await page.waitForTimeout(300);
  expect(await keysOf(page)).toEqual([API_KEY]);

  // The key of the tab: the tab takes the new one. (The message is what a
  // tab sends after `POST /v1/auth/refresh`; the lane does not wait the ten
  // minutes of the refresh timer.)
  await say(other, API_KEY, "clk_refreshed");
  await expect.poll(() => keysOf(page)).toEqual(["clk_refreshed"]);
});
