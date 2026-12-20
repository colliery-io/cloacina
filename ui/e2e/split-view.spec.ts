/*
 *  Copyright 2026 Colliery Software
 *  SPDX-License-Identifier: Apache-2.0
 */

import { expect, test, type Locator, type Page } from "@playwright/test";

import { uploadOnce } from "./docs-packages";
import { API_KEY, FAILED_ID, SERVER_URL, TENANT, openInNewTab, seedConnection } from "./env";

/**
 * CLOACINA-T-1543: the split view. With an execution, a workflow, a trigger
 * or a graph open, the list of its section is a pane on the left.
 *
 * The seeded lane gives `demo-slow-rust`, `demo-fail-rust` (one failed
 * execution), the graph `demo_py_graph` (with node docs), and packs
 * `demo-py-cron` (a cron trigger; navigation.spec.ts uploads it). The
 * Executions case starts more executions of `demo_fail_workflow`, so its
 * filtered list is longer than the pane.
 */

const auth = { Authorization: `Bearer ${API_KEY}` };
const tenantApi = `${SERVER_URL}/v1/tenants/${TENANT}`;
const FAIL_WORKFLOW = "demo_fail_workflow";
const TRIGGER_PACKAGE = process.env.E2E_TRIGGER_PY_PACKAGE ?? "";
const CRON_PACKAGE = "demo-py-cron";
const CRON_WORKFLOW = "demo_py_cron_workflow";
/** A second schedule of the cron workflow. It fires once a year. */
const SPLIT_INSTANCE = "t1543-split";
const SPLIT_CRON = "0 0 3 1 1 *";

type Execution = { id: string; workflow_name: string };
type Trigger = { id: string; workflow_name: string };

function pane(page: Page): Locator {
  return page.getByTestId("list-pane");
}

function paneRows(page: Page): Locator {
  return pane(page).locator("a.app-pane__row");
}

function paneRow(page: Page, href: string): Locator {
  return pane(page).locator(`a.app-pane__row[href="${href}"]`);
}

/** The open row is marked, and it is the only one. */
async function expectMarked(page: Page, href: string) {
  await expect(paneRow(page, href)).toHaveAttribute("aria-current", "page");
  await expect(pane(page).locator('a[aria-current="page"]')).toHaveCount(1);
}

/** The scroll position of the list of the pane. */
function paneScroll(page: Page): Promise<number> {
  return pane(page)
    .locator(".app-pane__list")
    .evaluate((el) => el.scrollTop);
}

/** True when `row` shows inside the list of the pane. */
async function inView(page: Page, row: Locator): Promise<boolean> {
  const list = await pane(page).locator(".app-pane__list").boundingBox();
  const box = await row.boundingBox();
  if (!list || !box) return false;
  return box.y >= list.y - 1 && box.y + box.height <= list.y + list.height + 1;
}

async function items<T>(page: Page, path: string): Promise<T[]> {
  const res = await page.request.get(`${tenantApi}/${path}`, { headers: auth });
  if (!res.ok()) return [];
  return ((await res.json()).items ?? []) as T[];
}

/** At least `count` executions of the failing workflow. */
async function failedExecutions(page: Page, count: number): Promise<Execution[]> {
  const have = await items<Execution>(page, `executions?workflow=${FAIL_WORKFLOW}&limit=50`);
  for (let i = have.length; i < count; i++) {
    const res = await page.request.post(`${tenantApi}/workflows/${FAIL_WORKFLOW}/execute`, {
      headers: auth,
      data: { context: {} },
    });
    expect(res.ok(), `start ${FAIL_WORKFLOW}: HTTP ${res.status()}`).toBeTruthy();
  }
  let all: Execution[] = [];
  await expect
    .poll(
      async () => {
        all = await items<Execution>(page, `executions?workflow=${FAIL_WORKFLOW}&limit=50`);
        return all.length;
      },
      { timeout: 60_000 },
    )
    .toBeGreaterThanOrEqual(count);
  return all;
}

