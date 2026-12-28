/*
 *  Copyright 2026 Colliery Software
 *  SPDX-License-Identifier: Apache-2.0
 */

import { expect, test, type Locator, type Page } from "@playwright/test";

import { uploadOnce } from "./docs-packages";
import { API_KEY, FAILED_ID, SERVER_URL, TENANT, openInNewTab, seedConnection } from "./env";

/**
 * CLOACINA-T-1538: names and rows are links, tabs and filters are in the URL,
 * and each page sets the browser title.
 *
 * The seeded lane gives `demo-slow-rust` (workflow `demo_slow_workflow`),
 * `demo-fail-rust` (`demo_fail_workflow`, one failed execution that the
 * harness started through the API) and the graph `demo_py_graph`. The lane
 * also packs `demo-py-cron`, a package with a cron trigger; the trigger test
 * uploads it and pauses its trigger at the end.
 */

const TRIGGER_PACKAGE = process.env.E2E_TRIGGER_PY_PACKAGE ?? "";
const CRON_PACKAGE = "demo-py-cron";
const CRON_WORKFLOW = "demo_py_cron_workflow";
/** The name of the cron trigger of the package: its Python function. */
const CRON_TRIGGER = "demo_py_cron_trigger";

const auth = { Authorization: `Bearer ${API_KEY}` };

type Trigger = {
  id: string;
  workflow_name: string;
  trigger_name: string | null;
  cron_expression: string | null;
};
type Execution = { id: string; trigger_origin: string | null };
type ExecutionDetail = { trigger_origin: string | null; trigger: { id: string } | null };

/** A second trigger of the cron workflow: a named instance with its own cron. */
const SECOND_INSTANCE = "t1568-second";
const SECOND_CRON = "*/20 * * * * *";

/** What the Started by field shows for `trigger`. */
function startedByLabel(trigger: Trigger): string {
  if (trigger.trigger_name) return trigger.trigger_name;
  return trigger.cron_expression ? `cron ${trigger.cron_expression}` : trigger.workflow_name;
}

/**
 * An execution of `workflow` whose detail names the schedule `scheduleId`,
 * once the schedule has fired.
 */
async function executionStartedBy(page: Page, workflow: string, scheduleId: string): Promise<string> {
  let found: string | undefined;
  await expect
    .poll(
      async () => {
        const rows = await items<Execution>(page, `executions?workflow=${workflow}`);
        for (const row of rows.filter((e) => !e.trigger_origin).slice(0, 20)) {
          const res = await page.request.get(
            `${SERVER_URL}/v1/tenants/${TENANT}/executions/${row.id}`,
            { headers: auth },
          );
          if (!res.ok()) continue;
          const detail = (await res.json()) as ExecutionDetail;
          if (detail.trigger?.id === scheduleId) {
            found = row.id;
            return true;
          }
        }
        return false;
      },
      { timeout: 180_000, intervals: [3_000] },
    )
    .toBe(true);
  return found!;
}

async function items<T>(page: Page, path: string): Promise<T[]> {
  const res = await page.request.get(`${SERVER_URL}/v1/tenants/${TENANT}/${path}`, {
    headers: auth,
  });
  if (!res.ok()) return [];
  return ((await res.json()).items ?? []) as T[];
}

/** The trigger that starts `workflow`, once the server has it. */
async function triggerOf(page: Page, workflow: string): Promise<Trigger> {
  let found: Trigger | undefined;
  await expect
    .poll(
      async () => {
        found = (await items<Trigger>(page, "triggers")).find((t) => t.workflow_name === workflow);
        return found !== undefined;
      },
      { timeout: 180_000, intervals: [2_000] },
    )
    .toBe(true);
  return found!;
}

/**
 * A cell of a row that has no link or button of its own. The link of the row
 * covers it, so the click is forced: Playwright does not click an element
 * that another one covers.
 */
function plainCell(row: Locator, index: number): Locator {
  return row.locator("td").nth(index);
}

test.beforeEach(async ({ page }) => {
  // This page only: a tab opened from a link takes the connection from it.
  await seedConnection(page);
});

