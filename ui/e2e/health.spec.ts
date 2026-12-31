/*
 *  Copyright 2026 Colliery Software
 *  SPDX-License-Identifier: Apache-2.0
 */

import { expect, test, type Page, type WebSocketRoute } from "@playwright/test";

import { API_KEY, SERVER_URL, TENANT, seedConnection } from "./env";
import { OPS_SOCKET, feedOpsSnapshot, opsFrames } from "./ops-snapshot";

/**
 * CLOACINA-T-1540: the Health page at `/platform/health`. It has the tab
 * "Components" (one row per component, from the ops snapshot) and the tab
 * "Agents" (the roster, the tenant's agent limit, provision / deprovision).
 * The tab is in the URL. `/operations` and `/fleet` redirect to it.
 *
 * Stack-gated: requires the demo stack (`angreal ui up`) or
 * `angreal test ui-e2e`, which seeds `acme:clk_demo_acme_key_0002:admin`.
 */
const ACME_ADMIN_KEY = process.env.E2E_ACME_ADMIN_KEY ?? "clk_demo_acme_key_0002";
const ACME_TENANT = "acme";

const HEALTH = "/platform/health";
const AGENTS = "/platform/health?tab=agents";
const COMPONENT_ROWS = ["server", "readiness", "compiler", "reconciler", "executor"];

test("the Components tab shows one row per component and the server's version", async ({
  page,
}) => {
  await seedConnection(page);
  await page.goto(HEALTH);
  await expect(page.getByRole("heading", { name: "Health" })).toBeVisible();
  await expect(page.getByRole("tab", { name: "Components" })).toHaveAttribute(
    "aria-selected",
    "true",
  );
  // The warm ops socket delivers a snapshot: the page goes live and the rows render.
  await expect(page.getByText("live", { exact: true })).toBeVisible({ timeout: 20_000 });
  for (const key of COMPONENT_ROWS) {
    await expect(page.getByTestId(`health-row-${key}`)).toBeVisible();
  }
  await expect(page.locator('[data-testid^="health-row-"]')).toHaveCount(COMPONENT_ROWS.length);
  await expect(page.getByTestId("health-row-server")).toContainText("alive");
  await expect(page.getByTestId("health-row-readiness")).toContainText("Database and graphs");

  // The version is the server's own, from its liveness route.
  const res = await page.request.get(`${SERVER_URL}/health`);
  const version = (await res.json()).version as string;
  expect(version).toBeTruthy();
  await expect(page.getByTestId("health-row-server")).toContainText(`version ${version}`);
});

test("the tab is in the URL, and Reload and Back keep it", async ({ page }) => {
  await seedConnection(page);
  await page.goto(HEALTH);
  await expect(page.getByRole("heading", { name: "Health" })).toBeVisible();

  await page.getByRole("tab", { name: "Agents" }).click();
  await expect(page).toHaveURL(/\/platform\/health\?tab=agents$/);
  await expect(page.getByRole("tab", { name: "Agents" })).toHaveAttribute("aria-selected", "true");
  await expect(page.getByText("Effective limit", { exact: true })).toBeVisible();

  await page.reload();
  await expect(page).toHaveURL(/\/platform\/health\?tab=agents$/);
  await expect(page.getByRole("tab", { name: "Agents" })).toHaveAttribute("aria-selected", "true");
  await expect(page.getByText("Effective limit", { exact: true })).toBeVisible();

  await page.goBack();
  await expect(page).toHaveURL(/\/platform\/health$/);
  await expect(page.getByRole("tab", { name: "Components" })).toHaveAttribute(
    "aria-selected",
    "true",
  );
  await expect(page.getByTestId("health-row-server")).toBeVisible({ timeout: 20_000 });
});

test("a reload of /platform/health serves the app", async ({ page }) => {
  // The server keeps `/health` for its liveness route; the page's own path
  // must get the app from the server, not an API answer.
  const res = await page.request.get(HEALTH);
  expect(res.status()).toBe(200);
  expect(res.headers()["content-type"]).toContain("text/html");

  await seedConnection(page);
  await page.goto(HEALTH);
  await expect(page.getByRole("heading", { name: "Health" })).toBeVisible();
  await page.reload();
  await expect(page.getByRole("heading", { name: "Health" })).toBeVisible();
  await expect(page.getByRole("tab", { name: "Components" })).toBeVisible();
});

