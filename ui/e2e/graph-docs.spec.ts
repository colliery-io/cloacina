/*
 *  Copyright 2026 Colliery Software
 *  SPDX-License-Identifier: Apache-2.0
 */

import { expect, test, type Page } from "@playwright/test";

import { API_KEY, SERVER_URL, seedConnection } from "./env";

/**
 * CLOACINA-T-1534: the graph detail page shows the graph doc in a Docs
 * section, and a click on a reactor or accumulator node opens a side panel
 * with its doc. The ui-e2e lane uploads `docs-rust` (graph `docs_graph`,
 * reactor `docs_reactor`, accumulators `alpha` with no doc and `history`)
 * and `demo-py-graph` (docstrings), and waits for both graphs to load.
 */

async function graph(page: Page, name: string) {
  const res = await page.request.get(`${SERVER_URL}/v1/health/graphs/${name}`, {
    headers: { Authorization: `Bearer ${API_KEY}` },
  });
  expect(res.ok(), `graph ${name} is loaded`).toBeTruthy();
  return (await res.json()) as { fires: number };
}

async function openNode(page: Page, id: string, title: string) {
  await page.locator(`svg.cl-dag [data-id="${id}"]`).click();
  const panel = page.getByRole("dialog", { name: title });
  await expect(panel).toBeVisible();
  return panel;
}

async function closePanel(page: Page) {
  await page.keyboard.press("Escape");
  await expect(page.getByRole("dialog")).toHaveCount(0);
}

test("a Rust graph shows its doc and the doc of each node", async ({ page }) => {
  await graph(page, "docs_graph");
  await seedConnection(page);
  await page.goto("/graphs/docs_graph");
  await expect(page.getByRole("heading", { name: "docs_graph" })).toBeVisible();

  // The graph doc: markdown and a Mermaid diagram.
  const docs = page.getByTestId("graph-docs");
  await expect(docs.locator(".app-markdown h1")).toHaveText("Doubler");
  await expect(docs.locator(".app-markdown code").first()).toHaveText("alpha");
  const diagram = docs.locator(".app-mermaid");
  await expect(diagram).toHaveAttribute("data-state", "ok");
  await expect(diagram.locator(".app-mermaid__diagram svg")).toContainText("compute");

  // The reactor.
  let panel = await openNode(page, "reactor:docs_reactor", "docs_reactor");
  await expect(panel.getByTestId("node-doc-what")).toContainText("fires the graph on each new reading");
  await expect(panel.getByTestId("node-doc-why")).toContainText(
    "the graph must answer each reading at once",
  );
  await closePanel(page);

  // An accumulator with a doc.
  panel = await openNode(page, "acc:history", "history");
  await expect(panel.getByTestId("node-doc-what")).toContainText("the last five readings");
  await expect(panel.getByTestId("node-doc-why")).toContainText(
    "an operator reads the recent values",
  );
  await closePanel(page);

  // An accumulator with no doc.
  panel = await openNode(page, "acc:alpha", "alpha");
  await expect(panel.getByText("No docs")).toBeVisible();
  await expect(panel.locator(".app-markdown")).toHaveCount(0);
  await closePanel(page);

  // Force-fire still works on the page.
  const before = (await graph(page, "docs_graph")).fires;
  await page.getByRole("button", { name: "⚡ Force-fire" }).click();
  await expect
    .poll(async () => (await graph(page, "docs_graph")).fires, { timeout: 30_000 })
    .toBeGreaterThan(before);
  await expect(page.getByRole("dialog")).toHaveCount(0);
});

test("a Python graph shows its module docstring and node docstrings", async ({ page }) => {
  await graph(page, "demo_py_graph");
  await seedConnection(page);
  await page.goto("/graphs/demo_py_graph");
  await expect(page.getByRole("heading", { name: "demo_py_graph" })).toBeVisible();

  await expect(page.getByTestId("graph-docs").locator(".app-markdown")).toContainText(
    "Demo Python computation graph",
  );

  let panel = await openNode(page, "acc:py_alpha", "py_alpha");
  await expect(panel.getByTestId("node-doc-what")).toContainText("the latest bid and ask");
  await expect(panel.getByTestId("node-doc-why")).toContainText(
    "the decision node trades only on a narrow spread",
  );
  await closePanel(page);

  panel = await openNode(page, "reactor:demo_py_graph_rx", "demo_py_graph_rx");
  await expect(panel.locator(".app-markdown")).toContainText("Fires the graph on each quote.");
  await closePanel(page);

  // A compute node has no doc panel.
  await page.locator('svg.cl-dag [data-id="decision"]').click();
  await expect(page.getByRole("dialog")).toHaveCount(0);
});
