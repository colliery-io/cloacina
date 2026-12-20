/*
 *  Copyright 2026 Colliery Software
 *  SPDX-License-Identifier: Apache-2.0
 */

import { expect, test, type Page } from "@playwright/test";
import { API_KEY, SERVER_URL, TENANT, seedConnection } from "./env";
import {
  DOCS_PY_PACKAGE,
  DOCS_PY_PACKAGE_V2,
  DOCS_RUST_PACKAGE,
  expectAuthorGuideLink,
  upload,
  uploadOnce,
  waitBuilt,
} from "./docs-packages";

const auth = { Authorization: `Bearer ${API_KEY}` };
const PY_VERSIONS = `${SERVER_URL}/v1/tenants/${TENANT}/workflows/demo-py-workflow/versions`;

/** Make `version` of demo-py-workflow the version in service. */
async function activate(page: Page, version: string) {
  const res = await page.request.post(`${PY_VERSIONS}/${version}/activate`, { headers: auth });
  expect(res.ok(), `activate ${version}: HTTP ${res.status()}`).toBe(true);
}

/**
 * Wait until `version` of demo-py-workflow is in service and loaded: a Python
 * package has its tasks once the reconciler has loaded it.
 */
async function waitInService(page: Page, version: string) {
  await expect
    .poll(
      async () => {
        const res = await page.request.get(
          `${SERVER_URL}/v1/tenants/${TENANT}/workflows/demo-py-workflow`,
          { headers: auth },
        );
        if (!res.ok()) return `HTTP ${res.status()}`;
        const d = await res.json();
        return `${d.version} ${String(d.build_status).toLowerCase()} tasks=${(d.tasks ?? []).length > 0}`;
      },
      { timeout: 300_000, intervals: [2_000] },
    )
    .toBe(`${version} success tasks=true`);
}

/**
 * Package docs on the workflow page (CLOACINA-T-1533). The lane packs a Rust
 * and a Python package with docs (`examples/fixtures/docs-rust`,
 * `demo-py-workflow`); this spec uploads them through the UI (unless the
 * graph docs spec already did), waits for the build, and checks the Docs
 * tab (`?tab=docs`, CLOACINA-T-1538) and the task doc panel.
 *
 * CLOACINA-T-1546: the same panel opens from a task of an execution, and a
 * task or a workflow with no doc links to the author guide.
 */

/**
 * Start an execution of `workflow` with the API, and give its id. The server
 * loads a package some time after its build, so the call is tried again.
 */
