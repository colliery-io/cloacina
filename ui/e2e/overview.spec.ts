/*
 *  Copyright 2026 Colliery Software
 *  SPDX-License-Identifier: Apache-2.0
 */

import { expect, test, type Page } from "@playwright/test";

import { API_KEY, SERVER_URL, TENANT, seedConnection } from "./env";
import { feedOpsSnapshot } from "./ops-snapshot";

/**
 * CLOACINA-T-1545: Overview opens with "Needs attention", then "Running now"
 * and "Recently finished", then the platform rows of the Health page.
 *
 * The seeded lane gives a failed execution of `demo_fail_workflow` and
 * executions of `demo_slow_workflow`. Its server runs tasks in its process
 * and has no agents, so no task of it waits and no component of it is in a
 * fault. The cases for those states, and the case for an empty list, give the
 * page other answers of the API: see `feed`.
 *
 * CLOACINA-T-1575: the executions list gives each row its failed task and its
 * waiting task, filters by start time and by a waiting task, and counts the
 * filter. The page reads those and asks for no task list of an execution.
 */

const auth = { Authorization: `Bearer ${API_KEY}` };
const tenantApi = `${SERVER_URL}/v1/tenants/${TENANT}`;

const EXECUTIONS = /\/v1\/tenants\/[^/]+\/executions\?/;
const WORKFLOWS = /\/v1\/tenants\/[^/]+\/workflows$/;
const TRIGGERS = /\/v1\/tenants\/[^/]+\/triggers\?/;
const GRAPHS = /\/v1\/health\/graphs$/;

type Execution = {
  id: string;
  workflow_name: string;
  status: string;
  started_at: string;
  completed_at: string | null;
  failed_task?: { id: string; task_name: string; last_error: string | null } | null;
  waiting_task?: {
    id: string;
    task_name: string;
    wait_reason: { code: string; message: string };
    waiting_tasks: number;
  } | null;
};
type Task = { task_name: string; status: string; last_error: string | null };
type Workflow = { package_name: string; workflow_name: string; paused: boolean };
type List<T> = { items: T[]; total: number };

/**
 * Change the answer of the server to each request that matches `pattern`,
 * before the page gets it. `change` gets the body and the URL of the request.
 */
async function feed<T>(
  page: Page,
  pattern: RegExp,
  change: (body: T, url: URL) => T,
): Promise<void> {
  await page.route(pattern, async (route) => {
    const response = await route.fetch();
    const body = (await response.json()) as T;
    await route.fulfill({ response, json: change(body, new URL(route.request().url())) });
  });
}

/** Collect the URL of each request the page makes for the tasks of an execution. */
function taskRequests(page: Page): string[] {
  const urls: string[] = [];
  page.on("request", (r) => {
    if (/\/executions\/[^/?]+\/tasks$/.test(r.url())) urls.push(r.url());
  });
  return urls;
}

function execution(id: string, status: string, endedMinutesAgo: number): Execution {
  const at = new Date(Date.now() - endedMinutesAgo * 60_000).toISOString();
  return {
    id,
    workflow_name: "demo_slow_workflow",
    status,
    started_at: at,
    completed_at: status === "Running" ? null : at,
    failed_task: null,
    waiting_task: null,
  };
}

function taskName(name: string): string {
  return `public::demo-slow-rust::demo_slow_workflow::${name}`;
}

function failedExecution(id: string, endedMinutesAgo: number, error: string): Execution {
  return {
    ...execution(id, "Failed", endedMinutesAgo),
    failed_task: { id: `task-${id}`, task_name: taskName("step_1"), last_error: error },
  };
}

function waitingExecution(
  id: string,
  startedMinutesAgo: number,
  message: string,
  waitingTasks = 1,
): Execution {
  return {
    ...execution(id, "Running", startedMinutesAgo),
    waiting_task: {
      id: `task-${id}`,
      task_name: taskName("step_2"),
      wait_reason: { code: "no_agent", message },
      waiting_tasks: waitingTasks,
    },
  };
}

/** The request of the page is the list of running executions with a waiting task. */
function isWaitingList(url: URL): boolean {
  return url.searchParams.get("status") === "Running" && url.searchParams.get("waiting") === "true";
}