test("the browser title names the page or the item", async ({ page }) => {
  test.skip(!FAILED_ID, "no failed execution id provided by the harness");

  await page.goto("/");
  await expect(page).toHaveTitle("Overview | Cloacina");
  await page.goto("/executions");
  await expect(page).toHaveTitle("Executions | Cloacina");
  await page.goto(`/executions/${FAILED_ID}`);
  await expect(page).toHaveTitle(`Execution ${FAILED_ID.slice(0, 8)} | Cloacina`);
  await page.goto("/workflows");
  await expect(page).toHaveTitle("Workflows | Cloacina");
  await page.goto("/workflows/demo-slow-rust");
  await expect(page).toHaveTitle("demo-slow-rust | Cloacina");
  await page.goto("/triggers");
  await expect(page).toHaveTitle("Triggers | Cloacina");
  await page.goto("/graphs");
  await expect(page).toHaveTitle("Graphs | Cloacina");
  await page.goto("/graphs/demo_py_graph");
  await expect(page).toHaveTitle("demo_py_graph | Cloacina");
  await page.goto("/platform/health");
  await expect(page).toHaveTitle("Health | Cloacina");
  await page.goto("/access");
  await expect(page).toHaveTitle("Access | Cloacina");

  // A move inside the app sets it too.
  await page.getByRole("navigation", { name: "Main" }).getByRole("link", { name: "Executions" }).click();
  await expect(page).toHaveTitle("Executions | Cloacina");
});

test("list rows are links, and Cmd-click opens the item in a new tab", async ({ page, context }) => {
  test.skip(!FAILED_ID, "no failed execution id provided by the harness");

  // Executions.
  await page.goto("/executions");
  const execution = page.getByRole("link", { name: new RegExp(FAILED_ID) });
  await expect(execution).toHaveAttribute("href", `/executions/${FAILED_ID}`);
  const executionRow = page.locator("tbody tr", { has: execution });

  // The status cell. The new tab has no seeded connection: it takes the one
  // of this tab, and shows the execution.
  let tab = await openInNewTab(context, plainCell(executionRow, 2));
  await expect(tab).toHaveURL(new RegExp(`/executions/${FAILED_ID}$`));
  await expect(tab.getByTestId("execution-status")).toBeVisible();
  expect(await tab.evaluate(() => window.sessionStorage.getItem("cloacina.active"))).toBe(TENANT);
  await expect(page).toHaveURL(/\/executions$/);
  await tab.close();

  // A plain click on the row opens it in this tab.
  await plainCell(executionRow, 2).click({ force: true });
  await expect(page).toHaveURL(new RegExp(`/executions/${FAILED_ID}$`));

  // Workflows.
  await page.goto("/workflows");
  const workflow = page.getByRole("link", { name: "demo-slow-rust", exact: true });
  await expect(workflow).toHaveAttribute("href", "/workflows/demo-slow-rust");
  const workflowRow = page.locator("tbody tr", { has: workflow });

  // The Updated cell.
  tab = await openInNewTab(context, plainCell(workflowRow, 3));
  await expect(tab).toHaveURL(/\/workflows\/demo-slow-rust$/);
  await expect(tab.getByRole("heading", { name: "demo-slow-rust" })).toBeVisible();
  await expect(page).toHaveURL(/\/workflows$/);
  await tab.close();

  // Each dot of the recent executions is a link to its execution.
  await expect(workflowRow.locator("a.app-rundot").first()).toHaveAttribute(
    "href",
    /^\/executions\/[0-9a-f-]{36}$/,
  );

  // A button of the row does its own action and does not open the row.
  await workflowRow.getByRole("button", { name: "Run workflow" }).click();
  await expect(page.getByRole("dialog")).toBeVisible();
  await expect(page).toHaveURL(/\/workflows$/);
  await page.getByRole("dialog").getByRole("button", { name: "Cancel" }).click();
  await expect(page.getByRole("dialog")).toHaveCount(0);

  await plainCell(workflowRow, 3).click({ force: true });
  await expect(page).toHaveURL(/\/workflows\/demo-slow-rust$/);
});

