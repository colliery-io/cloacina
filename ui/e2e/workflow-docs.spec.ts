/*
 *  Copyright 2026 Colliery Software
 *  SPDX-License-Identifier: Apache-2.0
 */

import { expect, test, type Page } from "@playwright/test";
import { API_KEY, SERVER_URL, TENANT, seedConnection } from "./env";

/**
 * Package docs on the workflow page (CLOACINA-T-1533). The lane packs a Rust
 * and a Python package with docs (`examples/fixtures/docs-rust`,
 * `demo-py-workflow`); this spec uploads them through the UI, waits for the
 * build, and checks the Docs section and the task doc panel.
 */

const RUST_PACKAGE = process.env.E2E_DOCS_RUST_PACKAGE ?? "";
const PY_PACKAGE = process.env.E2E_DOCS_PY_PACKAGE ?? "";

async function upload(page: Page, archive: string) {
  await page.goto("/workflows/upload");
  await page.setInputFiles('input[type="file"][accept=".cloacina"]', archive);
  await page.getByRole("button", { name: "Upload" }).click();
  await expect(page.getByText(/package registered/i)).toBeVisible({ timeout: 30_000 });
}

/** Wait until the compiler has built the package and stored its docs. */
async function waitBuilt(page: Page, name: string) {
  await expect
    .poll(
      async () => {
        const res = await page.request.get(`${SERVER_URL}/v1/tenants/${TENANT}/workflows/${name}`, {
          headers: { Authorization: `Bearer ${API_KEY}` },
        });
        if (!res.ok()) return `HTTP ${res.status()}`;
        const d = await res.json();
        if (String(d.build_status).toLowerCase() === "failed") {
          throw new Error(`${name} build failed: ${d.build_error}`);
        }
        return `${String(d.build_status).toLowerCase()} doc=${d.workflow_doc ? "yes" : "no"}`;
      },
      { timeout: 900_000, intervals: [2_000] },
    )
    .toBe("success doc=yes");
}

/** Open the task doc panel of `task` from the task graph. */
async function openTask(page: Page, task: string) {
  await page.getByRole("tab", { name: "Operational history" }).click();
  await page.locator(`[data-testid="workflow-graph"] [data-id="${task}"]`).click();
  const panel = page.getByRole("dialog");
  await expect(panel).toBeVisible();
  await expect(panel).toContainText(task);
  return panel;
}

async function closePanel(page: Page) {
  await page.keyboard.press("Escape");
  await expect(page.getByRole("dialog")).toHaveCount(0);
}

test.describe("workflow docs", () => {
  test.beforeEach(async ({ page }) => {
    await seedConnection(page);
  });

  test("a Rust and a Python package show the workflow doc and each task doc", async ({ page }) => {
    test.skip(!RUST_PACKAGE || !PY_PACKAGE, "no docs packages provided by the harness");
    // The Rust package is a cargo build in the compiler.
    test.setTimeout(1_200_000);

    await upload(page, RUST_PACKAGE);
    await upload(page, PY_PACKAGE);
    await waitBuilt(page, "docs-rust");
    await waitBuilt(page, "demo-py-workflow");

    // Rust: the `///` doc of the #[workflow] item, with its Mermaid diagram.
    await page.goto("/workflows/docs-rust");
    const docs = page.getByTestId("workflow-docs");
    await expect(docs.locator(".app-markdown h1")).toHaveText("Docs workflow");
    await expect(docs).toContainText("Extracts a batch, then loads it.");
    const diagram = docs.locator(".app-mermaid");
    await expect(diagram).toHaveAttribute("data-state", "ok");
    await expect(diagram.locator(".app-mermaid__diagram svg")).toContainText("extract");

    let panel = await openTask(page, "extract");
    await expect(panel.getByTestId("task-doc-what")).toContainText("stages the batch.");
    await expect(panel.getByTestId("task-doc-what").locator("li")).toHaveText([
      "reads the source",
      "marks the context",
    ]);
    await expect(panel.getByTestId("task-doc-why")).toContainText(
      "the load reads only a staged batch.",
    );
    await closePanel(page);

    // A task with only a summary: no Why part.
    panel = await openTask(page, "load");
    await expect(panel.getByTestId("task-doc-what")).toContainText("Loads the staged batch.");
    await expect(panel.getByTestId("task-doc-why")).toHaveCount(0);
    await closePanel(page);

    // Python: the module docstring of the entry module.
    await page.goto("/workflows/demo-py-workflow");
    const pyDocs = page.getByTestId("workflow-docs");
    await expect(pyDocs).toContainText("A branching Python workflow");
    const pyDiagram = pyDocs.locator(".app-mermaid");
    await expect(pyDiagram).toHaveAttribute("data-state", "ok");
    await expect(pyDiagram.locator(".app-mermaid__diagram svg")).toContainText("validate");

    panel = await openTask(page, "prepare");
    await expect(panel.getByTestId("task-doc-what")).toContainText("Stage the demo batch");
    await expect(panel.getByTestId("task-doc-why")).toContainText("Every branch keys off");
    await closePanel(page);

    // A task with no docstring.
    panel = await openTask(page, "validate");
    await expect(panel.getByTestId("task-doc")).toHaveCount(0);
    await expect(panel).toContainText("No docs");
    await closePanel(page);

    // The list keeps the one-line description, not the doc.
    await page.goto("/workflows");
    await expect(
      page.getByText("Docs fixture: a workflow, a reactor, accumulators and a graph, each with a doc"),
    ).toBeVisible();
    await expect(page.getByText("Extracts a batch, then loads it.")).toHaveCount(0);
  });

  test("a workflow with no doc says No docs", async ({ page }) => {
    // The seeded demo-slow-rust has no doc on its #[workflow] item.
    await page.goto("/workflows/demo-slow-rust");
    const docs = page.getByTestId("workflow-docs");
    await expect(docs).toContainText("No docs");
    await expect(docs.locator(".app-markdown")).toHaveCount(0);
  });
});