/** A healthy server that runs tasks in its process. */
const HEALTHY = { alive: true, ready: true, reason: null, tasks_run_in_process: true };

function items(page: Page, kind?: string) {
  const selector = kind
    ? `[data-testid="attention-item"][data-kind="${kind}"]`
    : '[data-testid="attention-item"]';
  return page.getByTestId("attention").locator(selector);
}

test.beforeEach(async ({ page }) => {
  await seedConnection(page);
});

test.afterEach(async ({ page }) => {
  // The page polls: a request of it can be in a `feed` route when the test
  // ends.
  await page.unrouteAll({ behavior: "ignoreErrors" });
});

test("Overview opens with the list, and has no count tiles and no search link", async ({ page }) => {
  await page.goto("/");
  await expect(page.getByRole("heading", { name: "Overview" })).toBeVisible();

  const sections = page.locator("section h3");
  await expect(sections.first()).toContainText("Needs attention");
  await expect(sections).toHaveCount(4);
  await expect(sections.nth(1)).toContainText("Running now");
  await expect(sections.nth(2)).toContainText("Recently finished");
  await expect(sections.nth(3)).toContainText("Platform");
  // The heading says the window of the failed executions.
  await expect(page.getByTestId("attention")).toContainText(
    "failed executions: started in the last 24 hours",
  );

  await expect(page.locator(".cl-stat")).toHaveCount(0);
  await expect(page.getByText("Find a workflow")).toHaveCount(0);
  await expect(page.getByText("runs tracked")).toHaveCount(0);
  await expect(page.getByText("Computation graphs")).toHaveCount(0);
});

test("a failed execution is in the list with its error, and its link opens it", async ({ page }) => {
  // The newest failed execution: the list shows the newest ones.
  const failed = (await (
    await page.request.get(`${tenantApi}/executions?status=Failed&limit=1`, { headers: auth })
  ).json()) as List<Execution>;
  test.skip(failed.items.length === 0, "no failed execution on this stack");
  const { id, workflow_name } = failed.items[0];

  const { tasks } = (await (
    await page.request.get(`${tenantApi}/executions/${id}/tasks`, { headers: auth })
  ).json()) as { tasks: Task[] };
  const failedTask = tasks.find((t) => t.status === "Failed");
  expect(failedTask, "the failed execution has a failed task").toBeTruthy();
  const error = failedTask!.last_error?.trim();
  expect(error, "the failed task has an error").toBeTruthy();

  const workflows = (await (
    await page.request.get(`${tenantApi}/workflows`, { headers: auth })
  ).json()) as List<Workflow>;
  const workflow = workflows.items.find((w) => w.workflow_name === workflow_name);
  expect(workflow, `the server lists the package of ${workflow_name}`).toBeTruthy();

  const tasksAsked = taskRequests(page);
  await page.goto("/");
  const row = items(page, "failed-execution").filter({ hasText: id.slice(0, 8) });
  await expect(row).toHaveCount(1);
  await expect(row).toHaveAttribute("data-tone", "bad");
  await expect(row).toContainText("Failed execution");
  // The failed task and its error.
  await expect(row).toContainText(failedTask!.task_name.split("::").pop()!);
  await expect(row).toContainText(error!);
  // The error comes with the row of the list: no request per execution.
  expect(tasksAsked).toEqual([]);

  // Each name is a link: the workflow, and the execution.
  await expect(row.getByRole("link", { name: workflow_name, exact: true })).toHaveAttribute(
    "href",
    `/workflows/${workflow!.package_name}`,
  );
  const execution = row.getByRole("link", { name: id.slice(0, 8), exact: true });
  await expect(execution).toHaveAttribute("href", `/executions/${id}`);
  await execution.click();
  await expect(page).toHaveURL(new RegExp(`/executions/${id}$`));
  await expect(page.getByTestId("execution-status")).toHaveText(/failed/i);
});