test("/operations and /fleet redirect to the Health page", async ({ page }) => {
  await seedConnection(page);

  await page.goto("/operations");
  await expect(page).toHaveURL(/\/platform\/health$/);
  await expect(page.getByRole("heading", { name: "Health" })).toBeVisible();
  await expect(page.getByRole("tab", { name: "Components" })).toHaveAttribute(
    "aria-selected",
    "true",
  );

  await page.goto("/fleet");
  await expect(page).toHaveURL(/\/platform\/health\?tab=agents$/);
  await expect(page.getByRole("tab", { name: "Agents" })).toHaveAttribute("aria-selected", "true");
});

test("the sidebar has one Health link", async ({ page }) => {
  await seedConnection(page);
  await page.goto("/");
  const nav = page.getByRole("navigation", { name: "Main" });
  await expect(nav.getByRole("link", { name: "Operations" })).toHaveCount(0);
  await expect(nav.getByRole("link", { name: "Agent fleet" })).toHaveCount(0);
  await nav.getByRole("link", { name: "Health", exact: true }).click();
  await expect(page).toHaveURL(/\/platform\/health$/);
  await expect(page.getByRole("heading", { name: "Health" })).toBeVisible();
});

test("no agents on a server that runs tasks in process is a neutral state", async ({ page }) => {
  // The seeded lane's server has `--single-trust`: it runs tasks in its
  // process, and it has no agents. The demo stack has agents: skip there.
  const res = await page.request.get(`${SERVER_URL}/v1/tenants/${TENANT}/fleet`, {
    headers: { Authorization: `Bearer ${API_KEY}` },
  });
  const running = ((await res.json()).actual_count ?? 0) as number;
  test.skip(running > 0, "this stack has agents");

  await seedConnection(page);
  await page.goto(HEALTH);
  const executor = page.getByTestId("health-row-executor");
  await expect(executor).toBeVisible({ timeout: 20_000 });
  await expect(executor).toHaveAttribute("data-tone", "neutral");
  await expect(executor).toContainText("in-process");
  await expect(executor).toContainText(
    "No agents registered. Work runs on the in-process executor.",
  );

  await page.goto(AGENTS);
  const empty = page.getByTestId("health-no-agents");
  await expect(empty).toBeVisible({ timeout: 20_000 });
  await expect(empty).toHaveAttribute("data-tone", "neutral");
  await expect(empty).toHaveText("No agents registered. Work runs on the in-process executor.");
  // A neutral line, not an alert.
  await expect(page.getByRole("alert")).toHaveCount(0);

  // Overview shows the same row, and no fault in its list.
  await page.goto("/");
  await expect(overviewExecutor(page)).toBeVisible({ timeout: 20_000 });
  await expect(overviewExecutor(page)).toHaveAttribute("data-tone", "neutral");
  await expect(overviewExecutor(page)).toContainText(
    "No agents registered. Work runs on the in-process executor.",
  );
  await expect(overviewComponentItems(page)).toHaveCount(0);
});

// CLOACINA-T-1566: the lane's server runs tasks in its process, so the next
// two cases give the page the ops snapshot of another server.

/** The executor row of the platform rows of Overview. */
function overviewExecutor(page: Page) {
  return page.getByTestId("platform-row-executor");
}

/** The components in the "Needs attention" list of Overview. */
function overviewComponentItems(page: Page) {
  return page.locator('[data-testid="attention-item"][data-kind="component"]');
}

