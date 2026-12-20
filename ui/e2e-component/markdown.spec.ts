/*
 *  Copyright 2026 Colliery Software
 *  SPDX-License-Identifier: Apache-2.0
 */

import { expect, test, type Page } from "@playwright/test";

/**
 * The Markdown component (CLOACINA-T-1532) on its test page /e2e/markdown
 * (src/routes/markdown_fixture.rs, `e2e-fixtures` feature).
 *
 * Every test cuts the network down to the UI's own origin: a request to any
 * other host is aborted and recorded, so Mermaid must come from the UI build.
 * Aurora's stylesheet asks for its web fonts from fonts.gstatic.com; those
 * fail offline and the system fonts are used, so fonts are not counted.
 */

const MERMAID_PATH = "/mermaid-12.4.1/";

type Net = { foreign: string[]; mermaid: string[] };

async function offline(page: Page, baseURL: string): Promise<Net> {
  const origin = new URL(baseURL).origin;
  const net: Net = { foreign: [], mermaid: [] };
  await page.route("**/*", (route) => {
    const url = route.request().url();
    if (new URL(url).origin !== origin) {
      if (route.request().resourceType() !== "font") net.foreign.push(url);
      return route.abort("internetdisconnected");
    }
    if (url.includes(MERMAID_PATH)) net.mermaid.push(url);
    return route.continue();
  });
  return net;
}

test.describe("Markdown component", () => {
  test("renders headings, lists, tables, links and code", async ({ page, baseURL }) => {
    await offline(page, baseURL!);
    await page.goto("/e2e/markdown");
    const doc = page.locator(".app-markdown");
    await expect(doc.locator("h1")).toHaveText("Sample doc");
    await expect(doc.locator("ul > li")).toHaveText(["first item", "second item"]);
    await expect(doc.locator("table td").first()).toHaveText("fetch");
    await expect(doc.locator("strong")).toHaveText("bold");
    await expect(doc.getByRole("link", { name: "link", exact: true })).toHaveAttribute(
      "href",
      "https://example.com/docs",
    );
    // A javascript: URL keeps its text and loses the link.
    await expect(doc.getByText("bad link")).toBeVisible();
    await expect(doc.getByRole("link", { name: "bad link" })).toHaveCount(0);
    await expect(doc.locator("pre code.language-rust")).toContainText('println!("hello")');
  });

  test("shows raw HTML as text", async ({ page, baseURL }) => {
    await offline(page, baseURL!);
    await page.goto("/e2e/markdown");
    const doc = page.locator(".app-markdown");
    await expect(doc.getByText("<script>window.__rawHtmlRan = true;</script>")).toBeVisible();
    await expect(doc.getByText("Inline <b>raw html</b> stays text.")).toBeVisible();
    await expect(doc.locator("script, b")).toHaveCount(0);
    expect(await page.evaluate(() => (window as { __rawHtmlRan?: boolean }).__rawHtmlRan)).toBe(
      undefined,
    );
  });

  test("draws a Mermaid diagram with no network beyond the UI", async ({ page, baseURL }) => {
    const net = await offline(page, baseURL!);
    await page.goto("/e2e/markdown");
    const block = page.locator(".app-mermaid").first();
    await expect(block).toHaveAttribute("data-state", "ok");
    await expect(block.locator(".app-mermaid__diagram svg")).toBeVisible();
    await expect(block.locator(".app-mermaid__diagram svg")).toContainText("Fetch");
    await expect(block.locator(".app-mermaid__diagram svg")).toContainText("Store");
    await expect(block.locator(".app-mermaid__source")).toBeHidden();
    expect(net.mermaid.length).toBeGreaterThan(0);
    expect(net.foreign).toEqual([]);
  });

  test("shows an invalid diagram's source and an error, and the rest of the doc", async ({
    page,
    baseURL,
  }) => {
    await offline(page, baseURL!);
    await page.goto("/e2e/markdown");
    const block = page.locator(".app-mermaid").nth(1);
    await expect(block).toHaveAttribute("data-state", "error");
    await expect(block.getByRole("alert")).toContainText("Diagram error");
    await expect(block.locator(".app-mermaid__source")).toContainText("this is not -> valid");
    await expect(block.locator("svg")).toHaveCount(0);
    await expect(page.getByText("The end of the doc.")).toBeVisible();
    // The valid diagram before it still draws.
    await expect(page.locator(".app-mermaid").first()).toHaveAttribute("data-state", "ok");
  });

  test("loads no Mermaid for a doc with no diagram", async ({ page, baseURL }) => {
    const net = await offline(page, baseURL!);
    await page.goto("/e2e/markdown?doc=plain");
    await expect(page.locator(".app-markdown h1")).toHaveText("Plain doc");
    await page.waitForLoadState("networkidle");
    expect(net.mermaid).toEqual([]);
    expect(await page.evaluate(() => document.querySelectorAll(".app-mermaid").length)).toBe(0);
  });

  test("draws diagrams in the light, dark and hyper themes", async ({ page, baseURL }) => {
    await offline(page, baseURL!);
    await page.goto("/e2e/markdown");
    const block = page.locator(".app-mermaid").first();
    await expect(block).toHaveAttribute("data-state", "ok");

    const fills: Record<string, string> = {};
    for (const theme of ["light", "dark", "hyper"]) {
      // What the theme toggle does (aurora_leptos::theme::apply_theme).
      await page.evaluate((t) => {
        const html = document.documentElement;
        html.setAttribute("data-theme", t);
        html.style.colorScheme = t === "hyper" ? "" : t;
      }, theme);
      // The node fill is the theme's --panel-2 token.
      const want = await page.evaluate(() => {
        const probe = document.createElement("span");
        probe.style.color = "var(--panel-2)";
        document.body.appendChild(probe);
        const c = getComputedStyle(probe).color;
        probe.remove();
        return c;
      });
      await expect
        .poll(() =>
          block
            .locator(".app-mermaid__diagram svg .node rect, .app-mermaid__diagram svg .node path")
            .first()
            .evaluate((el) => getComputedStyle(el).fill),
        )
        .toBe(want);
      fills[theme] = want;
    }
    expect(new Set(Object.values(fills)).size).toBe(3);
  });
});
