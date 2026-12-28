/*
 *  Copyright 2026 Colliery Software
 *  SPDX-License-Identifier: Apache-2.0
 */

import { expect, test } from "@playwright/test";

import { API_KEY, SERVER_URL, TENANT } from "./env";

/**
 * CLOACI-T-0934 (I-0141 Wave 3) — the graph/operate surfaces against a live
 * stack: graphs list, per-graph topology, accumulator inject round-trip,
 * triggers table, and the Health page fed by the live WS snapshot.
 * Requires the demo stack (`angreal ui up`).
 */

async function connect(page) {
  await page.goto("/connect");
  await page.getByLabel("Server URL").fill(SERVER_URL);
  await page.getByLabel("API key").fill(API_KEY);
  await page.getByLabel("Tenant").fill(TENANT);
  await page.getByRole("button", { name: "Connect" }).click();
  await expect(page.getByRole("heading", { name: "Overview" })).toBeVisible();
}

test("graphs list, topology, and an accumulator inject round-trip", async ({ page }) => {
  test.setTimeout(300_000);
  // Pick a real graph (with topology if any) from the API. The seeded ui-e2e
  // lane packs the Python graph demo_py_graph and waits for it before the
  // specs run (CLOACINA-T-0939), and the demo stack has its own graphs. Skip
  // only on a stack that has none.
  const res = await page.request.get(`${SERVER_URL}/v1/health/graphs`, {
    headers: { Authorization: `Bearer ${API_KEY}` },
  });
  const items = ((await res.json()).items ?? []) as {
    name: string;
    topology?: { nodes: unknown[] } | null;
    accumulators: string[];
  }[];
  test.skip(items.length === 0, "no computation graph on this stack");
  const withTopo = items.find((g) => (g.topology?.nodes?.length ?? 0) > 0) ?? items[0];

  await connect(page);

  await page.goto("/graphs");
  // level 1: the section heading "Graphs" has the same name.
  await expect(page.getByRole("heading", { name: "Graphs", exact: true, level: 1 })).toBeVisible();
  await expect(page.getByText(withTopo.name).first()).toBeVisible();

  await page.goto(`/graphs/${encodeURIComponent(withTopo.name)}`);
  await expect(page.getByRole("heading", { name: withTopo.name })).toBeVisible();
  await expect(page.getByText("Topology")).toBeVisible();
  if ((withTopo.topology?.nodes?.length ?? 0) > 0) {
    // The Aurora graph rendered, with its nodes. Not `svg` alone: since the
    // Aurora 0.4 move the first svg on the page is a nav icon.
    const dag = page.locator("svg.cl-dag");
    await expect(dag).toBeVisible();
    await expect(dag.locator(".cl-dag__item").first()).toBeVisible();
  }

  // Inject round-trip (bootstrap key is god → write-gated controls visible).
  if (withTopo.accumulators.length > 0) {
    await page.getByRole("button", { name: "＋ inject" }).first().click();
    // Typed fields or the raw-JSON fallback — either way the Inject button fires.
    await page.getByRole("button", { name: "＋ Inject", exact: true }).click();
    await expect(page.getByText(/Delivered to \d+ receiver/)).toBeVisible({ timeout: 15_000 });
    await page.getByRole("button", { name: "Done" }).click();
  }
});

test("triggers table and the live Health rows render", async ({ page }) => {
  await connect(page);

  await page.goto("/triggers");
  // exact: the section heading "Polling triggers" also has the word.
  await expect(page.getByRole("heading", { name: "Triggers", exact: true })).toBeVisible();

  await page.goto("/platform/health");
  await expect(page.getByRole("heading", { name: "Health" })).toBeVisible();
  // The warm ops WS delivers a snapshot → the pill flips to "live" and the
  // Server row renders.
  await expect(page.getByText("live", { exact: true })).toBeVisible({ timeout: 20_000 });
  await expect(page.getByText("Server", { exact: true })).toBeVisible();
});

test("trigger fire from the UI runs the subscribed workflow", async ({ page }) => {
  // Needs a named trigger (the demo stack seeds several, e.g. settlement_close).
  const res = await page.request.get(`${SERVER_URL}/v1/tenants/${TENANT}/triggers`, {
    headers: { Authorization: `Bearer ${API_KEY}` },
  });
  const items = (await res.json()).items as { trigger_name: string | null }[];
  const named = items.find((t) => t.trigger_name);
  test.skip(!named, "no named trigger seeded");

  await connect(page);
  await page.goto("/triggers");
  // Open the fire modal on the first fireable row.
  await page.getByRole("button", { name: "Fire trigger" }).first().click();
  await page.getByRole("button", { name: "⚡ Fire", exact: true }).click();
  await expect(page.getByText(/Fired \d+ workflow/)).toBeVisible({ timeout: 15_000 });
  await page.getByRole("button", { name: "Done" }).click();
});

test("the fire modal names the workflows that did not start", async ({ page }) => {
  const res = await page.request.get(`${SERVER_URL}/v1/tenants/${TENANT}/triggers`, {
    headers: { Authorization: `Bearer ${API_KEY}` },
  });
  const items = (await res.json()).items as { trigger_name: string | null }[];
  test.skip(!items.some((t) => t.trigger_name), "no named trigger seeded");

  // No seeded trigger starts three workflows, so the answer is written here.
  await page.route(/\/triggers\/[^/]+\/fire$/, (route) =>
    route.fulfill({
      json: {
        tenant_id: TENANT,
        trigger: "settlement_close",
        fired: 1,
        executions: [{ workflow_name: "settle_ledger", execution_id: "e-1" }],
        skipped_paused: ["settle_audit"],
        not_started: [
          {
            workflow_name: "settle_report",
            code: "workflow_not_loaded",
            error: "workflow 'settle_report' is not loaded on this server",
          },
        ],
      },
    }),
  );
  await connect(page);
  await page.goto("/triggers");
  await page.getByRole("button", { name: "Fire trigger" }).first().click();
  await page.getByRole("button", { name: "⚡ Fire", exact: true }).click();
  await expect(page.getByText("Fired 1 workflow:")).toBeVisible();
  await expect(page.getByText("Paused, not fired: settle_audit")).toBeVisible();
  await expect(
    page.getByText("Not started: settle_report: workflow 'settle_report' is not loaded on this server"),
  ).toBeVisible();
});