test("the Executions filters are in the URL, and Reload and Back keep them", async ({ page }) => {
  test.skip(!FAILED_ID, "no failed execution id provided by the harness");
  const filter = page.locator(".app-filterbar__search input");
  const onlyFailWorkflow = async () => {
    await expect(filter).toHaveValue("demo_fail_workflow");
    await expect(page.getByText("demo_fail_workflow").first()).toBeVisible();
    await expect(page.getByText("demo_slow_workflow")).toHaveCount(0);
  };

  // The workflow filter comes from the URL.
  await page.goto("/executions?workflow=demo_fail_workflow");
  await onlyFailWorkflow();

  await page.reload();
  await onlyFailWorkflow();

  // Open an execution and come back.
  await page.getByRole("link", { name: new RegExp(FAILED_ID) }).click();
  await expect(page).toHaveURL(new RegExp(`/executions/${FAILED_ID}$`));
  await page.goBack();
  await expect(page).toHaveURL(/\/executions\?workflow=demo_fail_workflow$/);
  await onlyFailWorkflow();

  // A status filter joins the workflow filter in the URL.
  await page.getByRole("button", { name: "Failed" }).click();
  await expect(page).toHaveURL(/workflow=demo_fail_workflow/);
  await expect(page).toHaveURL(/status=Failed/);
  await page.reload();
  await expect(page.getByRole("button", { name: "Failed" })).toHaveAttribute("aria-pressed", "true");
  await onlyFailWorkflow();

  // An edit of the box goes to the URL.
  await filter.fill("demo_slow_workflow");
  await expect(page).toHaveURL(/workflow=demo_slow_workflow/);

  // The box follows the URL: the Executions link has no filter.
  await page.getByRole("navigation", { name: "Main" }).getByRole("link", { name: "Executions" }).click();
  await expect(page).toHaveURL(/\/executions$/);
  await expect(filter).toHaveValue("");
  await expect(page.getByText("demo_slow_workflow").first()).toBeVisible();
  await expect(page.getByText("demo_fail_workflow").first()).toBeVisible();
});

test("the workflow page keeps its tab in the URL, and Docs is a tab", async ({ page }) => {
  const tab = (name: string) => page.getByRole("tab", { name });
  const selected = (name: string) => expect(tab(name)).toHaveAttribute("aria-selected", "true");

  await page.goto("/workflows/demo-slow-rust");
  await selected("Current execution");
  await expect(tab("Docs")).toHaveAttribute("href", "/workflows/demo-slow-rust?tab=docs");

  await tab("Operational history").click();
  await expect(page).toHaveURL(/\/workflows\/demo-slow-rust\?tab=history$/);
  await expect(page.getByText("Task outcomes").first()).toBeVisible();

  await page.reload();
  await selected("Operational history");
  await expect(page.getByText("Task outcomes").first()).toBeVisible();

  await tab("Docs").click();
  await expect(page).toHaveURL(/\/workflows\/demo-slow-rust\?tab=docs$/);
  await expect(page.getByTestId("workflow-docs")).toContainText("This workflow has no doc.");
  await expect(page.getByText("Task outcomes")).toHaveCount(0);

  await page.goBack();
  await expect(page).toHaveURL(/\?tab=history$/);
  await selected("Operational history");
  await page.goBack();
  await expect(page).toHaveURL(/\/workflows\/demo-slow-rust$/);
  await selected("Current execution");
  await page.goForward();
  await selected("Operational history");

  // A link with the tab opens on it; a tab the page does not have gives the
  // first tab.
  await page.goto("/workflows/demo-slow-rust?tab=docs");
  await selected("Docs");
  await expect(page.getByTestId("workflow-docs")).toBeVisible();
  await page.goto("/workflows/demo-slow-rust?tab=nope");
  await selected("Current execution");
});

test("the graph page keeps its tab in the URL, and Docs is a tab", async ({ page }) => {
  const tab = (name: string) => page.getByRole("tab", { name });
  const selected = (name: string) => expect(tab(name)).toHaveAttribute("aria-selected", "true");

  await page.goto("/graphs/demo_py_graph");
  await selected("Live");
  await expect(page.getByTestId("graph-dag")).toBeVisible();

  await tab("Docs").click();
  await expect(page).toHaveURL(/\/graphs\/demo_py_graph\?tab=docs$/);
  await expect(page.getByTestId("graph-docs")).toContainText("Demo Python computation graph");
  await expect(page.getByTestId("graph-dag")).toHaveCount(0);

  await page.reload();
  await selected("Docs");
  await expect(page.getByTestId("graph-docs")).toContainText("Demo Python computation graph");

  await tab("Operational history").click();
  await expect(page).toHaveURL(/\?tab=history$/);
  await expect(page.getByText("Fire activity", { exact: true })).toBeVisible();

  await page.goBack();
  await selected("Docs");
  await page.goBack();
  await expect(page).toHaveURL(/\/graphs\/demo_py_graph$/);
  await selected("Live");
  await expect(page.getByTestId("graph-dag")).toBeVisible();
});