test("no agents on a server that runs no tasks in process is a fault", async ({ page }) => {
  await feedOpsSnapshot(page, {
    alive: true,
    ready: true,
    reason: null,
    tasks_run_in_process: false,
  });
  await seedConnection(page);

  await page.goto(HEALTH);
  const executor = page.getByTestId("health-row-executor");
  await expect(executor).toBeVisible({ timeout: 20_000 });
  await expect(executor).toHaveAttribute("data-tone", "bad");
  await expect(executor).toContainText("no agents");
  await expect(executor).toContainText("No agents registered. Tasks wait for an agent.");
  await expect(executor).not.toContainText("in-process");

  await page.goto(AGENTS);
  const empty = page.getByTestId("health-no-agents");
  await expect(empty).toBeVisible({ timeout: 20_000 });
  await expect(empty).toHaveAttribute("data-tone", "bad");
  await expect(empty.getByRole("alert")).toHaveText(
    "No agents registered. Tasks wait for an agent.",
  );

  // Overview shows the same row, and the fault is in its list.
  await page.goto("/");
  await expect(overviewExecutor(page)).toBeVisible({ timeout: 20_000 });
  await expect(overviewExecutor(page)).toHaveAttribute("data-tone", "bad");
  await expect(overviewExecutor(page)).toContainText("No agents registered. Tasks wait for an agent.");
  const item = overviewComponentItems(page);
  await expect(item).toHaveCount(1);
  await expect(item).toHaveAttribute("data-tone", "bad");
  await expect(item).toContainText("No agents registered. Tasks wait for an agent.");
  await expect(item.getByRole("link", { name: "Executor" })).toHaveAttribute(
    "href",
    "/platform/health",
  );
});

test("no agents on a server that does not report where tasks run claims neither", async ({
  page,
}) => {
  // The snapshot of a server from before `server.tasks_run_in_process`.
  await feedOpsSnapshot(page, { alive: true, ready: true, reason: null });
  await seedConnection(page);

  await page.goto(HEALTH);
  const executor = page.getByTestId("health-row-executor");
  await expect(executor).toBeVisible({ timeout: 20_000 });
  await expect(executor).toHaveAttribute("data-tone", "neutral");
  await expect(executor).toContainText("not reported");
  await expect(executor).toContainText(
    "No agents registered. The server does not report where tasks run.",
  );

  await page.goto(AGENTS);
  const empty = page.getByTestId("health-no-agents");
  await expect(empty).toBeVisible({ timeout: 20_000 });
  await expect(empty).toHaveAttribute("data-tone", "neutral");
  await expect(empty).toHaveText(
    "No agents registered. The server does not report where tasks run.",
  );
  await expect(page.getByRole("alert")).toHaveCount(0);

  await page.goto("/");
  await expect(overviewExecutor(page)).toBeVisible({ timeout: 20_000 });
  await expect(overviewExecutor(page)).toHaveAttribute("data-tone", "neutral");
  await expect(overviewExecutor(page)).toContainText(
    "No agents registered. The server does not report where tasks run.",
  );
  await expect(overviewComponentItems(page)).toHaveCount(0);
});

/** The section "Builds by tenant" of the Components tab (CLOACINA-T-1634). */
const COMPILER_STATUS = "**/v1/compiler/status";

test("a platform admin sees the builds of each tenant, and a tenant with no build stands out", async ({
  page,
}) => {
  // A status with two tenants: one builds, one has packages that wait.
  await page.route(COMPILER_STATUS, (route) =>
    route.fulfill({
      json: {
        status: "building",
        pending: 3,
        building: 1,
        seconds_since_heartbeat: 2,
        last_success_at: null,
        last_failure_at: null,
        tenants: [
          { tenant: "public", pending: 1, building: 1 },
          { tenant: "acme", pending: 2, building: 0 },
        ],
      },
    }),
  );
  await seedConnection(page);
  await page.goto(HEALTH);

  const section = page.getByTestId("health-tenant-builds");
  await expect(section.getByRole("heading", { name: /^Builds by tenant/ })).toBeVisible();
  await expect(section.locator('[data-testid^="tenant-builds-"]')).toHaveCount(2);

  const cells = (tenant: string) => section.getByTestId(`tenant-builds-${tenant}`).locator("td");
  await expect(cells("public")).toHaveText(["public", "building", "1", "1"]);
  await expect(section.getByTestId("tenant-builds-public")).toHaveAttribute("data-tone", "busy");
  // Packages wait and no build runs: the warning tone.
  await expect(cells("acme")).toHaveText(["acme", "backlogged", "2", "0"]);
  await expect(section.getByTestId("tenant-builds-acme")).toHaveAttribute("data-tone", "warn");
  // The component rows stay as they are.
  await expect(page.locator('[data-testid^="health-row-"]')).toHaveCount(COMPONENT_ROWS.length);

  await page.unrouteAll({ behavior: "ignoreErrors" });
});