test("an execution that runs is under Running now, with a link to the running executions", async ({
  page,
}) => {
  const started = await page.request.post(`${tenantApi}/workflows/demo_slow_workflow/execute`, {
    headers: auth,
    data: {},
  });
  expect(started.ok(), `execute demo_slow_workflow: HTTP ${started.status()}`).toBeTruthy();
  const id = (await started.json()).execution_id as string;

  await page.goto("/");
  const section = page.getByTestId("running-now");
  const card = section.locator(`a[href="/executions/${id}"]`);
  await expect(card).toBeVisible();
  await expect(card).toContainText("demo_slow_workflow");
  await expect(card).toContainText(/running/i);

  const all = section.getByRole("link", { name: "All running executions" });
  await expect(all).toHaveAttribute("href", "/executions?status=Running");
  await all.click();
  await expect(page).toHaveURL(/\/executions\?status=Running$/);
  await expect(page.getByRole("button", { name: "Running" })).toHaveAttribute(
    "aria-pressed",
    "true",
  );
});

test("the list and Recently finished link the filtered Executions list", async ({ page }) => {
  await page.goto("/");

  await expect(
    page.getByTestId("recently-finished").getByRole("link", { name: "Completed executions" }),
  ).toHaveAttribute("href", "/executions?status=Completed");
  // A finished execution is a link to its page.
  await expect(
    page.getByTestId("recently-finished").locator('a[href^="/executions/"]').first(),
  ).toBeVisible();

  const failed = page.getByTestId("attention").getByRole("link", { name: "All failed executions" });
  await expect(failed).toHaveAttribute("href", "/executions?status=Failed");
  await failed.click();
  await expect(page).toHaveURL(/\/executions\?status=Failed$/);
  await expect(page.getByRole("button", { name: "Failed" })).toHaveAttribute(
    "aria-pressed",
    "true",
  );
  await expect(page.getByText("demo_fail_workflow").first()).toBeVisible();
  await expect(page.getByText("demo_slow_workflow")).toHaveCount(0);
});

/** Each row whose test id starts with `prefix`: its key, its tone and its text. */
async function componentRows(page: Page, prefix: string): Promise<(string | null)[][]> {
  return page.locator(`[data-testid^="${prefix}"]`).evaluateAll(
    (rows, prefix) =>
      rows.map((row) => [
        row.getAttribute("data-testid")!.replace(prefix, ""),
        row.getAttribute("data-tone"),
        (row as HTMLElement).innerText.replace(/\s+/g, " ").trim(),
      ]),
    prefix,
  );
}

test("the platform rows are the rows of the Health page, and link to it", async ({ page }) => {
  await page.goto("/platform/health");
  // The version of the server row comes from a second request.
  await expect(page.getByTestId("health-row-server")).toContainText(/version \d/, {
    timeout: 20_000,
  });
  const health = await componentRows(page, "health-row-");
  expect(health.map((r) => r[0])).toEqual([
    "server",
    "readiness",
    "compiler",
    "reconciler",
    "executor",
  ]);

  await page.goto("/");
  await expect(page.getByTestId("platform-row-server")).toContainText(/version \d/, {
    timeout: 20_000,
  });
  const overview = await componentRows(page, "platform-row-");
  // Each row has the same key and the same tone.
  expect(overview.map((r) => r.slice(0, 2))).toEqual(health.map((r) => r.slice(0, 2)));
  // The compiler and reconciler rows have counts and times that can move
  // between the two reads: the other rows have the same text too.
  const steady = (rows: (string | null)[][]) =>
    rows.filter((r) => r[0] !== "compiler" && r[0] !== "reconciler");
  expect(steady(overview)).toEqual(steady(health));
  // No agents on this server is not a fault: tasks run in its process.
  await expect(page.getByTestId("platform-row-executor")).toHaveAttribute("data-tone", "neutral");

  const section = page.getByTestId("platform");
  await expect(section.getByRole("link", { name: "Health", exact: true })).toHaveAttribute(
    "href",
    "/platform/health",
  );
  const server = page.getByTestId("platform-row-server").getByRole("link", { name: "Server" });
  await expect(server).toHaveAttribute("href", "/platform/health");
  await server.click();
  await expect(page).toHaveURL(/\/platform\/health$/);
  await expect(page.getByRole("heading", { name: "Health" })).toBeVisible();
});