test.beforeEach(async ({ page }) => {
  await seedConnection(page);
  await page.setViewportSize({ width: 1280, height: 800 });
});

test("executions: the pane keeps the filter, swaps the item, keeps its scroll, and moves with the arrows", async ({
  page,
  context,
}) => {
  test.skip(!FAILED_ID, "no failed execution id provided by the harness");
  // A short window, so the list is longer than the pane.
  await page.setViewportSize({ width: 1280, height: 480 });
  const runs = await failedExecutions(page, 10);

  // The filtered list: open its first row.
  await page.goto(`/executions?workflow=${FAIL_WORKFLOW}`);
  const first = page.locator('table[aria-label="Executions"] a.app-rowlink').first();
  const firstHref = (await first.getAttribute("href"))!;
  await first.click();
  await expect(page).toHaveURL(new RegExp(`${firstHref}$`));
  await expect(page.getByTestId("execution-status")).toBeVisible();

  // The pane: the list with its filter, the open row marked.
  await expect(pane(page)).toBeVisible();
  await expect(page.getByTestId("list-pane-filter")).toHaveText(FAIL_WORKFLOW);
  await expect(page.getByTestId("list-pane-all")).toHaveAttribute(
    "href",
    `/executions?workflow=${FAIL_WORKFLOW}`,
  );
  await expectMarked(page, firstHref);
  await expect(paneRows(page)).toHaveCount(Math.min(runs.length, 50));
  for (const name of await pane(page).locator(".app-pane__name").allTextContents()) {
    expect(name).toBe(FAIL_WORKFLOW);
  }

  // Scroll the pane to its end and open the last row: the item swaps, the
  // pane keeps its scroll and its filter.
  await pane(page).locator(".app-pane__list").hover();
  await page.mouse.wheel(0, 3000);
  let scrolled = 0;
  await expect
    .poll(async () => {
      const at = await paneScroll(page);
      const settled = at > 0 && at === scrolled;
      scrolled = at;
      return settled;
    })
    .toBe(true);
  const last = paneRows(page).last();
  const lastHref = (await last.getAttribute("href"))!;
  await last.click();
  await expect(page).toHaveURL(new RegExp(`${lastHref}$`));
  await expectMarked(page, lastHref);
  await expect(page.locator(".app-crumbs__item--current")).toHaveText(
    lastHref.split("/").pop()!.slice(0, 8),
  );
  expect(await paneScroll(page)).toBe(scrolled);
  await expect(page.getByTestId("list-pane-filter")).toHaveText(FAIL_WORKFLOW);
  // A move from the pane: the breadcrumb names the list.
  await expect(page.locator(".app-crumbs__link")).toHaveText(["Executions"]);

  // Up and Down, with the focus on a row, open the row before or after.
  await last.focus();
  await page.keyboard.press("ArrowUp");
  const before = paneRows(page).nth((await paneRows(page).count()) - 2);
  const beforeHref = (await before.getAttribute("href"))!;
  await expect(page).toHaveURL(new RegExp(`${beforeHref}$`));
  await expectMarked(page, beforeHref);
  await expect(before).toBeFocused();
  await page.keyboard.press("ArrowDown");
  await expect(page).toHaveURL(new RegExp(`${lastHref}$`));
  await expect(last).toBeFocused();
  // The last row has no row after it.
  await page.keyboard.press("ArrowDown");
  await expect(page).toHaveURL(new RegExp(`${lastHref}$`));

  // Cmd-click on a row opens it in a new tab; this tab stays.
  const top = paneRows(page).first();
  const topHref = (await top.getAttribute("href"))!;
  const tab = await openInNewTab(context, top);
  await expect(tab).toHaveURL(new RegExp(`${topHref}$`));
  await expect(tab.getByTestId("execution-status")).toBeVisible();
  await expect(page).toHaveURL(new RegExp(`${lastHref}$`));
  await expectMarked(page, lastHref);
  await tab.close();

  // The name of the list opens the full list, with the filter.
  await page.getByTestId("list-pane-all").click();
  await expect(page).toHaveURL(new RegExp(`/executions\\?workflow=${FAIL_WORKFLOW}$`));
  await expect(pane(page)).toHaveCount(0);
});

