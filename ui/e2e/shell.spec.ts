/*
 *  Copyright 2026 Colliery Software
 *  SPDX-License-Identifier: Apache-2.0
 */

import { expect, test, type Locator, type Page } from "@playwright/test";

import { uploadOnce } from "./docs-packages";
import {
  API_KEY,
  FAILED_ID,
  INFLIGHT_ID,
  SERVER_URL,
  TENANT,
  disconnect,
  healthControl,
  openHealthMenu,
  seedConnection,
} from "./env";
import { OPS_SOCKET, feedOpsSnapshot, opsFrames } from "./ops-snapshot";

/**
 * CLOACINA-T-1542: the shell. The top bar has the brand, the tenant switcher,
 * the breadcrumb and the health control; the sidebar has seven links in three
 * groups; Settings is gone.
 *
 * The seeded lane gives `demo-slow-rust` (workflow `demo_slow_workflow`) with
 * executions, a failed execution, and the tenant `acme` with no workflows.
 */

const ACME_ADMIN_KEY = process.env.E2E_ACME_ADMIN_KEY ?? "clk_demo_acme_key_0002";
const ACME_TENANT = "acme";
const TRIGGER_PACKAGE = process.env.E2E_TRIGGER_PY_PACKAGE ?? "";
const CRON_PACKAGE = "demo-py-cron";
const CRON_WORKFLOW = "demo_py_cron_workflow";

const SIDEBAR_LINKS = [
  "Overview",
  "Executions",
  "Workflows",
  "Triggers",
  "Graphs",
  "Health",
  "Access",
];

function breadcrumb(page: Page): Locator {
  return page.getByTestId("breadcrumb");
}

/** The crumbs of the page: the text of each, and the link of each but the last. */
async function expectTrail(page: Page, trail: [string | RegExp, string | null][]): Promise<void> {
  const items = breadcrumb(page).getByRole("listitem");
  await expect(items).toHaveCount(trail.length);
  for (const [i, [label, href]] of trail.entries()) {
    const item = items.nth(i);
    await expect(item).toHaveText(label);
    if (href === null) {
      await expect(item.getByRole("link")).toHaveCount(0);
      await expect(item).toHaveAttribute("aria-current", "page");
    } else {
      await expect(item.getByRole("link")).toHaveAttribute("href", href);
    }
  }
}

/** Fill the connect screen and submit. */
async function signIn(page: Page, key: string, tenant: string): Promise<void> {
  await page.getByLabel("Server URL").fill(SERVER_URL);
  await page.getByLabel("API key").fill(key);
  await page.getByLabel("Tenant").fill(tenant);
  await page.getByRole("button", { name: "Connect" }).click();
  await expect(page.getByRole("heading", { name: "Overview" })).toBeVisible();
}

