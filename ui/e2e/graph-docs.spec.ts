/*
 *  Copyright 2026 Colliery Software
 *  SPDX-License-Identifier: Apache-2.0
 */

import { expect, test, type Page } from "@playwright/test";

import { DOCS_RUST_PACKAGE, expectAuthorGuideLink, uploadOnce, waitBuilt } from "./docs-packages";
import { API_KEY, SERVER_URL, seedConnection } from "./env";

/**
 * CLOACINA-T-1534: the graph detail page shows the graph doc in its Docs
 * tab (CLOACINA-T-1538), and a click on a reactor or accumulator node opens a side panel
 * with its doc. The spec uploads `docs-rust` through the UI, unless the
 * workflow docs spec already did (graph `docs_graph`, reactor
 * `docs_reactor`, accumulators `alpha` with no doc and `history`). The
 * lane seeds `demo-py-graph` (docstrings) and waits for it.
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
  test.skip(!DOCS_RUST_PACKAGE, "no docs packages provided by the harness");
  // The Rust package is a cargo build in the compiler.
  test.setTimeout(1_200_000);
  await seedConnection(page);
  await uploadOnce(page, DOCS_RUST_PACKAGE, "docs-rust");
  await waitBuilt(page, "docs-rust");
  // The server loads the graph after the build.
  await expect
    .poll(
      async () =>
        (
          await page.request.get(`${SERVER_URL}/v1/health/graphs/docs_graph`, {
            headers: { Authorization: `Bearer ${API_KEY}` },
          })
        ).status(),
      { timeout: 300_000, intervals: [2_000] },
    )
    .toBe(200);
  await page.goto("/graphs/docs_graph");
  await expect(page.getByRole("heading", { name: "docs_graph" })).toBeVisible();

  // The graph doc, in the Docs tab: markdown and a Mermaid diagram.
  await page.getByRole("tab", { name: "Docs" }).click();
  const docs = page.getByTestId("graph-docs");
  await expect(docs.locator(".app-markdown h1")).toHaveText("Doubler");
  await expect(docs.locator(".app-markdown code").first()).toHaveText("alpha");
  const diagram = docs.locator(".app-mermaid");
  await expect(diagram).toHaveAttribute("data-state", "ok");
  await expect(diagram.locator(".app-mermaid__diagram svg")).toContainText("compute");

  // The topology is in the Live tab. The reactor.
  await page.getByRole("tab", { name: "Live" }).click();
  let panel = await openNode(page, "reactor:docs_reactor", "docs_reactor");
  await expect(panel.getByTestId("doc-what")).toContainText("fires the graph on each new reading");
  await expect(panel.getByTestId("doc-why")).toContainText(
    "the graph must answer each reading at once",
  );
  await closePanel(page);

  // An accumulator with a doc.
  panel = await openNode(page, "acc:history", "history");
  await expect(panel.getByTestId("doc-what")).toContainText("the last five readings");
  await expect(panel.getByTestId("doc-why")).toContainText(
    "an operator reads the recent values",
  );
  await closePanel(page);

  // An accumulator with no doc: one line, with the author guide
  // (CLOACINA-T-1546).
  panel = await openNode(page, "acc:alpha", "alpha");
  await expect(panel.getByTestId("doc-none")).toContainText("No doc.");
  await expectAuthorGuideLink(panel);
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

  await page.getByRole("tab", { name: "Docs" }).click();
  await expect(page.getByTestId("graph-docs").locator(".app-markdown")).toContainText(
    "Demo Python computation graph",
  );
  await page.getByRole("tab", { name: "Live" }).click();

  let panel = await openNode(page, "acc:py_alpha", "py_alpha");
  await expect(panel.getByTestId("doc-what")).toContainText("the latest bid and ask");
  await expect(panel.getByTestId("doc-why")).toContainText(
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

test("a graph with no doc says how to add one and links to the author guide", async ({ page }) => {
  // CLOACINA-T-1546. Each graph of the lane has a doc, so the test takes the
  // doc out of the server's answer for `demo_py_graph`.
  await page.route("**/v1/health/graphs/demo_py_graph", async (route) => {
    const response = await route.fetch();
    await route.fulfill({ response, json: { ...(await response.json()), graph_doc: null } });
  });
  await seedConnection(page);
  await page.goto("/graphs/demo_py_graph?tab=docs");

  const docs = page.getByTestId("graph-docs");
  await expect(docs).toContainText("This graph has no doc.");
  await expect(docs).toContainText("#[computation_graph]");
  await expectAuthorGuideLink(docs);
  await expect(docs.locator(".app-markdown")).toHaveCount(0);
  // The page polls the graph, so a request can still be in the route when
  // the test ends; without this its error lands on the next test.
  await page.unrouteAll({ behavior: "ignoreErrors" });
});