test("executions: a direct link opens the split unfiltered, with the row marked and in view", async ({
  page,
}) => {
  test.skip(!FAILED_ID, "no failed execution id provided by the harness");
  await page.setViewportSize({ width: 1280, height: 480 });
  const all = await items<Execution>(page, "executions?limit=50");
  expect(all.length).toBeGreaterThan(8);
  // A row far down the list.
  const deep = all[all.length - 1];
  const href = `/executions/${deep.id}`;
  // Count the scrolls of the pane's list from the first paint.
  await page.addInitScript(() => {
    (window as unknown as { paneScrolls: number }).paneScrolls = 0;
    document.addEventListener(
      "scroll",
      (e) => {
        if ((e.target as Element).classList?.contains("app-pane__list")) {
          (window as unknown as { paneScrolls: number }).paneScrolls += 1;
        }
      },
      true,
    );
  });

  await page.goto(href);
  await expect(page.getByTestId("execution-status")).toBeVisible();
  await expectMarked(page, href);
  await expect(page.getByTestId("list-pane-filter")).toHaveCount(0);
  await expect(page.getByTestId("list-pane-all")).toHaveAttribute("href", "/executions");
  await expect.poll(() => page.evaluate(() => (window as unknown as { paneScrolls: number }).paneScrolls)).toBe(1);
  // The web fonts swap in after the first paint; the row stays in view.
  await page.evaluate(() => document.fonts.ready.then(() => undefined));
  await page.evaluate(
    () => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))),
  );
  expect(await inView(page, paneRow(page, href)), "the open row is in view").toBe(true);
  // One scroll, and nothing moved the list after it.
  expect(await page.evaluate(() => (window as unknown as { paneScrolls: number }).paneScrolls)).toBe(1);
  expect(await paneScroll(page)).toBeGreaterThan(0);
  // The page itself did not scroll.
  expect(await page.evaluate(() => window.scrollY)).toBe(0);
});

test("executions: an execution opened from a workflow keeps the trail until the pane opens another", async ({
  page,
}) => {
  test.skip(!FAILED_ID, "no failed execution id provided by the harness");
  await page.goto("/workflows/demo-fail-rust");
  const current = page.locator('a.app-plainlink[href^="/executions/"]').first();
  const href = (await current.getAttribute("href"))!;
  await current.click();
  await expect(page).toHaveURL(new RegExp(`${href}$`));
  await expect(page.locator(".app-crumbs__link")).toHaveText([
    "Workflows",
    "demo-fail-rust / demo_fail_workflow",
  ]);
  await expectMarked(page, href);

  // Another execution from the pane: its parent is the list.
  const otherRow = pane(page).locator('a.app-pane__row:not([aria-current="page"])').first();
  const otherHref = (await otherRow.getAttribute("href"))!;
  await otherRow.click();
  await expect(page).toHaveURL(new RegExp(`${otherHref}$`));
  await expect(page.locator(".app-crumbs__link")).toHaveText(["Executions"]);
});

