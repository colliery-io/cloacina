/*
 *  Copyright 2026 Colliery Software
 *  SPDX-License-Identifier: Apache-2.0
 */

import { expect, test, type Page } from "@playwright/test";

import { FAILED_ID, TENANT, seedConnection } from "./env";

/**
 * CLOACINA-T-1539 — one vocabulary ("execution" is the noun, "Run" the verb),
 * and empty states that say how to get the first item.
 *
 * The seeded lane has workflows, executions, a trigger and a graph, so the
 * empty cases feed empty lists with `page.route`.
 */

const DOCS = "https://colliery-io.github.io/cloacina/";

/** Answer each request that matches `pattern` with an empty list. */
async function feedEmpty(page: Page, pattern: RegExp, tenant: boolean): Promise<void> {
  const json = tenant ? { tenant_id: TENANT, items: [], total: 0 } : { items: [], total: 0 };
  await page.route(pattern, (route) => route.fulfill({ json }));
}

test("the Graphs page with no graphs shows one empty state with its links", async ({ page }) => {
  await seedConnection(page);
  await feedEmpty(page, /\/v1\/health\/(graphs|reactors|accumulators)$/, false);

  await page.goto("/graphs");
  await expect(page.getByRole("heading", { name: "Graphs", exact: true, level: 1 })).toBeVisible();
  const empty = page.getByTestId("graphs-empty");
  await expect(empty).toContainText("No graphs yet.");
  await expect(empty.getByRole("link", { name: "Upload package", exact: true })).toHaveAttribute(
    "href",
    "/workflows/upload",
  );
  await expect(empty.getByTestId("docs-link")).toHaveAttribute(
    "href",
    `${DOCS}tutorials/service/04-packaging/`,
  );
  // No tiles and no sections.
  await expect(page.getByText("Graphs running")).toHaveCount(0);
  await expect(page.getByRole("heading", { name: "Reactors" })).toHaveCount(0);
  await expect(page.getByRole("heading", { name: "Accumulators" })).toHaveCount(0);
  await expect(page.locator(".cl-empty")).toHaveCount(1);

  await page.unrouteAll({ behavior: "ignoreErrors" });
});

test("Executions with no executions says to run a workflow", async ({ page }) => {
  await seedConnection(page);
  await feedEmpty(page, /\/v1\/tenants\/[^/]+\/executions(\?|$)/, true);

  await page.goto("/executions");
  const empty = page.locator(".cl-empty");
  await expect(empty).toContainText("No executions yet.");
  await expect(empty).toContainText("cloacinactl workflow run");
  await expect(empty.getByRole("link", { name: "Open workflows" })).toHaveAttribute(
    "href",
    "/workflows",
  );
  await expect(page.getByText("0 executions · 0 running · 0 failed")).toBeVisible();

  // With a filter, the list says that nothing matches.
  await page.goto("/executions?status=Failed");
  await expect(page.locator(".cl-empty")).toHaveText("No executions match.");

  await page.unrouteAll({ behavior: "ignoreErrors" });
});

test("Triggers with no triggers says triggers and links the docs", async ({ page }) => {
  await seedConnection(page);
  await feedEmpty(page, /\/v1\/tenants\/[^/]+\/triggers(\?|$)/, true);

  await page.goto("/triggers");
  const empty = page.locator(".cl-empty");
  await expect(empty).toContainText("No triggers.");
  await expect(page.getByText(/schedules/)).toHaveCount(0);
  await expect(empty.getByTestId("docs-link")).toHaveAttribute(
    "href",
    `${DOCS}explanation/primitives/scheduling/trigger/`,
  );

  await page.unrouteAll({ behavior: "ignoreErrors" });
});

test("Workflows with no workflows links the upload page", async ({ page }) => {
  await seedConnection(page);
  // The page asks for the packages with no build too (`?include_unbuilt=true`).
  await feedEmpty(page, /\/v1\/tenants\/[^/]+\/workflows(\?.*)?$/, true);

  await page.goto("/workflows");
  const empty = page.locator(".cl-empty");
  await expect(empty).toContainText("No workflows yet.");
  await expect(empty).toContainText("cloacinactl package upload");
  await expect(empty.getByRole("link", { name: "Upload package", exact: true })).toHaveAttribute(
    "href",
    "/workflows/upload",
  );

  await page.unrouteAll({ behavior: "ignoreErrors" });
});

test("a workflow shows its package and its name, and its button says Run", async ({ page }) => {
  await seedConnection(page);

  await page.goto("/workflows");
  const row = page.getByRole("row").filter({ hasText: "demo-slow-rust" });
  await expect(row.getByText("/ demo_slow_workflow", { exact: true })).toBeVisible();
  await expect(page.getByRole("columnheader", { name: "Recent executions" })).toBeVisible();

  await page.goto("/workflows/demo-slow-rust");
  await expect(
    page.getByRole("heading", { name: "demo-slow-rust / demo_slow_workflow", exact: true }),
  ).toBeVisible();
  await expect(page.getByRole("button", { name: "Run", exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: /Execute/ })).toHaveCount(0);
});

test("an execution's button says Run again", async ({ page }) => {
  test.skip(!FAILED_ID, "no failed execution seeded");
  await seedConnection(page);

  await page.goto(`/executions/${FAILED_ID}`);
  await expect(page.getByRole("button", { name: "Run again", exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: /Re-run/ })).toHaveCount(0);
});