test.describe("with a seeded connection", () => {
  test.beforeEach(async ({ page }) => {
    await seedConnection(page);
  });

  test("the top bar shows the tenant and the health on every page", async ({ page }) => {
    for (const path of ["/", "/executions", "/workflows", "/triggers", "/graphs", "/platform/health", "/access"]) {
      await page.goto(path);
      const bar = page.getByRole("banner");
      await expect(bar.locator(".app-brand")).toBeVisible();
      await expect(bar.locator(".app-tenant__current")).toHaveText(TENANT);
      await expect(bar.getByTestId("breadcrumb")).toBeVisible();
      await expect(bar.getByTestId("health-control")).toBeVisible();
      // The old server badge is gone.
      await expect(bar.getByText(/^server · v/)).toHaveCount(0);
    }
  });

  test("the sidebar has seven links in three groups, and no button or footer", async ({ page }) => {
    await page.goto("/");
    const nav = page.getByRole("navigation", { name: "Main" });
    await expect(nav.getByRole("link")).toHaveText(SIDEBAR_LINKS);
    await expect(nav.locator(".cl-sidenav__group")).toHaveCount(3);
    await expect(nav.getByRole("group", { name: "Orchestration" }).getByRole("link")).toHaveText([
      "Workflows",
      "Triggers",
      "Graphs",
    ]);
    await expect(nav.getByRole("group", { name: "Platform" }).getByRole("link")).toHaveText([
      "Health",
      "Access",
    ]);
    // The orchestration links keep their colour markers.
    await expect(nav.locator(".cl-navlink__marker")).toHaveCount(3);
    await expect(nav.getByRole("button")).toHaveCount(0);
    await expect(nav.locator(".cl-sidenav__footer")).toHaveCount(0);
    await expect(page.getByRole("link", { name: "Settings" })).toHaveCount(0);
    await expect(page.getByRole("button", { name: /Run workflow/ })).toHaveCount(0);
  });

  test("/settings redirects to Overview", async ({ page }) => {
    await page.goto("/settings");
    await expect(page).toHaveURL(/\/$/);
    await expect(page.getByRole("heading", { name: "Overview" })).toBeVisible();
    await expectTrail(page, [["Overview", null]]);
  });

  test("the breadcrumb of an execution opened from Executions", async ({ page }) => {
    test.skip(!FAILED_ID, "no failed execution id provided by the harness");

    await page.goto("/executions");
    await expectTrail(page, [["Executions", null]]);
    await page.getByRole("link", { name: new RegExp(FAILED_ID) }).click();
    await expect(page).toHaveURL(new RegExp(`/executions/${FAILED_ID}$`));
    await expectTrail(page, [
      ["Executions", "/executions"],
      [FAILED_ID.slice(0, 8), null],
    ]);

    // The parent crumb is a link.
    await breadcrumb(page).getByRole("link", { name: "Executions" }).click();
    await expect(page).toHaveURL(/\/executions$/);
  });

  test("the breadcrumb of an execution opened from a workflow page, and after a reload", async ({
    page,
  }) => {
    test.skip(!INFLIGHT_ID, "no seeded execution id provided by the harness");

    await page.goto("/workflows/demo-slow-rust");
    await expectTrail(page, [
      ["Workflows", "/workflows"],
      ["demo-slow-rust / demo_slow_workflow", null],
    ]);
    // The current execution of the workflow page links its full page.
    const open = page.locator('a.app-plainlink[href^="/executions/"]');
    const href = (await open.getAttribute("href"))!;
    const id = href.split("/").pop()!;
    await open.click();
    await expect(page).toHaveURL(new RegExp(`${href}$`));
    await expectTrail(page, [
      ["Workflows", "/workflows"],
      ["demo-slow-rust / demo_slow_workflow", "/workflows/demo-slow-rust"],
      [id.slice(0, 8), null],
    ]);

    // A reload (or a pasted link) has no page before it: the plain parent.
    await page.reload();
    await expect(page.getByTestId("execution-status")).toBeVisible();
    await expectTrail(page, [
      ["Executions", "/executions"],
      [id.slice(0, 8), null],
    ]);

    // Back on the workflow page, the workflow crumb opens it again.
    await page.goBack();
    await expect(page).toHaveURL(/\/workflows\/demo-slow-rust$/);
    await open.click();
    await breadcrumb(page).getByRole("link", { name: /demo-slow-rust/ }).click();
    await expect(page).toHaveURL(/\/workflows\/demo-slow-rust$/);
  });

  test("the breadcrumb of an execution opened from a trigger page", async ({ page }) => {
    test.skip(!TRIGGER_PACKAGE, "no trigger package provided by the harness");
    test.setTimeout(420_000);

    await uploadOnce(page, TRIGGER_PACKAGE, CRON_PACKAGE);
    type Trigger = {
      id: string;
      workflow_name: string;
      trigger_name: string | null;
      cron_expression: string | null;
    };
    let trigger: Trigger | undefined;
    await expect
      .poll(
        async () => {
          const res = await page.request.get(`${SERVER_URL}/v1/tenants/${TENANT}/triggers`, {
            headers: { Authorization: `Bearer ${API_KEY}` },
          });
          const items = (res.ok() ? (await res.json()).items ?? [] : []) as Trigger[];
          trigger = items.find((t) => t.workflow_name === CRON_WORKFLOW);
          return trigger !== undefined;
        },
        { timeout: 180_000, intervals: [2_000] },
      )
      .toBe(true);
    const { id: triggerId, trigger_name, cron_expression } = trigger!;
    const label = trigger_name ?? (cron_expression ? `cron ${cron_expression}` : CRON_WORKFLOW);

    await page.goto(`/triggers/${triggerId}`);
    await expectTrail(page, [
      ["Triggers", "/triggers"],
      [label, null],
    ]);
    // Run opens the new execution.
    await page.getByRole("button", { name: "Run", exact: true }).click();
    await expect(page).toHaveURL(/\/executions\/[0-9a-f-]{36}$/);
    const id = page.url().split("/").pop()!;
    await expectTrail(page, [
      ["Triggers", "/triggers"],
      [label, `/triggers/${triggerId}`],
      [id.slice(0, 8), null],
    ]);
    await breadcrumb(page).getByRole("link", { name: label }).click();
    await expect(page).toHaveURL(new RegExp(`/triggers/${triggerId}$`));
  });

  test("the health control shows Healthy on the seeded server", async ({ page }) => {
    await page.goto("/");
    const control = healthControl(page);
    await expect(control).toHaveAttribute("data-state", "ok", { timeout: 20_000 });
    await expect(control).toHaveText(/Healthy/);

    // Its menu: no issue, a link to Health, the theme, the server and Disconnect.
    const menu = await openHealthMenu(page);
    await expect(menu.getByTestId("health-issue")).toHaveCount(0);
    await expect(menu.getByTestId("health-server-url")).toHaveText(SERVER_URL);
    const res = await page.request.get(`${SERVER_URL}/health`);
    const version = (await res.json()).version as string;
    await expect(menu.getByTestId("health-server-version")).toHaveText(`Version ${version}`);
    // (A theme item also holds the check mark of the active theme.)
    await expect(menu.getByRole("menuitem")).toContainText([
      "Open Health",
      "Light",
      "Dark",
      "Hyper",
      "System",
      "Disconnect",
    ]);
    await expect(menu.getByRole("menuitem")).toHaveCount(6);
    await menu.getByRole("menuitem", { name: "Open Health" }).click();
    await expect(page).toHaveURL(/\/platform\/health$/);
    await expect(page.getByRole("heading", { name: "Health" })).toBeVisible();
  });

  test("the health control counts the issues of the Health page, and each links to it", async ({
    page,
  }) => {
    // A server whose database does not answer and whose tasks wait for an
    // agent: two rows of the Health page are faults.
    await feedOpsSnapshot(page, {
      alive: true,
      ready: false,
      reason: "database unreachable",
      tasks_run_in_process: false,
    });
    await page.goto("/");
    const control = healthControl(page);
    await expect(control).toHaveAttribute("data-state", "issues", { timeout: 20_000 });
    await expect(control).toHaveText(/2 issues/);

    const menu = await openHealthMenu(page);
    await expect(menu.getByTestId("health-issue")).toHaveText([
      "Database and graphs: not ready",
      "Executor: no agents",
    ]);
    const issue = menu.getByRole("menuitem", { name: "Executor: no agents" });
    await expect(issue).toHaveAttribute("href", "/platform/health");
    await issue.click();
    await expect(page).toHaveURL(/\/platform\/health$/);
    // The Health page shows the same two faults.
    await expect(page.locator('[data-testid^="health-row-"][data-tone="bad"]')).toHaveCount(2);
    await expect(control).toHaveText(/2 issues/);

    await page.unrouteAll({ behavior: "ignoreErrors" });
  });

  test("the health control shows a fault when the server stops answering", async ({ page }) => {
    // The first socket gets a healthy snapshot and then closes; each socket
    // after it closes at once, as with a server that went away.
    let opened = 0;
    await page.routeWebSocket(OPS_SOCKET, (ws) => {
      opened += 1;
      if (opened === 1) {
        for (const frame of opsFrames({ alive: true, ready: true, reason: null, tasks_run_in_process: true })) {
          ws.send(frame);
        }
        setTimeout(() => ws.close(), 1_000);
      } else {
        ws.close();
      }
    });
    await page.goto("/");
    const control = healthControl(page);
    await expect(control).toHaveAttribute("data-state", "ok", { timeout: 20_000 });
    await expect(control).toHaveAttribute("data-state", "fault", { timeout: 25_000 });
    await expect(control).toHaveText(/Not answering/);
    expect(opened).toBeGreaterThan(1);

    const menu = await openHealthMenu(page);
    await expect(menu.getByTestId("health-no-answer")).toBeVisible();

    await page.unrouteAll({ behavior: "ignoreErrors" });
  });

  test("the theme changes from the health menu", async ({ page }) => {
    await page.goto("/");
    const html = page.locator("html");

    let menu = await openHealthMenu(page);
    await menu.getByRole("menuitem", { name: "Dark" }).click();
    await expect(html).toHaveAttribute("data-theme", "dark");
    expect(await page.evaluate(() => window.localStorage.getItem("aurora-theme"))).toBe("dark");

    menu = await openHealthMenu(page);
    await expect(menu.getByRole("menuitem", { name: "Dark" }).locator(".app-health__check")).toHaveText("✓");
    await menu.getByRole("menuitem", { name: "Light" }).click();
    await expect(html).toHaveAttribute("data-theme", "light");

    menu = await openHealthMenu(page);
    await menu.getByRole("menuitem", { name: "System" }).click();
    await expect(html).not.toHaveAttribute("data-theme", /.+/);
    expect(await page.evaluate(() => window.localStorage.getItem("aurora-theme"))).toBeNull();
  });

  test("Disconnect in the health menu goes to the connect screen", async ({ page }) => {
    await page.goto("/executions");
    await disconnect(page);
    await expect(page).toHaveURL(/\/connect$/);
    await expect(page.getByLabel("API key")).toBeVisible();
    expect(await page.evaluate(() => window.sessionStorage.getItem("cloacina.connections"))).toBeNull();
  });

  test("at 390 px the drawer opens, and the tenant and health controls work", async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 844 });
    await page.goto("/workflows/demo-slow-rust");
    const nav = page.getByRole("navigation", { name: "Main" });
    await expect(nav).toBeHidden();

    // Brand, tenant and health on one row; the breadcrumb on its own row.
    const tenant = page.locator(".app-tenant__trigger");
    const health = page.locator(".app-health__trigger");
    const tenantBox = (await tenant.boundingBox())!;
    const healthBox = (await health.boundingBox())!;
    const crumbsBox = (await breadcrumb(page).boundingBox())!;
    expect(Math.abs(tenantBox.y - healthBox.y)).toBeLessThan(8);
    expect(crumbsBox.y).toBeGreaterThan(tenantBox.y + tenantBox.height - 1);
    expect(healthBox.x + healthBox.width).toBeLessThanOrEqual(390);
    for (const box of [tenantBox, healthBox]) {
      expect(box.height).toBeGreaterThanOrEqual(36);
    }
    // The current page stays readable.
    await expect(breadcrumb(page).locator(".app-crumbs__item--current")).toBeVisible();

    // The drawer.
    await page.getByRole("button", { name: "Menu" }).click();
    await expect(nav).toBeVisible();
    await nav.getByRole("link", { name: "Executions" }).click();
    await expect(page).toHaveURL(/\/executions$/);
    await expect(nav).toBeHidden();

    // The tenant list.
    await tenant.click();
    const list = page.locator(".app-tenant__list");
    await expect(list.getByRole("button", { name: TENANT, exact: true })).toBeVisible();
    await expect(list.getByRole("button", { name: "+ Add tenant" })).toBeVisible();
    const listBox = (await list.boundingBox())!;
    expect(listBox.x).toBeGreaterThanOrEqual(0);
    expect(listBox.x + listBox.width).toBeLessThanOrEqual(390);
    await page.keyboard.press("Escape");
    await expect(list).toHaveCount(0);

    // The health menu fits the screen and its links work.
    const menu = await openHealthMenu(page);
    const menuBox = (await menu.boundingBox())!;
    expect(menuBox.x).toBeGreaterThanOrEqual(0);
    expect(menuBox.x + menuBox.width).toBeLessThanOrEqual(390);
    await menu.getByRole("menuitem", { name: "Open Health" }).click();
    await expect(page).toHaveURL(/\/platform\/health$/);
  });
});