test("the execution page links its workflow, and a manual execution says manual", async ({ page }) => {
  test.skip(!FAILED_ID, "no failed execution id provided by the harness");

  await page.goto(`/executions/${FAILED_ID}`);
  const workflow = page.getByRole("link", { name: "demo_fail_workflow", exact: true });
  await expect(workflow).toHaveAttribute("href", "/workflows/demo-fail-rust");
  // The harness started it through the API.
  await expect(page.getByTestId("execution-started-by")).toHaveText("manual");

  await workflow.click();
  await expect(page).toHaveURL(/\/workflows\/demo-fail-rust$/);
  await expect(page.getByRole("heading", { name: "demo-fail-rust" })).toBeVisible();
});

test.describe("a workflow with a trigger", () => {
  test.afterAll(async ({ browser }) => {
    if (!TRIGGER_PACKAGE) return;
    // Stop the cron, so its executions do not fill the list of the specs
    // that run after this one.
    const page = await browser.newPage();
    const trigger = (await items<Trigger>(page, "triggers")).find(
      (t) => t.workflow_name === CRON_WORKFLOW,
    );
    if (trigger) {
      const res = await page.request.post(
        `${SERVER_URL}/v1/tenants/${TENANT}/triggers/${trigger.id}/pause`,
        { headers: auth },
      );
      expect(res.ok(), `pause ${trigger.id}: HTTP ${res.status()}`).toBeTruthy();
    }
    await page.close();
  });

  test("trigger rows and the trigger page link the workflow, and an execution links its trigger", async ({
    page,
    context,
  }) => {
    test.skip(!TRIGGER_PACKAGE, "no trigger package provided by the harness");
    test.setTimeout(420_000);

    await uploadOnce(page, TRIGGER_PACKAGE, CRON_PACKAGE);
    const trigger = await triggerOf(page, CRON_WORKFLOW);
    const label = startedByLabel(trigger);
    // CLOACINA-T-1634: a cron trigger of a package has its name
    // (CLOACINA-T-1612), so the pages show the name, not "cron" and the
    // expression.
    expect(trigger.trigger_name).toBe(CRON_TRIGGER);
    expect(label).toBe(CRON_TRIGGER);
    // CLOACINA-T-1570: the trigger URL has the schedule id.
    const triggerUrl = new RegExp(`/triggers/${trigger.id}$`);

    // The row: the workflow name opens the workflow, the row opens the trigger.
    await page.goto("/triggers");
    const row = page.locator("tbody tr", { hasText: CRON_WORKFLOW });
    const rowLink = row.getByRole("link", { name: `Open trigger ${label}`, exact: true });
    await expect(rowLink).toHaveAttribute("href", `/triggers/${trigger.id}`);
    const workflow = row.getByRole("link", { name: CRON_WORKFLOW, exact: true });
    await expect(workflow).toHaveAttribute("href", `/workflows/${CRON_PACKAGE}`);

    await workflow.click();
    await expect(page).toHaveURL(new RegExp(`/workflows/${CRON_PACKAGE}$`));
    await page.goBack();

    // The State cell.
    const tab = await openInNewTab(context, plainCell(row, 2));
    await expect(tab).toHaveURL(triggerUrl);
    await expect(page).toHaveURL(/\/triggers$/);
    await tab.close();

    await plainCell(row, 2).click({ force: true });
    await expect(page).toHaveURL(triggerUrl);
    await expect(page).toHaveTitle(`Trigger ${trigger.id.slice(0, 8)} | Cloacina`);

    // The trigger page links the workflow it starts.
    const fires = page.getByRole("link", { name: CRON_WORKFLOW, exact: true });
    await expect(fires).toHaveAttribute("href", `/workflows/${CRON_PACKAGE}`);

    // An execution that the cron started links the trigger (CLOACINA-T-1568:
    // the one that the execution detail names).
    const started = await executionStartedBy(page, CRON_WORKFLOW, trigger.id);
    await page.goto(`/executions/${started}`);
    const startedBy = page.getByTestId("execution-started-by").getByRole("link");
    await expect(startedBy).toHaveCount(1);
    await expect(startedBy).toHaveText(label);
    await expect(startedBy).toHaveAttribute("href", `/triggers/${trigger.id}`);
    await expect(
      page.getByRole("link", { name: CRON_WORKFLOW, exact: true }),
    ).toHaveAttribute("href", `/workflows/${CRON_PACKAGE}`);
    await startedBy.click();
    await expect(page).toHaveURL(triggerUrl);

    // An old URL by name opens the one trigger with that name, at its id URL.
    const name = trigger.trigger_name ?? trigger.workflow_name;
    await page.goto(`/triggers/${encodeURIComponent(name)}`);
    await expect(page).toHaveURL(triggerUrl);
    await expect(page.getByRole("link", { name: CRON_WORKFLOW, exact: true })).toHaveAttribute(
      "href",
      `/workflows/${CRON_PACKAGE}`,
    );
  });

  test("with two triggers an execution links only the one that fired, and a removed trigger keeps its name with no link", async ({
    page,
  }) => {
    test.skip(!TRIGGER_PACKAGE, "no trigger package provided by the harness");
    test.setTimeout(420_000);

    await uploadOnce(page, TRIGGER_PACKAGE, CRON_PACKAGE);
    const first = await triggerOf(page, CRON_WORKFLOW);

    const instances = `${SERVER_URL}/v1/tenants/${TENANT}/workflows/${CRON_WORKFLOW}/instances`;
    const created = await page.request.post(instances, {
      headers: auth,
      data: { instance_name: SECOND_INSTANCE, cron: SECOND_CRON },
    });
    expect(created.ok(), `create instance: HTTP ${created.status()}`).toBeTruthy();
    const second = (await created.json()).id as string;
    const remove = () =>
      page.request.delete(`${instances}/${SECOND_INSTANCE}`, { headers: auth });
    let removed = false;

    try {
      const both = (await items<Trigger>(page, "triggers")).filter(
        (t) => t.workflow_name === CRON_WORKFLOW,
      );
      expect(both.map((t) => t.id).sort()).toEqual([first.id, second].sort());

      const byFirst = await executionStartedBy(page, CRON_WORKFLOW, first.id);
      const bySecond = await executionStartedBy(page, CRON_WORKFLOW, second);
      const field = page.getByTestId("execution-started-by");

      await page.goto(`/executions/${byFirst}`);
      await expect(field.getByRole("link")).toHaveCount(1);
      await expect(field).toHaveText(startedByLabel(first));
      // CLOACINA-T-1570: each link opens its own schedule, by id.
      await expect(field.getByRole("link")).toHaveAttribute("href", `/triggers/${first.id}`);

      await page.goto(`/executions/${bySecond}`);
      await expect(field.getByRole("link")).toHaveCount(1);
      await expect(field).toHaveText(`cron ${SECOND_CRON}`);
      await expect(field.getByRole("link")).toHaveAttribute("href", `/triggers/${second}`);
      // Started by opens the named instance, not the cron of the package.
      await field.getByRole("link").click();
      await expect(page).toHaveURL(new RegExp(`/triggers/${second}$`));
      await expect(page.getByText(SECOND_CRON, { exact: true })).toBeVisible();

      // Both rows of the list open their own schedule.
      await page.goto("/triggers");
      for (const [trigger, id] of [
        [first, first.id],
        [{ ...first, trigger_name: null, cron_expression: SECOND_CRON }, second],
      ] as const) {
        await expect(
          page.getByRole("link", { name: `Open trigger ${startedByLabel(trigger)}`, exact: true }),
        ).toHaveAttribute("href", `/triggers/${id}`);
      }

      // The old URL by the workflow name names both: the page lists them, and
      // each links its own schedule.
      await page.goto(`/triggers/${CRON_WORKFLOW}`);
      await expect(page.getByText(`2 triggers have the name ${CRON_WORKFLOW}`)).toBeVisible();
      await expect(
        page.getByRole("link", { name: startedByLabel(first), exact: true }),
      ).toHaveAttribute("href", `/triggers/${first.id}`);
      await expect(
        page.getByRole("link", { name: `cron ${SECOND_CRON}`, exact: true }),
      ).toHaveAttribute("href", `/triggers/${second}`);
      await expect(page).toHaveURL(new RegExp(`/triggers/${CRON_WORKFLOW}$`));

      await page.goto(`/executions/${bySecond}`);
      await expect(field.getByRole("link")).toHaveCount(1);

      // The trigger is removed after it fired: the page still opens, and the
      // field names the trigger with no link, because its page is gone.
      const res = await remove();
      expect(res.ok(), `delete instance: HTTP ${res.status()}`).toBeTruthy();
      removed = true;
      await page.reload();
      await expect(page.getByTestId("execution-status")).toBeVisible();
      await expect(field).toHaveText(`cron ${SECOND_CRON}`);
      await expect(field.getByRole("link")).toHaveCount(0);
      await expect(
        page.getByRole("link", { name: CRON_WORKFLOW, exact: true }),
      ).toHaveAttribute("href", `/workflows/${CRON_PACKAGE}`);
    } finally {
      // Left in place, it hides the cron trigger from the pause in afterAll.
      if (!removed) await remove();
    }
  });
});
