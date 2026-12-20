/*
 *  Copyright 2026 Colliery Software
 *  SPDX-License-Identifier: Apache-2.0
 */

import { expect, test, type Locator, type Page } from "@playwright/test";

import { DOCS_PY_PACKAGE, uploadOnce, waitBuilt } from "./docs-packages";
import { API_KEY, FAILED_ID, SERVER_URL, TENANT, openInNewTab, seedConnection } from "./env";

/**
 * CLOACINA-T-1544: the search palette. A control in the top bar, `/` and
 * Cmd-K (Ctrl-K) open it; it finds pages, workflows (also by a word of a
 * doc), executions (by the first characters of the id), triggers and
 * graphs, and "run" starts a workflow through the run dialog.
 *
 * The seeded lane gives `demo-slow-rust`, `demo-fail-rust` (one failed
 * execution) and the graph `demo_py_graph` (with docstrings). The spec
 * uploads `demo-py-workflow` (docs) and `demo-py-cron` (a cron trigger), unless
 * an earlier spec did, and pauses the cron at the end.
 */

const TRIGGER_PACKAGE = process.env.E2E_TRIGGER_PY_PACKAGE ?? "";
const CRON_PACKAGE = "demo-py-cron";
const CRON_WORKFLOW = "demo_py_cron_workflow";

const auth = { Authorization: `Bearer ${API_KEY}` };

type Trigger = {
  id: string;
  workflow_name: string;
  trigger_name: string | null;
  cron_expression: string | null;
};

async function triggers(page: Page): Promise<Trigger[]> {
  const res = await page.request.get(`${SERVER_URL}/v1/tenants/${TENANT}/triggers`, { headers: auth });
  return res.ok() ? (((await res.json()).items ?? []) as Trigger[]) : [];
}

/** The cron trigger of the cron package, once the server has it. */
async function cronTrigger(page: Page): Promise<Trigger> {
  await uploadOnce(page, TRIGGER_PACKAGE, CRON_PACKAGE);
  let found: Trigger | undefined;
  await expect
    .poll(
      async () => {
        found = (await triggers(page)).find((t) => t.workflow_name === CRON_WORKFLOW);
        return found !== undefined;
      },
      { timeout: 180_000, intervals: [2_000] },
    )
    .toBe(true);
  return found!;
}

function control(page: Page): Locator {
  return page.getByRole("banner").getByTestId("search-control");
}

function palette(page: Page): Locator {
  return page.getByRole("dialog", { name: "Search" });
}

function field(page: Page): Locator {
  return palette(page).getByRole("combobox", { name: "Search" });
}

/** The results of one kind. */
function group(page: Page, heading: string): Locator {
  return palette(page).getByRole("group", { name: heading, exact: true });
}

/** Press `/` once the shell is up, and wait for the palette. */
async function openWithSlash(page: Page): Promise<void> {
  await expect(control(page)).toBeVisible();
  await page.keyboard.press("/");
  await expect(field(page)).toBeFocused();
}

async function openWithClick(page: Page): Promise<void> {
  await control(page).click();
  await expect(field(page)).toBeFocused();
}

test.beforeEach(async ({ page }) => {
  await seedConnection(page);
});

test("the top bar has the search control on every page", async ({ page }) => {
  for (const path of ["/", "/executions", "/workflows", "/triggers", "/graphs", "/platform/health", "/access"]) {
    await page.goto(path);
    await expect(control(page)).toBeVisible();
    await expect(control(page)).toContainText("Search or run a workflow");
    await expect(control(page).locator("kbd")).toHaveText(["/", /^(⌘K|Ctrl K)$/]);
  }
});

test("/, Cmd-K and a click open the palette; Esc closes it and gives focus back", async ({ page }) => {
  await page.goto("/");
  await expect(page.getByRole("heading", { name: "Overview" })).toBeVisible();

  await openWithSlash(page);
  await expect(palette(page)).toBeVisible();
  await expect(field(page)).toBeFocused();
  // With no query: the pages.
  await expect(group(page, "Pages").getByRole("option")).toHaveCount(7);
  await page.keyboard.press("Escape");
  await expect(palette(page)).toHaveCount(0);

  await page.keyboard.press("ControlOrMeta+k");
  await expect(palette(page)).toBeVisible();
  await expect(field(page)).toBeFocused();
  await page.keyboard.press("Escape");
  await expect(palette(page)).toHaveCount(0);

  await openWithClick(page);
  await page.keyboard.press("Escape");
  await expect(palette(page)).toHaveCount(0);
  await expect(control(page)).toBeFocused();

  // A page: Up and Down move, Enter opens.
  await openWithSlash(page);
  await field(page).fill("health");
  await page.keyboard.press("Enter");
  await expect(palette(page)).toHaveCount(0);
  await expect(page).toHaveURL(/\/platform\/health$/);
  await openWithSlash(page);
  await field(page).fill("o");
  const options = palette(page).getByRole("option");
  await expect(options.first()).toHaveAttribute("aria-selected", "true");
  await page.keyboard.press("ArrowDown");
  await expect(options.nth(1)).toHaveAttribute("aria-selected", "true");
  await page.keyboard.press("ArrowUp");
  await page.keyboard.press("ArrowUp");
  await expect(options.last()).toHaveAttribute("aria-selected", "true");
  await page.keyboard.press("Escape");
});

