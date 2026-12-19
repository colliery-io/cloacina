/*
 *  Doc-site screenshot generator (not a CI test): recaptures the
 *  docs/public/images/web-ui/*.png images from the UI on the demo stack
 *  (`angreal ui up`). It needs the demo packages (`demo-cron-rust`,
 *  `market_pipeline`). Run from ui/:
 *    E2E_BASE_URL=http://localhost:8080 E2E_SERVER_URL=http://localhost:8080 \
 *    E2E_API_KEY=clk_demo_bootstrap_key_0001 E2E_TENANT=public \
 *    npx playwright test e2e/docshots.spec.ts --project=chromium
 *  The images go to /tmp/docshots; copy them to docs/public/images/web-ui/.
 */
import { expect, test, type Locator, type Page } from "@playwright/test";
import * as fs from "fs";
import { API_KEY, SERVER_URL, TENANT, healthControl, openHealthMenu, seedConnection } from "./env";

const OUT = "/tmp/docshots";
fs.mkdirSync(OUT, { recursive: true });

const auth = { Authorization: `Bearer ${API_KEY}` };

/** Wait until no "Loading" text shows, the top bar is complete, then shoot. */
async function shot(page: Page, name: string, ready: Locator[] = []) {
  for (const locator of ready) {
    await expect(locator.first()).toBeVisible({ timeout: 60_000 });
  }
  await expect(page.getByRole("banner").getByTestId("search-control")).toBeVisible();
  await expect(healthControl(page)).toContainText(/Healthy|issue/, { timeout: 60_000 });
  await expect(page.getByText(/^Loading/).filter({ visible: true })).toHaveCount(0, { timeout: 60_000 });
  try {
    await page.waitForLoadState("networkidle", { timeout: 4000 });
  } catch {}
  // Let charts and open animations settle.
  await page.waitForTimeout(1500);
  await page.screenshot({ path: `${OUT}/${name}.png` });
  // eslint-disable-next-line no-console
  console.log(`SHOT ${name}`);
}

function pane(page: Page): Locator {
  return page.getByTestId("list-pane");
}

function paneRows(page: Page): Locator {
  return pane(page).locator("a.app-pane__row");
}

test("regenerate doc-site web-ui screenshots @audit", async ({ page }) => {
  test.setTimeout(600_000);
  await page.setViewportSize({ width: 1440, height: 900 });
  await seedConnection(page);

  // Land, hop to Health by client-side navigation (the shell keeps the same
  // ops socket), wait for its rows, then hop back: the Platform rows of
  // Overview read the connected feed.
  await page.goto("/");
  await page.getByRole("navigation", { name: "Main" }).getByRole("link", { name: "Health", exact: true }).click();
  await expect(page).toHaveURL(/\/platform\/health/);
  await shot(page, "12-health", [page.getByRole("tab", { name: "Components" })]);

  await page.getByRole("navigation", { name: "Main" }).getByRole("link", { name: "Overview", exact: true }).click();
  await shot(page, "01-overview", [page.getByTestId("platform"), page.getByTestId("recently-finished")]);

  await page.goto("/workflows");
  await shot(page, "02-workflows", [page.getByRole("link", { name: /demo-cron-rust/ })]);

  // The item pages show the list pane on the left.
  await page.goto("/workflows/demo-cron-rust?tab=history");
  await shot(page, "03-workflow-detail", [paneRows(page), page.getByRole("tab", { name: "Operational history" })]);

  await page.goto("/executions");
  await shot(page, "04-executions", [page.getByRole("link", { name: /demo_/ })]);

  // A completed execution of the six-task demo workflow, with the pane
  // beside it.
  const res = await page.request.get(
    `${SERVER_URL}/v1/tenants/${TENANT}/executions?status=Completed&workflow=demo_slow_workflow&limit=1`,
    { headers: auth },
  );
  const execId = ((await res.json()).items ?? [])[0]?.id;
  expect(execId, "a completed execution on the demo stack").toBeTruthy();
  await page.goto(`/executions/${execId}`);
  await shot(page, "05-execution-detail", [
    paneRows(page),
    page.getByTestId("execution-status"),
    page.getByTestId("execution-graph"),
  ]);

  await page.goto("/triggers");
  await shot(page, "06-triggers", [page.getByRole("link", { name: /demo_/ })]);

  await page.goto("/graphs");
  await shot(page, "07-graphs", [page.getByRole("link", { name: "market_pipeline" })]);

  await page.goto("/graphs/market_pipeline");
  await shot(page, "08-graph-detail", [paneRows(page), page.getByTestId("graph-dag")]);

  await page.getByRole("button", { name: "＋ inject" }).first().click();
  await shot(page, "09-inject-modal", [page.getByRole("dialog")]);

  // The search palette, with a workflow name typed.
  await page.goto("/");
  await expect(page.getByTestId("platform")).toBeVisible({ timeout: 60_000 });
  await page.getByRole("banner").getByTestId("search-control").click();
  const palette = page.getByRole("dialog", { name: "Search" });
  await palette.getByRole("combobox", { name: "Search" }).fill("demo_slow");
  await shot(page, "10-search-palette", [
    palette.getByRole("group", { name: "Workflows", exact: true }).getByRole("option"),
    palette.getByRole("group", { name: "Executions", exact: true }).getByRole("option"),
  ]);
  await page.keyboard.press("Escape");
  await expect(palette).toHaveCount(0);

  // The health menu of the top bar.
  const menu = await openHealthMenu(page);
  await shot(page, "11-health-menu", [menu.getByTestId("health-server-version")]);
});