test("with nothing to show, the list says so in one line", async ({ page }) => {
  // The seeded stack always has a failed execution. Give the page a tenant
  // with nothing wrong: no executions, no triggers, no graphs, no paused
  // workflow, and a healthy server.
  await feedOpsSnapshot(page, HEALTHY);
  await feed<List<Execution>>(page, EXECUTIONS, (body) => ({ ...body, items: [], total: 0 }));
  await feed<List<object>>(page, TRIGGERS, (body) => ({ ...body, items: [], total: 0 }));
  await feed<List<object>>(page, GRAPHS, (body) => ({ ...body, items: [], total: 0 }));
  await feed<List<Workflow>>(page, WORKFLOWS, (body) => ({
    ...body,
    items: body.items.map((w) => ({ ...w, paused: false })),
  }));

  await page.goto("/");
  const empty = page.getByTestId("attention-empty");
  await expect(empty).toBeVisible({ timeout: 20_000 });
  await expect(empty).toHaveText("Nothing needs attention.");
  await expect(items(page)).toHaveCount(0);
  await expect(page.getByTestId("running-now")).toContainText("No execution runs now.");
  await expect(page.getByTestId("recently-finished")).toContainText(
    "No execution has finished yet.",
  );
});

test("the list has a waiting task, a failed poll, a fault, a stopped graph and a paused workflow", async ({
  page,
}) => {
  // The seeded stack has none of these. The page gets: a server that runs no
  // task in its process and has no agents, a running execution with a task
  // that waits, a trigger whose last poll failed, a stopped graph, and
  // `demo-slow-rust` as paused.
  const waitingId = "11111111-2222-4333-8444-555555555555";
  const reason = "no live agent of tenant public in pool default";
  await feedOpsSnapshot(page, { ...HEALTHY, tasks_run_in_process: false });
  await feed<List<Execution>>(page, EXECUTIONS, (body, url) =>
    url.searchParams.get("status") === "Running"
      ? { ...body, items: [waitingExecution(waitingId, 5, reason, 2)], total: 1 }
      : body,
  );
  const tasksAsked = taskRequests(page);
  await feed<List<object>>(page, TRIGGERS, (body) => ({
    ...body,
    items: [
      ...body.items,
      {
        id: "99999999-2222-4333-8444-555555555555",
        schedule_type: "trigger",
        workflow_name: "demo_slow_workflow",
        enabled: true,
        cron_expression: null,
        trigger_name: "fed poller",
        poll_interval_ms: 5000,
        next_run_at: null,
        last_run_at: null,
        created_at: new Date().toISOString(),
        paused: false,
        paused_at: null,
        last_poll_at: new Date().toISOString(),
        last_poll_error: "no agent of the tenant took the poll",
      },
    ],
  }));
  await feed<List<object>>(page, GRAPHS, (body) => ({
    ...body,
    items: [
      ...body.items,
      { name: "fed graph", health: { state: "stopped" }, accumulators: [], paused: false },
    ],
  }));
  await feed<List<Workflow>>(page, WORKFLOWS, (body) => ({
    ...body,
    items: body.items.map((w) => ({ ...w, paused: w.package_name === "demo-slow-rust" })),
  }));

  await page.goto("/");

  const waiting = items(page, "waiting-task");
  await expect(waiting).toHaveCount(1, { timeout: 20_000 });
  await expect(waiting).toHaveAttribute("data-tone", "warn");
  await expect(waiting).toContainText(`step_2: ${reason} (and 1 more task)`);
  // The reason comes with the row of the list: no request per execution.
  expect(tasksAsked).toEqual([]);
  await expect(waiting.getByRole("link", { name: "demo_slow_workflow" })).toHaveAttribute(
    "href",
    "/workflows/demo-slow-rust",
  );
  await expect(waiting.getByRole("link", { name: waitingId.slice(0, 8) })).toHaveAttribute(
    "href",
    `/executions/${waitingId}`,
  );

  const trigger = items(page, "trigger").filter({ hasText: "fed poller" });
  await expect(trigger).toHaveCount(1);
  await expect(trigger).toContainText("last poll: no agent of the tenant took the poll");
  await expect(trigger.getByRole("link", { name: "fed poller" })).toHaveAttribute(
    "href",
    "/triggers/99999999-2222-4333-8444-555555555555",
  );

  const component = items(page, "component");
  await expect(component).toHaveCount(1);
  await expect(component).toHaveAttribute("data-tone", "bad");
  await expect(component).toContainText("No agents registered. Tasks wait for an agent.");
  await expect(component.getByRole("link", { name: "Executor" })).toHaveAttribute(
    "href",
    "/platform/health",
  );
  // The platform row has the same tone.
  await expect(page.getByTestId("platform-row-executor")).toHaveAttribute("data-tone", "bad");

  const graph = items(page, "graph").filter({ hasText: "fed graph" });
  await expect(graph).toHaveCount(1);
  await expect(graph).toContainText("stopped");
  await expect(graph.getByRole("link", { name: "fed graph" })).toHaveAttribute(
    "href",
    "/graphs/fed%20graph",
  );

  const paused = items(page, "paused-workflow");
  await expect(paused).toHaveCount(1);
  await expect(paused.getByRole("link", { name: "demo_slow_workflow" })).toHaveAttribute(
    "href",
    "/workflows/demo-slow-rust",
  );

  // The execution that waits also runs.
  await expect(
    page.getByTestId("running-now").locator(`a[href="/executions/${waitingId}"]`),
  ).toBeVisible();
});