test("/ does not open the palette while the user types in a field", async ({ page }) => {
  await page.goto("/executions");
  const filter = page.locator(".app-filterbar__search input");
  await filter.click();
  await page.keyboard.type("a/b");
  await expect(filter).toHaveValue("a/b");
  await expect(palette(page)).toHaveCount(0);
  // Cmd-K opens it from a field too.
  await page.keyboard.press("ControlOrMeta+k");
  await expect(palette(page)).toBeVisible();
  // `/` in the palette's own field is a character.
  await page.keyboard.type("/");
  await expect(field(page)).toHaveValue("/");
});

test("finds a workflow by name and by a word of its doc or of a task doc", async ({ page }) => {
  test.skip(!DOCS_PY_PACKAGE, "no docs packages provided by the harness");
  test.setTimeout(600_000);
  await uploadOnce(page, DOCS_PY_PACKAGE, "demo-py-workflow");
  await waitBuilt(page, "demo-py-workflow");
  // A Python package has its tasks, and so its task docs, only once the
  // reconciler has loaded it, after the build.
  await expect
    .poll(
      async () => {
        const res = await page.request.get(
          `${SERVER_URL}/v1/tenants/${TENANT}/workflows/demo-py-workflow`,
          { headers: auth },
        );
        return res.ok() ? ((await res.json()).tasks ?? []).length : 0;
      },
      { timeout: 120_000, intervals: [2_000] },
    )
    .toBeGreaterThan(0);

  await page.goto("/");
  await openWithSlash(page);
  await field(page).fill("demo_slow");
  const slow = group(page, "Workflows").getByRole("option", { name: /^demo-slow-rust \/ demo_slow_workflow/ });
  await expect(slow).toHaveAttribute("href", "/workflows/demo-slow-rust");
  // The first result: Enter opens it.
  await expect(palette(page).getByRole("option").first()).toHaveText(/demo-slow-rust/);
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(/\/workflows\/demo-slow-rust$/);

  // A word of the workflow doc (the module docstring).
  await openWithSlash(page);
  await field(page).fill("branching");
  const py = group(page, "Workflows").getByRole("option", { name: /demo-py-workflow \/ demo_py_workflow/ });
  await expect(py).toContainText(/branching Python workflow/i);
  // A word of a task doc.
  await field(page).fill("stage the demo batch");
  await expect(py).toContainText(/Stage the demo batch/);
  await py.click();
  await expect(page).toHaveURL(/\/workflows\/demo-py-workflow$/);
  await expect(palette(page)).toHaveCount(0);
});

test("finds an execution by the first characters of its id, or by its workflow", async ({
  page,
  context,
}) => {
  test.skip(!FAILED_ID, "no failed execution id provided by the harness");
  // CLOACINA-T-1575: the palette reads no page of newest executions; it asks
  // the server for the executions whose id starts with what is typed, so it
  // finds an execution of any age.
  const listed: string[] = [];
  page.on("request", (r) => {
    if (/\/v1\/tenants\/[^/]+\/executions\?/.test(r.url())) listed.push(r.url());
  });
  await page.goto("/");
  await openWithSlash(page);
  await expect(palette(page).getByRole("option").first()).toBeVisible();
  expect(listed.filter((u) => u.includes("limit=200"))).toEqual([]);
  const prefix = FAILED_ID.slice(0, 6);
  const lookup = page.waitForRequest((r) => r.url().includes(`id_prefix=${prefix}`));
  await field(page).fill(prefix);
  expect((await lookup).url()).not.toContain("workflow=");
  const hit = group(page, "Executions").getByRole("option", {
    name: new RegExp(`^${FAILED_ID.slice(0, 8)} · demo_fail_workflow`),
  });
  await expect(hit).toHaveAttribute("href", `/executions/${FAILED_ID}`);

  // Cmd-click opens it in a new tab, and the palette stays.
  const tab = await openInNewTab(context, hit);
  await expect(tab).toHaveURL(new RegExp(`/executions/${FAILED_ID}$`));
  await expect(tab.getByTestId("execution-status")).toBeVisible();
  await tab.close();
  await expect(palette(page)).toBeVisible();

  // Cmd-Enter in the field too.
  await field(page).focus();
  await expect(palette(page).getByRole("option").first()).toHaveAttribute("href", `/executions/${FAILED_ID}`);
  const [second] = await Promise.all([context.waitForEvent("page"), page.keyboard.press("ControlOrMeta+Enter")]);
  await expect(second).toHaveURL(new RegExp(`/executions/${FAILED_ID}$`));
  await second.close();

  // Enter opens it here.
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(new RegExp(`/executions/${FAILED_ID}$`));

  // By its workflow: all its executions, then the newest ones.
  await openWithSlash(page);
  await field(page).fill("demo_fail");
  const executions = group(page, "Executions").getByRole("option");
  await expect(executions.first()).toHaveText(/^All executions of demo_fail_workflow/);
  await expect(executions.first()).toHaveAttribute("href", "/executions?workflow=demo_fail_workflow");
  await expect(group(page, "Executions").getByRole("option", { name: new RegExp(FAILED_ID.slice(0, 8)) })).toBeVisible();
  await executions.first().click();
  await expect(page).toHaveURL(/\/executions\?workflow=demo_fail_workflow$/);
});