test("the tenant switch of the top bar changes the data shown", async ({ page }) => {
  await page.goto("/connect");
  await signIn(page, API_KEY, TENANT);
  await page.goto("/connect?add=1");
  await signIn(page, ACME_ADMIN_KEY, ACME_TENANT);

  const current = page.getByRole("banner").locator(".app-tenant__current");
  const list = page.locator(".app-tenant__list");
  const seeded = page.getByRole("link", { name: "demo-slow-rust", exact: true });

  // acme has none of the seeded workflows.
  const heading = page.getByRole("heading", { name: "Workflows", exact: true });
  await page.goto("/workflows");
  await expect(current).toHaveText(ACME_TENANT);
  await expect(heading).toBeVisible();
  await expect(seeded).toHaveCount(0);

  // The list offers each tenant and "Add tenant".
  await current.click();
  await expect(list.getByRole("button", { name: "+ Add tenant" })).toBeVisible();
  await list.getByRole("button", { name: TENANT, exact: true }).click();
  await expect(list).toHaveCount(0);
  await expect(current).toHaveText(TENANT);
  await expect(seeded).toBeVisible();

  await current.click();
  await list.getByRole("button", { name: ACME_TENANT, exact: true }).click();
  await expect(current).toHaveText(ACME_TENANT);
  await expect(seeded).toHaveCount(0);

  // A click outside closes the list.
  await current.click();
  await expect(list).toBeVisible();
  await heading.click();
  await expect(list).toHaveCount(0);
});
