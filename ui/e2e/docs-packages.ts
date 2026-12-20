/*
 *  Copyright 2026 Colliery Software
 *  SPDX-License-Identifier: Apache-2.0
 */

import { expect, type Locator, type Page } from "@playwright/test";
import { API_KEY, SERVER_URL, TENANT } from "./env";

/**
 * The packages with docs (CLOACINA-T-1533, CLOACINA-T-1534). The lane packs
 * `examples/fixtures/docs-rust` and `demo-py-workflow`; the first spec that
 * needs one uploads it through the UI, and the next finds it there.
 */
export const DOCS_RUST_PACKAGE = process.env.E2E_DOCS_RUST_PACKAGE ?? "";
export const DOCS_PY_PACKAGE = process.env.E2E_DOCS_PY_PACKAGE ?? "";
/**
 * Version 0.1.1 of `demo-py-workflow`, with another `why` of `transform`
 * (CLOACINA-T-1576). The lane packs it beside the first version.
 */
export const DOCS_PY_PACKAGE_V2 = process.env.E2E_DOCS_PY_PACKAGE_V2 ?? "";

/** The author guide that a page with no doc links to (CLOACINA-T-1546). */
export const AUTHOR_GUIDE_URL =
  "https://colliery-io.github.io/cloacina/how-to/service/document-a-package/";

/** The link to the author guide in `scope`: it opens the guide in a new tab. */
export async function expectAuthorGuideLink(scope: Page | Locator) {
  const link = scope.getByTestId("author-guide-link");
  await expect(link).toBeVisible();
  await expect(link).toHaveAttribute("href", AUTHOR_GUIDE_URL);
  await expect(link).toHaveAttribute("target", "_blank");
}

async function workflow(page: Page, name: string) {
  return page.request.get(`${SERVER_URL}/v1/tenants/${TENANT}/workflows/${name}`, {
    headers: { Authorization: `Bearer ${API_KEY}` },
  });
}

/** Upload `archive` through the UI, unless the workflow `name` is there. */
export async function uploadOnce(page: Page, archive: string, name: string) {
  if ((await workflow(page, name)).ok()) return;
  await upload(page, archive);
}

/** Upload `archive` through the UI. */
export async function upload(page: Page, archive: string) {
  await page.goto("/workflows/upload");
  await page.setInputFiles('input[type="file"][accept=".cloacina"]', archive);
  await page.getByRole("button", { name: "Upload" }).click();
  await expect(page.getByText(/package registered/i)).toBeVisible({ timeout: 30_000 });
}

/** Wait until the compiler has built the package and stored its docs. */
export async function waitBuilt(page: Page, name: string) {
  await expect
    .poll(
      async () => {
        const res = await workflow(page, name);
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