test.describe("with the cron package", () => {
  test.afterAll(async ({ browser }) => {
    if (!TRIGGER_PACKAGE) return;
    // Stop the cron, so its executions do not fill the lists of later specs.
    const page = await browser.newPage();
    const trigger = (await triggers(page)).find((t) => t.workflow_name === CRON_WORKFLOW);
    if (trigger) {
      await page.request.post(`${SERVER_URL}/v1/tenants/${TENANT}/triggers/${trigger.id}/pause`, {
        headers: auth,
      });
    }
    await page.close();
  });

  test("finds a trigger by its workflow or cron, and a graph by name or doc", async ({ page }) => {
    test.skip(!TRIGGER_PACKAGE, "no trigger package provided by the harness");
    test.setTimeout(420_000);
    const trigger = await cronTrigger(page);

    await page.goto("/");
    await openWithSlash(page);
    await field(page).fill(trigger.cron_expression ?? CRON_WORKFLOW);
    const triggerHit = group(page, "Triggers").getByRole("option").first();
    await expect(triggerHit).toHaveAttribute("href", `/triggers/${trigger.id}`);
    await field(page).fill("demo_py_cron");
    await group(page, "Triggers").getByRole("option").first().click();
    await expect(page).toHaveURL(new RegExp(`/triggers/${trigger.id}$`));

    await openWithSlash(page);
    await field(page).fill("demo_py_graph");
    await expect(group(page, "Graphs").getByRole("option").first()).toHaveAttribute("href", "/graphs/demo_py_graph");
    // A word of the doc of a node of the graph.
    await field(page).fill("narrow spread");
    const graph = group(page, "Graphs").getByRole("option", { name: /^demo_py_graph/ });
    await expect(graph).toContainText("narrow spread");
    await graph.click();
    await expect(page).toHaveURL(/\/graphs\/demo_py_graph$/);
  });

  test("run lists the workflows; Enter opens the run dialog, and Run starts an execution", async ({
    page,
  }) => {
    test.skip(!TRIGGER_PACKAGE, "no trigger package provided by the harness");
    test.setTimeout(420_000);
    await cronTrigger(page);

    await page.goto("/workflows");
    await openWithSlash(page);
    await field(page).fill("run");
    const runs = group(page, "Run").getByRole("option");
    await expect(runs.filter({ hasText: "Run demo_slow_workflow" })).toHaveCount(1);
    await expect(runs.filter({ hasText: `Run ${CRON_WORKFLOW}` })).toHaveCount(1);

    await field(page).fill(`run ${CRON_WORKFLOW}`);
    await expect(runs.first()).toHaveText(new RegExp(`^Run ${CRON_WORKFLOW}`));
    await page.keyboard.press("Enter");
    await expect(palette(page)).toHaveCount(0);
    const dialog = page.getByRole("dialog", { name: `Run ${CRON_WORKFLOW}` });
    await expect(dialog).toBeVisible();
    await dialog.getByRole("button", { name: "Run", exact: true }).click();
    await expect(page).toHaveURL(/\/executions\/[0-9a-f-]{36}$/);
    await expect(page.getByTestId("execution-status")).toBeVisible();
  });
});

test("no match says what to try", async ({ page }) => {
  await page.goto("/");
  await openWithSlash(page);
  await field(page).fill("zzqx-nothing-here");
  const status = palette(page).getByTestId("search-no-match");
  await expect(status).toContainText("No matches for “zzqx-nothing-here”.");
  await expect(status).toContainText("Try a workflow name, or the first characters of an execution id.");
  await expect(palette(page).getByRole("option")).toHaveCount(0);
});

test("at 390 px the control is an icon and the palette takes the full width", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/workflows");
  const icon = control(page);
  await expect(icon).toBeVisible();
  await expect(icon.locator(".app-search__label")).toBeHidden();
  const box = (await icon.boundingBox())!;
  expect(box.width).toBeLessThanOrEqual(40);
  expect(box.height).toBeGreaterThanOrEqual(36);
  // On the first row, with the health control.
  const health = (await page.locator(".app-health__trigger").boundingBox())!;
  expect(Math.abs(box.y - health.y)).toBeLessThan(8);

  await icon.click();
  await expect(field(page)).toBeFocused();
  // After the opening animation (a scale from 0.99).
  await expect
    .poll(async () => {
      const panel = (await palette(page).boundingBox())!;
      return [Math.round(panel.x), Math.round(panel.width)];
    })
    .toEqual([0, 390]);
  await field(page).fill("graphs");
  await group(page, "Pages").getByRole("option", { name: /^Graphs/ }).click();
  await expect(page).toHaveURL(/\/graphs$/);
});