test("the builds by tenant wait for the component rows", async ({ page }) => {
  // CLOACINA-T-1659: a tenant has a row, and the ops socket gives no snapshot
  // until the test sends one.
  const sockets: WebSocketRoute[] = [];
  await page.routeWebSocket(OPS_SOCKET, (ws) => {
    sockets.push(ws);
  });
  await page.route(COMPILER_STATUS, (route) =>
    route.fulfill({
      json: {
        status: "backlogged",
        pending: 2,
        building: 0,
        seconds_since_heartbeat: 2,
        last_success_at: null,
        last_failure_at: null,
        tenants: [{ tenant: "acme", pending: 2, building: 0 }],
      },
    }),
  );
  await seedConnection(page);
  await page.goto(HEALTH);

  await expect(page.getByText("Subscribing to operational metrics…")).toBeVisible();
  await expect.poll(() => sockets.length).toBeGreaterThan(0);
  // Time for an answer of the compiler status to show.
  await page.waitForTimeout(2_000);
  await expect(page.getByTestId("health-tenant-builds")).toHaveCount(0);

  for (const frame of opsFrames({ alive: true, ready: true, reason: null })) {
    sockets[sockets.length - 1].send(frame);
  }
  await expect(page.getByTestId("health-row-compiler")).toBeVisible();
  await expect(page.getByTestId("tenant-builds-acme")).toBeVisible();
  await page.unrouteAll({ behavior: "ignoreErrors" });
});

test("the builds section has one row for each tenant of the compiler status, and none when it is empty", async ({
  page,
}) => {
  const answer = page.waitForResponse(
    (r) => new URL(r.url()).pathname === "/v1/compiler/status" && r.ok(),
  );
  await seedConnection(page);
  await page.goto(HEALTH);

  const tenants = ((await (await answer).json()).tenants ?? []) as { tenant: string }[];
  await expect(page.getByTestId("health-row-compiler")).toBeVisible({ timeout: 20_000 });
  const section = page.getByTestId("health-tenant-builds");
  if (tenants.length === 0) {
    await expect(section).toHaveCount(0);
  } else {
    await expect(section.locator('[data-testid^="tenant-builds-"]')).toHaveCount(tenants.length);
  }
});

test("a tenant admin does not ask for the compiler status of all tenants", async ({ page }) => {
  // The route is for a platform admin. A tenant key reads the counts of its
  // own tenant in the compiler row.
  let asked = 0;
  page.on("request", (r) => {
    if (new URL(r.url()).pathname === "/v1/compiler/status") asked += 1;
  });
  await seedConnection(page, { apiKey: ACME_ADMIN_KEY, tenant: ACME_TENANT });
  await page.goto(HEALTH);

  await expect(page.getByTestId("health-row-compiler")).toBeVisible({ timeout: 20_000 });
  await expect(page.getByTestId("health-tenant-builds")).toHaveCount(0);
  expect(asked).toBe(0);
});

test("tenant-admin scales the agent fleet up then down @smoke", async ({ page }) => {
  // Connect as the acme tenant-admin (API-key path).
  await page.goto("/connect");
  await page.getByLabel("Server URL").fill(SERVER_URL);
  await page.getByLabel("API key").fill(ACME_ADMIN_KEY);
  await page.getByLabel("Tenant").fill(ACME_TENANT);
  await page.getByRole("button", { name: "Connect" }).click();
  await expect(page.getByRole("heading", { name: "Overview" })).toBeVisible();

  // Agents tab → the limit stats + admin controls are visible.
  await page.goto(AGENTS);
  await expect(page.getByRole("heading", { name: "Health" })).toBeVisible();
  // exact: the "Effective limit N = …" breakdown line also matches these as
  // substrings (getByText is case-insensitive substring by default).
  await expect(page.getByText("Provisioned", { exact: true })).toBeVisible();
  await expect(page.getByText("Running", { exact: true })).toBeVisible();
  await expect(page.getByText("Effective limit", { exact: true })).toBeVisible();

  const provision = page.getByRole("button", { name: "Provision +1" });
  const deprovision = page.getByRole("button", { name: "Deprovision −1" });
  await expect(provision).toBeVisible();
  await expect(deprovision).toBeVisible();

  // Provision +1 (unless already at capacity), then deprovision −1 to restore.
  if (await provision.isEnabled()) {
    await provision.click();
    await expect(deprovision).toBeEnabled();
    await deprovision.click();
  }
});