async function startExecution(page: Page, workflow: string, context: object): Promise<string> {
  let id = "";
  await expect
    .poll(
      async () => {
        const res = await page.request.post(
          `${SERVER_URL}/v1/tenants/${TENANT}/workflows/${workflow}/execute`,
          { headers: { Authorization: `Bearer ${API_KEY}` }, data: { context } },
        );
        if (!res.ok()) return `HTTP ${res.status()}`;
        id = (await res.json()).execution_id;
        return "started";
      },
      { timeout: 120_000, intervals: [2_000] },
    )
    .toBe("started");
  return id;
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
    test.skip(!DOCS_RUST_PACKAGE || !DOCS_PY_PACKAGE, "no docs packages provided by the harness");
    // The Rust package is a cargo build in the compiler.
    test.setTimeout(1_200_000);

    await uploadOnce(page, DOCS_RUST_PACKAGE, "docs-rust");
    await uploadOnce(page, DOCS_PY_PACKAGE, "demo-py-workflow");
    await waitBuilt(page, "docs-rust");
    await waitBuilt(page, "demo-py-workflow");

    // Rust: the `///` doc of the #[workflow] item, with its Mermaid diagram.
    await page.goto("/workflows/docs-rust?tab=docs");
    const docs = page.getByTestId("workflow-docs");
    await expect(docs.locator(".app-markdown h1")).toHaveText("Docs workflow");
    await expect(docs).toContainText("Extracts a batch, then loads it.");
    const diagram = docs.locator(".app-mermaid");
    await expect(diagram).toHaveAttribute("data-state", "ok");
    await expect(diagram.locator(".app-mermaid__diagram svg")).toContainText("extract");

    let panel = await openTask(page, "extract");
    await expect(panel.getByTestId("doc-what")).toContainText("stages the batch.");
    await expect(panel.getByTestId("doc-what").locator("li")).toHaveText([
      "reads the source",
      "marks the context",
    ]);
    await expect(panel.getByTestId("doc-why")).toContainText(
      "the load reads only a staged batch.",
    );
    await closePanel(page);

    // A task with only a summary: no Why part.
    panel = await openTask(page, "load");
    await expect(panel.getByTestId("doc-what")).toContainText("Loads the staged batch.");
    await expect(panel.getByTestId("doc-why")).toHaveCount(0);
    await closePanel(page);

    // Python: the module docstring of the entry module.
    await page.goto("/workflows/demo-py-workflow?tab=docs");
    const pyDocs = page.getByTestId("workflow-docs");
    await expect(pyDocs).toContainText("A branching Python workflow");
    const pyDiagram = pyDocs.locator(".app-mermaid");
    await expect(pyDiagram).toHaveAttribute("data-state", "ok");
    await expect(pyDiagram.locator(".app-mermaid__diagram svg")).toContainText("validate");

    panel = await openTask(page, "prepare");
    await expect(panel.getByTestId("doc-what")).toContainText("Stage the demo batch");
    await expect(panel.getByTestId("doc-why")).toContainText("Every branch keys off");
    await closePanel(page);

    // A task with no docstring: one line, with the author guide
    // (CLOACINA-T-1546).
    panel = await openTask(page, "validate");
    await expect(panel.getByTestId("doc-parts")).toHaveCount(0);
    await expect(panel.getByTestId("doc-none")).toContainText("No doc.");
    await expectAuthorGuideLink(panel);
    await closePanel(page);

    // The list keeps the one-line description, not the doc.
    await page.goto("/workflows");
    await expect(
      page.getByText("Docs fixture: a workflow, a reactor, accumulators and a graph, each with a doc"),
    ).toBeVisible();
    await expect(page.getByText("Extracts a batch, then loads it.")).toHaveCount(0);
  });

  test("a task of an execution opens the doc panel of the workflow page", async ({ page }) => {
    test.skip(!DOCS_PY_PACKAGE, "no docs packages provided by the harness");
    test.setTimeout(600_000);
    await uploadOnce(page, DOCS_PY_PACKAGE, "demo-py-workflow");
    await waitBuilt(page, "demo-py-workflow");
    const id = await startExecution(page, "demo_py_workflow", { source_id: "docs", batch_size: 1 });

    await page.goto(`/executions/${id}`);
    // A live execution draws its graph again on each poll: wait for the end.
    await expect(page.getByTestId("execution-status")).toContainText(/completed/i, {
      timeout: 120_000,
    });

    // A task of the task graph.
    await page.locator('[data-testid="execution-graph"] [data-id="prepare"]').click();
    let panel = page.getByRole("dialog", { name: "prepare" });
    await expect(panel.getByTestId("doc-what")).toContainText("Stage the demo batch");
    await expect(panel.getByTestId("doc-why")).toContainText("Every branch keys off");
    await closePanel(page);

    // A task of the task table: its name opens the doc.
    const row = (task: string) =>
      page.getByRole("row").filter({ has: page.getByRole("button", { name: task, exact: true }) });
    await row("transform").getByRole("button", { name: "transform", exact: true }).click();
    panel = page.getByRole("dialog", { name: "transform" });
    await expect(panel.getByTestId("doc-what")).toContainText("Apply the demo transformation");
    await expect(panel.getByTestId("doc-why")).toContainText("Runs in parallel with validate");
    await closePanel(page);

    // The other content of the row stays, and does not open the panel.
    await expect(row("transform")).toContainText(/completed/i);
    await row("transform").locator("summary", { hasText: "Output" }).click();
    await expect(row("transform").locator("details[open]")).toHaveCount(1);
    await expect(page.getByRole("dialog")).toHaveCount(0);

    // A task with no doc: one line, with the author guide.
    await row("validate").getByRole("button", { name: "validate", exact: true }).click();
    panel = page.getByRole("dialog", { name: "validate" });
    await expect(panel.getByTestId("doc-none")).toContainText("No doc.");
    await expect(panel.getByTestId("doc-parts")).toHaveCount(0);
    await expectAuthorGuideLink(panel);
    await closePanel(page);

    // The workflow page shows the same execution in its first tab, with the
    // same panel.
    await page.goto("/workflows/demo-py-workflow");
    await expect(page.getByRole("link", { name: new RegExp(`^${id}`) })).toBeVisible();
    await row("prepare").getByRole("button", { name: "prepare", exact: true }).click();
    panel = page.getByRole("dialog", { name: "prepare" });
    await expect(panel.getByTestId("doc-what")).toContainText("Stage the demo batch");
    await closePanel(page);

    // The panel of the workflow's own task graph still opens.
    panel = await openTask(page, "prepare");
    await expect(panel.getByTestId("doc-why")).toContainText("Every branch keys off");
    await closePanel(page);
  });

  test("a workflow with no doc says how to add one and links to the author guide", async ({
    page,
  }) => {
    // The seeded demo-slow-rust has no doc on its #[workflow] item.
    await page.goto("/workflows/demo-slow-rust");
    await page.getByRole("tab", { name: "Docs" }).click();
    const docs = page.getByTestId("workflow-docs");
    await expect(docs).toContainText("This workflow has no doc.");
    await expect(docs).toContainText("#[workflow]");
    await expectAuthorGuideLink(docs);
    await expect(docs.locator(".app-markdown")).toHaveCount(0);
  });

  test("an execution of a version no longer in service shows the docs of that version", async ({
    page,
  }) => {
    test.skip(!DOCS_PY_PACKAGE || !DOCS_PY_PACKAGE_V2, "no docs packages provided by the harness");
    test.setTimeout(900_000);
    await uploadOnce(page, DOCS_PY_PACKAGE, "demo-py-workflow");
    await waitBuilt(page, "demo-py-workflow");
    // An earlier try of this test can have left 0.1.1 in service.
    await activate(page, "0.1.0");
    await waitInService(page, "0.1.0");

    // An execution of 0.1.0.
    const id = await startExecution(page, "demo_py_workflow", { source_id: "docs", batch_size: 1 });
    await page.goto(`/executions/${id}`);
    await expect(page.getByTestId("execution-status")).toContainText(/completed/i, {
      timeout: 120_000,
    });
    const ran = await page.request.get(`${SERVER_URL}/v1/tenants/${TENANT}/executions/${id}`, {
      headers: auth,
    });
    expect(((await ran.json()).packages ?? []).map((p: { version: string }) => p.version)).toEqual([
      "0.1.0",
    ]);

    // Version 0.1.1 replaces it, with another doc of `transform`.
    const versions = await (await page.request.get(PY_VERSIONS, { headers: auth })).json();
    if (versions.items.some((v: { version: string }) => v.version === "0.1.1")) {
      await activate(page, "0.1.1");
    } else {
      await upload(page, DOCS_PY_PACKAGE_V2);
    }
    await waitInService(page, "0.1.1");

    // The execution shows the doc of the version it ran.
    await page.goto(`/executions/${id}`);
    await expect(page.getByTestId("execution-status")).toContainText(/completed/i);
    const row = page
      .getByRole("row")
      .filter({ has: page.getByRole("button", { name: "transform", exact: true }) });
    await row.getByRole("button", { name: "transform", exact: true }).click();
    let panel = page.getByRole("dialog", { name: "transform" });
    await expect(panel.getByTestId("doc-why")).toContainText(
      "Runs in parallel with validate to demonstrate the fan-out shape.",
    );
    await expect(panel.getByTestId("doc-why")).not.toContainText("0.1.1");
    await expect(panel.getByTestId("doc-unavailable")).toHaveCount(0);
    await closePanel(page);

    // The workflow page shows the version in service.
    await page.goto("/workflows/demo-py-workflow");
    panel = await openTask(page, "transform");
    await expect(panel.getByTestId("doc-why")).toContainText(
      "Version 0.1.1 runs it beside validate.",
    );
    await closePanel(page);

    // The specs that follow find 0.1.0 in service.
    await activate(page, "0.1.0");
    await waitInService(page, "0.1.0");
  });
});