test("workflows: the pane swaps the workflow, moves with the arrows, and a direct link marks the row", async ({
  page,
}) => {
  await page.goto("/workflows");
  await page.getByRole("link", { name: "demo-slow-rust", exact: true }).click();
  await expect(page).toHaveURL(/\/workflows\/demo-slow-rust$/);
  await expect(page.getByRole("heading", { name: "demo-slow-rust" })).toBeVisible();
  await expectMarked(page, "/workflows/demo-slow-rust");

  await paneRow(page, "/workflows/demo-fail-rust").click();
  await expect(page).toHaveURL(/\/workflows\/demo-fail-rust$/);
  await expect(page.getByRole("heading", { name: "demo-fail-rust" })).toBeVisible();
  await expectMarked(page, "/workflows/demo-fail-rust");

  // The arrows move through the list.
  const hrefs = await paneRows(page).evaluateAll((rows) =>
    rows.map((r) => r.getAttribute("href")!),
  );
  const at = hrefs.indexOf("/workflows/demo-fail-rust");
  const step = at + 1 < hrefs.length ? 1 : -1;
  await paneRow(page, "/workflows/demo-fail-rust").focus();
  await page.keyboard.press(step === 1 ? "ArrowDown" : "ArrowUp");
  await expect(page).toHaveURL(new RegExp(`${hrefs[at + step]}$`));
  await expectMarked(page, hrefs[at + step]);

  // A direct link.
  await page.goto("/workflows/demo-slow-rust?tab=docs");
  await expectMarked(page, "/workflows/demo-slow-rust");
  await expect(page.getByTestId("workflow-docs")).toBeVisible();

  // The index is the full-width list, with no pane.
  await page.goto("/workflows");
  await expect(page.locator('table[aria-label="Workflows"]')).toBeVisible();
  await expect(pane(page)).toHaveCount(0);
});

test.describe("triggers", () => {
  test.afterAll(async ({ browser }) => {
    if (!TRIGGER_PACKAGE) return;
    const page = await browser.newPage();
    await page.request.delete(`${tenantApi}/workflows/${CRON_WORKFLOW}/instances/${SPLIT_INSTANCE}`, {
      headers: auth,
    });
    await page.close();
  });

  test("triggers: the pane swaps the trigger, and a direct link marks the row", async ({ page }) => {
    test.skip(!TRIGGER_PACKAGE, "no trigger package provided by the harness");
    test.setTimeout(300_000);
    await uploadOnce(page, TRIGGER_PACKAGE, CRON_PACKAGE);
    let ours: Trigger[] = [];
    await expect
      .poll(
        async () => {
          ours = (await items<Trigger>(page, "triggers")).filter((t) => t.workflow_name === CRON_WORKFLOW);
          return ours.length;
        },
        { timeout: 180_000, intervals: [2_000] },
      )
      .toBeGreaterThan(0);
    if (ours.length < 2) {
      const res = await page.request.post(`${tenantApi}/workflows/${CRON_WORKFLOW}/instances`, {
        headers: auth,
        data: { instance_name: SPLIT_INSTANCE, cron: SPLIT_CRON },
      });
      expect(res.ok(), `create instance: HTTP ${res.status()}`).toBeTruthy();
      ours = (await items<Trigger>(page, "triggers")).filter((t) => t.workflow_name === CRON_WORKFLOW);
    }
    const [a, b] = ours;

    await page.goto("/triggers");
    await page.locator(`table a.app-rowlink[href="/triggers/${a.id}"]`).click({ force: true });
    await expect(page).toHaveURL(new RegExp(`/triggers/${a.id}$`));
    await expectMarked(page, `/triggers/${a.id}`);

    await paneRow(page, `/triggers/${b.id}`).click();
    await expect(page).toHaveURL(new RegExp(`/triggers/${b.id}$`));
    await expectMarked(page, `/triggers/${b.id}`);
    await expect(page.getByRole("link", { name: CRON_WORKFLOW, exact: true })).toBeVisible();

    await page.goto(`/triggers/${a.id}`);
    await expectMarked(page, `/triggers/${a.id}`);
  });
});