test("the list shows five failed and five waiting executions, and counts the rest", async ({
  page,
}) => {
  // The server counts 8 failed executions that started in the last 24 hours,
  // and 6 running executions with a waiting task. The page asks for five of
  // each.
  const failed = Array.from({ length: 5 }, (_, n) =>
    failedExecution(`aaaaaaa${n}-2222-4333-8444-555555555555`, n + 1, `boom ${n}`),
  );
  const waiting = Array.from({ length: 5 }, (_, n) =>
    waitingExecution(`ccccccc${n}-2222-4333-8444-555555555555`, n + 1, `no agent ${n}`),
  );
  const asked: URL[] = [];
  await feedOpsSnapshot(page, HEALTHY);
  await feed<List<Execution>>(page, EXECUTIONS, (body, url) => {
    asked.push(url);
    if (url.searchParams.get("status") === "Failed") return { ...body, items: failed, total: 8 };
    if (isWaitingList(url)) return { ...body, items: waiting, total: 6 };
    return body;
  });
  const tasksAsked = taskRequests(page);

  await page.goto("/");
  const failedRows = items(page, "failed-execution");
  await expect(failedRows).toHaveCount(5);
  for (let n = 0; n < 5; n++) {
    await expect(failedRows.nth(n)).toContainText(`aaaaaaa${n}`);
    await expect(failedRows.nth(n)).toContainText(`step_1: boom ${n}`);
  }
  const moreFailed = page.getByTestId("attention-more-failed").getByRole("link");
  await expect(moreFailed).toHaveText("3 more failed executions started in the last 24 hours");
  await expect(moreFailed).toHaveAttribute("href", "/executions?status=Failed");

  const waitingRows = items(page, "waiting-task");
  await expect(waitingRows).toHaveCount(5);
  await expect(waitingRows.first()).toContainText("step_2: no agent 0");
  const moreWaiting = page.getByTestId("attention-more-waiting").getByRole("link");
  await expect(moreWaiting).toHaveText("1 more running execution with a waiting task");
  await expect(moreWaiting).toHaveAttribute("href", "/executions?status=Running");

  // The failed list asks for the executions that started in the last 24
  // hours, five of them; the waiting list asks the server for the running
  // executions with a waiting task, not for the tasks of each.
  const failedAsk = asked.find((u) => u.searchParams.get("status") === "Failed")!;
  expect(failedAsk.searchParams.get("limit")).toBe("5");
  const since = Date.parse(failedAsk.searchParams.get("since") ?? "");
  expect(Math.abs(Date.now() - 24 * 3_600_000 - since)).toBeLessThan(10 * 60_000);
  expect(asked.find(isWaitingList)!.searchParams.get("limit")).toBe("5");
  expect(tasksAsked).toEqual([]);
});
