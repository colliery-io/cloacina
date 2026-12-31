/*
 *  Visual-regression suite (CLOACI-T-0771) — pixel gate for the Aurora design
 *  system in its themes (CLOACINA-T-0943, CLOACINA-T-1536). Captures each
 *  route in light, dark and hyper at a fixed 1440-wide viewport, and Overview
 *  at 390 wide (the shell on a phone), and asserts against committed
 *  baselines via `toHaveScreenshot`.
 *
 *  Run on the seeded e2e stack (the deterministic environment; from the repo
 *  root):
 *    angreal test ui-e2e --visual                       # assert
 *    angreal test ui-e2e --visual --update-baselines    # refresh baselines
 *
 *  Or against the live demo stack (`angreal ui up`):
 *    npm run test:visual            # assert
 *    npm run test:visual -- -u      # refresh baselines (after intended changes)
 *
 *  The detail routes come from the environment, so one spec serves both
 *  stacks: E2E_VISUAL_WORKFLOW (a package name; default `demo-py-workflow`,
 *  the demo stack's) and E2E_VISUAL_GRAPH (default `market_pipeline`). The
 *  graph-detail shot skips when the server has no such graph. The seeded e2e
 *  lane sets E2E_VISUAL_GRAPH=demo_py_graph, the Python graph it packs
 *  (CLOACINA-T-0939).
 *
 *  Theme: Aurora reads `localStorage["aurora-theme"]` before the first paint
 *  (THEME_INIT_SCRIPT in index.html), so each shot seeds that key and
 *  emulates the matching `prefers-color-scheme`.
 *
 *  What it gates: layout, colour, typography, spacing and words. The seeded
 *  lane waits until each seeded execution has ended, so every page shows the
 *  same executions in the same states on each run. Only text that changes
 *  between two runs is masked (see `masks`), and the tolerance is set so that
 *  a removed section, a removed sidebar link or a changed colour fails the
 *  shot (CLOACINA-T-1572).
 *
 *  Platform note: snapshots are OS-specific (font AA differs). The darwin
 *  baselines are captured on the maintainer host; the `ui-visual` workflow
 *  generates the linux ones (`update_baselines = true`).
 */
import { fileURLToPath } from "node:url";
import { test, expect, type Locator, type Page } from "@playwright/test";
import { API_KEY, SERVER_URL, TENANT } from "./env";

const STORAGE_KEY = "cloacina.connection";
const THEME_KEY = "aurora-theme";
const THEMES = ["light", "dark", "hyper"] as const;
type Theme = (typeof THEMES)[number];

const VISUAL_WORKFLOW = process.env.E2E_VISUAL_WORKFLOW ?? "demo-py-workflow";
const VISUAL_GRAPH = process.env.E2E_VISUAL_GRAPH ?? "market_pipeline";

/** The text that changes between two runs of the seeded lane or between two
 *  releases. Everything else on a page is the same on each run, so it is not masked. */
function masks(page: Page): Locator[] {
  return [
    // Relative times ("12s ago"): the clock moves between two runs.
    page.locator("time.cl-reltime"),
    // Execution ids: the server makes a new id for each execution.
    page.locator(".app-attention__names .cl-tnum"), // Overview, Needs attention
    page.locator(".cl-feed__actor"), // Overview, Recently finished
    page.locator("a.app-rowlink > .app-meta"), // Executions
    page.locator('a.app-plainlink[href^="/executions/"]'), // workflow page
    // Durations: the seeded tasks sleep for a time with jitter.
    page.locator(".cl-feed__text"), // Overview, Recently finished
    page.locator('table[aria-label="Executions"] td.cl-tnum'),
    page.locator(".cl-kv").filter({ hasText: "Duration" }).locator(".cl-kv__value"),
    // The task table of the workflow page lists the tasks in one fixed order
    // (CLOACINA-T-1579), so only its Duration column is masked.
    page.locator('table[aria-label="Tasks"] tbody td:nth-child(4)'),
    // The version: a release changes it (CLOACINA-T-1638).
    page.locator(".app-connect__version"), // the footer of the connect gate
    page.locator('[data-testid="platform-row-server"] td:nth-child(3)'), // Overview
    // The time of the last build, in the Compiler and Reconciler rows.
    page.locator('[data-testid="platform-row-compiler"] td:nth-child(3)'),
    page.locator('[data-testid="platform-row-reconciler"] td:nth-child(3)'),
  ];
}

// visual.css gives each masked inline text a fixed width while the shot is
// taken, so its mask has the same size on each run.
const VISUAL_CSS = fileURLToPath(new URL("./visual.css", import.meta.url));

// Fixed-viewport (not fullPage) capture: the 1440x900 viewport gates the
// chrome and the part of each page above the fold at a stable size.
//
// Tolerance: zero differing pixels. The darwin baselines passed three runs in
// a row at zero. A removed sidebar link differed by 202 pixels and a swap of
// the ok and bad colours by 158, so a tolerance above zero must stay well
// under that. When one shot needs more, give that shot its own
// `maxDiffPixels`, with a comment that says why; do not raise it here.
const SHOT = {
  maxDiffPixels: 0,
  animations: "disabled" as const,
  caret: "hide" as const,
  fullPage: false,
  stylePath: VISUAL_CSS,
};