test("graphs: a direct link marks the row, and a node doc opens over the item, not as a column", async ({
  page,
}) => {
  await page.goto("/graphs/demo_py_graph");
  await expect(page.getByRole("heading", { name: "demo_py_graph" })).toBeVisible();
  await expectMarked(page, "/graphs/demo_py_graph");

  const item = page.locator(".app-splitview__item");
  const before = (await item.boundingBox())!;
  const paneBox = (await pane(page).boundingBox())!;

  await page.locator('svg.cl-dag [data-id="acc:py_alpha"]').click();
  const panel = page.getByRole("dialog", { name: "py_alpha" });
  await expect(panel).toBeVisible();
  await expect(panel.getByTestId("doc-what")).toContainText("the latest bid and ask");

  // The panel lies over the item, right of the pane; the layout does not
  // change for it. It slides in: measure it once it is at the right edge.
  await expect
    .poll(async () => {
      const b = (await panel.boundingBox())!;
      return Math.round(b.x + b.width);
    })
    .toBe(1280);
  const box = (await panel.boundingBox())!;
  expect(box.x).toBeGreaterThanOrEqual(paneBox.x + paneBox.width);
  expect(box.x).toBeGreaterThanOrEqual(before.x);
  const during = (await item.boundingBox())!;
  expect(during.width).toBe(before.width);
  expect(during.x).toBe(before.x);
  await expect(pane(page)).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(page.getByRole("dialog")).toHaveCount(0);
});

test("the pane hides to a rail, and the choice holds for the session", async ({ page }) => {
  await page.goto("/workflows/demo-slow-rust");
  const toggle = page.getByTestId("list-pane-toggle");
  await expect(toggle).toHaveAttribute("aria-expanded", "true");
  const wide = (await page.locator(".app-splitview__item").boundingBox())!.width;

  await toggle.click();
  await expect(toggle).toHaveAttribute("aria-expanded", "false");
  await expect(toggle).toHaveAccessibleName("Show list");
  await expect(paneRows(page)).toHaveCount(0);
  const wider = (await page.locator(".app-splitview__item").boundingBox())!.width;
  expect(wider).toBeGreaterThan(wide + 200);

  // A reload and another section keep it hidden.
  await page.reload();
  await expect(page.getByTestId("list-pane-toggle")).toHaveAttribute("aria-expanded", "false");
  await page.goto("/graphs/demo_py_graph");
  await expect(page.getByTestId("list-pane-toggle")).toHaveAttribute("aria-expanded", "false");

  await page.getByTestId("list-pane-toggle").click();
  await expectMarked(page, "/graphs/demo_py_graph");
  await page.reload();
  await expect(page.getByTestId("list-pane-toggle")).toHaveAttribute("aria-expanded", "true");
});

test("at 1280 px the wide pages fit beside the pane", async ({ page }) => {
  test.skip(!FAILED_ID, "no failed execution id provided by the harness");
  for (const path of ["/workflows/demo-slow-rust", `/executions/${FAILED_ID}`]) {
    await page.goto(path);
    await expect(pane(page)).toBeVisible();
    await expect(page.locator(".cl-dag, [data-testid='execution-graph']").first()).toBeVisible();
    // Nothing is wider than the window.
    const overflow = await page.evaluate(
      () => document.documentElement.scrollWidth - document.documentElement.clientWidth,
    );
    expect(overflow, path).toBe(0);
  }
});

test("at 390 px the pane hides and the item takes the full width", async ({ page }) => {
  test.skip(!FAILED_ID, "no failed execution id provided by the harness");
  await page.setViewportSize({ width: 390, height: 844 });
  for (const [path, ready] of [
    [`/executions/${FAILED_ID}`, page.getByTestId("execution-status")],
    ["/workflows/demo-slow-rust", page.getByRole("heading", { name: "demo-slow-rust" })],
    ["/graphs/demo_py_graph", page.getByRole("heading", { name: "demo_py_graph" })],
  ] as const) {
    await page.goto(path);
    await expect(ready).toBeVisible();
    await expect(pane(page)).toBeHidden();
    const item = (await page.locator(".app-splitview__item").boundingBox())!;
    // The main area has 16 px of padding on each side.
    expect(item.width, path).toBeGreaterThanOrEqual(390 - 32 - 1);
    // The breadcrumb leads back to the list.
    await expect(page.locator(".app-crumbs__link").first()).toBeVisible();
  }
});
