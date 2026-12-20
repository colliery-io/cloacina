/*
 *  Copyright 2026 Colliery Software
 *  SPDX-License-Identifier: Apache-2.0
 */

import { expect, test, type Page } from "@playwright/test";

import { API_KEY, SERVER_URL, TENANT, seedConnection } from "./env";
import { feedOpsSnapshot } from "./ops-snapshot";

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