async function useTheme(page: Page, theme: Theme) {
  // Hyper is a dark theme: it sets no colour scheme of its own.
  await page.emulateMedia({ colorScheme: theme === "hyper" ? "dark" : theme });
  await page.addInitScript(
    ([key, value]) => window.localStorage.setItem(key, value),
    [THEME_KEY, theme] as [string, string],
  );
}

test.beforeEach(async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.addInitScript(
    ([key, value]) => window.sessionStorage.setItem(key, value),
    [STORAGE_KEY, JSON.stringify({ serverUrl: SERVER_URL, apiKey: API_KEY, tenant: TENANT })] as [
      string,
      string,
    ],
  );
});

/** The health control of the top bar once the first ops snapshot is in: it
 *  shows "Connecting…" before. Every page of the shell has it. */
function healthReady(page: Page): Locator {
  return page.locator('[data-testid="health-control"]:not([data-state="connecting"])');
}

async function settle(page: Page) {
  try {
    await page.waitForLoadState("networkidle", { timeout: 8000 });
  } catch {
    /* live polling keeps the network busy; proceed */
  }
  await page.waitForTimeout(900);
}

/** The names of the computation graphs the server knows, or [] when it has
 *  none (the seeded e2e lane). */
async function graphNames(page: Page): Promise<string[]> {
  try {
    const res = await page.request.get(`${SERVER_URL}/v1/health/graphs`, {
      headers: { Authorization: `Bearer ${API_KEY}` },
    });
    const items = ((await res.json()).items ?? []) as { name: string }[];
    return items.map((g) => g.name);
  } catch {
    return [];
  }
}

type Route = {
  name: string;
  path: string;
  /** Parts of the page that load on their own. The shot waits for each, so
   *  it never catches a part still loading. */
  ready?: (page: Page) => Locator[];
};

const ROUTES: Route[] = [
  {
    name: "overview",
    path: "/",
    ready: (page) => [
      page.getByTestId("attention-item").first(),
      page.locator('[data-testid="recently-finished"] .cl-feed__row').first(),
      page.getByTestId("platform-row-executor"),
    ],
  },
  {
    name: "workflows",
    path: "/workflows",
    ready: (page) => [page.locator('table[aria-label="Workflows"] tbody tr').first()],
  },
  {
    name: "workflow-detail",
    path: `/workflows/${encodeURIComponent(VISUAL_WORKFLOW)}`,
    ready: (page) => [
      page.locator('[data-testid="execution-graph"] svg').first(),
      page.locator('table[aria-label="Tasks"] tbody tr').first(),
      // The breadcrumb names the workflow once the page has loaded it.
      page.locator(".app-crumbs__item--current", { hasText: " / " }),
    ],
  },
  {
    name: "executions",
    path: "/executions",
    ready: (page) => [page.locator('table[aria-label="Executions"] tbody tr').first()],
  },
  { name: "triggers", path: "/triggers" },
  { name: "graphs", path: "/graphs" },
];

for (const theme of THEMES) {
  test.describe(theme, () => {
    test.beforeEach(async ({ page }) => {
      await useTheme(page, theme);
    });

    test(`connect gate (${theme})`, { tag: "@visual" }, async ({ page }) => {
      await page.context().clearCookies();
      await page.addInitScript((key) => window.sessionStorage.removeItem(key), STORAGE_KEY);
      await page.goto("/connect");
      await settle(page);
      await expect(page).toHaveScreenshot(`connect-${theme}.png`, { ...SHOT, mask: masks(page) });
    });

    for (const { name, path, ready } of ROUTES) {
      test(`${name} (${theme})`, { tag: "@visual" }, async ({ page }) => {
        await page.goto(path);
        for (const part of [healthReady(page), ...(ready?.(page) ?? [])]) {
          await expect(part).toBeVisible();
        }
        await settle(page);
        await expect(page).toHaveScreenshot(`${name}-${theme}.png`, { ...SHOT, mask: masks(page) });
      });
    }

    // The shell on a phone (CLOACINA-T-1542): the sidebar is a drawer, and
    // the breadcrumb has a row of its own under brand, tenant and health.
    test(`overview-narrow (${theme})`, { tag: "@visual" }, async ({ page }) => {
      await page.setViewportSize({ width: 390, height: 844 });
      await page.goto("/");
      for (const part of [
        healthReady(page),
        page.getByTestId("attention-item").first(),
        page.locator('[data-testid="recently-finished"] .cl-feed__row').first(),
      ]) {
        await expect(part).toBeVisible();
      }
      await settle(page);
      await expect(page).toHaveScreenshot(`overview-narrow-${theme}.png`, {
        ...SHOT,
        // At this width the error of the failed execution wraps, so its
        // timestamps show: they change between runs.
        mask: [...masks(page), page.locator(".app-attention__detail")],
      });
    });

    test(`graph-detail (${theme})`, { tag: "@visual" }, async ({ page }) => {
      const names = await graphNames(page);
      test.skip(
        !names.includes(VISUAL_GRAPH),
        `the server has no graph "${VISUAL_GRAPH}"`,
      );
      await page.goto(`/graphs/${encodeURIComponent(VISUAL_GRAPH)}`);
      await expect(page.locator('[data-testid="graph-dag"] svg').first()).toBeVisible();
      await expect(healthReady(page)).toBeVisible();
      await settle(page);
      await expect(page).toHaveScreenshot(`graph-detail-${theme}.png`, { ...SHOT, mask: masks(page) });
    });
  });
}
